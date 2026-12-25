// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

mod sci_b_irq;
mod timed;

use super::pad_lines::PadLines;
use super::uart_waveform::{UartFraming, UartNarrator};
use super::wave_plan::NarrationFit;
use crate::SimResult;
use std::collections::VecDeque;
use std::io::{self, Write};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

/// Phase 2B.3b (issue #192): the UART's self-perpetuating wake. It has one
/// kind of wakeup ("do one tick of work"); the low bits carry the chain's
/// generation (see `wake_gen`), so the first chain is token 0.
const UART_WAKE_TOKEN: u32 = 0;
/// Generation bits of a wake token. A chain is superseded by bumping the
/// generation; its in-flight event then fires stale and is dropped. Kept far
/// below the SCI_B edge tokens (`0x5C1B_xxxx`).
const UART_WAKE_GEN_MASK: u32 = 0xFFFF;

/// The pad lines a UART drives, in the order a lab probes them.
pub(crate) const UART_LINES: &[&str] = &["TX", "RX"];
pub(crate) const LINE_TX: usize = 0;
pub(crate) const LINE_RX: usize = 1;

/// Characters a narration may hold waiting for the wire before it is published
/// anyway, compressed.
///
/// A writer that outruns the baud rate forever would otherwise buffer forever
/// and the trace would stay empty — the one outcome worse than a compressed
/// one. 256 is deeper than any real TX FIFO (the PL011's is 32), so a burst
/// hits this only when the firmware is genuinely transmitting faster than the
/// line it programmed can carry.
const WIRE_BURST_CAP: usize = 256;

/// A projection of this UART's rows in the machine's ONE bus trace — NOT a
/// second home.
///
/// It holds no state: [`Uart::trace_snapshot`] computes it on demand by
/// filtering the shared ring (see [`crate::bus::bus_trace`]). It survives the
/// move off the old per-instance `VecDeque` only because the tests written
/// against it are what prove that move changed no observable behaviour.
///
/// `seq` is therefore the GLOBAL sequence number, not a per-UART counter. That
/// is the point: one counter across every wired bus is what makes "did this
/// UART byte precede that I²C address phase?" answerable at all.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UartTraceEvent {
    pub seq: u64,
    pub direction: &'static str,
    pub byte: u8,
}

/// The UART cross-link contracts — a model that can HOST a stream peer
/// ([`UartStreamHost`]) and the peer itself ([`UartStreamDevice`]). Declared
/// in [`peripherals::device`](crate::peripherals::device) — the ONE home for
/// the vocabulary of things that hang off a wire — and re-exported here so
/// every existing `impl`, bound and intra-doc link at this path keeps
/// resolving.
pub use crate::peripherals::device::{UartStreamDevice, UartStreamHost};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UartRegisterLayout {
    #[default]
    Stm32F1,
    Stm32V2,
    Nrf52,
    /// NXP Kinetis Low-Power UART (LPUART), as on the KW41Z / K-series. A flat
    /// 32-bit register block: BAUD@0x00, STAT@0x04 (TDRE/TC/RDRF in the high
    /// byte), CTRL@0x08 (TE/RE + TIE/TCIE interrupt enables), DATA@0x0C
    /// (read pops RX, write transmits). Register offsets ingested from the
    /// public CMSIS-SVD (cmsis-svd-data: NXP/MKW41Z4.svd).
    Lpuart,
    /// Standard 16550 (THR/RBR@0x00, LSR@0x05). Byte-addressed.
    Ns16550,
    /// Synopsys DW_apb_uart: 16550 semantics, 4-byte register stride, LSR@0x14
    /// (Dialog/Renesas DA1469x).
    DwApbUart,
    /// ARM PrimeCell PL011 (DR@0x00, FR@0x18; RXFE set when empty).
    Pl011,
    /// Cadence UART (Xilinx Zynq) — FIFO@0x30, SR@0x2C.
    Cadence,
    /// Silicon Labs EFM32 USART (Series 0) — STATUS@0x10, reset 0x40.
    Efm32,
    /// Silicon Labs EFR32 USART (Series 1) — STATUS@0x10, reset 0x2040.
    Efr32,
    /// Silicon Labs EFR32 Series-2 USART (xG21–xG29) — the Series-1 register
    /// block shifted: STATUS@0x18, RXDATA@0x24, TXDATA@0x38. Flag semantics and
    /// the STATUS reset value are unchanged (TXBL|TXIDLE = 0x2040). Offsets
    /// from the vendor CMSIS header (simplicity_sdk `efr32mg26_usart.h`,
    /// `USART_TypeDef`).
    Efr32s2,
    /// Silicon Labs LEUART (Low Energy UART) — STATUS@0x08, reset 0x10.
    Leuart,
    /// Renesas SCI (classic SH/RX and RA-series) — SSR@0x04, byte registers.
    Sci,
    /// Renesas SCI_B (RA8M1/RA8D1/RA8T1) — the 32-bit rework of the SCI:
    /// RDR@0x00, TDR@0x04, CCR0-CCR4@0x08-0x18, CESR@0x1C, CSR@0x48 (TDRE
    /// bit29, TEND bit30, RDRF bit31). Offsets from the FSP CMSIS header
    /// `R7FA8M1AH.h` (`R_SCI_B0_Type`). TX is gated on CCR0.TE; the control
    /// registers read back what firmware wrote.
    SciB,
    /// Renesas SCIFA (RZ/G2L, RZ/V2L; Renode `RenesasRZG_SCIFA`): 16-bit
    /// register block SMR@0x00, BRR@0x02, SCR@0x04, FTDR@0x06, FSR@0x08
    /// (TDFE bit 5, TEND bit 6, RDF bit 1, DR bit 0), FRDR@0x0A, FCR@0x0C,
    /// FDR@0x0E, SPTR@0x10, LSR@0x12, SEMR@0x14, FTCR@0x16. TX is dropped
    /// while SCR.TE is clear. Interrupts are not modelled.
    Scifa,
    /// Gaisler APBUART (LEON/GRLIB) — DATA@0x00, STATUS@0x04.
    Gaisler,
    /// Nuvoton NPCX — UTBUF@0x00, URBUF@0x02, readiness in UICTRL@0x04.
    Npcx,
    /// Maxim MAX32650 — FIFO@0x1C, STAT@0x08.
    Max32650,
    /// lowRISC OpenTitan — WDATA@0x1C, RDATA@0x18, STATUS@0x14.
    OpenTitan,
    /// Atmel/Microchip SAM USART (SAM3/SAM4) — US_IER/IDR/IMR@0x08/0x0C/0x10,
    /// US_CSR@0x14, US_RHR@0x18, US_THR@0x1C. IER/IDR/IMR and level IRQs
    /// follow the modeled CSR flags; error/status producers beyond TXRDY,
    /// TXEMPTY, and the RX queue's RXRDY remain outside this model.
    Sam,
    /// Microchip SAMD5x/SAME5x SERCOM USART — DATA@0x28, INTFLAG@0x18.
    Sercom,
    /// NXP i.MX UART — UTXD@0x40, URXD@0x00, USR1@0x94.
    Imx,
    /// SiFive UART (FE310/FU540) — txdata@0x00 / rxdata@0x04, status folded in
    /// data; TX/RX watermark IE/IP at 0x10/0x14. FIFO occupancy is bounded to
    /// immediate TX drain and the live RX byte queue.
    Sifive,
    /// LiteX UART — rxtx@0x00, txfull@0x04 (TX faithful, RX approximate).
    Litex,
    /// VexRiscv Murax SoC UART (SpinalHDL) — DATA@0x00, STATUS@0x04 with TX-free
    /// count in bits[23:16] and RX-occupancy in bits[31:24].
    Murax,
    /// Microsemi/Microchip CoreUARTapb (Mi-V) — TxData@0x00, RxData@0x04,
    /// Status@0x10 (TXRDY bit0, RXRDY bit1).
    CoreUart,
    /// NXP/Freescale Kinetis K6x UART (classic 8-bit, not LPUART) — D@0x07,
    /// S1@0x04 (TDRE bit7, TC bit6, RDRF bit5).
    KinetisUart,
    /// PULP uDMA UART — DMA-only TX (no byte-write register); STATUS@0x20,
    /// DATA@0x34. Estate-level: reads don't fault, TX byte-path is nominal.
    Pulp,
    /// Freescale MPC5500 eSCI (MPC5567) — DR@0x06 (byte at 0x07), SR@0x08
    /// (TDRE bit31, TC bit30, RDRF bit29). Big-endian part; this estate-level
    /// model keeps the engine's little-endian status byte order.
    Esci,
    /// PicoSoC simpleuart — reg_dat@0x04 (write=TX, read=RX), no status register
    /// (TX blocks in HW; RX reads -1 when empty). Estate-level.
    PicoUart,
    /// FocalTech FT9001 USART (Renode `UART.FT9001_USART`): byte registers
    /// BDL@0x00, BDH@0x01, CR2@0x02 (TE bit 3), CR1@0x03, DRL@0x06,
    /// BRDF@0x0A, FCR@0x0E, FSR@0x11 (REMPTY bit 0, TEMPTY bit 2, RFTS bit 5,
    /// FTC bit 6), FCR2@0x13 (RXFCLR bit 0), FSR2@0x15. TX is dropped while
    /// CR2.TE is clear. Interrupts are not modelled.
    Ft9001,
    /// Microchip AVR USART0 (ATmega328P), mirrored from the CPU: UCSR0A@0x00,
    /// UCSR0B@0x01, UCSR0C@0x02, UBRR0@0x04/0x05, UDR0@0x06. The AVR core keeps
    /// the registers firmware reads back; this model hosts the stream peers and
    /// the RX queue behind them, so the console stays with the CPU.
    Avr,
    /// Vendor-neutral map: offsets and ready bits come from chip YAML
    /// (`config.profile: custom` plus `tx_offset` / `status_offset` / …).
    /// The concrete [`UartRegMap`] lives on the `Uart` instance — see
    /// [`Uart::with_custom_map`].
    ///
    /// Custom maps do **not** model TX/TC IRQ enables (`txeie_mask` /
    /// `tcie_mask` stay 0; `cr1` is unused). Fire-and-forget TX capture and
    /// status/RX polling work; interrupt-driven TX needs a named family layout
    /// or a future YAML extension.
    Custom,
}

impl FromStr for UartRegisterLayout {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let v = value.trim().to_ascii_lowercase();
        match v.as_str() {
            "stm32f1" | "f1" | "legacy" => Ok(Self::Stm32F1),
            "stm32v2" | "v2" | "modern" | "stm32-modern" | "h5" | "stm32h5" => Ok(Self::Stm32V2),
            "nrf52" | "nordic" => Ok(Self::Nrf52),
            "lpuart" | "kinetis" | "nxp" => Ok(Self::Lpuart),
            "16550" | "ns16550" | "uart16550" => Ok(Self::Ns16550),
            "dw_apb_uart" | "dwapb" | "designware" => Ok(Self::DwApbUart),
            "pl011" | "primecell" | "rp2040" => Ok(Self::Pl011),
            "cadence" | "cdns" | "zynq" => Ok(Self::Cadence),
            "efm32" => Ok(Self::Efm32),
            "efr32" => Ok(Self::Efr32),
            "efr32s2" | "efr32_series2" | "efr32xg2" => Ok(Self::Efr32s2),
            "leuart" => Ok(Self::Leuart),
            "sci" | "renesas_sci" | "sh_sci" => Ok(Self::Sci),
            "sci_b" | "renesas_sci_b" | "ra8_sci" => Ok(Self::SciB),
            "scifa" | "renesas_scifa" | "rzg_scifa" => Ok(Self::Scifa),
            "gaisler" | "apbuart" | "grlib" => Ok(Self::Gaisler),
            "npcx" | "nuvoton" => Ok(Self::Npcx),
            "max32650" | "maxim" => Ok(Self::Max32650),
            "opentitan" | "lowrisc" => Ok(Self::OpenTitan),
            "sam" | "sam_usart" | "atmel" => Ok(Self::Sam),
            "sercom" | "samd5" => Ok(Self::Sercom),
            "imx" | "imxuart" => Ok(Self::Imx),
            "sifive" => Ok(Self::Sifive),
            "litex" => Ok(Self::Litex),
            "murax" => Ok(Self::Murax),
            "coreuart" | "miv" => Ok(Self::CoreUart),
            "k6xf" | "kinetis_uart" => Ok(Self::KinetisUart),
            "pulp" | "udma" => Ok(Self::Pulp),
            "esci" | "mpc5567" => Ok(Self::Esci),
            "picosoc" | "simpleuart" => Ok(Self::PicoUart),
            "ft9001" | "ft9001_usart" | "focaltech" => Ok(Self::Ft9001),
            "avr" | "atmega" | "usart0" => Ok(Self::Avr),
            "custom" | "generic" | "offsets" => Ok(Self::Custom),
            _ => Err(format!(
                "unsupported UART register layout '{}'; supported: stm32f1, stm32v2, nrf52, \
                 lpuart, ns16550, dw_apb_uart, pl011, cadence, efm32, efr32, efr32s2, leuart, sci, \
                 sci_b, scifa, gaisler, npcx, max32650, opentitan, sam, sercom, imx, sifive, litex, murax, \
                 coreuart, k6xf, pulp, esci, picosoc, ft9001, avr, custom",
                value
            )),
        }
    }
}

/// The complete per-family UART register map: register offsets plus the
/// interrupt-enable bit masks. **Every** family difference lives in this one
/// descriptor — the TX sink / RX buffer / stream / scheduler engine on `Uart`
/// is architecture-independent and shared. Adding or changing a family touches
/// only its arm of `regmap`, never another family's.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UartRegMap {
    pub(crate) status: u64,
    pub(crate) tx: u64,
    pub(crate) rx: u64,
    pub(crate) cr3: u64,
    /// CR1 base offset, or `None` for families with no CR1 interrupt concept.
    pub(crate) cr1: Option<u64>,
    pub(crate) txeie_mask: u32,
    pub(crate) tcie_mask: u32,
    /// Width in bytes of the status register window, [`status`, `status`+N).
    /// 4 for 32-bit status words; 1 for byte-register families (16550 LSR,
    /// Renesas SSR, NPCX UICTRL) where the next byte is a *different* register
    /// (e.g. SCI packs SSR@0x04 and RDR@0x05 adjacently).
    pub(crate) status_width: u64,
    /// Status-register value at idle: every TX-ready / transmitter-empty flag
    /// set and the RX shown empty. Any byte read within the window returns the
    /// matching byte of this value (so an 8-bit LSR and a 32-bit STAT share one
    /// path).
    pub(crate) status_idle: u32,
    /// Bits OR-ed into the status word when the RX buffer holds a byte —
    /// active-high "data present" flags (16550 LSR.DR, STM32 RXNE, Kinetis RDRF).
    pub(crate) rx_present_set: u32,
    /// Bits cleared from the status word when the RX buffer holds a byte —
    /// active-high "empty" flags that go low when data arrives (PL011 FR.RXFE,
    /// Cadence SR.RxEMPTY). Most families leave this 0.
    pub(crate) rx_present_clear: u32,
}

impl UartRegisterLayout {
    /// RXNEIE bit in CR1. Only the STM32/LPUART and Kinetis K6x UART layouts
    /// have the RX-data interrupt; everything else keeps the previous "no RX
    /// level IRQ" shape.
    fn rxneie_mask(self) -> u32 {
        match self {
            UartRegisterLayout::Stm32F1 | UartRegisterLayout::Stm32V2 => 1 << 5,
            UartRegisterLayout::Lpuart => 1 << 5,
            // Kinetis K6x UART C2.RIE (bit 5).
            UartRegisterLayout::KinetisUart => 1 << 5,
            _ => 0,
        }
    }

    /// CR3.DMAR: the receiver's DMA request enable (STM32/LPUART bit 6).
    fn dmar_mask(self) -> u32 {
        match self {
            UartRegisterLayout::Stm32F1 | UartRegisterLayout::Stm32V2 => 1 << 6,
            UartRegisterLayout::Lpuart => 1 << 6,
            _ => 0,
        }
    }
}

impl UartRegisterLayout {
    fn regmap(self) -> UartRegMap {
        match self {
            UartRegisterLayout::Stm32F1 => UartRegMap {
                status: 0x00, // SR
                tx: 0x04,     // DR
                rx: 0x04,     // DR
                cr3: 0x14,
                cr1: Some(0x0C),
                txeie_mask: 1 << 7, // TXEIE
                tcie_mask: 1 << 6,  // TCIE
                status_width: 4,
                status_idle: 0xC0,      // TXE | TC
                rx_present_set: 1 << 5, // RXNE
                rx_present_clear: 0,
            },
            // CR1 bit 3 is TE (transmitter enable) on the v2 USART — NOT an
            // interrupt enable; TXEIE/TXFNFIE lives at bit 7. The mask
            // previously said `1 << 3`, so any firmware that turned the
            // transmitter on held a phantom TX interrupt — invisible until
            // foreign firmware enabled the NVIC line and spun in its default
            // handler. Silicon-pinned on the bench NUCLEO-H563ZI
            // (2026-06-11): CR1=FIFOEN|TE|RE|UE pends nothing; adding TXEIE
            // (bit 7) pends the USART3 NVIC line (TXFNF high at idle).
            UartRegisterLayout::Stm32V2 => UartRegMap {
                status: 0x1C, // ISR
                tx: 0x28,     // TDR
                rx: 0x24,     // RDR
                cr3: 0x08,
                cr1: Some(0x00),
                txeie_mask: 1 << 7, // TXEIE/TXFNFIE
                tcie_mask: 1 << 6,  // TCIE
                status_width: 4,
                status_idle: 0xC0,      // TXE | TC
                rx_present_set: 1 << 5, // RXNE
                rx_present_clear: 0,
            },
            UartRegisterLayout::Nrf52 => UartRegMap {
                status: 0x400, // EVENTS_TXDRDY
                tx: 0x51C,     // TXD
                rx: 0x518,     // RXD
                cr3: 0x500,    // ENABLE
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0xC0,
                rx_present_set: 1 << 5,
                rx_present_clear: 0,
            },
            // NXP Kinetis LPUART. Flat 32-bit block: STAT.TDRE(23)/TC(22)/
            // RDRF(21) → ready flags in byte 2 of the status word; CTRL.TIE(23)
            // / TCIE(22) are the TX interrupt enables; DATA@0x0C is the shared
            // TX/RX data register. CR3 points at MODIR (no DMAT-on-CR3 concept;
            // the smoke path never touches it).
            UartRegisterLayout::Lpuart => UartRegMap {
                status: 0x04,        // STAT
                tx: 0x0C,            // DATA (write transmits)
                rx: 0x0C,            // DATA (read pops RX)
                cr3: 0x14,           // MODIR
                cr1: Some(0x08),     // CTRL
                txeie_mask: 1 << 23, // TIE
                tcie_mask: 1 << 22,  // TCIE
                status_width: 4,
                status_idle: 0x00C0_0000, // TDRE | TC (bits 23/22)
                rx_present_set: 1 << 21,  // RDRF
                rx_present_clear: 0,
            },
            // ── Vendor UART families (register maps from public datasheets /
            //    vendor CMSIS headers / in-tree Linux drivers). All share the
            //    generic TX-sink + status-word engine; only offsets and the
            //    idle/rx flag masks differ. cr3 is parked at an unused offset
            //    (0xF00) for families with no STM32-style DMAT-on-CR3 concept.
            // Standard 16550 (PC16550D). THR/RBR@0x00, LSR@0x05 (8-bit):
            // THRE(5)|TEMT(6) ready, DR(0) set when data present. Reset 0x60.
            UartRegisterLayout::Ns16550 => UartRegMap {
                status: 0x05,
                tx: 0x00,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 1,
                status_idle: 0x60,
                rx_present_set: 1 << 0, // DR
                rx_present_clear: 0,
            },
            // Synopsys DW_apb_uart (16550 semantics, 4-byte register stride),
            // as on Dialog/Renesas DA1469x. THR/RBR@0x00, LSR@0x14. Reset 0x60.
            UartRegisterLayout::DwApbUart => UartRegMap {
                status: 0x14,
                tx: 0x00,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x60, // THRE | TEMT
                rx_present_set: 1 << 0,
                rx_present_clear: 0,
            },
            // ARM PrimeCell PL011 (DDI 0183G). DR@0x00, FR@0x18: TXFE(7) ready,
            // RXFE(4) SET WHEN EMPTY (cleared on data), RXFF(6). Reset 0x90.
            UartRegisterLayout::Pl011 => UartRegMap {
                status: 0x18,
                tx: 0x00,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x90,        // TXFE | RXFE (TX empty, RX empty)
                rx_present_set: 1 << 6,   // RXFF
                rx_present_clear: 1 << 4, // clear RXFE on data
            },
            // Cadence UART (Xilinx Zynq UG585). FIFO@0x30, SR@0x2C: TxEMPTY(3),
            // RxEMPTY(1) SET WHEN EMPTY. Reset 0x0A.
            UartRegisterLayout::Cadence => UartRegMap {
                status: 0x2C,
                tx: 0x30,
                rx: 0x30,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x0A, // TxEMPTY(3) | RxEMPTY(1)
                rx_present_set: 0,
                rx_present_clear: 1 << 1, // clear RxEMPTY on data
            },
            // Silicon Labs EFM32 USART (Series 0). TXDATA@0x34, RXDATA@0x1C,
            // STATUS@0x10: TXBL(6) ready, RXDATAV(7) set on data. Reset 0x40.
            UartRegisterLayout::Efm32 => UartRegMap {
                status: 0x10,
                tx: 0x34,
                rx: 0x1C,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x40,      // TXBL
                rx_present_set: 1 << 7, // RXDATAV
                rx_present_clear: 0,
            },
            // Silicon Labs EFR32 USART (Series 1): same map as EFM32, reset
            // STATUS adds TXIDLE(13) → 0x2040.
            UartRegisterLayout::Efr32 => UartRegMap {
                status: 0x10,
                tx: 0x34,
                rx: 0x1C,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x2040,    // TXBL | TXIDLE
                rx_present_set: 1 << 7, // RXDATAV
                rx_present_clear: 0,
            },
            // Silicon Labs EFR32 Series-2 USART (xG21/xG24/xG26/…): the flag
            // semantics are Series-1-identical (TXBL(6) ready, RXDATAV(7) set
            // on data, reset TXBL|TXIDLE = 0x2040) but the register block
            // shifted — STATUS 0x10→0x18, RXDATA 0x1C→0x24, TXDATA 0x34→0x38
            // (simplicity_sdk `efr32mg26_usart.h`, `USART_TypeDef`). A firmware
            // built for Series 1 writes TXDATA at 0x34, which on this map is
            // TXDATAX — treating them as one layout transmits nothing and hangs
            // the driver's TXBL poll at the wrong address.
            UartRegisterLayout::Efr32s2 => UartRegMap {
                status: 0x18,
                tx: 0x38,
                rx: 0x24,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x2040,    // TXBL | TXIDLE
                rx_present_set: 1 << 7, // RXDATAV
                rx_present_clear: 0,
            },
            // Silicon Labs LEUART (Low Energy UART). TXDATA@0x28, RXDATA@0x1C,
            // STATUS@0x08: TXBL(4) ready, RXDATAV(5) set on data. Reset 0x10.
            UartRegisterLayout::Leuart => UartRegMap {
                status: 0x08,
                tx: 0x28,
                rx: 0x1C,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x10,      // TXBL
                rx_present_set: 1 << 5, // RXDATAV
                rx_present_clear: 0,
            },
            // Renesas SCI (classic SH/RX and RA-series, async non-FIFO).
            // TDR@0x03, SSR@0x04 (8-bit): TDRE(7)|TEND(2) ready, RDRF(6) set on
            // data; RDR@0x05. Reset SSR 0x84. status_width=1 so RDR stays clear.
            UartRegisterLayout::Sci => UartRegMap {
                status: 0x04,
                tx: 0x03,
                rx: 0x05,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 1,
                status_idle: 0x84,      // TDRE | TEND
                rx_present_set: 1 << 6, // RDRF
                rx_present_clear: 0,
            },
            // Renesas SCI_B (RA8). RDR@0x00, TDR@0x04, CSR@0x48 (32-bit):
            // TDRE(29)|TEND(30) ready, RDRF(31) set on data. The control
            // registers are kept in `Uart::sci_b_regs`.
            UartRegisterLayout::SciB => UartRegMap {
                status: 0x48,
                tx: 0x04,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: (1 << 29) | (1 << 30), // TDRE | TEND
                rx_present_set: 1 << 31,            // RDRF
                rx_present_clear: 0,
            },
            // Renesas SCIFA (RZ/G2L). FTDR@0x06, FRDR@0x0A, FSR@0x08 (16-bit):
            // TDFE(5)|TEND(6) at idle (Renode resets FSR to 0x60), a waiting
            // byte sets RDF(1)|DR(0). TX leaves at once, so TDFE/TEND never
            // drop; firmware's clear-after-read writes to FSR are accepted
            // and ignored. The control registers live in `Uart::scifa_regs`.
            UartRegisterLayout::Scifa => UartRegMap {
                status: SCIFA_FSR,
                tx: SCIFA_FTDR,
                rx: SCIFA_FRDR,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 2,
                status_idle: 0x60,    // TDFE | TEND
                rx_present_set: 0x03, // RDF | DR
                rx_present_clear: 0,
            },
            // Gaisler APBUART (LEON/GRLIB). DATA@0x00, STATUS@0x04: TS(1)|TE(2)
            // ready, DR(0) set on data. Reset 0x06.
            UartRegisterLayout::Gaisler => UartRegMap {
                status: 0x04,
                tx: 0x00,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x06,      // TS | TE
                rx_present_set: 1 << 0, // DR
                rx_present_clear: 0,
            },
            // Nuvoton NPCX (Zephyr). UTBUF@0x00 (TX), URBUF@0x02 (RX), readiness
            // in UICTRL@0x04 (8-bit): TBE(0) ready, RBF(1) set on data. The
            // error-only USTAT@0x06 is not modelled (reads 0 = no errors).
            UartRegisterLayout::Npcx => UartRegMap {
                status: 0x04,
                tx: 0x00,
                rx: 0x02,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 1,
                status_idle: 0x01,      // TBE
                rx_present_set: 1 << 1, // RBF
                rx_present_clear: 0,
            },
            // Maxim MAX32650. FIFO@0x1C, STAT@0x08: TX_EMPTY(6) ready (TX_FULL(7)
            // clear), RX_EMPTY(4) SET WHEN EMPTY. Reset 0x50.
            UartRegisterLayout::Max32650 => UartRegMap {
                status: 0x08,
                tx: 0x1C,
                rx: 0x1C,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x50, // RX_EMPTY(4) | TX_EMPTY(6)
                rx_present_set: 0,
                rx_present_clear: 1 << 4, // clear RX_EMPTY on data
            },
            // lowRISC OpenTitan. WDATA@0x1C (TX), RDATA@0x18 (RX), STATUS@0x14:
            // TXFULL(0) clear = ready, TXEMPTY(2)|TXIDLE(3) set, RXEMPTY(5) SET
            // WHEN EMPTY. Reset 0x2C.
            UartRegisterLayout::OpenTitan => UartRegMap {
                status: 0x14,
                tx: 0x1C,
                rx: 0x18,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x2C, // TXEMPTY(2) | TXIDLE(3) | RXEMPTY(5)
                rx_present_set: 0,
                rx_present_clear: 1 << 5, // clear RXEMPTY on data
            },
            // Atmel/Microchip SAM USART (SAM3/SAM4 "US"). US_THR@0x1C, US_RHR@
            // 0x18, US_CSR@0x14: TXRDY(1)|TXEMPTY(9) ready, RXRDY(0) set on data.
            // Idle (TX enabled) 0x202.
            UartRegisterLayout::Sam => UartRegMap {
                status: 0x14,
                tx: 0x1C,
                rx: 0x18,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x202,     // TXRDY | TXEMPTY
                rx_present_set: 1 << 0, // RXRDY
                rx_present_clear: 0,
            },
            // Microchip SAMD5x/SAME5x SERCOM USART. Shared DATA@0x28, INTFLAG@
            // 0x18 (8-bit): DRE(0) ready, RXC(2) set on data. Idle 0x01.
            UartRegisterLayout::Sercom => UartRegMap {
                status: 0x18,
                tx: 0x28,
                rx: 0x28,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 1,
                status_idle: 0x01,      // DRE
                rx_present_set: 1 << 2, // RXC
                rx_present_clear: 0,
            },
            // NXP i.MX UART. UTXD@0x40, URXD@0x00, USR1@0x94: TRDY(13) ready,
            // RRDY(9) set on data. Idle USR1 0x2040 (USR2@0x98 not modelled).
            UartRegisterLayout::Imx => UartRegMap {
                status: 0x94,
                tx: 0x40,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x2040,    // TRDY | RXDS
                rx_present_set: 1 << 9, // RRDY
                rx_present_clear: 0,
            },
            // SiFive UART (FE310). txdata@0x00 (bit31 full), rxdata@0x04 (bit31
            // empty). Status is folded into the data registers, so the generic
            // engine models TX faithfully (write @0x00 transmits; full reads 0 =
            // ready) but RX presence (rxdata bit31) is approximate.
            UartRegisterLayout::Sifive => UartRegMap {
                status: 0x00, // txdata.full = 0 at idle (ready)
                tx: 0x00,
                rx: 0x04,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x0000_0000,
                rx_present_set: 0,
                rx_present_clear: 0,
            },
            // LiteX UART. rxtx@0x00 (shared), txfull@0x04, rxempty@0x08. The
            // generic engine polls txfull@0x04 (idle 0 = ready) for faithful TX;
            // rxempty@0x08 is not in the window, so RX presence is approximate.
            UartRegisterLayout::Litex => UartRegMap {
                status: 0x04, // txfull = 0 at idle (ready)
                tx: 0x00,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x0000_0000,
                rx_present_set: 0,
                rx_present_clear: 0,
            },
            // VexRiscv Murax. DATA@0x00, STATUS@0x04: TX-free count bits[23:16]
            // (idle 16 = 0x100000, firmware writes while != 0), RX-occupancy
            // bits[31:24] (!= 0 means data present).
            UartRegisterLayout::Murax => UartRegMap {
                status: 0x04,
                tx: 0x00,
                rx: 0x00,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x0010_0000,    // TX FIFO free = 16
                rx_present_set: 0x0100_0000, // RX occupancy = 1
                rx_present_clear: 0,
            },
            // Microsemi CoreUARTapb. TxData@0x00, RxData@0x04, Status@0x10:
            // TXRDY(0) ready, RXRDY(1) set on data. Idle 0x01.
            UartRegisterLayout::CoreUart => UartRegMap {
                status: 0x10,
                tx: 0x00,
                rx: 0x04,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x01,      // TXRDY
                rx_present_set: 1 << 1, // RXRDY
                rx_present_clear: 0,
            },
            // NXP Kinetis K6x UART (classic). D@0x07, S1@0x04 (8-bit): TDRE(7)|
            // TC(6) ready, RDRF(5) set on data. Idle 0xC0. width=1 (S2@0x05).
            // C2@0x03 carries the interrupt enables (K64P144M120SF5RM §52.3.4):
            // TIE(7) on TDRE, TCIE(6) on TC, RIE(5) on RDRF — what Zephyr's
            // uart_mcux irq_tx/rx_enable set. TE(3)/RE(2) are stored, not gated.
            UartRegisterLayout::KinetisUart => UartRegMap {
                status: 0x04,
                tx: 0x07,
                rx: 0x07,
                cr3: 0xF00,
                cr1: Some(0x03),    // C2
                txeie_mask: 1 << 7, // TIE
                tcie_mask: 1 << 6,  // TCIE
                status_width: 1,
                status_idle: 0xC0,      // TDRE | TC
                rx_present_set: 1 << 5, // RDRF
                rx_present_clear: 0,
            },
            // PULP uDMA UART. Transmit is DMA-descriptor only on real silicon —
            // there is no byte-write TX register — so this is an estate-level
            // model: STATUS@0x20 (TX_BUSY=0 idle), DATA@0x34 read. RX presence
            // (VALID@0x30) is not in the status window, so it is approximate.
            UartRegisterLayout::Pulp => UartRegMap {
                status: 0x20,
                tx: 0x34,
                rx: 0x34,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x0000_0000, // TX_BUSY = 0 (ready)
                rx_present_set: 0,
                rx_present_clear: 0,
            },
            // Freescale MPC5567 eSCI. DR@0x06 (data byte at 0x07), SR@0x08:
            // TDRE(31)|TC(30) ready, RDRF(29) set on data. Idle SR 0xC0000000.
            UartRegisterLayout::Esci => UartRegMap {
                status: 0x08,
                tx: 0x07,
                rx: 0x07,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0xC000_0000,    // TDRE | TC
                rx_present_set: 0x2000_0000, // RDRF
                rx_present_clear: 0,
            },
            // PicoSoC simpleuart. reg_dat@0x04 (write=TX, read=RX). No status
            // register exists (TX blocks in HW); status parks at reg_div@0x00.
            UartRegisterLayout::PicoUart => UartRegMap {
                status: 0x00,
                tx: 0x04,
                rx: 0x04,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0x0000_0000,
                rx_present_set: 0,
                rx_present_clear: 0,
            },
            // FocalTech FT9001 USART. DRL@0x06 is both data registers;
            // FSR@0x11 (8-bit): REMPTY(0)|TEMPTY(2)|FTC(6) at idle, and a
            // waiting byte clears REMPTY and sets RFTS(5). Matches Renode's
            // FT9001_USART, whose TX queue is never full.
            UartRegisterLayout::Ft9001 => UartRegMap {
                status: FT9001_FSR,
                tx: FT9001_DRL,
                rx: FT9001_DRL,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 1,
                status_idle: 0x45,        // REMPTY | TEMPTY | FTC
                rx_present_set: 1 << 5,   // RFTS
                rx_present_clear: 1 << 0, // REMPTY
            },
            // AVR USART0: UCSR0A is the status byte (UDRE0 bit 5 idle, RXC0
            // bit 7 when a byte waits), UDR0@0x06 is both data registers. No
            // TX interrupt: the model never holds a byte in UDR0.
            UartRegisterLayout::Avr => UartRegMap {
                status: 0x00,
                tx: 0x06,
                rx: 0x06,
                cr3: 0xF00,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 1,
                status_idle: 0x20,    // UDRE0
                rx_present_set: 0x80, // RXC0
                rx_present_clear: 0,
            },
            // Placeholder only — `Uart::effective_regmap` uses `custom_map`.
            UartRegisterLayout::Custom => UartRegMap {
                status: 0,
                tx: 0,
                rx: 0,
                cr3: 0xFFFF_FFFF,
                cr1: None,
                txeie_mask: 0,
                tcie_mask: 0,
                status_width: 4,
                status_idle: 0,
                rx_present_set: 0,
                rx_present_clear: 0,
            },
        }
    }
}

/// SCI_B control registers stored by [`Uart::sci_b_regs`]: 0x08..0x40.
const SCI_B_REGS: usize = 14;
const SCI_B_CTRL_BASE: u64 = 0x08;
/// CCR0 (index 0): TE bit 4, RE bit 0.
const SCI_B_CCR0_TE: u32 = 1 << 4;
const SCI_B_CCR0_RE: u32 = 1 << 0;
/// CESR (index 5, 0x1C): TIST bit 4 / RIST bit 0 mirror CCR0.TE / CCR0.RE.
const SCI_B_CESR_INDEX: usize = 5;
/// FCR (index 7, 0x24): TFRST bit 15 and RFRST bit 23 are write-only.
const SCI_B_FCR_INDEX: usize = 7;
const SCI_B_FCR_WO: u32 = (1 << 15) | (1 << 23);
/// FRSR (0x50): FIFO receive status. R (bits 13:8) is the RX queue length
/// capped at the 16-stage FIFO (FSP ra8m1 `BSP_FEATURE_SCI_UART_FIFO_DEPTH`;
/// SCI0-4 and SCI9 have the FIFO). DR (bit 0), PNUM and FNUM read 0. FTSR
/// (0x54) reads 0: a written byte leaves at once, so the TX FIFO is empty.
const SCI_B_FRSR: u64 = 0x50;
/// Reset values: CCR2 0xFF00FF04 (MDDR 0xFF, BRR 0xFF, BCP 4) and FCR
/// 0x1F1F0000, the FSP `r_sci_b_uart.c` `SCI_B_UART_CCR2_DEFAULT_VALUE` /
/// `SCI_B_UART_FCR_DEFAULT_VALUE`. Every other stored register resets to 0.
const SCI_B_RESET: [u32; SCI_B_REGS] = {
    let mut r = [0u32; SCI_B_REGS];
    r[2] = 0xFF00_FF04;
    r[SCI_B_FCR_INDEX] = 0x1F1F_0000;
    r
};

/// Classic SCI FIFO registers (RA6/RA4 SCI0-9 with a 16-stage FIFO,
/// R01UH0891 "FIFO Control Register (FCR)"): FTDRH/FTDRL 0x0E/0x0F,
/// FRDRH/FRDRL 0x10/0x11, FCR 0x14 (16-bit), FDR 0x16 (16-bit, R[4:0] in
/// the low byte, T[4:0] in the high byte).
const SCI_FTDRL: u64 = 0x0F;
const SCI_FRDRH: u64 = 0x10;
const SCI_FRDRL: u64 = 0x11;
const SCI_FCR: u64 = 0x14;
const SCI_FDR: u64 = 0x16;
/// FCR: FM bit 0 (FIFO mode), RFRST bit 1 / TFRST bit 2 write-only resets.
const SCI_FCR_FM: u16 = 1 << 0;
const SCI_FCR_RFRST: u16 = 1 << 1;
const SCI_FCR_TFRST: u16 = 1 << 2;
/// FCR.RTRG (bits 11:8): the receive count that sets SSR_FIFO.RDF.
const SCI_FCR_RTRG_SHIFT: u16 = 8;
const SCI_FIFO_DEPTH: usize = 16;
/// Classic SCI SCR (serial control) at 0x02 and SSR at 0x04. In FIFO mode
/// the SSR address reads as SSR_FIFO: TDFE bit 7, RDF bit 6, TEND bit 2,
/// DR bit 0 (FSP `R_SCI0_SSR_FIFO_*_Pos`).
const SCI_SCR: u64 = 0x02;
const SCI_SSR: u64 = 0x04;
const SCI_SSR_FIFO_TDFE: u8 = 1 << 7;
const SCI_SSR_FIFO_RDF: u8 = 1 << 6;
const SCI_SSR_FIFO_TEND: u8 = 1 << 2;
const SCI_SSR_FIFO_DR: u8 = 1 << 0;

/// FocalTech FT9001 USART byte registers (Renode `FT9001_USART`).
const FT9001_CR2: u64 = 0x02;
const FT9001_DRL: u64 = 0x06;
const FT9001_FSR: u64 = 0x11;
const FT9001_FCR2: u64 = 0x13;
const FT9001_CR2_TE: u8 = 1 << 3;
const FT9001_FCR2_RXFCLR: u8 = 1 << 0;
const FT9001_FCR2_RXFIE: u8 = 1 << 5;
const FT9001_FCR2_TXFIE: u8 = 1 << 7;
/// Stored control registers and the bits that read back: BDL, BDH, CR2
/// (RE|TE), CR1 (PT|PE|M), BRDF, FCR (RX/TX levels, TFEN, RFEN), FCR2
/// (every enable except the write-only RXFCLR and reserved bit 6).
const FT9001_CTRL: [(u64, u8); 7] = [
    (0x00, 0xFF),
    (0x01, 0xFF),
    (FT9001_CR2, 0x0C),
    (0x03, 0x23),
    (0x0A, 0xFF),
    (0x0E, 0xCF),
    (FT9001_FCR2, 0xBE),
];

/// Nuvoton NPCX FIFO-mode registers (Renode `NPCX_UART`, Zephyr
/// `struct uart_reg`): UFTSTS, UFRSTS, UFTCTL, UFRCTL.
const NPCX_UFTSTS: u64 = 0x20;
const NPCX_UFRSTS: u64 = 0x22;
const NPCX_UFTCTL: u64 = 0x24;
const NPCX_UFRCTL: u64 = 0x26;
const NPCX_UMDSL: u64 = 0x0A;
const NPCX_UMDSL_ERD: u8 = 1 << 5;
const NPCX_UFTCTL_TEMPTY_EN: u8 = 1 << 6;
const NPCX_UFTCTL_NXMIP_EN: u8 = 1 << 7;
const NPCX_UFRCTL_RFULL_LVL_EN: u8 = 1 << 5;
const NPCX_UFRCTL_RNEMPTY_EN: u8 = 1 << 6;
const NPCX_UFRCTL_RFULL_LVL_SEL: u8 = 0x1F;
/// UFRCTL reset value: RFULL_LVL_SEL = 1 (Renode `Reset()`).
const NPCX_UFRCTL_RESET: u8 = 0x01;
/// The 16-byte TX and RX FIFOs.
const NPCX_FIFO_DEPTH: usize = 16;

/// Renesas SCIFA 16-bit registers (Renode `RenesasRZG_SCIFA`, RZ/G2L
/// R01UH0914 "Serial Communication Interface with FIFO").
const SCIFA_BRR: u64 = 0x02;
const SCIFA_SCR: u64 = 0x04;
const SCIFA_FTDR: u64 = 0x06;
const SCIFA_FSR: u64 = 0x08;
const SCIFA_FRDR: u64 = 0x0A;
const SCIFA_FCR: u64 = 0x0C;
const SCIFA_FDR: u64 = 0x0E;
const SCIFA_REGS: usize = 12;
/// SCR: RE bit 4, TE bit 5.
const SCIFA_SCR_RE: u16 = 1 << 4;
const SCIFA_SCR_TE: u16 = 1 << 5;
/// FCR: RFRST bit 1 empties the RX FIFO; RFRST/TFRST read back 0.
const SCIFA_FCR_RFRST: u16 = 1 << 1;
/// Bits that read back, indexed by offset / 2: SMR (CKS, STOP, PM, PE, CHR,
/// C/A), BRR, SCR, -, -, -, FCR (LOOP, MCE, TTRG, RTRG, RSTRG), -, SPTR,
/// LSR (error counts never set), SEMR (ABCS0, NFEN, DIR, MDDRS, BRME, BGDM),
/// FTCR (TFTC, TTRGS, RFTC, RTRGS). FTDR/FSR/FRDR/FDR are handled apart.
const SCIFA_MASK: [u16; SCIFA_REGS] = [
    0x00FB, 0x00FF, 0x00FF, 0, 0, 0, 0x07F9, 0, 0x00FF, 0, 0x00BD, 0x9F9F,
];
/// Reset values: BRR 0xFF and FTCR 0x1F1F (Renode defaults).
const SCIFA_RESET: [u16; SCIFA_REGS] = [0, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x1F1F];

// EFR32 Series-2 USART registers outside the console path. Offsets, masks and
// reset values from `USART_TypeDef` and the `_USART_*` defines in
// efr32mg24_usart.h (simplicity_sdk sisdk-2025.6); efr32mg26_usart.h agrees.
const EFR32S2_USART_EN: u64 = 0x04;
const EFR32S2_USART_EN_MASK: u32 = 0x0000_0001;
const EFR32S2_USART_CTRL: u64 = 0x08;
const EFR32S2_USART_CTRL_MASK: u32 = 0xF3FF_FF7F;
/// `USART_CTRL_LOOPBK`: the receiver input is the USART's own TX output.
const EFR32S2_USART_CTRL_LOOPBK: u32 = 1 << 1;
const EFR32S2_USART_FRAME: u64 = 0x0C;
const EFR32S2_USART_FRAME_MASK: u32 = 0x0000_330F;
const EFR32S2_USART_FRAME_RESET: u32 = 0x0000_1005;
const EFR32S2_USART_CMD: u64 = 0x14;
const EFR32S2_USART_CLKDIV: u64 = 0x1C;
const EFR32S2_USART_CLKDIV_MASK: u32 = 0x807F_FFF8;
/// `TXDATAX` (+0x38) and `TXDATA` (+0x3C) both load the TX buffer; bits 7:0
/// are the character in either. emlib `USART_Tx` writes `TXDATA`.
const EFR32S2_USART_TXDATAX: u64 = 0x38;
const EFR32S2_USART_TXDATA: u64 = 0x3C;
const EFR32S2_USART_CMD_RXEN: u32 = 1 << 0;
const EFR32S2_USART_CMD_RXDIS: u32 = 1 << 1;
const EFR32S2_USART_CMD_TXEN: u32 = 1 << 2;
const EFR32S2_USART_CMD_TXDIS: u32 = 1 << 3;
const EFR32S2_USART_CMD_CLEARRX: u32 = 1 << 11;
const EFR32S2_USART_STATUS_RXENS: u32 = 1 << 0;
const EFR32S2_USART_STATUS_TXENS: u32 = 1 << 1;

/// EFR32 Series-2 USART state that the shared UART register map does not
/// hold. Configuration registers read back what firmware wrote (masked);
/// `CMD` sets and clears the two enable-status bits; `CTRL.LOOPBK` with the
/// receiver enabled copies each transmitted character into RX.
///
/// Not modelled: frame format, parity, baud timing from `CLKDIV`, the
/// interrupt flags, and `EN` as a module reset. Transmission is NOT gated by
/// `STATUS.TXENS`, because existing smoke ELFs write the TX register without
/// `CMD.TXEN`; a byte written while the transmitter is disabled still reaches
/// the console.
#[derive(Debug, Clone, Copy, serde::Serialize)]
struct Efr32s2UsartRegs {
    en: u32,
    ctrl: u32,
    frame: u32,
    clkdiv: u32,
    rxens: bool,
    txens: bool,
}

impl Default for Efr32s2UsartRegs {
    fn default() -> Self {
        Self {
            en: 0,
            ctrl: 0,
            frame: EFR32S2_USART_FRAME_RESET,
            clkdiv: 0,
            rxens: false,
            txens: false,
        }
    }
}

impl Efr32s2UsartRegs {
    /// The stored register at word offset `reg` and its writable mask.
    fn word_mut(&mut self, reg: u64) -> Option<(&mut u32, u32)> {
        match reg {
            EFR32S2_USART_EN => Some((&mut self.en, EFR32S2_USART_EN_MASK)),
            EFR32S2_USART_CTRL => Some((&mut self.ctrl, EFR32S2_USART_CTRL_MASK)),
            EFR32S2_USART_FRAME => Some((&mut self.frame, EFR32S2_USART_FRAME_MASK)),
            EFR32S2_USART_CLKDIV => Some((&mut self.clkdiv, EFR32S2_USART_CLKDIV_MASK)),
            _ => None,
        }
    }

    fn word(&self, reg: u64) -> Option<u32> {
        match reg {
            EFR32S2_USART_EN => Some(self.en),
            EFR32S2_USART_CTRL => Some(self.ctrl),
            EFR32S2_USART_FRAME => Some(self.frame),
            EFR32S2_USART_CLKDIV => Some(self.clkdiv),
            _ => None,
        }
    }

    /// Apply the command bits carried by one byte lane of `CMD`. A disable
    /// bit is applied after its enable bit in the same write.
    fn command(&mut self, bits: u32) {
        if bits & EFR32S2_USART_CMD_RXEN != 0 {
            self.rxens = true;
        }
        if bits & EFR32S2_USART_CMD_RXDIS != 0 {
            self.rxens = false;
        }
        if bits & EFR32S2_USART_CMD_TXEN != 0 {
            self.txens = true;
        }
        if bits & EFR32S2_USART_CMD_TXDIS != 0 {
            self.txens = false;
        }
    }

    fn status_bits(&self) -> u32 {
        (u32::from(self.rxens) * EFR32S2_USART_STATUS_RXENS)
            | (u32::from(self.txens) * EFR32S2_USART_STATUS_TXENS)
    }
}

/// Minimal UART mock with selectable register layout.
#[derive(serde::Serialize)]
pub struct Uart {
    layout: UartRegisterLayout,
    /// YAML-parameterised map when `layout` is [`UartRegisterLayout::Custom`].
    /// Skipped in snapshots (not serialized). `Uart::restore` is a no-op, so
    /// the live instance keeps this map across snapshot restore; it is not
    /// rebuilt from chip YAML.
    #[serde(skip)]
    custom_map: Option<UartRegMap>,
    /// Optional TX-enable gate (`config.enable_offset` / `enable_mask`).
    /// When set, TX bytes are dropped until `(enable_value & mask) == mask`.
    /// Skipped in snapshots — kept on the live instance like `custom_map`.
    #[serde(skip)]
    enable_offset: Option<u64>,
    #[serde(skip)]
    enable_mask: u32,
    #[serde(skip)]
    enable_value: u32,
    /// EFR32 only: "my TX currently reaches a pad", published by
    /// `GPIO_USARTROUTE`.
    ///
    /// ⚠️ A USART'S TX REACHES NO PIN UNTIL ITS ROUTE NAMES ONE. Firmware that
    /// skips it prints nothing on a real board, and this model used to hand
    /// the byte to the console sink regardless — a serial assertion that
    /// passed in the twin and produced silence on the bench. `None` means no
    /// route block is wired (every other family), and the gate is open.
    #[serde(skip)]
    route_gate: Option<crate::peripherals::efr32::usart_route::RouteGate>,
    /// STM32F1 TX pad is an alternate-function output. Installed only when
    /// pad wiring binds a default-column TX pin. `None` keeps the permissive
    /// console (unit tests, every other layout).
    #[serde(skip)]
    tx_console_af: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    #[serde(skip)]
    sink: Option<Arc<Mutex<Vec<u8>>>>,
    #[serde(skip)]
    rx_buf: Arc<Mutex<VecDeque<u8>>>,
    /// Scripted host input waiting for an STM32 receiver to be enabled.
    /// It is kept separate from `rx_buf` so bytes injected before UE|RE do
    /// not appear in DR/RDR or SR/ISR until the guest enables the receiver.
    #[serde(skip)]
    rx_wire_buf: Arc<Mutex<VecDeque<u8>>>,
    echo_stdout: bool,
    /// Optional prefix emitted at the start of each echoed line (used to label
    /// per-device output when several machines share one stdout, e.g. the
    /// two-C3 WiFi run). `None` = no prefix.
    #[serde(skip)]
    stdout_prefix: Option<String>,
    /// Per-line accumulator used when `stdout_prefix` is set: bytes buffer here
    /// until a newline, then the whole `prefix + line` is printed in one call —
    /// so two machines sharing stdout produce atomic, non-interleaved lines.
    #[serde(skip)]
    stdout_line_buf: String,
    /// CR1 register (tracks TXEIE and TE bits for interrupt-driven TX simulation).
    cr1: u32,
    cr3: u32,
    /// SAM USART interrupt mask, set/cleared through write-only IER/IDR.
    /// The wired IRQ is the level `(US_CSR & US_IMR) != 0`.
    #[serde(default)]
    sam_imr: u32,
    /// F1-layout config registers, captured for read-back fidelity (BRR/CR2/GTPR
    /// have no behavioural effect in this instruction-level model, but firmware
    /// reads them back). Masked to the silicon writable bits on read. Unused by
    /// the V2 layout, whose register map differs.
    cr2: u32,
    brr: u32,
    gtpr: u32,
    /// PL011 baud divisors: UARTIBRD@0x24 (integer) and UARTFBRD@0x28
    /// (fractional, 6 bits), per ARM DDI 0183G §3.3.6-7. Captured for
    /// read-back — a driver that writes then verifies its divisor used to read
    /// zero — and used by [`Uart::bit_time_cycles`] as the wire timebase.
    ibrd: u32,
    fbrd: u32,
    /// PL011 UARTCR and UARTIMSC. This UART profile has an immediate TX sink
    /// and a byte-queue RX path, so the level conditions model TX FIFO empty
    /// and RX FIFO non-empty; FIFO thresholds, RX timeout, and error sources
    /// are not modelled.
    #[serde(default)]
    pl011_cr: u32,
    #[serde(default)]
    pl011_imsc: u32,
    /// CR3 writable mask — a per-part delta on the shared F1 USART map. The F1
    /// USART implements bits [10:0] (`0x07FF`); the F4 USART adds bit 11
    /// (ONEBIT, one-sample-bit mode) → `0x0FFF`, silicon-confirmed on the bench
    /// F103 (0x07FF) and F407 (0x0FFF). Set from the chip config's `cr3_mask`.
    cr3_mask: u32,
    /// U5 full-featured USART (TCBGT present); false for the basic UART4.
    #[serde(default)]
    full_featured: bool,
    /// U5 PRESC register (offset 0x2C), locked while UE=1.
    #[serde(default)]
    presc: u32,
    /// U5 USART-only register/status features (TXFE and AUTOCR).
    #[serde(default)]
    u5_features: bool,
    /// `pad_map: wch_x035`: route TX through the CH32X035 default pads
    /// instead of the STM32F1 ones. Read once while the bus wires pads.
    #[serde(skip)]
    pad_map_wch_x035: bool,
    /// U5 AUTOCR (offset 0x30; reset 0x8000_0000), storage.
    #[serde(default)]
    autocr: u32,
    /// STM32 LPUART on the V2 register map (TXFE only in FIFO mode).
    #[serde(default)]
    stm32_lpuart: bool,
    dma_tx_pending: bool,
    /// 16550 line control register (Ns16550 / DwApbUart layouts). Bit 7 is
    /// DLAB: while set, offsets 0 and 1 (times the register stride) are the
    /// baud divisor latches DLL/DLM instead of RBR/THR and IER (PC16550D
    /// Table II). Without it a driver's divisor write went out as a TX byte.
    #[serde(default)]
    lcr16550: u8,
    #[serde(default)]
    dll16550: u8,
    #[serde(default)]
    dlm16550: u8,
    /// Stream devices attached to the RX path (e.g. GPS modules).
    #[serde(skip)]
    pub attached_streams: Vec<Box<dyn UartStreamDevice>>,
    /// The machine's ONE bus trace, and the name to stamp events with.
    ///
    /// Born as a private handle so a hand-built `Uart::new()` (unit tests,
    /// fixtures) still records into something; `attach_bus_trace` REPLACES it
    /// with the bus's shared handle at registration. A model that never got
    /// registered keeps the orphan — which is what
    /// `crate::tests::bus_trace_one_home` asserts cannot happen on a real
    /// machine, by `Arc` identity rather than by contents.
    #[serde(skip)]
    trace: crate::bus::bus_trace::BusTrace,
    #[serde(skip)]
    trace_name: String,
    /// Microseconds accumulated since last stream tick.
    elapsed_us: u32,
    /// Phase 2B.3b (issue #192): whether a self-perpetuating scheduler WAKE
    /// event is currently in flight. Guards against double-arming. Only used
    /// under the `event-scheduler` feature (flag-off drives via `tick()`).
    #[serde(skip)]
    scheduled: bool,
    /// Generation of the in-flight wake chain; the chain's token is
    /// `UART_WAKE_TOKEN | wake_gen`. Bumped when an idle RX watch (a slow
    /// chain) must give way to an immediate wake.
    #[serde(skip)]
    wake_gen: u32,
    /// The in-flight chain is an idle RX watch: an RX interrupt or DMA request
    /// is armed but the receive queue is empty, so the wake only looks for a
    /// byte pushed through the raw shared handle. It runs once per character
    /// time instead of once per cycle (see `rx_watch_cadence`).
    #[serde(skip)]
    rx_watch: bool,
    /// The in-flight chain re-arms every cycle (see `fast_needed`).
    #[serde(skip)]
    chain_fast: bool,
    /// Whether this UART was registered with an IRQ line (`PeripheralEntry::irq`).
    /// Set at the bus attach choke points via `attach_irq_line`.
    ///
    /// `true` by DEFAULT — the conservative value. `has_active_work` uses it to
    /// decide whether holding a level-triggered TXEIE/TCIE is worth a per-cycle
    /// wakeup: the machine drops `raise_own_irq` when the entry has no `irq`, so
    /// on such a bus (e.g. the ESP32-C3, whose chip yaml declares `uart0` with no
    /// `irq:` and whose intmatrix never reads this model — it implements no
    /// `matrix_irq_sources`) those wakeups are provably unobservable. Defaulting
    /// to `true` means any bus that bypasses the choke points keeps the exact
    /// legacy cadence.
    ///
    /// ⚠️ `true`-by-default holds only because the CONSTRUCTOR sets it. `Uart`
    /// derives `Serialize` ALONE — there is no `Deserialize`. If you ever add
    /// one, `#[serde(skip)]` will populate this from `bool::default()` == FALSE,
    /// which is the UNSAFE direction: a restored UART would silently stop
    /// scheduling real IRQ wakeups on buses that DO wire an IRQ (STM32 et al),
    /// dropping interrupts with no error. Adding `Deserialize` REQUIRES
    /// `#[serde(skip, default = "…")]` returning `true`. Stale `true` is merely
    /// slow; stale `false` breaks fidelity.
    #[serde(skip)]
    irq_wired: bool,
    /// SiFive UART control and interrupt-enable registers. Its FIFOs are not
    /// buffered in this byte-oriented model: TX is empty after each accepted
    /// byte, and the RX queue is the receive FIFO. The watermark interrupt
    /// status is derived from those live occupancies.
    #[serde(default)]
    sifive_txctrl: u32,
    #[serde(default)]
    sifive_rxctrl: u32,
    #[serde(default)]
    sifive_ie: u32,
    /// Test/differential knob: pin this model to the legacy per-cycle walk
    /// (`uses_scheduler() == false`). `false` in every real config. See
    /// [`Uart::force_legacy_walk`].
    #[serde(skip)]
    legacy_walk_forced: bool,
    /// Bus cycle clock, attached by the registration choke
    /// (`add_peripheral` / `push_peripheral`). Present ⇒ this UART knows how
    /// much simulated time passed between two scheduler wakeups and can
    /// service its RX streams in a catch-up loop instead of demanding one
    /// wakeup per cycle. `None` (hand-built test buses, or the feature off)
    /// keeps the exact legacy cadence — the same conservative contract every
    /// other `attach_cycle_clock` opt-in follows.
    #[serde(skip)]
    stream_clock: Option<crate::CycleClock>,
    /// Cycle at which the RX streams were last serviced. Only meaningful with
    /// `stream_clock` attached.
    #[serde(skip)]
    last_stream_cycle: u64,
    /// Core clock, from `attach_cpu_hz`. Zero on a hand-built bus.
    #[serde(skip)]
    cpu_hz: u64,
    /// How many attached streams are paced by their OWN baud
    /// ([`UartStreamDevice::paced_by_device`]). Zero for every UART that hosts
    /// only the historical peers, which keeps their path untouched.
    #[serde(skip)]
    device_paced: usize,
    /// Cycle up to which real device time was credited to device-paced peers.
    #[serde(skip)]
    dev_cycle_mark: u64,
    /// `cycles * 1e6 mod cpu_hz` carried between credits so no time is lost.
    #[serde(skip)]
    dev_us_rem: u64,
    /// Bit period (cycles) the baud-mismatch check last ran for.
    #[serde(skip)]
    baud_checked_bit: u64,
    /// The TX/RX wire this UART drives.
    ///
    /// ALWAYS present. It used to be created only when a lab routed a pad to
    /// this instance, which made the wire an accident of the pad tables: the
    /// STM32 V2 table stops at instance 3, so a UART4 or UART5 owned no wire
    /// and there was nothing to probe on any STM32 that has them (the
    /// STM32L476 has both — DS10198 Rev 11, Table 13, p53). A UART knows what
    /// it is transmitting whether or not a pin on this package can carry it,
    /// so the wire exists whether or not a pad reaches it, and a
    /// [`LogicSource::Wire`](crate::logic_capture::LogicSource::Wire) channel
    /// can address it.
    ///
    /// The cost this replaces was noted at the wiring sites: a UART owning a
    /// cell no route reaches still narrates every transmitted byte "into a
    /// wire nothing reads". That is now false — a wire probe reads it — and
    /// the work is bounded by [`WIRE_BURST_CAP`] characters per flush.
    /// Narration remains gated on a programmed baud divisor, so a UART the
    /// firmware never set up still costs one branch per byte.
    #[serde(skip)]
    lines: Option<Arc<PadLines>>,
    /// Characters transmitted since the last narration flush, waiting for the
    /// wire to have had time to carry them. See [`Uart::wire_flush`].
    #[serde(skip)]
    wire_chars: Vec<u8>,
    /// Cycle the last narration ran to — the floor the next one may not reach
    /// back past. See [`Uart::wire_flush`].
    #[serde(skip)]
    wave_cursor: u64,
    /// Cycle the first of [`Self::wire_chars`] was written: a start bit cannot
    /// precede the write that caused it.
    #[serde(skip)]
    wire_start: u64,
    /// Characters a PEER really drove into this UART's RX path since the last
    /// narration flush — the RX twin of [`Self::wire_chars`].
    ///
    /// Filled ONLY from `advance_ticks`, where an attached
    /// [`UartStreamDevice`] (a GPS module, the far end of a `uart_cross_link`)
    /// hands over bytes it has actually transmitted. Nothing else writes it,
    /// which is the whole discipline: `LINE_RX` used to be read in four places
    /// and written in none, and the fix for that is to publish what a peer
    /// really sent, never to invent a level so a channel looks alive. With no
    /// peer, this stays empty and an RX probe stays honestly flat.
    #[serde(skip)]
    wire_rx_chars: Vec<u8>,
    /// [`Self::wave_cursor`] for the RX line. Separate because the two
    /// directions are independent wires that narrate at different times; one
    /// shared cursor would let a TX flush stop an RX burst from reaching back
    /// over the cycles it really occupied.
    #[serde(skip)]
    wave_cursor_rx: u64,
    /// [`Self::wire_start`] for the RX line.
    #[serde(skip)]
    wire_start_rx: u64,
    /// Timed mode: this USART is one end of a timed network link (see
    /// `uart/timed.rs`). `None` for every other use, which keeps the
    /// instant-TX, unbounded-RX behaviour those rely on.
    #[serde(skip)]
    timed: Option<Box<timed::TimedUart>>,
    /// RS-485 transceiver between this UART and its stream peers, when a
    /// MAX485 is wired to it. See [`crate::peripherals::rs485`].
    #[serde(skip)]
    rs485: Option<Box<crate::peripherals::rs485::Rs485Gate>>,
    /// TI single-wire CQ transceiver. Separate from the RS-485 gate.
    #[serde(skip)]
    tiol112: Option<super::components::tiol112::Tiol112>,
    /// AVR layout: UCSR0A as the CPU last wrote it (U2X is bit 1).
    avr_ucsra: u8,
    /// AVR layout: UBRR0 and whether firmware wrote it.
    avr_ubrr: u16,
    avr_baud_set: bool,
    /// AVR layout: the CPU does not write this USART to its console (the
    /// mega's USART1..3), so the window keeps a host TX sink.
    avr_host_sink: bool,
    /// SCI_B layout: CCR0-CCR4, CESR, ICR, FCR, (reserved), MCR, DCR,
    /// XCR0-XCR2 at 0x08 + 4*i, as firmware last wrote them. CESR is not
    /// stored; it reads CCR0.TE/RE back as TIST/RIST.
    sci_b_regs: [u32; SCI_B_REGS],
    /// SCI_B or classic SCI layout with `elc_event` configured: the
    /// RXI/TXI/TEI interrupt events, linked to the NVIC through the RA ICU.
    /// `None` keeps the polled-only SCI.
    sci_b_irq: Option<Box<sci_b_irq::SciBIrq>>,
    /// The SCI requests are interrupt vectors of a core-side ICU (the
    /// Renesas RX ICU) rather than ELC events for the RA ICU to link.
    sci_irq_vectors: bool,
    /// Classic SCI layout: FCR as firmware last wrote it, without the
    /// write-only RFRST/TFRST bits.
    sci_fcr: u16,
    /// Classic SCI layout: SCR as firmware last wrote it. Zephyr's
    /// `uart_ra_sci` read-modify-writes it (`SCR |= TIE | TEIE`) and reads
    /// TIE/RIE back in `irq_tx_ready` / `irq_rx_ready`.
    sci_scr: u8,
    /// The last transmitted byte went onto an RS-485 bus (driver enabled). The
    /// AVR core reads it to keep frames off its console.
    last_tx_on_bus: bool,
    /// FT9001 layout: control registers as firmware wrote them, indexed by
    /// offset (see [`FT9001_CTRL`]).
    ft9001_regs: [u8; 0x14],
    /// NPCX layout: UFTCTL and UFRCTL as firmware wrote them.
    npcx_fifo_ctl: [u8; 2],
    /// NPCX UMDSL bits, including ERD (enable receive DMA).
    npcx_mode: u8,
    /// SCIFA layout: 16-bit registers as firmware wrote them, indexed by
    /// offset / 2 (see [`SCIFA_MASK`]).
    scifa_regs: [u16; SCIFA_REGS],
    /// EFR32 Series-2 layout: the registers listed in [`Efr32s2UsartRegs`].
    efr32s2: Efr32s2UsartRegs,
}

impl core::fmt::Debug for Uart {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Uart")
            .field("layout", &self.layout)
            .field("cr1", &self.cr1)
            .field("streams", &self.attached_streams.len())
            .finish()
    }
}

impl Default for Uart {
    fn default() -> Self {
        Self::new()
    }
}

impl Uart {
    pub fn new() -> Self {
        Self::new_with_layout(UartRegisterLayout::Stm32F1)
    }

    pub fn new_with_layout(layout: UartRegisterLayout) -> Self {
        Self::new_with_layout_cr3(layout, 0x0000_07FF)
    }

    /// Like [`new_with_layout`] but with an explicit CR3 writable mask — the
    /// per-part delta on the shared F1 map (F1 `0x07FF`, F4 `0x0FFF`).
    pub fn new_with_layout_cr3(layout: UartRegisterLayout, cr3_mask: u32) -> Self {
        Self {
            layout,
            custom_map: None,
            enable_offset: None,
            enable_mask: 0,
            enable_value: 0,
            route_gate: None,
            tx_console_af: None,
            sink: None,
            rx_buf: Arc::new(Mutex::new(VecDeque::new())),
            rx_wire_buf: Arc::new(Mutex::new(VecDeque::new())),
            echo_stdout: !matches!(layout, UartRegisterLayout::Avr),
            stdout_prefix: None,
            stdout_line_buf: String::new(),
            cr1: 0,
            cr3: 0,
            sam_imr: 0,
            cr2: 0,
            brr: 0,
            gtpr: 0,
            ibrd: 0,
            fbrd: 0,
            pl011_cr: 0,
            pl011_imsc: 0,
            cr3_mask,
            full_featured: false,
            presc: 0,
            u5_features: false,
            pad_map_wch_x035: false,
            autocr: 0x8000_0000,
            stm32_lpuart: false,
            dma_tx_pending: false,
            lcr16550: 0,
            dll16550: 0,
            dlm16550: 0,
            attached_streams: Vec::new(),
            trace: crate::bus::bus_trace::BusTrace::new(),
            trace_name: String::new(),
            elapsed_us: 0,
            scheduled: false,
            wake_gen: 0,
            rx_watch: false,
            chain_fast: false,
            // Conservative until the bus says otherwise (see `attach_irq_line`).
            irq_wired: true,
            sifive_txctrl: 0,
            sifive_rxctrl: 0,
            sifive_ie: 0,
            legacy_walk_forced: false,
            stream_clock: None,
            last_stream_cycle: 0,
            cpu_hz: 0,
            device_paced: 0,
            dev_cycle_mark: 0,
            dev_us_rem: 0,
            baud_checked_bit: 0,
            // A serial line idles HIGH (mark) on both directions, so a start
            // bit is always a falling edge — on TX and on RX alike.
            lines: Some(Arc::new(PadLines::new(UART_LINES, &[true, true]))),
            wire_chars: Vec::new(),
            wave_cursor: 0,
            wire_start: 0,
            wire_rx_chars: Vec::new(),
            wave_cursor_rx: 0,
            wire_start_rx: 0,
            timed: None,
            rs485: None,
            tiol112: None,
            avr_ucsra: 0,
            avr_ubrr: 0,
            avr_baud_set: false,
            avr_host_sink: false,
            sci_b_regs: SCI_B_RESET,
            sci_b_irq: None,
            sci_irq_vectors: false,
            sci_fcr: 0,
            sci_scr: 0,
            last_tx_on_bus: false,
            ft9001_regs: [0; 0x14],
            npcx_fifo_ctl: [0, NPCX_UFRCTL_RESET],
            npcx_mode: 0,
            scifa_regs: SCIFA_RESET,
            efr32s2: Efr32s2UsartRegs::default(),
        }
    }

    /// Test/differential knob: pin the UART to the legacy per-cycle walk
    /// (`uses_scheduler() == false`), so the bus drives it through `tick()`
    /// every cycle — the exact pre-scheduler semantics. Used by
    /// `esp32c3_walk_differential` to build the ground-truth reference config
    /// from the same bus assembly (mirrors `Esp32c3I2c::force_legacy_walk`).
    ///
    /// This is the reference the `has_active_work` IRQ gate is proven against:
    /// the walk ticks this model every cycle unconditionally, so if skipping
    /// unobservable scheduler wakeups changed ANY guest-visible byte, the
    /// walk-on-vs-scheduler differential would diverge.
    /// Mark this instance as a U5 full-featured USART (TCBGT in ISR reset).
    pub fn set_full_featured(mut self, yes: bool) -> Self {
        self.full_featured = yes;
        self
    }

    /// Mark this instance as an STM32 LPUART on the V2 register map.
    pub fn set_stm32_lpuart(mut self, yes: bool) -> Self {
        self.stm32_lpuart = yes;
        self
    }

    /// Enable STM32U5-only USART status/register behavior (TXFE and AUTOCR).
    /// SCI_B and classic SCI only: raise the RXI/TXI/TEI interrupt events
    /// (`rxi_event`, then +1, +2) through the RA ICU, with the wire timed at
    /// `baud` in `clock_hz` cycles. See [`sci_b_irq`].
    pub fn set_sci_events(mut self, rxi_event: u32, clock_hz: u64, baud: u64) -> Self {
        if matches!(
            self.layout,
            UartRegisterLayout::SciB | UartRegisterLayout::Sci
        ) {
            self.sci_b_irq = Some(Box::new(sci_b_irq::SciBIrq::new(rxi_event, clock_hz, baud)));
        }
        self
    }

    /// Classic SCI on a Renesas RX: raise RXI/TXI/TEI as ICU vectors
    /// `rxi_vector`, +1, +2 (RX261 SCI6: 227/228/229), which the core's ICU
    /// latches in `IRn` directly; there is no event link. Timing as
    /// [`set_sci_events`].
    pub fn set_sci_vectors(self, rxi_vector: u32, clock_hz: u64, baud: u64) -> Self {
        let mut uart = self.set_sci_events(rxi_vector, clock_hz, baud);
        uart.sci_irq_vectors = uart.sci_b_irq.is_some();
        uart
    }

    /// Bus cycle for the SCI_B event timing (0 on a bus without a clock).
    fn cycle_now(&self) -> u64 {
        self.stream_clock.as_ref().map_or(0, |c| c.now())
    }

    /// The interrupt enables in SCI_B CCR0 positions: CCR0 itself, or the
    /// classic SCI's SCR moved there.
    fn sci_irq_ctrl(&self) -> u32 {
        match self.layout {
            UartRegisterLayout::Sci => sci_b_irq::classic_scr_as_ccr0(self.sci_scr),
            _ => self.sci_b_regs[0],
        }
    }

    /// Raise the SCI interrupt events due now.
    fn sci_b_service(&mut self) -> Vec<u32> {
        if self.sci_b_irq.is_none() {
            return Vec::new();
        }
        let now = self.cycle_now();
        let ccr0 = self.sci_irq_ctrl();
        let rx_waiting = self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false);
        match self.sci_b_irq.as_deref_mut() {
            Some(irq) => irq.service(now, ccr0, rx_waiting),
            None => Vec::new(),
        }
    }

    pub fn set_u5_features(mut self, yes: bool) -> Self {
        self.u5_features = yes;
        self
    }

    /// AVR layout: keep a host TX sink (`config.cpu_console: false`), for a
    /// USART whose transmitted frames the CPU does not copy to its console.
    pub(crate) fn with_avr_host_sink(mut self, yes: bool) -> Self {
        self.avr_host_sink = yes;
        self
    }

    /// Select the datasheet pad table that routes TX (`pad_map: wch_x035`).
    /// Without it, the GPIO register layout picks the table.
    pub fn set_pad_map(mut self, pad_map: &str) -> anyhow::Result<Self> {
        match pad_map.to_ascii_lowercase().as_str() {
            "wch_x035" => self.pad_map_wch_x035 = true,
            "none" => {}
            other => anyhow::bail!("unsupported UART pad_map '{other}'; supported: wch_x035, none"),
        }
        Ok(self)
    }

    /// Install a YAML-parameterised register map for [`UartRegisterLayout::Custom`].
    pub(crate) fn with_custom_map(mut self, map: UartRegMap) -> Self {
        self.custom_map = Some(map);
        self
    }

    /// Gate TX on an enable register write matching `mask` (all mask bits set).
    pub(crate) fn with_enable_gate(mut self, offset: u64, mask: u32) -> Self {
        self.enable_offset = Some(offset);
        self.enable_mask = mask;
        self.enable_value = 0;
        self
    }

    fn effective_regmap(&self) -> UartRegMap {
        self.custom_map.unwrap_or_else(|| self.layout.regmap())
    }

    /// SCI_B control-register byte at `offset`, or `None` outside the
    /// stored window (or on other layouts).
    fn sci_b_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::SciB) {
            return None;
        }
        if (SCI_B_FRSR..SCI_B_FRSR + 4).contains(&offset) {
            // FRSR.R (bits 13:8): characters in the receive FIFO.
            let len = self.rx_buf.lock().map(|g| g.len()).unwrap_or(0);
            let word = (len.min(SCI_FIFO_DEPTH) as u32) << 8;
            return Some((word >> ((offset - SCI_B_FRSR) * 8)) as u8);
        }
        let rel = offset.checked_sub(SCI_B_CTRL_BASE)?;
        let index = (rel / 4) as usize;
        if index >= SCI_B_REGS {
            return None;
        }
        let word = if index == SCI_B_CESR_INDEX {
            self.sci_b_regs[0] & (SCI_B_CCR0_TE | SCI_B_CCR0_RE)
        } else {
            self.sci_b_regs[index]
        };
        Some(((word >> ((rel % 4) * 8)) & 0xFF) as u8)
    }

    /// Store one byte of an SCI_B control register. Returns false outside
    /// the window. CESR is read-only; FCR's FIFO-reset bits are write-only
    /// (an RFRST write empties the RX queue).
    fn sci_b_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::SciB) {
            return false;
        }
        let Some(rel) = offset.checked_sub(SCI_B_CTRL_BASE) else {
            return false;
        };
        let index = (rel / 4) as usize;
        if index >= SCI_B_REGS {
            return false;
        }
        if index == SCI_B_CESR_INDEX {
            return true;
        }
        let shift = (rel % 4) * 8;
        let mut v = u32::from(value) << shift;
        if index == SCI_B_FCR_INDEX {
            if v & (1 << 23) != 0 {
                if let Ok(mut guard) = self.rx_buf.lock() {
                    guard.clear();
                }
            }
            v &= !SCI_B_FCR_WO;
        }
        let old = self.sci_b_regs[index];
        let new = (old & !(0xFFu32 << shift)) | v;
        self.sci_b_regs[index] = new;
        if index == 0 {
            let now = self.cycle_now();
            if let Some(irq) = self.sci_b_irq.as_deref_mut() {
                irq.on_ccr0(old, new, now);
            }
        }
        true
    }

    /// Classic SCI FIFO register byte at `offset` (FCR, FDR, FRDRH), or
    /// `None` outside them (or on other layouts). FRDRL is popped by the
    /// caller. TX drains at once, so FDR.T is always 0; FDR.R is the RX
    /// queue length capped at the 16-stage FIFO while FCR.FM is set, 0
    /// otherwise.
    fn sci_fifo_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::Sci) {
            return None;
        }
        match offset {
            SCI_SCR => Some(self.sci_scr),
            SCI_FCR => Some(self.sci_fcr as u8),
            o if o == SCI_FCR + 1 => Some((self.sci_fcr >> 8) as u8),
            // FDR only counts in FIFO mode (FCR.FM = 1); on a FIFO-less
            // channel or with FM = 0 there is no FIFO to report.
            SCI_FDR if !self.sci_fifo_mode() => Some(0),
            SCI_FDR => {
                let rx = self.rx_buf.lock().map(|g| g.len()).unwrap_or(0);
                Some(rx.min(SCI_FIFO_DEPTH) as u8)
            }
            o if o == SCI_FDR + 1 => Some(0),
            SCI_FRDRH => Some(0),
            _ => None,
        }
    }

    /// SSR_FIFO, which the SSR address reads as in FIFO mode. TX drains at
    /// once, so TDFE (count <= TTRG) and TEND read 1. RDF is the receive
    /// count at or above FCR.RTRG (0 reads as 1); DR is a smaller count
    /// still waiting — silicon sets it 15 ETU after the last stop bit, this
    /// model at once. Both follow the queue, so the write-0 clears firmware
    /// does after reading the FIFO out need no storing.
    fn sci_ssr_fifo(&self) -> u8 {
        let rx = self
            .rx_buf
            .lock()
            .map(|g| g.len().min(SCI_FIFO_DEPTH))
            .unwrap_or(0);
        let rtrg = usize::from((self.sci_fcr >> SCI_FCR_RTRG_SHIFT) & 0xF).max(1);
        let mut ssr = SCI_SSR_FIFO_TDFE | SCI_SSR_FIFO_TEND;
        if rx >= rtrg {
            ssr |= SCI_SSR_FIFO_RDF;
        } else if rx > 0 {
            ssr |= SCI_SSR_FIFO_DR;
        }
        ssr
    }

    /// Store the classic SCI SCR. Returns false for any other offset.
    fn sci_scr_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Sci) || offset != SCI_SCR {
            return false;
        }
        let old = sci_b_irq::classic_scr_as_ccr0(self.sci_scr);
        self.sci_scr = value;
        let now = self.cycle_now();
        if let Some(irq) = self.sci_b_irq.as_deref_mut() {
            irq.on_ccr0(old, sci_b_irq::classic_scr_as_ccr0(value), now);
        }
        true
    }

    fn sci_fifo_mode(&self) -> bool {
        matches!(self.layout, UartRegisterLayout::Sci) && self.sci_fcr & SCI_FCR_FM != 0
    }

    /// Store one byte of the classic SCI FCR. Returns false for any other
    /// offset. RFRST empties the RX queue; RFRST/TFRST read back 0, which
    /// is what FSP's `r_sci_uart_fifo_cfg` waits for.
    fn sci_fcr_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Sci) {
            return false;
        }
        let shift = match offset {
            SCI_FCR => 0,
            o if o == SCI_FCR + 1 => 8,
            _ => return false,
        };
        let mut v = u16::from(value) << shift;
        if v & SCI_FCR_RFRST != 0 {
            if let Ok(mut guard) = self.rx_buf.lock() {
                guard.clear();
            }
        }
        v &= !(SCI_FCR_RFRST | SCI_FCR_TFRST);
        self.sci_fcr = (self.sci_fcr & !(0xFF << shift)) | v;
        true
    }

    /// FT9001 control register at `offset`, masked to its readable bits.
    fn ft9001_ctrl_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::Ft9001) {
            return None;
        }
        let (_, mask) = FT9001_CTRL.iter().find(|(o, _)| *o == offset)?;
        Some(self.ft9001_regs[offset as usize] & mask)
    }

    /// NPCX FIFO-mode register at `offset`. The TX FIFO is always empty (a
    /// written byte leaves at once): UFTSTS reads NXMIP | TFIFO_EMPTY_STS and
    /// TEMPTY_LVL = 16. UFRSTS reports the RX queue: RFIFO_NEMPTY_STS,
    /// RFULL_LVL_STS (count >= RFULL_LVL_SEL) and RFULL_LVL capped at 16.
    /// TEMPTY_LVL_STS and ERR read 0, as in Renode.
    fn npcx_fifo_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::Npcx) {
            return None;
        }
        let count = || self.rx_buf.lock().map(|g| g.len()).unwrap_or(0);
        match offset {
            NPCX_UMDSL => Some(self.npcx_mode),
            NPCX_UFTSTS => Some(0x80 | 0x40 | NPCX_FIFO_DEPTH as u8),
            NPCX_UFRSTS => {
                let count = count();
                let mut v = count.min(NPCX_FIFO_DEPTH) as u8;
                if count != 0 {
                    v |= 1 << 6;
                }
                if self.npcx_rx_full_level(count) {
                    v |= 1 << 5;
                }
                Some(v)
            }
            NPCX_UFTCTL => Some(self.npcx_fifo_ctl[0]),
            NPCX_UFRCTL => Some(self.npcx_fifo_ctl[1]),
            _ => None,
        }
    }

    /// NPCX UFRSTS.RFULL_LVL_STS: the RX count has reached RFULL_LVL_SEL.
    fn npcx_rx_full_level(&self, count: usize) -> bool {
        count >= usize::from(self.npcx_fifo_ctl[1] & NPCX_UFRCTL_RFULL_LVL_SEL)
    }

    /// NPCX UFTCTL / UFRCTL write. Returns false for other offsets and
    /// layouts. UFTSTS and UFRSTS are read-only.
    fn npcx_fifo_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Npcx) {
            return false;
        }
        match offset {
            NPCX_UMDSL => self.npcx_mode = value & 0x30,
            NPCX_UFTCTL => self.npcx_fifo_ctl[0] = value,
            NPCX_UFRCTL => self.npcx_fifo_ctl[1] = value,
            NPCX_UFTSTS | NPCX_UFRSTS => {}
            _ => return false,
        }
        true
    }

    /// SCIFA register byte at `offset`, other than FSR/FRDR (shared path).
    /// FDR.R (bits 4:0) is the RX queue length capped at the 16-byte FIFO;
    /// FDR.T reads 0 because a written byte leaves at once.
    fn scifa_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::Scifa) {
            return None;
        }
        let index = (offset / 2) as usize;
        if index >= SCIFA_REGS {
            return None;
        }
        let word = if offset & !1 == SCIFA_FDR {
            let len = self.rx_buf.lock().map(|g| g.len()).unwrap_or(0);
            len.min(SCI_FIFO_DEPTH) as u16
        } else {
            self.scifa_regs[index] & SCIFA_MASK[index]
        };
        Some((word >> ((offset & 1) * 8)) as u8)
    }

    /// SCIFA register write other than FTDR. Returns false for FTDR (and on
    /// other layouts) so the shared TX path transmits it. BRR only takes a
    /// write while TE and RE are both clear, as in Renode. FCR.RFRST empties
    /// the RX FIFO.
    fn scifa_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Scifa) || offset & !1 == SCIFA_FTDR {
            return false;
        }
        let index = (offset / 2) as usize;
        if index >= SCIFA_REGS {
            return true;
        }
        let scr = self.scifa_regs[(SCIFA_SCR / 2) as usize];
        if offset & !1 == SCIFA_BRR && scr & (SCIFA_SCR_TE | SCIFA_SCR_RE) != 0 {
            return true;
        }
        let shift = (offset & 1) * 8;
        let v = u16::from(value) << shift;
        if offset & !1 == SCIFA_FCR && v & SCIFA_FCR_RFRST != 0 {
            if let Ok(mut guard) = self.rx_buf.lock() {
                guard.clear();
            }
        }
        let reg = &mut self.scifa_regs[index];
        *reg = (*reg & !(0xFFu16 << shift)) | v;
        true
    }

    /// FT9001 register write other than DRL. Returns false for DRL (and on
    /// other layouts) so the shared TX path transmits it. RXFCLR empties the
    /// RX FIFO; FSR is read-only and FSR2's error flags never set here.
    /// EFR32 Series-2 configuration-register byte, or `None` outside them
    /// (or on other layouts). `STATUS` is composed in [`Uart::status_word`].
    fn efr32s2_usart_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::Efr32s2) {
            return None;
        }
        let word = self.efr32s2.word(offset & !3)?;
        Some((word >> ((offset % 4) * 8)) as u8)
    }

    /// EFR32 Series-2 byte write to `EN`, `CTRL`, `FRAME`, `CMD`, `CLKDIV`,
    /// `TXDATAX` or `TXDATA`. Returns `false` for every other offset or
    /// layout, so the shared path handles it.
    fn efr32s2_usart_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Efr32s2) {
            return false;
        }
        let reg = offset & !3;
        let shift = (offset % 4) * 8;
        if let Some((word, mask)) = self.efr32s2.word_mut(reg) {
            let lane = 0xFFu32 << shift;
            *word = (*word & !lane) | ((u32::from(value) << shift) & lane & mask);
            return true;
        }
        if reg == EFR32S2_USART_CMD {
            let bits = u32::from(value) << shift;
            self.efr32s2.command(bits);
            if bits & EFR32S2_USART_CMD_CLEARRX != 0 {
                if let Ok(mut guard) = self.rx_buf.lock() {
                    guard.clear();
                }
            }
            return true;
        }
        if reg == EFR32S2_USART_TXDATAX || reg == EFR32S2_USART_TXDATA {
            // The character is bits 7:0. TXDATAX bits 15:11 are per-frame
            // control flags, and TXDATA has no bits above 7: the other lanes
            // transmit nothing.
            if shift == 0 {
                self.push_tx(value);
                if self.efr32s2.ctrl & EFR32S2_USART_CTRL_LOOPBK != 0 && self.efr32s2.rxens {
                    if let Ok(mut guard) = self.rx_buf.lock() {
                        guard.push_back(value);
                    }
                    self.record_trace("rx", value);
                }
            }
            return true;
        }
        false
    }

    fn ft9001_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Ft9001) || offset == FT9001_DRL {
            return false;
        }
        if offset == FT9001_FCR2 && value & FT9001_FCR2_RXFCLR != 0 {
            if let Ok(mut guard) = self.rx_buf.lock() {
                guard.clear();
            }
        }
        if FT9001_CTRL.iter().any(|(o, _)| *o == offset) {
            self.ft9001_regs[offset as usize] = value;
        }
        true
    }

    fn tx_enabled(&self) -> bool {
        // Keep the STM32v2 console sink behind the same UE+TE prerequisite
        // used by this layout's TEACK status model. A TDR write while either
        // CR1 bit is clear is accepted by the bus, but it does not represent
        // an emitted byte in the captured UART stream.
        if matches!(self.layout, UartRegisterLayout::Stm32V2)
            && self.cr1 & ((1 << 0) | (1 << 3)) != ((1 << 0) | (1 << 3))
        {
            return false;
        }
        if matches!(self.layout, UartRegisterLayout::Ft9001)
            && self.ft9001_regs[FT9001_CR2 as usize] & FT9001_CR2_TE == 0
        {
            return false;
        }
        if matches!(self.layout, UartRegisterLayout::SciB)
            && self.sci_b_regs[0] & SCI_B_CCR0_TE == 0
        {
            return false;
        }
        if matches!(self.layout, UartRegisterLayout::Scifa)
            && self.scifa_regs[(SCIFA_SCR / 2) as usize] & SCIFA_SCR_TE == 0
        {
            return false;
        }
        match self.enable_offset {
            None => true,
            Some(_) => self.enable_value & self.enable_mask == self.enable_mask,
        }
    }

    /// True when `offset` falls in the status window, using saturating end so
    /// hostile `status_width` cannot overflow the add in debug builds.
    fn status_window_contains(&self, offset: u64) -> bool {
        let m = self.effective_regmap();
        let status = m.status;
        let end = status.saturating_add(m.status_width);
        offset >= status && offset < end
    }

    pub fn force_legacy_walk(&mut self) {
        self.legacy_walk_forced = true;
    }

    /// Attach a stream device to the UART RX path.
    pub fn attach_stream(&mut self, dev: Box<dyn UartStreamDevice>) {
        if dev.paced_by_device() {
            if self.device_paced == 0 {
                // Real device time starts when the first such peer attaches.
                self.dev_cycle_mark = self.stream_clock.as_ref().map_or(0, |c| c.now());
            }
            self.device_paced += 1;
        }
        self.attached_streams.push(dev);
    }

    /// Real device time, in µs, since it was last credited to device-paced
    /// peers: engine cycles at the core clock. `None` when this UART has no
    /// clock or no core frequency (a hand-built bus), in which case the peers
    /// fall back to the nominal tick.
    fn device_paced_us(&mut self) -> Option<u32> {
        let now = self.stream_clock.as_ref()?.now();
        if self.cpu_hz == 0 {
            return None;
        }
        let delta = now.saturating_sub(self.dev_cycle_mark);
        self.dev_cycle_mark = now;
        let num = self.dev_us_rem + delta.saturating_mul(1_000_000);
        self.dev_us_rem = num % self.cpu_hz;
        Some((num / self.cpu_hz).min(u64::from(u32::MAX)) as u32)
    }

    /// Compare the baud the firmware programmed with the baud each
    /// device-paced peer declares, once per programmed divisor, and note a
    /// disagreement in the fidelity census. 3 % is the tolerance, about what an
    /// asynchronous receiver survives over a 10-bit character. Power-of-two
    /// multiples are tolerated, see below.
    fn check_baud_mismatch(&mut self) {
        let Some(bit) = self.bit_time_cycles() else {
            return;
        };
        if bit == self.baud_checked_bit || self.cpu_hz == 0 {
            return;
        }
        self.baud_checked_bit = bit;
        let mcu = (self.cpu_hz / bit).min(u64::from(u32::MAX)) as u32;
        for s in &self.attached_streams {
            let Some(dev) = s.declared_baud().filter(|b| *b > 0) else {
                continue;
            };
            // The divisor is read as core-clock cycles, but an STM32 UART runs
            // from its APB clock, which is the core clock divided by 1, 2, 4, 8
            // or 16. A programmed rate that is the device's rate times one of
            // those is therefore indistinguishable from a correct one and is
            // NOT reported; anything else is.
            let consistent = (0..=4).any(|k| {
                let want = u64::from(dev) << k;
                u64::from(mcu).abs_diff(want) * 100 <= want * 3
            });
            if !consistent {
                let name = if self.trace_name.is_empty() {
                    "uart"
                } else {
                    self.trace_name.as_str()
                };
                crate::fidelity::record_uart_baud_mismatch(
                    name,
                    s.device_id().unwrap_or("uart_device"),
                    mcu,
                    dev,
                );
            }
        }
    }

    /// Get a shared handle to the RX buffer for external data injection.
    pub fn rx_buffer(&self) -> Arc<Mutex<VecDeque<u8>>> {
        self.rx_buf.clone()
    }

    /// Deliver bytes from a scripted or interactive UART peer. On STM32 F1
    /// and V2 layouts, peer bytes sit on the wire until both UE and RE are
    /// enabled; other layouts retain their established input-queue behavior.
    pub fn inject_rx_bytes(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let queue = if matches!(
            self.layout,
            UartRegisterLayout::Stm32F1 | UartRegisterLayout::Stm32V2
        ) {
            &self.rx_wire_buf
        } else {
            &self.rx_buf
        };
        let mut guard = queue
            .lock()
            .map_err(|e| format!("UART RX queue poisoned: {e}"))?;
        guard.extend(bytes.iter().copied());
        Ok(bytes.len())
    }

    fn stm32_receiver_enabled(&self) -> bool {
        let enable_mask = match self.layout {
            // Legacy STM32 USART: UE is CR1 bit 13, RE is bit 2.
            UartRegisterLayout::Stm32F1 => (1 << 13) | (1 << 2),
            // Modern STM32 USART: UE is CR1 bit 0, RE is bit 2.
            UartRegisterLayout::Stm32V2 => (1 << 0) | (1 << 2),
            _ => return false,
        };
        self.cr1 & enable_mask == enable_mask
    }

    /// Phase 2B.3b (issue #192): does the UART have anything that needs a
    /// per-tick wakeup? Level-triggered TXEIE/TCIE, an attached RX stream, or
    /// a pending DMA TX. Drives both the initial scheduler arm and the
    /// self-reschedule decision so the event path matches the legacy `tick()`.
    fn has_active_work(&self) -> bool {
        if self.timed.is_some() {
            // Timed mode schedules its own wakes (`timed_claim_wake`).
            return false;
        }
        let txeie_set = (self.cr1 & self.txeie_mask()) != 0 && self.txeie_mask() != 0;
        let tcie_set = (self.cr1 & self.tcie_mask()) != 0 && self.tcie_mask() != 0;
        // The TXEIE/TCIE arm's ONLY product is `raise_own_irq` — `advance_one_tick`
        // feeds it nowhere else, and it mutates no state on this path (the
        // `elapsed_us`/stream bookkeeping lives behind the `attached_streams`
        // arm, the DMA signal behind `dma_tx_pending`). The machine DROPS
        // `raise_own_irq` when the entry carries no `irq` (`apply_event_result`),
        // so on an IRQ-less bus a wakeup held open by TXEIE/TCIE alone can
        // neither pend a line nor change a byte: it is unobservable work. Skip
        // scheduling it there, and keep the exact legacy cadence everywhere the
        // line is actually wired (`irq_wired` defaults to `true`).
        //
        // This narrows WAKEUPS only. Event DELIVERY is untouched: the moment an
        // MMIO write gives the UART real work (a stream byte to pace, a DMA TX),
        // `take_scheduled_events` re-arms at the same cycle it always did.
        let rxneie_armed =
            self.layout.rxneie_mask() != 0 && (self.cr1 & self.layout.rxneie_mask()) != 0;
        let dmar_armed = self.layout.dmar_mask() != 0 && (self.cr3 & self.layout.dmar_mask()) != 0;
        let npcx_dma_armed = matches!(self.layout, UartRegisterLayout::Npcx)
            && self.npcx_mode & NPCX_UMDSL_ERD != 0
            && self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false);
        let rxftie_armed = matches!(self.layout, UartRegisterLayout::Stm32V2)
            && self.cr1 & (1 << 29) != 0
            && self.cr3 & (1 << 28) != 0;
        let rx_wire_ready = self.stm32_receiver_enabled()
            && self
                .rx_wire_buf
                .lock()
                .map(|g| !g.is_empty())
                .unwrap_or(false);
        let sam_irq_armed =
            matches!(self.layout, UartRegisterLayout::Sam) && self.sam_irq_asserted();
        let sifive_irq_armed = matches!(self.layout, UartRegisterLayout::Sifive)
            && self.irq_wired
            && self.sifive_irq_asserted();
        let pl011_irq_armed = self.irq_wired && self.pl011_irq_asserted();
        let ft9001_irq_armed = self.irq_wired && self.ft9001_irq_asserted();
        let npcx_irq_armed = self.irq_wired && self.npcx_irq_asserted();
        // RXNEIE is a level enable with no local producer: the byte arrives
        // asynchronously (an injected peer, a cross-chip link). Keep a wakeup
        // armed while it is set so a byte landing in `rx_buf` is observed and
        // the NVIC line is pended — the RX counterpart of the TXEIE/TCIE arm
        // below. Without it firmware waiting in HAL_UART_Receive_IT never sees
        // the character (60North hal-uart/hal-uart-dma).
        //
        // With the receive queue EMPTY there is nothing for those enables to
        // answer yet, so they are not work: `rx_watch_needed` keeps a slow
        // watch for bytes pushed through the raw RX handle instead, and every
        // producer that re-harvests (`deliver_uart_rx_named`, attached
        // streams) wakes the UART immediately. Holding a per-cycle wake here
        // pinned every STM32duino sketch (Serial.begin() sets RXNEIE) to a
        // one-instruction CPU window for the whole run.
        let rx_armed = rxneie_armed || rxftie_armed || dmar_armed;
        let level_irq_observable = self.irq_wired
            && (txeie_set
                || tcie_set
                || (rx_armed && self.rx_byte_waiting())
                || sam_irq_armed
                || sifive_irq_armed
                || pl011_irq_armed
                || ft9001_irq_armed
                || npcx_irq_armed);
        // A buffered narration is real work: the wire is mid-burst, and the
        // flush that ends it needs a wakeup to happen on. Without this a
        // scheduler-driven bus would leave the last print unpublished.
        // SCI_B RXI: wake while a character waits for its RXI or behind
        // the one being read. An empty queue needs no wake: injection
        // (`deliver_uart_rx_named`) and stream peers re-harvest this.
        let sci_b_rx_armed = self.sci_b_irq.is_some()
            && sci_b_irq::SciBIrq::rx_armed(self.sci_irq_ctrl())
            && self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false);
        level_irq_observable
            || rx_wire_ready
            || sci_b_rx_armed
            || !self.attached_streams.is_empty()
            || self.dma_tx_pending
            || npcx_dma_armed
            || !self.wire_chars.is_empty()
    }

    /// Current UART interrupt output. STM32v2 exposes TXE/TC/RX conditions as
    /// a level to the NVIC; the scheduler also samples this on each wake so
    /// its legacy per-tick result stays identical.
    fn irq_asserted(&self) -> bool {
        let txeie_set = (self.cr1 & self.txeie_mask()) != 0 && self.txeie_mask() != 0;
        let tcie_set = (self.cr1 & self.tcie_mask()) != 0 && self.tcie_mask() != 0;
        let rx_len = self.rx_buf.lock().map(|g| g.len()).unwrap_or(0) as u32;
        let rxneie_set = self.layout.rxneie_mask() != 0
            && (self.cr1 & self.layout.rxneie_mask()) != 0
            && rx_len > 0;
        // FIFO threshold interrupt (CR3.RXFTIE, RM0456 §66.8.4): the same
        // threshold that sets ISR.RXFT.
        let rxftie_set = matches!(self.layout, UartRegisterLayout::Stm32V2)
            && self.cr1 & (1 << 29) != 0
            && self.cr3 & (1 << 28) != 0
            && {
                let cfg = (self.cr3 >> 25) & 0x7;
                let threshold = match cfg {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 => 6,
                    4 => 7,
                    5 => 8,
                    _ => 8,
                };
                rx_len >= threshold
            };
        let sifive_irq =
            matches!(self.layout, UartRegisterLayout::Sifive) && self.sifive_irq_asserted();
        txeie_set
            || tcie_set
            || rxneie_set
            || rxftie_set
            || sifive_irq
            || self.pl011_irq_asserted()
            || self.ft9001_irq_asserted()
            || self.npcx_irq_asserted()
    }

    fn rx_byte_waiting(&self) -> bool {
        self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false)
    }

    /// Whether the next cycle can change what the machine sees: a level IRQ
    /// that can be asserted now (TXEIE/TCIE, or an RX enable with a byte
    /// waiting) or a DMA TX request. Only then does the wake chain run every
    /// cycle; other work (a narration draining, an attached stream) runs at
    /// the bus tick interval. The status flags themselves are computed on
    /// read, so the cadence never changes a value the firmware reads; a state
    /// that turns IRQ-relevant does so by an MMIO write or a received byte,
    /// and `take_scheduled_events` then supersedes the slower chain.
    fn fast_needed(&self) -> bool {
        let txeie_set = (self.cr1 & self.txeie_mask()) != 0 && self.txeie_mask() != 0;
        let tcie_set = (self.cr1 & self.tcie_mask()) != 0 && self.tcie_mask() != 0;
        let rxneie_armed =
            self.layout.rxneie_mask() != 0 && (self.cr1 & self.layout.rxneie_mask()) != 0;
        let dmar_armed = self.layout.dmar_mask() != 0 && (self.cr3 & self.layout.dmar_mask()) != 0;
        let rxftie_armed = matches!(self.layout, UartRegisterLayout::Stm32V2)
            && self.cr1 & (1 << 29) != 0
            && self.cr3 & (1 << 28) != 0;
        let rx_armed = rxneie_armed || rxftie_armed || dmar_armed;
        (self.irq_wired && (txeie_set || tcie_set || (rx_armed && self.rx_byte_waiting())))
            || self.dma_tx_pending
    }

    /// An RX interrupt / DMA request is armed with an empty receive queue and
    /// nothing else to do: the only thing a wake could find is a byte pushed
    /// through the raw shared RX handle (interactive serial, a cross-chip
    /// link). See `rx_watch_cadence`.
    fn rx_watch_needed(&self) -> bool {
        if self.timed.is_some() || !self.irq_wired || self.rx_byte_waiting() {
            return false;
        }
        let rxneie_armed =
            self.layout.rxneie_mask() != 0 && (self.cr1 & self.layout.rxneie_mask()) != 0;
        let dmar_armed = self.layout.dmar_mask() != 0 && (self.cr3 & self.layout.dmar_mask()) != 0;
        let rxftie_armed = matches!(self.layout, UartRegisterLayout::Stm32V2)
            && self.cr1 & (1 << 29) != 0
            && self.cr3 & (1 << 28) != 0;
        rxneie_armed || rxftie_armed || dmar_armed
    }

    /// Cycles between idle RX watches: one 10-bit character time at the
    /// programmed baud, the soonest a receiver can complete a byte. The
    /// divisor counts peripheral clocks, and a peripheral bus never runs
    /// faster than the core, so this never exceeds the real character time in
    /// core cycles. With no divisor programmed, the per-cycle cadence.
    fn rx_watch_cadence(&self) -> u64 {
        self.bit_time_cycles()
            .map_or(1, |bit| bit.saturating_mul(10))
            .max(1)
    }

    fn wake_token(&self) -> u32 {
        UART_WAKE_TOKEN | (self.wake_gen & UART_WAKE_GEN_MASK)
    }

    /// Phase 2B.3b: one tick-equivalent of work, shared verbatim by the legacy
    /// `tick()` and the scheduler `on_event` so both paths are identical.
    /// Returns `(raise_irq, dma_signals)`.
    fn advance_one_tick(&mut self) -> (bool, Vec<u32>) {
        self.advance_ticks(1)
    }

    /// `n` tick-equivalents of work. The DMA-TX signal and the level-triggered
    /// IRQ answer are per-WAKEUP (they are edge/level state, not accumulators),
    /// so they are evaluated once; only the RX-stream pacing is replayed `n`
    /// times. Replaying it — rather than handing a stream one poll carrying
    /// `n * TICK_US` — is what keeps this refactor byte-exact: the
    /// [`UartStreamDevice::poll`] contract emits at most ONE byte per call
    /// (times the peer's [`UartStreamDevice::max_bytes_per_tick`] budget, 1 by
    /// default), so `n` polls is the only way to produce the `n` bytes the
    /// per-cycle path would have produced, in the same order.
    fn advance_ticks(&mut self, n: u32) -> (bool, Vec<u32>) {
        if self.stm32_receiver_enabled() {
            if let (Ok(mut wire), Ok(mut rx)) = (self.rx_wire_buf.lock(), self.rx_buf.lock()) {
                rx.append(&mut wire);
            }
        }
        // Publish any burst the wire has now had time to carry. Cheap and
        // inert when nothing is buffered, which is every tick on a UART that
        // has no routed pads.
        self.wire_flush(
            self.wire_chars.len() >= WIRE_BURST_CAP || self.wire_rx_chars.len() >= WIRE_BURST_CAP,
        );
        let mut dma_signals = Vec::new();
        if self.dma_tx_pending {
            dma_signals.push(1); // 1 = TX Signal
            self.dma_tx_pending = false;
        }

        // Poll attached stream devices and push emitted bytes into the RX
        // buffer. Each tick represents ~1000 µs (1 ms) of simulated time. At
        // 9600 baud that is about 1 byte/ms, which matches the GPS pacing.
        if !self.attached_streams.is_empty() {
            const TICK_US: u32 = 1000;
            // Real time for peers that opted in to their own baud. Not touched
            // (and not computed) on a UART that hosts none.
            let real_us = if self.device_paced > 0 {
                self.check_baud_mismatch();
                self.device_paced_us()
            } else {
                None
            };
            // One lock for the whole catch-up run, not one per tick-equivalent.
            // Disjoint field borrows: the guard borrows `rx_buf`, the poll loop
            // borrows `attached_streams` and `elapsed_us`.
            let tiol_rx_enabled = self.cr1 & (1 | (1 << 2)) == (1 | (1 << 2));
            let Self {
                rx_buf,
                attached_streams,
                elapsed_us,
                rs485,
                tiol112,
                stream_clock,
                trace_name,
                ..
            } = self;
            let mut rx_trace = Vec::new();
            if let Ok(mut rx_guard) = rx_buf.lock() {
                for tick in 0..n.max(1) {
                    *elapsed_us = elapsed_us.saturating_add(TICK_US);
                    let elapsed = *elapsed_us;
                    *elapsed_us = 0; // consumed this tick

                    // Bytes the peers put on the bus this tick, with the index
                    // of the peer. Only filled behind a transceiver.
                    let mut on_bus: Vec<(usize, u8)> = Vec::new();
                    for (peer, stream) in attached_streams.iter_mut().enumerate() {
                        // Time is credited once per tick; the remaining calls
                        // pass 0, so a fast peer drains what it earned without
                        // being handed the tick again. The default budget of 1
                        // is exactly the old single-poll behaviour.
                        let budget = stream.max_bytes_per_tick().max(1);
                        let mut credit = match real_us {
                            // A peer on its own baud is credited the real time
                            // once per service, not once per tick-equivalent.
                            Some(us) if stream.paced_by_device() => {
                                if tick == 0 {
                                    us
                                } else {
                                    0
                                }
                            }
                            _ => elapsed,
                        };
                        for _ in 0..budget {
                            let Some(byte) = stream.poll(credit) else {
                                break;
                            };
                            if let Some(phy) = tiol112.as_ref() {
                                if !tiol_rx_enabled || !phy.accept_peer_byte() {
                                    credit = 0;
                                    continue;
                                }
                            }
                            if rs485.is_some() {
                                on_bus.push((peer, byte));
                            } else {
                                rx_guard.push_back(byte);
                                rx_trace.push(byte);
                            }
                            credit = 0;
                        }
                    }
                    if let (Some(gate), false) = (rs485.as_deref_mut(), on_bus.is_empty()) {
                        use crate::peripherals::rs485::BusSource;
                        let now = stream_clock.as_ref().map_or(0, |c| c.now());
                        // Two peers talking in the same interval, or a peer
                        // talking while this end's driver is on, is a
                        // collision: neither byte is a valid character.
                        let two_peers = on_bus.iter().any(|(p, _)| *p != on_bus[0].0);
                        if two_peers || gate.driver_enabled() {
                            for &(_, byte) in &on_bus {
                                gate.record(BusSource::Collision, byte, now);
                                gate.collisions += 1;
                            }
                            let name: &str = if trace_name.is_empty() {
                                "uart"
                            } else {
                                trace_name.as_str()
                            };
                            let detail = if two_peers {
                                "two slaves drove the bus at once"
                            } else {
                                "a slave answered while the master's driver was still enabled (DE high)"
                            };
                            crate::fidelity::record_rs485_contention(name, gate.id(), detail);
                        } else {
                            for &(peer, byte) in &on_bus {
                                let id = attached_streams[peer]
                                    .device_id()
                                    .unwrap_or("slave")
                                    .to_string();
                                gate.record(BusSource::Slave(id), byte, now);
                                if gate.receiver_enabled() {
                                    rx_guard.push_back(byte);
                                    rx_trace.push(byte);
                                }
                            }
                        }
                    }
                }
            }
            for byte in rx_trace {
                self.record_trace("rx", byte);
                // A peer really put this character on the wire, so RX really
                // moved. Same gate as TX (`wire_push`): a programmed baud
                // divisor, or nothing is narrated — a received character
                // painted at an invented rate would be a trace measuring a
                // frequency no wire carried.
                self.wire_rx_push(byte);
            }
        }

        // Fire while TXEIE/TCIE is set or a buffered RX threshold is met.
        // USART_RX DMA request: asserted while a character is available in the
        // receiver and CR3.DMAR is set. The DMA reads RDR, which pops it.
        if self.layout.dmar_mask() != 0
            && (self.cr3 & self.layout.dmar_mask()) != 0
            && self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false)
        {
            dma_signals.push(crate::DMA_SIGNAL_RX);
        }
        // Renode NPCX_UART drives DMAReceive when UMDSL.ERD is set and a
        // character is available. NPCX MDMA consumes one byte per request.
        if matches!(self.layout, UartRegisterLayout::Npcx)
            && self.npcx_mode & NPCX_UMDSL_ERD != 0
            && self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false)
        {
            dma_signals.push(crate::DMA_SIGNAL_RX);
        }
        (self.irq_asserted(), dma_signals)
    }

    /// SiFive UART `ip` watermark status. This profile models the transmit
    /// FIFO as empty between writes and uses the receive queue as its RX FIFO.
    /// The manual defines TXWM as `txfifo < txcnt` and RXWM as `rxfifo > rxcnt`.
    fn sifive_ip(&self) -> u32 {
        if !matches!(self.layout, UartRegisterLayout::Sifive) {
            return 0;
        }
        let tx_threshold = (self.sifive_txctrl >> 16) & 0x7;
        let tx_fifo_count = 0; // TXDATA is drained immediately by this model.
        let rx_enabled = self.sifive_rxctrl & 1 != 0;
        let rx_threshold = (self.sifive_rxctrl >> 16) & 0x7;
        let rx_count = self.rx_buf.lock().map(|g| g.len() as u32).unwrap_or(0);
        (u32::from(tx_fifo_count < tx_threshold))
            | (u32::from(rx_enabled && rx_count > rx_threshold) << 1)
    }

    fn sifive_irq_asserted(&self) -> bool {
        self.sifive_ip() & self.sifive_ie != 0
    }

    /// PL011 raw interrupt status for the two FIFO conditions this byte-level
    /// model can observe: TX FIFO empty (TXE enabled) and an RX byte waiting
    /// (RXE enabled). Error, modem, and receive-timeout sources are absent.
    fn pl011_ris(&self) -> u32 {
        const UARTEN: u32 = 1;
        const TXE: u32 = 1 << 8;
        const RXE: u32 = 1 << 9;
        if !matches!(self.layout, UartRegisterLayout::Pl011) || self.pl011_cr & UARTEN == 0 {
            return 0;
        }
        let mut raw = 0;
        if self.pl011_cr & TXE != 0 {
            raw |= 1 << 5; // TX: the model drains each accepted byte immediately.
        }
        if self.pl011_cr & RXE != 0 && self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false) {
            raw |= 1 << 4; // RX: at least one byte is waiting in the modeled FIFO.
        }
        raw
    }

    fn pl011_irq_asserted(&self) -> bool {
        matches!(self.layout, UartRegisterLayout::Pl011) && self.pl011_ris() & self.pl011_imsc != 0
    }

    /// FT9001 IRQ as Renode `FT9001_USART.UpdateInterrupts` computes it:
    /// FCR2.TXFIE alone (the TX queue is always empty), or FCR2.RXFIE with a
    /// byte in the RX FIFO. RXFTOIE and RXORIE have no source here.
    fn ft9001_irq_asserted(&self) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Ft9001) {
            return false;
        }
        let fcr2 = self.ft9001_regs[FT9001_FCR2 as usize];
        fcr2 & FT9001_FCR2_TXFIE != 0
            || (fcr2 & FT9001_FCR2_RXFIE != 0
                && self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false))
    }

    /// NPCX IRQ as Renode `NPCX_UART.UpdateInterrupts` computes it: UFTCTL
    /// TEMPTY_EN or NXMIP_EN alone (the TX FIFO is always empty and idle), or
    /// UFRCTL RNEMPTY_EN with a byte queued, or RFULL_LVL_EN with the count at
    /// RFULL_LVL_SEL. UICTRL ETI/ERI (non-FIFO mode) are not modelled.
    fn npcx_irq_asserted(&self) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Npcx) {
            return false;
        }
        let [uftctl, ufrctl] = self.npcx_fifo_ctl;
        if uftctl & (NPCX_UFTCTL_TEMPTY_EN | NPCX_UFTCTL_NXMIP_EN) != 0 {
            return true;
        }
        let count = self.rx_buf.lock().map(|g| g.len()).unwrap_or(0);
        (ufrctl & NPCX_UFRCTL_RNEMPTY_EN != 0 && count != 0)
            || (ufrctl & NPCX_UFRCTL_RFULL_LVL_EN != 0 && self.npcx_rx_full_level(count))
    }

    /// PL011's interrupt/control word registers. Unmodelled IFLS, DMA, and
    /// error-control registers keep the generic UART's existing zero/no-op
    /// behavior.
    fn pl011_control_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::Pl011) {
            return None;
        }
        let base = offset & !3;
        let word = match base {
            0x30 => self.pl011_cr,
            0x38 => self.pl011_imsc,
            0x3C => self.pl011_ris(),
            0x40 => self.pl011_ris() & self.pl011_imsc,
            0x44 => 0, // ICR has no modeled latched sources to clear.
            _ => return None,
        };
        Some((word >> ((offset - base) * 8)) as u8)
    }

    fn pl011_control_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Pl011) {
            return false;
        }
        let base = offset & !3;
        let shift = ((offset - base) * 8) as u32;
        let byte_mask = 0xFFu32 << shift;
        match base {
            0x30 => {
                self.pl011_cr =
                    ((self.pl011_cr & !byte_mask) | (u32::from(value) << shift)) & 0x0000_FFFF;
                true
            }
            0x38 => {
                self.pl011_imsc =
                    ((self.pl011_imsc & !byte_mask) | (u32::from(value) << shift)) & 0x7FF;
                true
            }
            0x3C | 0x40 | 0x44 => true, // RIS/MIS are read-only; ICR clears no modeled source.
            _ => false,
        }
    }

    /// Byte view of the SiFive-specific control/status words. `None` leaves
    /// data registers on the shared UART TX/RX paths.
    fn sifive_control_byte(&self, offset: u64) -> Option<u8> {
        if !matches!(self.layout, UartRegisterLayout::Sifive) {
            return None;
        }
        let base = offset & !3;
        let word = match base {
            0x08 => self.sifive_txctrl,
            0x0C => self.sifive_rxctrl,
            0x10 => self.sifive_ie,
            0x14 => self.sifive_ip(),
            _ => return None,
        };
        let shift = ((offset - base) * 8) as u32;
        Some((word >> shift) as u8)
    }

    /// SiFive UART writable control words. TXDATA remains handled by the
    /// shared transmit path; `ip` is read-only.
    fn sifive_control_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Sifive) {
            return false;
        }
        let base = offset & !3;
        let shift = ((offset - base) * 8) as u32;
        let byte_mask = 0xFFu32 << shift;
        let slot = match base {
            0x08 => &mut self.sifive_txctrl,
            0x0C => &mut self.sifive_rxctrl,
            0x10 => &mut self.sifive_ie,
            0x14 => return true, // IP is read-only.
            _ => return false,
        };
        *slot = (*slot & !byte_mask) | (u32::from(value) << shift);
        match base {
            0x08 | 0x0C => *slot &= 0x0007_0003, // EN, NSTOP, watermark
            0x10 => *slot &= 0x3,                // TXWM and RXWM enables
            _ => {}
        }
        true
    }

    // The 7 accessors below all read from the single per-family `regmap()`
    // descriptor, so a family's register map lives in exactly one place.
    /// Register stride of the 16550-family layouts, `None` for every other map.
    fn uart16550_stride(&self) -> Option<u64> {
        match self.layout {
            UartRegisterLayout::Ns16550 => Some(1),
            UartRegisterLayout::DwApbUart => Some(4),
            _ => None,
        }
    }

    /// LCR, and DLL/DLM while LCR.DLAB is set (16550 family only).
    fn lcr_dlab_read(&self, offset: u64) -> Option<u8> {
        let stride = self.uart16550_stride()?;
        let dlab = self.lcr16550 & 0x80 != 0;
        match offset {
            o if o == 3 * stride => Some(self.lcr16550),
            0 if dlab => Some(self.dll16550),
            o if dlab && o == stride => Some(self.dlm16550),
            _ => None,
        }
    }

    /// Capture an LCR write, or a DLL/DLM write while DLAB is set. `true`
    /// when the byte was consumed (it must not reach THR or IER).
    fn lcr_dlab_write(&mut self, offset: u64, value: u8) -> bool {
        let Some(stride) = self.uart16550_stride() else {
            return false;
        };
        let dlab = self.lcr16550 & 0x80 != 0;
        match offset {
            o if o == 3 * stride => self.lcr16550 = value,
            0 if dlab => self.dll16550 = value,
            o if dlab && o == stride => self.dlm16550 = value,
            _ => return false,
        }
        true
    }

    fn status_offset(&self) -> u64 {
        self.effective_regmap().status
    }

    fn sam_imr_byte(&self, offset: u64) -> Option<u8> {
        if matches!(self.layout, UartRegisterLayout::Sam) && (0x10..0x14).contains(&offset) {
            Some((self.sam_imr >> ((offset - 0x10) * 8)) as u8)
        } else {
            None
        }
    }

    fn sam_interrupt_write(&mut self, offset: u64, value: u8) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Sam) {
            return false;
        }
        let (base, enable) = match offset {
            0x08..0x0C => (0x08, true),
            0x0C..0x10 => (0x0C, false),
            _ => return false,
        };
        let shift = ((offset - base) * 8) as u32;
        let mask = u32::from(value) << shift;
        if enable {
            self.sam_imr |= mask;
        } else {
            self.sam_imr &= !mask;
        }
        true
    }

    fn sam_irq_asserted(&self) -> bool {
        if !matches!(self.layout, UartRegisterLayout::Sam) {
            return false;
        }
        let rx_present = self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false);
        self.status_word(rx_present) & self.sam_imr != 0
    }

    /// The status register as a 32-bit word: the idle pattern adjusted for a
    /// pending RX byte (set the active-high "data present" flags, clear the
    /// active-high "empty" flags). Byte-addressed reads slice this word, so an
    /// 8-bit LSR and a 32-bit STAT share one path.
    fn status_word(&self, rx_present: bool) -> u32 {
        let m = self.effective_regmap();
        let mut v = if rx_present {
            (m.status_idle & !m.rx_present_clear) | m.rx_present_set
        } else {
            m.status_idle
        };
        // Modern STM32 USART (ISR at 0x1C): bits 21/22 are TEACK/REACK — hardware
        // sets them once the transmitter/receiver are acknowledged after the USART
        // is enabled (UE) with TE/RE, and Zephyr's uart_stm32_init spins on TEACK.
        // They are 0 while the USART is disabled, so a reset-state ISR read still
        // sees status_idle (0xC0). The legacy SR has no such bits.
        if matches!(self.layout, UartRegisterLayout::Stm32V2) {
            const UE: u32 = 1 << 0;
            const RE: u32 = 1 << 2;
            const TE: u32 = 1 << 3;
            if self.cr1 & UE != 0 {
                if self.cr1 & TE != 0 {
                    v |= 1 << 21; // TEACK
                }
                if self.cr1 & RE != 0 {
                    v |= 1 << 22; // REACK
                }
            }
            // U5 USART reset ISR: TXFE (23) is present on the U5 USART instances
            // and TCBGT (25) on the full-featured parts only. Other V2-family
            // parts such as H563 omit TXFE. LPUART reports TXFE only in FIFO
            // mode (handled below).
            if !self.stm32_lpuart {
                if self.u5_features {
                    v |= 1 << 23;
                }
                if self.full_featured {
                    v |= 1 << 25;
                }
            }
        }
        if matches!(self.layout, UartRegisterLayout::Efr32s2) {
            v |= self.efr32s2.status_bits();
        }
        if matches!(self.layout, UartRegisterLayout::Stm32V2) {
            let fifo = self.cr1 & (1 << 29) != 0;
            let rx_len = self.rx_buf.lock().map(|g| g.len()).unwrap_or(0) as u32;
            // STM32 LPUART only reports TXFE in FIFO mode (RM0456 §67.7.9).
            if self.stm32_lpuart && fifo {
                v |= 1 << 23;
            }
            if fifo && rx_present {
                let cfg = (self.cr3 >> 25) & 0x7;
                let threshold = match cfg {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    3 => 6,
                    4 => 7,
                    5 => 8,
                    _ => 8,
                };
                if rx_len >= threshold {
                    v |= 1 << 26; // RXFT
                }
                if rx_len >= 8 {
                    v |= 1 << 24; // RXFF
                }
            }
        }
        v
    }
    fn tx_offset(&self) -> u64 {
        self.effective_regmap().tx
    }
    fn rx_offset(&self) -> u64 {
        self.effective_regmap().rx
    }
    fn cr3_offset(&self) -> u64 {
        self.effective_regmap().cr3
    }

    /// F1-layout config registers as `(base offset, silicon writable mask)`.
    /// Masks silicon-confirmed on the bench F103 (RM0008 §27.6): BRR 0xFFFF,
    /// CR1 0x3FFD, CR2 0x7F6F, CR3 0x07FF, GTPR 0xFFFF.
    const F1_CONFIG: [(u64, u32); 5] = [
        (0x08, 0x0000_FFFF), // BRR
        (0x0C, 0x0000_3FFD), // CR1
        (0x10, 0x0000_7F6F), // CR2
        (0x14, 0x0000_07FF), // CR3
        (0x18, 0x0000_FFFF), // GTPR
    ];

    fn f1_config_value(&self, base: u64) -> u32 {
        match base {
            0x08 => self.brr,
            0x0C => self.cr1,
            0x10 => self.cr2,
            0x14 => self.cr3,
            0x18 => self.gtpr,
            _ => {
                crate::census_reg!("uart:Uart", base, "read");
                0
            }
        }
    }

    /// Masked read-back byte for an F1 config register, or `None` if `offset` is
    /// not one. F1 layout only. CR3 uses the per-part `cr3_mask` (F1 0x07FF / F4
    /// 0x0FFF) rather than the const, since it's the one register that differs.
    fn f1_config_byte(&self, offset: u64) -> Option<u8> {
        for (base, const_mask) in Self::F1_CONFIG {
            let bo = offset.wrapping_sub(base);
            if bo < 4 {
                let mask = if base == 0x14 {
                    self.cr3_mask
                } else {
                    const_mask
                };
                return Some((((self.f1_config_value(base) & mask) >> (bo * 8)) & 0xFF) as u8);
            }
        }
        None
    }

    /// Accumulate one written byte into an F1 config register. Returns true if
    /// `offset` belonged to one. F1 layout only.
    fn f1_config_write(&mut self, offset: u64, value: u8) -> bool {
        for (base, _mask) in Self::F1_CONFIG {
            let bo = offset.wrapping_sub(base);
            if bo < 4 {
                let shift = bo * 8;
                let set =
                    |reg: &mut u32| *reg = (*reg & !(0xFF << shift)) | ((value as u32) << shift);
                match base {
                    0x08 => set(&mut self.brr),
                    0x0C => set(&mut self.cr1),
                    0x10 => set(&mut self.cr2),
                    0x14 => set(&mut self.cr3),
                    0x18 => set(&mut self.gtpr),
                    _ => {
                        crate::census_reg!("uart:Uart", base, "write");
                    }
                }
                return true;
            }
        }
        false
    }
    /// Offset of the CR1 register. `None` for layouts without a CR1 interrupt concept.
    fn cr1_offset(&self) -> Option<u64> {
        self.effective_regmap().cr1
    }
    /// Bitmask of the TXEIE bit within CR1 for interrupt-driven TX detection.
    fn txeie_mask(&self) -> u32 {
        self.effective_regmap().txeie_mask
    }
    /// Bitmask of the transmission-complete interrupt enable bit within CR1.
    fn tcie_mask(&self) -> u32 {
        self.effective_regmap().tcie_mask
    }

    /// The shared pad-line cell for this UART's TX/RX pair, created on first
    /// use. Called at bus wiring time; a serial line idles HIGH (mark) on both
    /// directions, so a start bit is always a falling edge.
    pub(crate) fn pad_lines_arc(&mut self) -> Arc<PadLines> {
        self.lines
            .get_or_insert_with(|| Arc::new(PadLines::new(UART_LINES, &[true, true])))
            .clone()
    }

    /// Engine cycles in one bit period, from this layout's baud divisor.
    ///
    /// `None` means the layout's divisor register is not modelled, and that is
    /// the reason no waveform is published for it: a character narrated at a
    /// made-up baud rate would give a trace that measures a frequency the
    /// firmware never asked for, which is worse than an empty channel. Adding
    /// a family is one arm here plus capturing its divisor in `write`.
    ///
    /// The divisor counts PERIPHERAL clock ticks and is used here as engine
    /// cycles. That is exact on the RP2040, whose `clk_peri` defaults to
    /// `clk_sys`; on an STM32 with an APB prescaler the trace is slow by that
    /// prescaler. The bit values and framing are unaffected either way.
    fn bit_time_cycles(&self) -> Option<u64> {
        let ticks = match self.layout {
            // STM32 USART. Under the default 16× oversampling, BRR = f_ck/baud
            // outright, so the register IS one bit period in peripheral clocks.
            //
            // Under 8× (CR1.OVER8, bit 15) it is not: the hardware programs
            // USARTDIV = 2 × f_ck/baud, stores USARTDIV[15:4] in BRR[15:4] and
            // USARTDIV[3:0] >> 1 in BRR[2:0], and forces BRR[3] to zero. Taking
            // the register at face value there reports a bit period twice the
            // real one — a waveform at half the baud the firmware asked for,
            // with nothing to flag it. So reconstruct USARTDIV and halve it.
            //
            // The F1 USART has no OVER8 bit at all (its CR1 ends at bit 13), so
            // the test is inert there rather than wrong.
            // STM32 LPUART: baud = 256 × f_ck / BRR with a 20-bit BRR
            // (RM0351 §41.4.4), so one bit is BRR / 256 clocks. Read as a
            // USART divisor it is 256× too long, and every narrated character
            // held the wire (and this model's wake chain) 256× too long.
            UartRegisterLayout::Stm32V2 if self.stm32_lpuart => {
                u64::from(self.brr & 0xF_FFFF) / 256
            }
            UartRegisterLayout::Stm32F1 | UartRegisterLayout::Stm32V2 => {
                let brr = u64::from(self.brr & 0xFFFF);
                if matches!(self.layout, UartRegisterLayout::Stm32V2) && self.cr1 & (1 << 15) != 0 {
                    ((brr & 0xFFF0) | ((brr & 0x0007) << 1)) / 2
                } else {
                    brr
                }
            }
            // PL011: baud = f_uartclk / (16 × (IBRD + FBRD/64)), so one bit is
            // 16 × (IBRD + FBRD/64) = (64 × IBRD + FBRD) / 4 clocks.
            UartRegisterLayout::Pl011 => {
                // IBRD == 0 is an invalid divisor: real PL011 silicon does not
                // transmit at all, so neither does the trace. Reachable from any
                // driver that writes FBRD before IBRD, where a naive formula
                // would narrate at a rate no wire could carry.
                if self.ibrd & 0xFFFF == 0 {
                    0
                } else {
                    (u64::from(self.ibrd & 0xFFFF) * 64 + u64::from(self.fbrd & 0x3F)) / 4
                }
            }
            // AVR: one bit is 16 (or 8 with U2X) clocks per UBRR0 + 1.
            UartRegisterLayout::Avr if self.avr_baud_set => {
                let div = if self.avr_ucsra & 0x02 != 0 { 8 } else { 16 };
                (u64::from(self.avr_ubrr) + 1) * div
            }
            _ => 0,
        };
        (ticks >= 2).then_some(ticks)
    }

    /// The baud-divisor registers, masked to their silicon widths.
    ///
    /// Shared by `read` and `peek` deliberately. They had drifted before: the
    /// V2 BRR arm existed only in `read`, so a register view reported 0 for a
    /// divisor an MMIO read returned correctly, and the divisor is now what
    /// sets the trace's timebase — a debugger disagreeing with the wire about
    /// the baud rate is the confusing kind of wrong.
    fn baud_register_byte(&self, offset: u64) -> Option<u8> {
        match self.layout {
            // V2 USARTDIV at 0x0C, 16 bits.
            UartRegisterLayout::Stm32V2 => {
                let bo = offset.wrapping_sub(0x0C);
                (bo < 4).then(|| (((self.brr & 0x0000_FFFF) >> (bo * 8)) & 0xFF) as u8)
            }
            // PL011 UARTIBRD@0x24 (16 bits) and UARTFBRD@0x28 (6 bits).
            UartRegisterLayout::Pl011 => {
                if (0x24..0x28).contains(&offset) {
                    Some((((self.ibrd & 0xFFFF) >> ((offset - 0x24) * 8)) & 0xFF) as u8)
                } else if (0x28..0x2C).contains(&offset) {
                    Some((((self.fbrd & 0x3F) >> ((offset - 0x28) * 8)) & 0xFF) as u8)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// The present cycle.
    fn wire_now(&self) -> u64 {
        self.stream_clock.as_ref().map_or(0, crate::CycleClock::now)
    }

    /// Queue a transmitted character for narration. Buffered, not published —
    /// see [`Uart::wire_flush`]. No routed pads or no programmed baud rate ⇒
    /// nothing to narrate, and the call costs one branch.
    fn wire_push(&mut self, byte: u8) {
        // The AVR host is a mirror of the CPU's USART: it narrates no waveform,
        // and a buffered narration would hold it on the scheduler for a flush
        // that nothing reads, narrowing every batch.
        if matches!(self.layout, UartRegisterLayout::Avr) {
            return;
        }
        if self.lines.is_some() && self.bit_time_cycles().is_some() {
            if self.wire_chars.is_empty() {
                self.wire_start = self.wave_cursor.max(self.wire_now());
            }
            self.wire_chars.push(byte);
        }
    }

    /// [`Uart::wire_push`] for the RX direction: queue a character a PEER
    /// drove into this UART for narration on `LINE_RX`.
    ///
    /// Only ever called from the stream-device service loop, i.e. only when
    /// some other device really transmitted. Where nothing drives RX this is
    /// never reached and the line stays at its idle mark — silence, not an
    /// invented waveform.
    fn wire_rx_push(&mut self, byte: u8) {
        if matches!(self.layout, UartRegisterLayout::Avr) {
            return;
        }
        if self.lines.is_some() && self.bit_time_cycles().is_some() {
            if self.wire_rx_chars.len() >= WIRE_BURST_CAP {
                return;
            }
            if self.wire_rx_chars.is_empty() {
                self.wire_start_rx = self.wave_cursor_rx.max(self.wire_now());
            }
            self.wire_rx_chars.push(byte);
        }
    }

    /// Publish the buffered characters onto the routed pads, once the wire has
    /// had time to carry them.
    ///
    /// The byte-level model hands a character to the sink in an instant, and
    /// firmware never waits: this model reports TX permanently empty, so a
    /// `printf` arrives as a whole string within a few cycles. The WIRE cannot
    /// do that — four characters at 115200 baud take about 43 000 cycles — and
    /// the capture layer only accepts stamps in the past, so there is nowhere
    /// to put a character that has not yet had time to cross.
    ///
    /// So the burst accumulates and is narrated as one waveform ending at the
    /// present cycle, exactly as the I²C narrators publish a whole transaction.
    /// Holding the flush until `now` has passed the burst's wire time is what
    /// makes the common case exact: the trace then carries every character at
    /// the programmed baud, which is what the FIFO would really have drained.
    ///
    /// `force` publishes regardless, for a writer that outruns the wire
    /// indefinitely — the burst is then compressed, and the characters stay
    /// readable while the timebase does not.
    ///
    /// Framing is 8N1. Parity and 9-bit/2-stop modes exist on the wire in
    /// silicon but are not decoded here: they live in PL011 UARTLCR_H and STM32
    /// CR1.PCE/PS/M and CR2.STOP, none of which this model captures yet.
    fn wire_flush(&mut self, force: bool) {
        if !self.wire_chars.is_empty() {
            let chars = std::mem::take(&mut self.wire_chars);
            let (held, cursor) =
                self.narrate_line(LINE_TX, chars, self.wire_start, self.wave_cursor, force);
            self.wire_chars = held;
            self.wave_cursor = cursor;
        }
        if !self.wire_rx_chars.is_empty() {
            let chars = std::mem::take(&mut self.wire_rx_chars);
            let (held, cursor) = self.narrate_line(
                LINE_RX,
                chars,
                self.wire_start_rx,
                self.wave_cursor_rx,
                force,
            );
            self.wire_rx_chars = held;
            self.wave_cursor_rx = cursor;
        }
    }

    /// Narrate `chars` onto one line, returning `(characters still held, new
    /// cursor)`.
    ///
    /// One body for both directions. A `WavePlan` only records transitions on
    /// the line a narrator was built for, so narrating RX never disturbs the
    /// TX levels the same cell carries, and vice versa — the two directions
    /// share a wire cell and nothing else.
    fn narrate_line(
        &self,
        line: usize,
        chars: Vec<u8>,
        start: u64,
        cursor: u64,
        force: bool,
    ) -> (Vec<u8>, u64) {
        let (Some(lines), Some(clock)) = (self.lines.clone(), self.stream_clock.clone()) else {
            return (Vec::new(), cursor);
        };
        let Some(bit_time) = self.bit_time_cycles() else {
            return (Vec::new(), cursor);
        };
        // The burst's OCCUPIED length, which is not its last edge: a character
        // of all ones transitions once and occupies ten bit periods. Waiting on
        // the span would flush before the wire had finished. Computed from the
        // framing rather than by building the plan, so a deferred flush — every
        // wakeup for the whole wire time of a burst — allocates nothing.
        let now = clock.now();
        let duration = chars.len() as u64 * UartFraming::default().frame_bits() * bit_time;
        if !force && now < start.saturating_add(duration) {
            return (chars, cursor);
        }
        let mut narrator = UartNarrator::with_lines(
            line,
            &[lines.level(LINE_TX), lines.level(LINE_RX)],
            bit_time,
        );
        for &byte in &chars {
            narrator.frame(byte, UartFraming::default());
        }
        // A forced burst has not had its wire time since `start`. Reaching back
        // over the idle wire before it keeps the programmed rate.
        let floor = if force { cursor } else { start };
        if let NarrationFit::LevelsOnly { .. } = narrator.emit_between(&lines, floor, now) {
            // Not enough cycles exist to hold even one per transition, so
            // nothing was drawn. Keep the characters and the cursor: `now` only
            // grows, so a later wakeup will have the room. Clearing here would
            // delete a message that was really transmitted and advance the
            // cursor past cycles nothing ever painted — silent, unrecoverable
            // data loss, and the reason this result is `#[must_use]`.
            return (chars, cursor);
        }
        (Vec::new(), now)
    }

    /// Can this UART's TX reach a pin at all?
    fn reaches_a_pad(&self) -> bool {
        self.route_gate
            .as_ref()
            .is_none_or(|g| g.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Install the `GPIO_USARTROUTE` gate for this instance.
    pub(crate) fn set_route_gate(
        &mut self,
        gate: crate::peripherals::efr32::usart_route::RouteGate,
    ) {
        self.route_gate = Some(gate);
    }

    /// F1 console follows the TX pad. The GPIO port stores whether that pad
    /// is an alternate-function output; [`Uart::push_tx`] also requires a
    /// baud divisor (`BRR >= 2`).
    pub(crate) fn set_tx_console_af(
        &mut self,
        gate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        self.tx_console_af = Some(gate);
    }

    fn push_tx(&mut self, value: u8) {
        // The byte leaves the shift register either way — what an unrouted TX
        // cannot do is reach a wire, so nothing downstream sees it.
        if !self.reaches_a_pad() {
            return;
        }
        // Optional YAML enable gate. Open when unset — bare TX-data writes
        // (common in smoke ELFs) still capture.
        if !self.tx_enabled() {
            return;
        }
        // F1: the console sink is the same path a probe on the pad sees.
        // No alternate-function output, or no divisor, and the byte is gone.
        if let Some(gate) = &self.tx_console_af {
            let routed = gate.load(std::sync::atomic::Ordering::Relaxed);
            if !routed || self.bit_time_cycles().is_none() {
                return;
            }
        }
        self.record_trace("tx", value);
        self.wire_push(value);

        // Behind an RS-485 transceiver the bus hears a byte only while the
        // driver is enabled; see `peripherals::rs485`.
        let mut echo = false;
        let mut on_bus = true;
        if let Some(phy) = &self.tiol112 {
            if self.cr1 & (1 | (1 << 3)) != (1 | (1 << 3)) || self.presc != 0 {
                return;
            }
            on_bus = phy.allow_tx();
            // TI RX is always active; the MCU must disable RE to reject echo.
            echo = on_bus && self.cr1 & (1 | (1 << 2)) == (1 | (1 << 2));
        }
        if self.rs485.is_some() {
            let now = self.stream_clock.as_ref().map_or(0, |c| c.now());
            let gap = self.bit_time_cycles().map_or(0, |bit| bit * 35);
            if let Some(gate) = self.rs485.as_deref_mut() {
                gate.set_frame_gap_cycles(gap);
                on_bus = gate.driver_enabled();
                if on_bus {
                    gate.record(crate::peripherals::rs485::BusSource::Master, value, now);
                    echo = gate.receiver_enabled();
                }
            }
        }
        self.last_tx_on_bus = (self.rs485.is_some() || self.tiol112.is_some()) && on_bus;
        // A byte the driver put on the bus is a frame, not console text: it
        // is in the `rs485` bus log instead.
        if !self.last_tx_on_bus {
            if let Some(sink) = &self.sink {
                if let Ok(mut guard) = sink.lock() {
                    guard.push(value);
                }
            }
        }
        if on_bus {
            for stream in &mut self.attached_streams {
                stream.on_tx_byte(value);
            }
        }
        if echo {
            // Half-duplex echo: DE high and /RE low, the receiver hears the
            // driver.
            if let Ok(mut guard) = self.rx_buf.lock() {
                guard.push_back(value);
            }
            self.record_trace("rx", value);
        }

        if self.echo_stdout {
            #[allow(unused_must_use)]
            if let Some(prefix) = &self.stdout_prefix {
                // Line-buffer so each machine's lines print atomically (no
                // byte-level interleaving when several machines share stdout).
                if value == b'\n' {
                    println!("{prefix}{}", self.stdout_line_buf);
                    self.stdout_line_buf.clear();
                    io::stdout().flush();
                } else if value != b'\r' {
                    self.stdout_line_buf.push(value as char);
                }
            } else {
                print!("{}", value as char);
                io::stdout().flush();
            }
        }
    }

    /// Wire an RS-485 transceiver between this UART and its stream peers.
    pub fn set_rs485_gate(&mut self, gate: crate::peripherals::rs485::Rs485Gate) {
        self.rs485 = Some(Box::new(gate));
    }

    /// The transceiver gate, when one is wired.
    pub fn rs485_gate(&self) -> Option<&crate::peripherals::rs485::Rs485Gate> {
        self.rs485.as_deref()
    }

    /// Attach the exact TI digital model; sharing one UART with another
    /// transceiver would hide conflicting wire ownership, so reject it.
    pub fn set_tiol112(&mut self, phy: super::components::tiol112::Tiol112) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.rs485.is_none() && self.tiol112.is_none(),
            "UART already has a transceiver attached"
        );
        anyhow::ensure!(
            matches!(self.layout, UartRegisterLayout::Stm32V2),
            "TIOL112 currently requires a modern STM32 USART"
        );
        if let Some(t) = &self.timed {
            t.port
                .set_path_delays(phy.driver_delay_ps, phy.receiver_delay_ps);
            phy.bind_timed_port(t.port.clone());
        }
        self.set_sink(None, false);
        self.tiol112 = Some(phy);
        Ok(())
    }

    pub fn tiol112(&self) -> Option<&super::components::tiol112::Tiol112> {
        self.tiol112.as_ref()
    }

    pub fn set_sink(&mut self, sink: Option<Arc<Mutex<Vec<u8>>>>, echo_stdout: bool) {
        // The AVR core writes its own console; this model only hosts the peers.
        if matches!(self.layout, UartRegisterLayout::Avr) && !self.avr_host_sink {
            self.sink = None;
            self.echo_stdout = false;
            return;
        }
        self.sink = sink;
        self.echo_stdout = echo_stdout;
    }

    fn record_trace(&mut self, direction: &'static str, byte: u8) {
        use crate::bus::bus_trace::{BusDir, BusPayload};
        let direction = match direction {
            "tx" => BusDir::Tx,
            "rx" => BusDir::Rx,
            other => unreachable!("UART trace direction is tx or rx, got {other:?}"),
        };
        self.trace
            .push(&self.trace_name, BusPayload::Uart { direction, byte });
    }

    /// This UART's rows in the shared trace, oldest first. Derived per call —
    /// see [`UartTraceEvent`] for why this is a view and not a second home.
    pub fn trace_snapshot(&self) -> Vec<UartTraceEvent> {
        use crate::bus::bus_trace::{BusDir, BusPayload};
        self.trace
            .snapshot()
            .into_iter()
            .filter(|e| e.bus == self.trace_name)
            .filter_map(|e| match e.payload {
                BusPayload::Uart { direction, byte } => Some(UartTraceEvent {
                    seq: e.seq,
                    direction: match direction {
                        BusDir::Tx => "tx",
                        BusDir::Rx => "rx",
                    },
                    byte,
                }),
                _ => None,
            })
            .collect()
    }

    /// Set a prefix emitted before each echoed stdout line, to label this UART's
    /// output when multiple machines share one stdout (e.g. the two-C3 WiFi run).
    pub fn set_stdout_prefix(&mut self, prefix: impl Into<String>) {
        self.stdout_prefix = Some(prefix.into());
    }
}

impl UartStreamHost for Uart {
    fn attach_stream_device(&mut self, dev: Box<dyn UartStreamDevice>) {
        self.attach_stream(dev);
    }

    fn try_set_rs485_gate(
        &mut self,
        gate: crate::peripherals::rs485::Rs485Gate,
    ) -> Result<(), String> {
        self.set_rs485_gate(gate);
        Ok(())
    }

    fn detach_console_sink(&mut self) {
        self.set_sink(None, false);
    }

    fn hosts_protocol_peer(&self) -> bool {
        self.timed.is_some()
            || self
                .attached_streams
                .iter()
                .any(|s| s.carries_protocol_octets())
    }

    fn peer_ids(&self) -> Vec<String> {
        self.attached_streams
            .iter()
            .filter_map(|s| s.device_id().map(str::to_string))
            .collect()
    }

    fn inject_peer_remote(&mut self, device: &str, bytes: &[u8]) -> Result<(), String> {
        crate::peripherals::device::inject_remote_into(&mut self.attached_streams, device, bytes)
    }
}

impl crate::Peripheral for Uart {
    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    fn inject_uart_rx(&mut self, bytes: &[u8]) -> Option<Result<usize, String>> {
        Some(self.inject_rx_bytes(bytes))
    }

    fn uart_pad_map_wch_x035(&self) -> bool {
        self.pad_map_wch_x035
    }

    fn line_names(&self) -> &'static [&'static str] {
        UART_LINES
    }

    fn wire_lines(&self) -> Option<&PadLines> {
        self.lines.as_deref()
    }

    fn bus_trace_handle(&self) -> Option<crate::bus::bus_trace::BusTrace> {
        Some(self.trace.clone())
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        if let Some(byte) = self.timed_read(offset) {
            return Ok(byte);
        }
        if let Some(byte) = self.sifive_control_byte(offset) {
            return Ok(byte);
        }
        if let Some(byte) = self.sam_imr_byte(offset) {
            return Ok(byte);
        }
        if let Some(byte) = self.pl011_control_byte(offset) {
            return Ok(byte);
        }
        if let Some(byte) = self.lcr_dlab_read(offset) {
            return Ok(byte);
        }
        if matches!(self.layout, UartRegisterLayout::Avr) && offset == 0x07 {
            return Ok(u8::from(self.last_tx_on_bus));
        }
        if offset == SCI_SSR && self.sci_fifo_mode() {
            return Ok(self.sci_ssr_fifo());
        }
        let status = self.status_offset();
        if self.status_window_contains(offset) {
            let rx_present = self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false);
            let word = self.status_word(rx_present);
            let shift = (offset - status).saturating_mul(8);
            if shift >= 32 {
                return Ok(0);
            }
            return Ok(((word >> shift) & 0xFF) as u8);
        }
        if offset == self.rx_offset() || (offset == SCI_FRDRL && self.sci_fifo_mode()) {
            // Pop one byte from RX buffer
            if let Some(irq) = self.sci_b_irq.as_deref() {
                irq.note_rx_pop();
            }
            if let Ok(mut guard) = self.rx_buf.lock() {
                return Ok(guard.pop_front().unwrap_or(0x00));
            }
            return Ok(0x00);
        }
        if let Some(b) = self.efr32s2_usart_byte(offset) {
            return Ok(b);
        }
        if let Some(b) = self.ft9001_ctrl_byte(offset) {
            return Ok(b);
        }
        if let Some(b) = self.npcx_fifo_byte(offset) {
            return Ok(b);
        }
        if let Some(b) = self.scifa_byte(offset) {
            return Ok(b);
        }
        // F1 config registers (BRR/CR1/CR2/CR3/GTPR), masked read-back.
        if matches!(self.layout, UartRegisterLayout::Stm32F1) {
            if let Some(b) = self.f1_config_byte(offset) {
                return Ok(b);
            }
        }
        // Baud divisors (V2 BRR, PL011 IBRD/FBRD) must read back what firmware
        // wrote: Zephyr's uart_stm32_set_baudrate writes BRR then asserts
        // `BRR >= 16`, and pico-sdk's uart_set_baudrate reads IBRD/FBRD back to
        // report the baud it achieved.
        if let Some(byte) = self.baud_register_byte(offset) {
            return Ok(byte);
        }
        if let Some(byte) = self.sci_b_byte(offset) {
            return Ok(byte);
        }
        if let Some(byte) = self.sci_fifo_byte(offset) {
            return Ok(byte);
        }
        if matches!(self.layout, UartRegisterLayout::Stm32V2) && offset == 0x2C {
            return Ok(self.presc as u8);
        }
        if self.u5_features
            && matches!(self.layout, UartRegisterLayout::Stm32V2)
            && (0x30..0x34).contains(&offset)
        {
            return Ok(((self.autocr >> ((offset - 0x30) * 8)) & 0xFF) as u8);
        }
        if offset == self.cr3_offset() {
            return Ok(self.cr3 as u8);
        }
        // Return CR1 bytes so interrupt-driven firmware can read back TXEIE state.
        if let Some(cr1_base) = self.cr1_offset() {
            let byte_offset = offset.wrapping_sub(cr1_base);
            if byte_offset < 4 {
                return Ok(((self.cr1 >> (byte_offset * 8)) & 0xFF) as u8);
            }
        }
        Ok(0)
    }

    /// Keep timed and vendor layouts on their byte-write dispatch path;
    /// only untimed STM32 V2 registers need whole-word assignment here.
    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if self.timed.is_none() && matches!(self.layout, UartRegisterLayout::Stm32V2) {
            if offset == self.tx_offset() {
                self.push_tx(value as u8);
                if (self.cr3 & (1 << 7)) != 0 {
                    self.dma_tx_pending = true;
                }
                return Ok(());
            }
            match offset {
                0x00 => {
                    self.cr1 = value;
                    return Ok(());
                }
                0x08 => {
                    self.cr3 = value;
                    if (self.cr3 & (1 << 7)) != 0 {
                        self.dma_tx_pending = true;
                    }
                    return Ok(());
                }
                0x0C => {
                    self.brr = value;
                    return Ok(());
                }
                0x2C => {
                    if self.cr1 & 1 == 0 {
                        self.presc = value & 0xF;
                    }
                    return Ok(());
                }
                0x30 if self.u5_features => {
                    self.autocr = value;
                    return Ok(());
                }
                _ => {}
            }
        }
        self.write(offset, (value & 0xFF) as u8)?;
        self.write(offset + 1, ((value >> 8) & 0xFF) as u8)?;
        self.write(offset + 2, ((value >> 16) & 0xFF) as u8)?;
        self.write(offset + 3, ((value >> 24) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if self.timed.is_some() {
            if self.timed_write(offset, value) {
                return Ok(());
            }
            if self.timed_config_write(offset, value) {
                self.timed_config_written();
            }
            return Ok(());
        }
        if self.sifive_control_write(offset, value) {
            return Ok(());
        }
        if self.sam_interrupt_write(offset, value) {
            return Ok(());
        }
        if self.pl011_control_write(offset, value) {
            return Ok(());
        }
        if self.efr32s2_usart_write(offset, value) {
            return Ok(());
        }
        if matches!(self.layout, UartRegisterLayout::Avr) {
            match offset {
                0x00 => self.avr_ucsra = value,
                0x01 => self.cr1 = u32::from(value),
                0x04 => {
                    self.avr_ubrr = (self.avr_ubrr & 0xFF00) | u16::from(value);
                    self.avr_baud_set = true;
                }
                0x05 => {
                    self.avr_ubrr = (self.avr_ubrr & 0x00FF) | (u16::from(value & 0x0F) << 8);
                    self.avr_baud_set = true;
                }
                0x06 => self.push_tx(value),
                _ => {}
            }
            return Ok(());
        }
        if self.ft9001_write(offset, value)
            || self.scifa_write(offset, value)
            || self.npcx_fifo_write(offset, value)
        {
            return Ok(());
        }
        if self.lcr_dlab_write(offset, value) {
            return Ok(());
        }
        if let Some(en_off) = self.enable_offset {
            let byte_off = offset.wrapping_sub(en_off);
            if byte_off < 4 {
                let shift = (byte_off * 8) as u32;
                self.enable_value =
                    (self.enable_value & !(0xFFu32 << shift)) | (u32::from(value) << shift);
            }
        }
        let is_legacy_tx_alias =
            matches!(self.layout, UartRegisterLayout::Stm32F1) && offset == 0x00;

        if self.sci_b_write(offset, value)
            || self.sci_fcr_write(offset, value)
            || self.sci_scr_write(offset, value)
        {
            return Ok(());
        }
        if matches!(self.layout, UartRegisterLayout::SciB) && offset != self.tx_offset() {
            // TDR bytes 1-3 (MPBT/TSYNC), CFCLR and the other flag-clear
            // registers: accepted, nothing stored.
            return Ok(());
        }
        let is_sci_fifo_tx = offset == SCI_FTDRL && self.sci_fifo_mode();
        if offset == self.tx_offset() || is_legacy_tx_alias || is_sci_fifo_tx {
            if self.sci_b_irq.is_some() && self.tx_enabled() {
                let now = self.cycle_now();
                if let Some(irq) = self.sci_b_irq.as_deref_mut() {
                    irq.on_tdr_write(now);
                }
            }
            self.push_tx(value);
            // If DMAT bit is set, we might be in a DMA sequence.
            if (self.cr3 & (1 << 7)) != 0 {
                self.dma_tx_pending = true;
            }
        } else if matches!(self.layout, UartRegisterLayout::Stm32F1)
            && self.f1_config_write(offset, value)
        {
            // F1 config register (BRR/CR1/CR2/CR3/GTPR) captured. CR3.DMAT
            // (bit 7) still gates DMA-driven TX.
            if (self.cr3 & (1 << 7)) != 0 {
                self.dma_tx_pending = true;
            }
        } else if matches!(self.layout, UartRegisterLayout::Stm32V2)
            && offset.wrapping_sub(0x0C) < 4
        {
            // V2 BRR@0x0C: capture the written USARTDIV byte so the driver's
            // read-back assert (BRR >= 16) sees what it wrote. Read-back only.
            let shift = (offset - 0x0C) * 8;
            self.brr = (self.brr & !(0xFF << shift)) | ((value as u32) << shift);
        } else if matches!(self.layout, UartRegisterLayout::Pl011) && (0x24..0x2C).contains(&offset)
        {
            // PL011 UARTIBRD@0x24 / UARTFBRD@0x28 (DDI 0183G §3.3.6-7). The
            // pico-sdk's uart_set_baudrate writes both then reads them back to
            // compute the baud it actually achieved; a model that dropped them
            // reported zero. They are also the wire timebase — see
            // `bit_time_cycles`.
            let (reg, shift) = if offset < 0x28 {
                (&mut self.ibrd, (offset - 0x24) * 8)
            } else {
                (&mut self.fbrd, (offset - 0x28) * 8)
            };
            *reg = (*reg & !(0xFF << shift)) | ((value as u32) << shift);
        } else if offset == self.cr3_offset() {
            self.cr3 = value as u32;
            if (self.cr3 & (1 << 7)) != 0 {
                self.dma_tx_pending = true;
            }
        } else if matches!(self.layout, UartRegisterLayout::Stm32V2) && offset == 0x2C {
            // PRESC is locked while the USART is enabled (UE).
            if self.cr1 & 1 == 0 {
                self.presc = u32::from(value) & 0xF;
            }
        } else if self.u5_features
            && matches!(self.layout, UartRegisterLayout::Stm32V2)
            && (0x30..0x34).contains(&offset)
        {
            let shift = (offset - 0x30) * 8;
            self.autocr = (self.autocr & !(0xFF << shift)) | ((value as u32) << shift);
        } else if let Some(cr1_base) = self.cr1_offset() {
            // Track CR1 byte-by-byte so TXEIE state is visible to tick().
            let byte_offset = offset.wrapping_sub(cr1_base);
            if byte_offset < 4 {
                let shift = byte_offset * 8;
                self.cr1 = (self.cr1 & !(0xFF << shift)) | ((value as u32) << shift);
            }
        }
        Ok(())
    }

    fn tick(&mut self) -> crate::PeripheralTickResult {
        if self.timed.is_some() {
            let now = self.timed_now();
            let irq = self.timed_service(now);
            let dma_signals = self.timed_dma_signals();
            return crate::PeripheralTickResult {
                irq,
                dma_signals: (!dma_signals.is_empty()).then_some(dma_signals),
                ..Default::default()
            };
        }
        let (irq, dma_signals) = self.advance_one_tick();
        let events = self.sci_b_service();
        crate::PeripheralTickResult {
            irq,
            dma_signals: (!dma_signals.is_empty()).then_some(dma_signals),
            explicit_irqs: (!events.is_empty()).then_some(events),
            ..Default::default()
        }
    }

    /// SCI_B with interrupt events: its explicit IRQs are ELC event numbers
    /// (RA), or interrupt vectors the bus pends as-is (RX).
    fn explicit_irqs_are_link_events(&self) -> bool {
        self.sci_b_irq.is_some() && !self.sci_irq_vectors
    }

    /// Phase 2B.3b (issue #192): the shared `Uart` is migrated to the event
    /// scheduler. With the feature on, the bus stops calling `tick()` every
    /// cycle; `take_scheduled_events` / `on_event` drive it instead. With the
    /// feature off this is ignored and `tick()` still runs.
    fn uses_scheduler(&self) -> bool {
        !self.legacy_walk_forced
    }

    /// Record whether a line was wired, so `has_active_work` can tell a
    /// level-triggered own-IRQ that someone observes from one that the machine
    /// will drop on the floor. See the field docs on `irq_wired`.
    fn attach_irq_line(&mut self, irq: Option<u32>) {
        self.irq_wired = irq.is_some();
    }

    /// Timed UARTs, PL011, STM32v2 USARTs, SAM USARTs, SiFive UARTs, FT9001
    /// USARTs and NPCX UARTs report their interrupt as a level. Other layouts
    /// keep their existing pulse semantics.
    fn irq_line_level(&self) -> Option<bool> {
        self.timed_level()
            .or_else(|| {
                matches!(self.layout, UartRegisterLayout::Pl011).then(|| self.pl011_irq_asserted())
            })
            .or_else(|| {
                matches!(self.layout, UartRegisterLayout::Stm32V2).then(|| self.irq_asserted())
            })
            .or_else(|| {
                matches!(self.layout, UartRegisterLayout::Sam).then(|| self.sam_irq_asserted())
            })
            .or_else(|| {
                matches!(self.layout, UartRegisterLayout::Sifive)
                    .then(|| self.sifive_irq_asserted())
            })
            .or_else(|| {
                matches!(self.layout, UartRegisterLayout::Ft9001)
                    .then(|| self.ft9001_irq_asserted())
            })
            .or_else(|| {
                matches!(self.layout, UartRegisterLayout::Npcx).then(|| self.npcx_irq_asserted())
            })
    }

    fn reads_can_deassert_irq(&self) -> bool {
        // STM32v2: an RDR read lowers RXNE/RXFT. The NVIC keeps a marked
        // level pend until the line is reported low, so the read must report
        // it; the wake chain no longer runs every cycle to do so.
        matches!(
            self.layout,
            UartRegisterLayout::Pl011
                | UartRegisterLayout::Ft9001
                | UartRegisterLayout::Npcx
                | UartRegisterLayout::Stm32V2
        )
    }

    fn on_node_reset(&mut self) {
        if matches!(self.layout, UartRegisterLayout::Pl011) {
            self.pl011_cr = 0;
            self.pl011_imsc = 0;
        }
        if matches!(self.layout, UartRegisterLayout::Sam) {
            self.sam_imr = 0;
        }
        if matches!(self.layout, UartRegisterLayout::Ft9001) {
            self.ft9001_regs = [0; 0x14];
        }
        if matches!(self.layout, UartRegisterLayout::Npcx) {
            self.npcx_fifo_ctl = [0, NPCX_UFRCTL_RESET];
            self.npcx_mode = 0;
        }
        if matches!(self.layout, UartRegisterLayout::Sifive) {
            self.sifive_txctrl = 0;
            self.sifive_rxctrl = 0;
            self.sifive_ie = 0;
        }
        if self.timed.is_some() {
            self.timed_reset();
        }
        if let Some(irq) = self.sci_b_irq.as_deref_mut() {
            irq.reset();
        }
    }

    fn attach_timed_uart_port(
        &mut self,
        port: crate::network::timed_uart::TimedUartPort,
    ) -> anyhow::Result<()> {
        self.attach_timed_port(port)
    }

    fn claim_timed_uart_wake(&self, now: u64) -> Option<u64> {
        if self.timed.is_some() {
            self.timed_claim_wake(now)
        } else {
            None
        }
    }

    fn unpublished_pad_edges_from(&self) -> Option<u64> {
        self.lines.as_ref().filter(|lines| lines.watched())?;
        let tx = (!self.wire_chars.is_empty()).then_some(self.wire_start);
        let rx = (!self.wire_rx_chars.is_empty()).then_some(self.wire_start_rx);
        tx.into_iter().chain(rx).min()
    }

    /// Opt in to interval-paced RX-stream service. See `on_event` and the
    /// field docs on `stream_clock`; without this the model keeps waking (and
    /// pacing) once per cycle.
    fn attach_cycle_clock(&mut self, clock: crate::CycleClock) {
        self.last_stream_cycle = clock.now();
        self.dev_cycle_mark = clock.now();
        self.stream_clock = Some(clock);
    }

    /// The core clock, which converts engine cycles to real device time for
    /// peers on their own baud and gives the baud-mismatch check its scale.
    fn attach_cpu_hz(&mut self, hz: u64) {
        self.cpu_hz = hz;
    }

    /// Join the machine's one bus trace, replacing the private handle this
    /// model was born with. See the `trace` field docs.
    fn attach_bus_trace(&mut self, name: &str, trace: &crate::bus::bus_trace::BusTrace) {
        self.trace = trace.clone();
        self.trace_name = name.to_string();
    }

    fn replaces_scheduled_wake(&self) -> bool {
        // A DMA request can preempt the slower narration flush on every
        // byte. Retire that stale generation immediately. SCI_B has an
        // independent edge timer, and timed transfers own their scheduling.
        self.sci_b_irq.is_none() && self.timed.is_none()
    }

    /// Hand the bus a single self-perpetuating WAKE event when the UART has
    /// active work and none is already in flight. Called after an MMIO write
    /// (TXEIE/TCIE arm, DMA trigger) and once at scheduler bootstrap (so an
    /// RX stream attached before firmware runs gets polled).
    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        if self.timed.is_some() {
            // The bus schedules this at `current_cycle + 1 + delay`.
            let now = self.timed_now();
            return self
                .timed_claim_wake(now)
                .map(|t| vec![(t.saturating_sub(now + 1), UART_WAKE_TOKEN)])
                .unwrap_or_default();
        }
        let mut wakes = Vec::new();
        if self.sci_b_irq.is_some() {
            let now = self.cycle_now();
            if let Some(irq) = self.sci_b_irq.as_deref_mut() {
                wakes.extend(irq.take_edge_wake(now));
            }
        }
        if self.has_active_work() {
            if self.scheduled && (self.rx_watch || (!self.chain_fast && self.fast_needed())) {
                // Work that must be seen on the next cycle arrived under a
                // slower chain (an idle watch, or a narration draining at the
                // tick interval): supersede it, so the IRQ is raised exactly
                // when the per-cycle chain always raised it.
                self.wake_gen = self.wake_gen.wrapping_add(1) & UART_WAKE_GEN_MASK;
                self.scheduled = false;
            }
            if !self.scheduled {
                self.scheduled = true;
                self.rx_watch = false;
                self.chain_fast = true;
                wakes.push((0, self.wake_token()));
            }
        } else if !self.scheduled && self.rx_watch_needed() {
            self.scheduled = true;
            self.rx_watch = true;
            self.chain_fast = false;
            wakes.push((self.rx_watch_cadence() - 1, self.wake_token()));
        }
        wakes
    }

    /// Fire one tick-equivalent of work and re-arm while there's still work.
    /// `raise_own_irq` mirrors the legacy `tick()` returning `irq: true` (the
    /// bus pends the UART's configured NVIC line); `dma_signals` route exactly
    /// as the legacy path; `reschedule_delay` keeps the level-triggered IRQ
    /// (and stream pacing) going at one event per tick until work drains.
    fn on_event(
        &mut self,
        event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        if sci_b_irq::SciBIrq::is_edge_token(event_token) && self.sci_b_irq.is_some() {
            // A TDRE/TEND edge wake: raise what is due, then re-arm the
            // same token for the next edge (or for this one, if the clock
            // has not reached it yet).
            let explicit_irqs = self.sci_b_service();
            let now = self.cycle_now();
            let reschedule_delay = self
                .sci_b_irq
                .as_deref_mut()
                .and_then(|irq| irq.on_edge_wake(event_token, now));
            return crate::sched::EventResult {
                explicit_irqs,
                reschedule_delay,
                ..Default::default()
            };
        }
        if self.timed.is_some() {
            let now = bus.current_cycle();
            self.timed_event_fired();
            let raise = self.timed_service(now);
            let next = self.timed_claim_wake(now);
            return crate::sched::EventResult {
                raise_own_irq: raise,
                dma_signals: self.timed_dma_signals(),
                reschedule_delay: next.map(|t| t - now),
                ..Default::default()
            };
        }
        if event_token != self.wake_token() {
            // A chain superseded by `take_scheduled_events`; its successor is
            // already in flight.
            return crate::sched::EventResult::default();
        }
        // Service cadence. An attached RX stream used to hold this UART at
        // `reschedule_delay: 1` for the whole run, which pinned
        // `plan_cpu_window` to a one-instruction quantum through the
        // next-event-deadline clamp — so EVERY lab with a GPS, an HC-05, a
        // modem, an IO-Link peer or a cross-chip UART link ran unbatched, for
        // a peer that emits at most one byte per tick-equivalent.
        //
        // Instead wake once per `peripheral_tick_interval` and replay that many
        // tick-equivalents (`advance_ticks`). Byte VALUES and ORDER are
        // identical to the per-cycle path; only the instant they become visible
        // in the RX buffer is quantised, by at most one interval — the same
        // bound every other scheduler-driven peripheral on a walk-deleted bus
        // already carries. A bus that needs cycle-exact delivery reports an
        // interval of 1 and gets the old cadence back verbatim.
        //
        // The widened cadence exists only under `event-scheduler`: without the
        // feature nothing drives `on_event`, so the featureless arm is the
        // legacy one-tick-per-wakeup path verbatim. `current_cycle` itself is
        // ungated (its default is 0) because `advance_cycle` composes it.
        #[cfg(feature = "event-scheduler")]
        let (interval, ticks) = {
            let interval = if self.stream_clock.is_some() {
                bus.peripheral_tick_interval().max(1)
            } else {
                // No clock attached (hand-built bus): keep the legacy cadence.
                1
            };
            let ticks = if interval > 1 && !self.attached_streams.is_empty() {
                let now = bus.current_cycle();
                let elapsed = now.saturating_sub(self.last_stream_cycle);
                self.last_stream_cycle = now;
                // Clamp: the first wakeup (and any wakeup delayed past its
                // deadline, e.g. across an idle fast-forward window) must not
                // turn into an unbounded poll loop. Bounded at one interval
                // because that is the cadence we re-arm at.
                elapsed.clamp(1, u64::from(interval)) as u32
            } else {
                1
            };
            (interval, ticks)
        };
        #[cfg(not(feature = "event-scheduler"))]
        let (interval, ticks) = {
            let _ = &bus;
            (1u32, 1u32)
        };

        let (irq, dma_signals) = self.advance_ticks(ticks);
        let working = self.has_active_work();
        let watching = !working && self.rx_watch_needed();
        let keep_going = working || watching;
        self.scheduled = keep_going;
        self.rx_watch = watching;
        // An assertable level IRQ or a DMA-TX request keeps the per-cycle
        // cadence (see `fast_needed`); a narration or stream drains at the
        // tick interval, and a pure idle RX watch at one character time.
        let delay = if watching {
            self.rx_watch_cadence()
        } else if self.fast_needed() {
            1
        } else {
            u64::from(interval.max(1))
        };
        self.chain_fast = delay == 1;
        let explicit_irqs = self.sci_b_service();
        crate::sched::EventResult {
            raise_own_irq: irq,
            dma_signals,
            explicit_irqs,
            reschedule_delay: keep_going.then_some(delay),
            ..Default::default()
        }
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        if let Some(byte) = self.timed_peek(offset) {
            return Some(byte);
        }
        if let Some(byte) = self.sifive_control_byte(offset) {
            return Some(byte);
        }
        if let Some(byte) = self.sam_imr_byte(offset) {
            return Some(byte);
        }
        if let Some(byte) = self.pl011_control_byte(offset) {
            return Some(byte);
        }
        if offset == SCI_SSR && self.sci_fifo_mode() {
            return Some(self.sci_ssr_fifo());
        }
        let status = self.status_offset();
        if self.status_window_contains(offset) {
            let rx_present = self.rx_buf.lock().map(|g| !g.is_empty()).unwrap_or(false);
            let word = self.status_word(rx_present);
            let shift = (offset - status).saturating_mul(8);
            if shift >= 32 {
                return Some(0);
            }
            return Some(((word >> shift) & 0xFF) as u8);
        }
        if offset == self.rx_offset() || (offset == SCI_FRDRL && self.sci_fifo_mode()) {
            // Peek without consuming
            if let Ok(guard) = self.rx_buf.lock() {
                return Some(*guard.front().unwrap_or(&0x00));
            }
            return Some(0x00);
        }
        if matches!(self.layout, UartRegisterLayout::Stm32F1) {
            if let Some(b) = self.f1_config_byte(offset) {
                return Some(b);
            }
        }
        if let Some(byte) = self.baud_register_byte(offset) {
            return Some(byte);
        }
        if let Some(byte) = self.sci_b_byte(offset) {
            return Some(byte);
        }
        if let Some(byte) = self.sci_fifo_byte(offset) {
            return Some(byte);
        }
        if offset == self.cr3_offset() {
            return Some(self.cr3 as u8);
        }
        if let Some(cr1_base) = self.cr1_offset() {
            let byte_offset = offset.wrapping_sub(cr1_base);
            if byte_offset < 4 {
                return Some(((self.cr1 >> (byte_offset * 8)) & 0xFF) as u8);
            }
        }
        Some(0)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn as_uart_stream_host(&mut self) -> Option<&mut dyn UartStreamHost> {
        Some(self)
    }

    /// The logs of the attached stream peers (a UART records none itself).
    fn logs(&self) -> Vec<crate::peripheral_log::PeripheralLog> {
        let mut out: Vec<_> = self
            .attached_streams
            .iter()
            .flat_map(|s| s.logs())
            .collect();
        if let Some(gate) = &self.rs485 {
            out.push(crate::peripheral_log::PeripheralLog::new(
                "rs485",
                gate.log_lines(self.cpu_hz),
            ));
        }
        out
    }

    /// UART's attachables are byte streams (GPS, modem), not addressed slaves,
    /// but they carry stimulus channels the same way.
    fn for_each_attached_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        for stream in self.attached_streams.iter_mut() {
            if let Some(si) = stream.as_sim_input_mut() {
                if f(si) {
                    return true;
                }
            }
        }
        false
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::{Uart, UartRegMap, UartRegisterLayout};
    use crate::Peripheral;
    use std::sync::{Arc, Mutex};

    #[test]
    fn sci_requests_are_link_events_on_ra_and_vectors_on_rx() {
        let ra = Uart::new_with_layout(UartRegisterLayout::Sci).set_sci_events(0x180, 0, 0);
        assert!(ra.explicit_irqs_are_link_events());
        let rx = Uart::new_with_layout(UartRegisterLayout::Sci).set_sci_vectors(227, 0, 0);
        assert!(rx.sci_b_irq.is_some());
        assert!(!rx.explicit_irqs_are_link_events());
        // Not an SCI layout: no requests, so nothing to route either way.
        let stm = Uart::new_with_layout(UartRegisterLayout::Stm32F1).set_sci_vectors(227, 0, 0);
        assert!(stm.sci_b_irq.is_none() && !stm.explicit_irqs_are_link_events());
    }

    #[test]
    fn test_word_write_preserves_timed_transmit_and_disable() {
        use crate::network::timed_uart::TimedUartNet;
        for (layout, brr, cr1, tx, status, enable) in [
            (UartRegisterLayout::Stm32F1, 8, 12, 4, 0, (1 << 13) | 8),
            (UartRegisterLayout::Stm32V2, 12, 0, 40, 28, 1 | 8),
        ] {
            let net = TimedUartNet::new();
            let (_, port, _) = net.add_link(
                ("a", "uart", 16_000_000),
                ("b", "uart", 16_000_000),
                0,
                0,
                7,
            );
            let mut uart = Uart::new_with_layout(layout);
            uart.attach_timed_port(port).unwrap();
            uart.write_u32(brr, 160).unwrap();
            uart.write_u32(cr1, enable).unwrap();
            uart.write_u32(tx, u32::from(b'A')).unwrap();
            assert_eq!(
                uart.read(status).unwrap() & 0xC0,
                0,
                "word TX must occupy timed TDR for {layout:?}"
            );
            uart.write_u32(cr1, 0).unwrap();
            assert_eq!(
                uart.read(status).unwrap() & 0xC0,
                0xC0,
                "disabling must reset timed TDR for {layout:?}"
            );
        }
    }

    /// TXE stays set while TXEIE is toggled, so the second enable is a new
    /// interrupt even when no service pass ran in between.
    #[test]
    fn timed_uart_re_enabled_interrupt_source_is_a_new_edge() {
        use crate::network::timed_uart::TimedUartNet;
        for (layout, cr1, ue) in [
            (UartRegisterLayout::Stm32F1, 12, 1 << 13),
            (UartRegisterLayout::Stm32V2, 0, 1),
        ] {
            let net = TimedUartNet::new();
            let (_, port, _) = net.add_link(
                ("a", "uart", 16_000_000),
                ("b", "uart", 16_000_000),
                0,
                0,
                7,
            );
            let mut uart = Uart::new_with_layout(layout);
            uart.attach_timed_port(port).unwrap();
            let (te, txeie) = (1 << 3, 1 << 7);
            uart.write_u32(cr1, ue | te | txeie).unwrap();
            assert!(uart.timed_service(1), "first enable, {layout:?}");
            assert!(!uart.timed_service(2), "held level is no edge, {layout:?}");
            uart.write_u32(cr1, ue | te).unwrap();
            uart.write_u32(cr1, ue | te | txeie).unwrap();
            assert!(uart.timed_service(3), "second enable, {layout:?}");
        }
    }

    #[test]
    fn test_word_write_preserves_nxp_ctrl_and_no_stm32_registers() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Lpuart);
        uart.write_u32(8, 1 << 23).unwrap();
        assert!(uart.tick().irq, "NXP CTRL TIE must enable IRQ");
        uart.write_u32(0, 0x1234).unwrap();
        assert_eq!(uart.cr1, 1 << 23, "NXP BAUD must not overwrite CTRL");
        uart.write_u32(0x2c, 5).unwrap();
        uart.write_u32(0x30, 0x1234).unwrap();
        assert_eq!(uart.read_u32(0x2c).unwrap(), 0);
        assert_eq!(uart.read_u32(0x30).unwrap(), 0);
    }

    #[test]
    fn test_nxp_lpuart_does_not_use_stm32_fifo_threshold_irq() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Lpuart);
        // NXP CTRL bit 29 is not STM32 FIFOEN; no NXP interrupt is enabled.
        uart.write(0x0b, 1 << 5).unwrap();
        uart.cr3 = 1 << 28;
        uart.rx_buffer().lock().unwrap().push_back(b'R');
        assert!(uart.take_scheduled_events().is_empty());
        assert!(!uart.tick().irq);
        assert_eq!(
            uart.status_word(true) & (1 << 26),
            0,
            "NXP STAT must not gain STM32 RXFT"
        );
    }

    #[test]
    fn test_uart_f1_transmit_offsets() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);

        // DR offset
        uart.write(0x04, b'A').unwrap();
        // Legacy alias for compatibility in existing fixtures
        uart.write(0x00, b'B').unwrap();

        let data = sink.lock().unwrap().clone();
        assert_eq!(data, vec![b'A', b'B']);
    }

    /// The F1 console gate is opt-in. With it installed, the sink takes a
    /// byte only when the pad flag is set and BRR is a real divisor.
    #[test]
    fn test_f1_console_af_and_baud_gate_sink() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);
        let af = Arc::new(AtomicBool::new(false));
        uart.set_tx_console_af(af.clone());

        uart.write(0x04, b'A').unwrap();
        assert!(sink.lock().unwrap().is_empty(), "no AF and no BRR");

        uart.write(0x08, 69).unwrap();
        uart.write(0x04, b'B').unwrap();
        assert!(sink.lock().unwrap().is_empty(), "BRR set, pad still GPIO");

        af.store(true, Ordering::Relaxed);
        uart.write(0x04, b'C').unwrap();
        assert_eq!(sink.lock().unwrap().clone(), vec![b'C']);

        uart.write(0x08, 0).unwrap();
        uart.write(0x04, b'D').unwrap();
        assert_eq!(
            sink.lock().unwrap().clone(),
            vec![b'C'],
            "AF set, divisor cleared"
        );
    }

    #[test]
    fn test_uart_v2_transmit_uses_tdr_only() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32V2);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);

        // A disabled transmitter accepts TDR writes without emitting a byte.
        uart.write(0x04, b'X').unwrap();
        // TDR writes before UE+TE are not captured as emitted bytes.
        uart.write(0x28, b'Y').unwrap();
        uart.write(0x00, 1 << 0).unwrap(); // UE without TE
        uart.write(0x28, b'Z').unwrap();
        uart.write(0x00, 1 << 3).unwrap(); // TE without UE
        uart.write(0x28, b'W').unwrap();
        assert!(
            sink.lock().unwrap().is_empty(),
            "UE and TE are both required"
        );
        uart.write(0x00, (1 << 0) | (1 << 3)).unwrap();
        uart.write(0x04, b'Q').unwrap(); // CR2 is not the v2 TDR
        uart.write(0x28, b'K').unwrap();
        assert_eq!(sink.lock().unwrap().clone(), vec![b'K']);
        assert_eq!(uart.read(0x1C).unwrap(), 0xC0); // ISR ready flags
    }

    /// Modern-USART ISR exposes TEACK (bit 21) / REACK (bit 22), but ONLY once
    /// the USART is enabled (CR1.UE) with TE/RE set — Zephyr's uart_stm32_init
    /// spins on TEACK after enabling, while firmware that samples ISR at reset
    /// (CONFIG read-back) must still see 0xC0. Word reads must serve the upper
    /// bytes too, since the driver reads ISR with a 32-bit load.
    #[test]
    fn test_uart_v2_teack_gated_on_enable() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32V2);
        // Reset: UART disabled → no TEACK/REACK.
        assert_eq!(uart.read_u32(0x1C).unwrap(), 0xC0);
        // CR1 (offset 0x00 on v2) = UE | TE | RE = 0xD.
        uart.write(0x00, 0x0D).unwrap();
        let isr = uart.read_u32(0x1C).unwrap();
        assert_ne!(isr & (1 << 21), 0, "TEACK set once UE+TE");
        assert_ne!(isr & (1 << 22), 0, "REACK set once UE+RE");
        assert_eq!(isr & 0xC0, 0xC0, "TXE/TC still present");
    }

    /// Modern-USART BRR (USARTDIV) lives at 0x0C and must read back what
    /// firmware wrote: Zephyr's uart_stm32_set_baudrate writes BRR then
    /// `__ASSERT(BRR >= 16)`. A model that dropped the write returned 0 and
    /// panicked the kernel before the console banner (silent boot hang).
    /// BRR is read-back-only here — it has no behavioural effect on the
    /// instruction-level TX path (byte timing is not simulated).
    #[test]
    fn test_uart_v2_brr_readback() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32V2);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);

        // Reset BRR reads 0; the driver's assert would fire here.
        assert_eq!(uart.read_u32(0x0C).unwrap(), 0);

        // 80 MHz PCLK1 / 115200 baud, oversampling 16 → USARTDIV = 694 (0x2B6).
        uart.write_u32(0x0C, 0x2B6).unwrap();
        assert_eq!(uart.read_u32(0x0C).unwrap(), 0x2B6, "BRR reads back");
        assert!(
            uart.read_u32(0x0C).unwrap() >= 16,
            "passes BRR >= 16 assert"
        );

        // Writing BRR must not transmit (TDR is 0x28).
        assert!(sink.lock().unwrap().is_empty(), "BRR write is not a TX");
        // Only the upper 16 bits are reserved; the divisor is 16-bit.
        uart.write_u32(0x0C, 0xFFFF_FFFF).unwrap();
        assert_eq!(uart.read_u32(0x0C).unwrap(), 0x0000_FFFF, "BRR is 16-bit");
    }

    #[test]
    fn test_uart_lpuart_transmit_uses_data_register() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Lpuart);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);

        // STAT (0x04) must report TDRE (bit 23) + TC (bit 22) ready: that is
        // 0xC0 in byte 2 of the word, i.e. read at offset 0x06.
        assert_eq!(uart.read(0x06).unwrap(), 0xC0, "STAT byte 2 = TDRE|TC");
        // A write to a wrong offset (STAT) must not transmit.
        uart.write(0x04, b'X').unwrap();
        // DATA register at 0x0C transmits.
        uart.write(0x0C, b'K').unwrap();

        assert_eq!(sink.lock().unwrap().clone(), vec![b'K']);
    }

    /// 16550 family (PC16550D): with LCR.DLAB set, offsets 0 and 1 (times the
    /// register stride) are the divisor latches DLL/DLM, so the baud divisor a
    /// driver programs never reaches THR; clearing DLAB restores THR. Zephyr's
    /// ns16550 driver does exactly this before its first byte (MPFS MMUART,
    /// `reg-shift = <2>`, divisor 81 = 'Q' at 150 MHz / 115200).
    #[test]
    fn uart16550_dlab_routes_divisor_writes_to_the_latches() {
        use super::UartRegisterLayout::{DwApbUart, Ns16550};
        for (layout, stride) in [(Ns16550, 1u64), (DwApbUart, 4)] {
            let mut uart = Uart::new_with_layout(layout);
            let sink = Arc::new(Mutex::new(Vec::new()));
            uart.set_sink(Some(sink.clone()), false);
            uart.write(3 * stride, 0x83).unwrap(); // LCR: DLAB | 8N1
            uart.write(0, 81).unwrap(); // DLL
            uart.write(stride, 0).unwrap(); // DLM
            assert_eq!(uart.read(0).unwrap(), 81, "{layout:?} DLL reads back");
            assert_eq!(uart.read(3 * stride).unwrap(), 0x83);
            uart.write(3 * stride, 0x03).unwrap(); // DLAB off
            uart.write(0, b'Z').unwrap();
            assert_eq!(sink.lock().unwrap().clone(), vec![b'Z'], "{layout:?}");
        }
    }

    /// Every vendor layout: a write to its TX data offset reaches the sink, and
    /// its status offset reports transmitter-ready at idle. Offsets are the
    /// datasheet values encoded in `regmap()`.
    #[test]
    fn test_vendor_layout_tx_and_status() {
        use super::UartRegisterLayout::*;
        // (layout, tx_offset, status_offset)
        let cases = [
            (Ns16550, 0x00u64, 0x05u64),
            (DwApbUart, 0x00, 0x14),
            (Pl011, 0x00, 0x18),
            (Cadence, 0x30, 0x2C),
            (Efm32, 0x34, 0x10),
            (Efr32, 0x34, 0x10),
            (Efr32s2, 0x38, 0x18),
            (Leuart, 0x28, 0x08),
            (Sci, 0x03, 0x04),
            (Gaisler, 0x00, 0x04),
            (Npcx, 0x00, 0x04),
            (Max32650, 0x1C, 0x08),
            (OpenTitan, 0x1C, 0x14),
            (Sam, 0x1C, 0x14),
            (Sercom, 0x28, 0x18),
            (Imx, 0x40, 0x94),
            (Sifive, 0x00, 0x00),
            (Litex, 0x00, 0x04),
            (Murax, 0x00, 0x04),
            (CoreUart, 0x00, 0x10),
            (KinetisUart, 0x07, 0x04),
            (Pulp, 0x34, 0x20),
            (Esci, 0x07, 0x08),
            (PicoUart, 0x04, 0x00),
        ];
        for (layout, tx, status) in cases {
            let mut uart = Uart::new_with_layout(layout);
            let sink = Arc::new(Mutex::new(Vec::new()));
            uart.set_sink(Some(sink.clone()), false);
            uart.write(tx, b'Q').unwrap();
            assert_eq!(
                sink.lock().unwrap().clone(),
                vec![b'Q'],
                "{layout:?}: write to tx offset {tx:#x} must reach the sink"
            );
            // The status register must read non-faulting and is consistent with
            // its idle word (a 32-bit read assembled from the byte path).
            let w = uart.read_u32(status).unwrap();
            assert_eq!(
                w,
                layout.regmap().status_idle,
                "{layout:?}: idle status at {status:#x}"
            );
        }
    }

    #[test]
    fn sam_usart_ier_idr_imr_drive_the_csr_level_irq() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Sam);
        assert_eq!(uart.read_u32(0x10).unwrap(), 0, "IMR resets disabled");
        assert_eq!(uart.irq_line_level(), Some(false));

        // CSR.TXRDY is already asserted by this model's idle status word.
        uart.write_u32(0x08, 1 << 1).unwrap(); // IER.TXRDY
        assert_eq!(uart.read_u32(0x10).unwrap(), 1 << 1);
        assert_eq!(uart.peek(0x10), Some(1 << 1));
        assert_eq!(uart.irq_line_level(), Some(true));

        uart.write_u32(0x0C, 1 << 1).unwrap(); // IDR.TXRDY
        assert_eq!(uart.read_u32(0x10).unwrap(), 0);
        assert_eq!(uart.irq_line_level(), Some(false));

        // RXRDY follows the live receive queue and drops when RHR is read.
        uart.rx_buffer().lock().unwrap().push_back(b'R');
        uart.write_u32(0x08, 1).unwrap(); // IER.RXRDY
        assert_eq!(uart.read_u32(0x10).unwrap(), 1);
        assert_eq!(uart.irq_line_level(), Some(true));
        assert_eq!(uart.read_u32(0x18).unwrap() & 0xFF, u32::from(b'R'));
        assert_eq!(uart.irq_line_level(), Some(false));
    }

    #[test]
    fn sifive_uart_watermark_status_drives_its_level_irq() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Sifive);
        assert_eq!(uart.read_u32(0x10).unwrap(), 0, "IE resets disabled");
        assert_eq!(uart.read_u32(0x14).unwrap(), 0, "TX is disabled at reset");
        assert_eq!(uart.irq_line_level(), Some(false));

        uart.write_u32(0x08, (1 << 16) | 1).unwrap(); // TXEN and TXCNT=1.
        assert_eq!(uart.read_u32(0x14).unwrap(), 1, "IP.TXWM follows TXCTRL");
        assert_eq!(uart.irq_line_level(), Some(false), "IE still masks TXWM");

        uart.write_u32(0x10, 1).unwrap(); // IE.TXWM
        assert_eq!(uart.read_u32(0x10).unwrap(), 1);
        assert_eq!(uart.irq_line_level(), Some(true));
        assert!(uart.tick().irq, "wired level is delivered on the next tick");

        uart.write_u32(0x10, 0).unwrap();
        assert_eq!(uart.irq_line_level(), Some(false));
        assert!(!uart.tick().irq, "disabling IE drops the UART source");
    }

    #[test]
    fn test_sci_classic_fifo_mode() {
        // FSP r_sci_uart (RA6M5 SCI0, 16-stage FIFO): FCR = FM | RFRST |
        // TFRST, wait until FCR reads back without the reset bits; Zephyr's
        // poll_out waits FDR.T <= 8 and writes FTDRL; poll_in reads FDR.R
        // and FRDRL.
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut u = Uart::new_with_layout(UartRegisterLayout::Sci);
        u.set_sink(Some(sink.clone()), false);
        // Non-FIFO mode: FTDRL is not a transmit register.
        u.write(0x0F, b'x').unwrap();
        assert!(sink.lock().unwrap().is_empty());
        u.rx_buffer().lock().unwrap().push_back(b'q');
        assert_eq!(u.read(0x16).unwrap(), 0, "FDR.R is 0 with FM = 0");
        u.write(0x14, 0x07).unwrap();
        u.write(0x15, 0xF8).unwrap();
        assert_eq!(u.read(0x14).unwrap(), 0x01, "RFRST/TFRST read 0");
        assert_eq!(u.read(0x15).unwrap(), 0xF8);
        assert!(u.rx_buffer().lock().unwrap().is_empty(), "RFRST");
        // TX drains at once: FDR.T stays 0.
        u.write(0x0F, b'o').unwrap();
        u.write(0x0F, b'k').unwrap();
        assert_eq!(sink.lock().unwrap().as_slice(), b"ok");
        assert_eq!(u.read(0x17).unwrap(), 0, "FDR.T");
        // RX: FDR.R counts the queue (capped at 16), FRDRL pops.
        for b in 0..20u8 {
            u.rx_buffer().lock().unwrap().push_back(b'a' + b);
        }
        assert_eq!(u.read(0x16).unwrap(), 16, "FDR.R");
        assert_eq!(u.peek(0x11), Some(b'a'));
        assert_eq!(u.read(0x11).unwrap(), b'a');
        assert_eq!(u.read(0x11).unwrap(), b'b');
        assert_eq!(u.read(0x10).unwrap(), 0, "FRDRH");
        // The non-FIFO TDR/RDR path still works.
        u.write(0x03, b'!').unwrap();
        assert_eq!(sink.lock().unwrap().as_slice(), b"ok!");
    }

    /// SCI_B (RA8M1, FSP `R_SCI_B0_Type`): TDR@0x04 transmits only while
    /// CCR0.TE is set, CESR mirrors TE/RE, CSR@0x48 reports TDRE|TEND and
    /// RDRF on RX data, control registers read back from their FSP reset.
    #[test]
    fn test_sci_b_tx_gate_status_and_readback() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut u = Uart::new_with_layout(UartRegisterLayout::SciB);
        u.set_sink(Some(sink.clone()), false);
        assert_eq!(u.read_u32(0x10).unwrap(), 0xFF00_FF04, "CCR2 reset");
        assert_eq!(u.read_u32(0x24).unwrap(), 0x1F1F_0000, "FCR reset");
        assert_eq!(u.read_u32(0x48).unwrap(), 0x6000_0000, "CSR TDRE|TEND");
        // TE off: the byte is dropped.
        u.write_u32(0x04, b'x' as u32).unwrap();
        assert!(sink.lock().unwrap().is_empty());
        // CCR2 BRR = 25, CCR3 8-bit LSB-first, then TE|RE.
        u.write_u32(0x10, 25 << 8).unwrap();
        u.write_u32(0x14, (2 << 8) | (1 << 12)).unwrap();
        u.write_u32(0x08, (1 << 4) | 1).unwrap();
        assert_eq!(u.read_u32(0x10).unwrap(), 25 << 8);
        assert_eq!(u.read_u32(0x14).unwrap(), 0x1200);
        assert_eq!(u.read_u32(0x1C).unwrap(), 0x11, "CESR TIST|RIST");
        // CESR is read-only.
        u.write_u32(0x1C, 0).unwrap();
        assert_eq!(u.read_u32(0x1C).unwrap(), 0x11);
        u.write_u32(0x04, b'o' as u32).unwrap();
        u.write_u32(0x04, b'k' as u32).unwrap();
        assert_eq!(sink.lock().unwrap().as_slice(), b"ok");
        // CFCLR (write-only) stores nothing.
        u.write_u32(0x68, 0x9D07_0010).unwrap();
        assert_eq!(u.read_u32(0x68).unwrap(), 0);
        // RX: RDRF in CSR, RDR pops the byte.
        u.rx_buffer().lock().unwrap().push_back(b'r');
        assert_eq!(u.read_u32(0x48).unwrap() >> 31, 1, "RDRF");
        assert_eq!(u.read(0x00).unwrap(), b'r');
        assert_eq!(u.read_u32(0x48).unwrap() >> 31, 0);
        // FCR: TFRST/RFRST are write-only; RFRST empties the RX queue.
        u.rx_buffer().lock().unwrap().push_back(b'z');
        u.write_u32(0x24, 0x1F1F_0000 | (1 << 23) | (1 << 15))
            .unwrap();
        assert_eq!(u.read_u32(0x24).unwrap(), 0x1F1F_0000);
        assert!(u.rx_buffer().lock().unwrap().is_empty());
        // TE off again: TIST drops and TX is gated.
        u.write_u32(0x08, 1).unwrap();
        assert_eq!(u.read_u32(0x1C).unwrap(), 0x01);
        u.write_u32(0x04, b'!' as u32).unwrap();
        assert_eq!(sink.lock().unwrap().as_slice(), b"ok");
    }

    #[test]
    fn test_sci_b_profile_names() {
        for name in ["sci_b", "renesas_sci_b", "ra8_sci"] {
            assert_eq!(
                name.parse::<UartRegisterLayout>().unwrap(),
                UartRegisterLayout::SciB
            );
        }
        assert_eq!(
            "sci".parse::<UartRegisterLayout>().unwrap(),
            UartRegisterLayout::Sci
        );
    }

    #[test]
    fn scifa_matches_the_renode_rzg_register_block() {
        // Renode `RenesasRZG_SCIFA`: FTDR@0x06, FSR@0x08 resets to 0x60,
        // FRDR@0x0A, SCR.TE (0x04 bit 5) gates TX, BRR locks while TE|RE.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Scifa);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);
        assert_eq!(
            "renesas_scifa".parse::<UartRegisterLayout>().unwrap(),
            UartRegisterLayout::Scifa
        );
        assert_eq!(uart.read_u16(0x08).unwrap(), 0x60, "TDFE|TEND idle");
        assert_eq!(uart.read(0x02).unwrap(), 0xFF, "BRR reset");
        assert_eq!(uart.read_u16(0x16).unwrap(), 0x1F1F, "FTCR reset");

        uart.write(0x06, b'x').unwrap();
        assert!(sink.lock().unwrap().is_empty(), "TE clear drops TX");

        uart.write_u16(0x00, 0xFFFF).unwrap();
        uart.write(0x02, 0x1A).unwrap();
        uart.write_u16(0x0C, 0xFFFF).unwrap();
        assert_eq!(uart.read_u16(0x00).unwrap(), 0x00FB, "SMR readable bits");
        assert_eq!(uart.read(0x02).unwrap(), 0x1A, "BRR reads back");
        assert_eq!(uart.read_u16(0x0C).unwrap(), 0x07F9, "RFRST/TFRST read 0");

        uart.write_u16(0x04, 0x0030).unwrap();
        assert_eq!(uart.read_u16(0x04).unwrap(), 0x0030, "SCR keeps TE|RE");
        uart.write(0x02, 0x55).unwrap();
        assert_eq!(uart.read(0x02).unwrap(), 0x1A, "BRR locked while TE|RE");
        uart.write(0x06, b'Q').unwrap();
        assert_eq!(sink.lock().unwrap().clone(), vec![b'Q']);
        assert_eq!(uart.read_u16(0x08).unwrap(), 0x60, "TX leaves at once");

        uart.rx_buffer().lock().unwrap().extend([b'A', b'B']);
        assert_eq!(uart.read_u16(0x08).unwrap(), 0x63, "RDF|DR on RX");
        assert_eq!(uart.read_u16(0x0E).unwrap(), 2, "FDR.R counts RX");
        assert_eq!(uart.read(0x0A).unwrap(), b'A');
        uart.write_u16(0x0C, 0x0002).unwrap(); // FCR.RFRST
        assert_eq!(uart.read_u16(0x08).unwrap(), 0x60, "RFRST emptied RX");
        assert_eq!(uart.read_u16(0x0E).unwrap(), 0);
    }

    /// YAML `profile: custom`: TX at a declared data-register offset reaches
    /// the UART capture sink; optional enable_mask gates TX until set.
    /// Offsets are synthetic (0x10/0x14/0x18) — not a vendor fingerprint.
    #[test]
    fn test_custom_layout_tx_offset_and_enable_gate() {
        let map = UartRegMap {
            status: 0x10,
            tx: 0x14,
            rx: 0x18,
            cr3: 0xFFFF_FFFF,
            cr1: None,
            txeie_mask: 0,
            tcie_mask: 0,
            status_width: 4,
            status_idle: 0x30,
            rx_present_set: 1 << 6,
            rx_present_clear: 0,
        };
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Custom)
            .with_custom_map(map)
            .with_enable_gate(0x00, 1);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);

        uart.write_u32(0x14, u32::from(b'X')).unwrap();
        assert!(
            sink.lock().unwrap().is_empty(),
            "TX must not capture while enable gate is closed"
        );

        uart.write_u32(0x00, 1).unwrap();
        uart.write_u32(0x14, u32::from(b'O')).unwrap();
        uart.write_u32(0x14, u32::from(b'K')).unwrap();
        assert_eq!(
            sink.lock().unwrap().clone(),
            b"OK".to_vec(),
            "word write to custom tx_offset must capture the low byte only"
        );
        assert_eq!(uart.read_u32(0x10).unwrap(), 0x30, "custom status_idle");
        uart.write(0x10, b'Z').unwrap();
        assert_eq!(sink.lock().unwrap().clone(), b"OK".to_vec());
    }

    /// Custom map with no enable gate: bare TX writes always capture.
    #[test]
    fn test_custom_layout_ungated_tx() {
        let map = UartRegMap {
            status: 0x100,
            tx: 0x104,
            rx: 0x108,
            cr3: 0xFFFF_FFFF,
            cr1: None,
            txeie_mask: 0,
            tcie_mask: 0,
            status_width: 4,
            status_idle: 0x01,
            rx_present_set: 0,
            rx_present_clear: 0,
        };
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Custom).with_custom_map(map);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);
        for b in b"hi" {
            uart.write_u32(0x104, u32::from(*b)).unwrap();
        }
        assert_eq!(sink.lock().unwrap().clone(), b"hi".to_vec());
    }

    /// Hostile status_width must not panic on status reads (saturating window).
    #[test]
    fn test_custom_layout_hostile_status_width_no_panic() {
        let map = UartRegMap {
            status: u64::MAX - 2,
            tx: 0x14,
            rx: 0x18,
            cr3: 0xFFFF_FFFF,
            cr1: None,
            txeie_mask: 0,
            tcie_mask: 0,
            status_width: u64::MAX,
            status_idle: 0xAB,
            rx_present_set: 0,
            rx_present_clear: 0,
        };
        let uart = Uart::new_with_layout(UartRegisterLayout::Custom).with_custom_map(map);
        // Window saturates to end==u64::MAX; offset near status still reads.
        assert_eq!(uart.read(u64::MAX - 2).unwrap(), 0xAB);
        assert_eq!(uart.peek(u64::MAX - 2), Some(0xAB));
    }

    /// Series-2 USART (EFR32MG26 and the whole xG2 family): the register block
    /// shifted vs Series 1, so the Series-1 TXDATA offset (0x34) must NOT
    /// transmit, STATUS lives at 0x18 and resets to TXBL|TXIDLE (0x2040) — the
    /// value a polling driver spins on before its first byte — and RXDATAV /
    /// RXDATA moved with it (bit 7 / 0x24, same bit as Series 1).
    #[test]
    fn test_uart_efr32s2_transmit_and_status() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Efr32s2);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);

        assert_eq!(uart.read_u32(0x18).unwrap(), 0x2040, "STATUS reset");
        // Series-1 TXDATA offset: on Series 2 that is TXDATAX, which this
        // model does not treat as the byte-TX register.
        uart.write(0x34, b'X').unwrap();
        assert!(
            sink.lock().unwrap().is_empty(),
            "the Series-1 TX offset must not transmit on a Series-2 map"
        );
        // Series-2 TXDATAX @ 0x38 and TXDATA @ 0x3C both transmit bits 7:0.
        uart.write(0x38, b'K').unwrap();
        uart.write_u32(0x3C, u32::from(b'L')).unwrap();
        assert_eq!(sink.lock().unwrap().clone(), vec![b'K', b'L']);
        // RXDATAV (STATUS bit 7) sets while a byte is pending; RXDATA @ 0x24
        // pops it and the flag clears.
        uart.rx_buffer().lock().unwrap().push_back(b'Z');
        assert_eq!(uart.read_u32(0x18).unwrap() & (1 << 7), 1 << 7);
        assert_eq!(uart.read(0x24).unwrap(), b'Z');
        assert_eq!(uart.read_u32(0x18).unwrap() & (1 << 7), 0);
    }

    /// efr32mg24_usart.h: EN/CTRL/FRAME/CLKDIV read back masked, FRAME
    /// resets to 0x1005, and CMD drives STATUS.RXENS/TXENS (bits 0/1).
    #[test]
    fn test_uart_efr32s2_config_readback_and_enable_status() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Efr32s2);
        assert_eq!(uart.read_u32(0x0C).unwrap(), 0x1005, "FRAME reset");
        uart.write_u32(0x04, 0xFFFF_FFFF).unwrap();
        uart.write_u32(0x08, 0xFFFF_FFFF).unwrap();
        uart.write_u32(0x0C, 0xFFFF_FFFF).unwrap();
        uart.write_u32(0x1C, 0xFFFF_FFFF).unwrap();
        assert_eq!(uart.read_u32(0x04).unwrap(), 0x0000_0001, "EN mask");
        assert_eq!(uart.read_u32(0x08).unwrap(), 0xF3FF_FF7F, "CTRL mask");
        assert_eq!(uart.read_u32(0x0C).unwrap(), 0x0000_330F, "FRAME mask");
        assert_eq!(uart.read_u32(0x1C).unwrap(), 0x807F_FFF8, "CLKDIV mask");

        assert_eq!(uart.read_u32(0x18).unwrap() & 0b11, 0, "both disabled");
        uart.write_u32(0x14, 1 << 2).unwrap(); // TXEN
        assert_eq!(uart.read_u32(0x18).unwrap() & 0b11, 0b10);
        uart.write_u32(0x14, 1 << 0).unwrap(); // RXEN
        assert_eq!(uart.read_u32(0x18).unwrap() & 0b11, 0b11);
        uart.write_u32(0x14, (1 << 2) | (1 << 3)).unwrap(); // TXEN|TXDIS
        assert_eq!(uart.read_u32(0x18).unwrap() & 0b11, 0b01, "disable wins");
        assert_eq!(uart.read_u32(0x14).unwrap(), 0, "CMD is write-only");
        assert_eq!(uart.read_u32(0x18).unwrap() & 0x2040, 0x2040, "TXBL|TXIDLE");
    }

    /// CTRL.LOOPBK with the receiver enabled returns each transmitted
    /// character through RXDATA; without RXEN, or without LOOPBK, RX stays
    /// empty. CMD.CLEARRX (bit 11, second byte lane) empties RX.
    #[test]
    fn test_uart_efr32s2_loopback_and_clearrx() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Efr32s2);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);

        uart.write_u32(0x08, 1 << 1).unwrap(); // LOOPBK, receiver disabled
        uart.write_u32(0x3C, u32::from(b'a')).unwrap();
        assert_eq!(uart.read_u32(0x18).unwrap() & (1 << 7), 0);

        uart.write_u32(0x14, 1 << 0).unwrap(); // RXEN
        uart.write_u32(0x3C, u32::from(b'b')).unwrap();
        assert_eq!(uart.read_u32(0x18).unwrap() & (1 << 7), 1 << 7, "RXDATAV");
        assert_eq!(uart.read_u32(0x24).unwrap() & 0xFF, u32::from(b'b'));
        assert_eq!(uart.read_u32(0x18).unwrap() & (1 << 7), 0);

        uart.write_u32(0x38, u32::from(b'c')).unwrap();
        uart.write_u32(0x14, 1 << 11).unwrap(); // CLEARRX
        assert_eq!(uart.read_u32(0x18).unwrap() & (1 << 7), 0, "CLEARRX");

        uart.write_u32(0x08, 0).unwrap(); // LOOPBK off
        uart.write_u32(0x3C, u32::from(b'd')).unwrap();
        assert_eq!(uart.read_u32(0x18).unwrap() & (1 << 7), 0);
        assert_eq!(sink.lock().unwrap().clone(), b"abcd".to_vec(), "TX pin");
    }

    /// Empty-flag families (PL011 FR.RXFE, Cadence SR.RxEMPTY, OpenTitan
    /// STATUS.RXEMPTY) must show "RX empty" at idle and clear that bit when a
    /// byte arrives — the inverse of the STM32 "set RXNE" convention.
    #[test]
    fn test_vendor_empty_flag_rx_semantics() {
        use super::UartRegisterLayout::*;
        // (layout, status_offset, rx_empty_bit)
        for (layout, status, empty_bit) in [
            (Pl011, 0x18u64, 4u32),
            (Cadence, 0x2C, 1),
            (OpenTitan, 0x14, 5),
        ] {
            let mut uart = Uart::new_with_layout(layout);
            uart.set_sink(None, false);
            // Idle: empty bit set.
            assert_ne!(
                uart.read_u32(status).unwrap() & (1 << empty_bit),
                0,
                "{layout:?}: RX-empty must be set at idle"
            );
            // A pending RX byte clears the empty bit.
            uart.rx_buffer().lock().unwrap().push_back(b'Z');
            assert_eq!(
                uart.read_u32(status).unwrap() & (1 << empty_bit),
                0,
                "{layout:?}: RX-empty must clear when data is present"
            );
        }
    }

    #[test]
    fn test_uart_lpuart_tie_and_tcie_raise_irq() {
        // CTRL (0x08): TIE = bit 23, TCIE = bit 22. Either pends the LPUART IRQ.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Lpuart);
        uart.write_u32(0x08, 1 << 23).unwrap(); // TIE
        assert!(uart.tick().irq, "TIE must pend");

        let mut uart = Uart::new_with_layout(UartRegisterLayout::Lpuart);
        uart.write_u32(0x08, 1 << 22).unwrap(); // TCIE
        assert!(uart.tick().irq, "TCIE must pend");

        // TE alone (bit 19, transmitter enable — not an interrupt) must not pend.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Lpuart);
        uart.write_u32(0x08, 1 << 19).unwrap();
        assert!(!uart.tick().irq, "TE alone must not pend");
    }

    #[test]
    fn ft9001_usart_matches_the_renode_register_block() {
        // Renode `FT9001_USART`: DRL@0x06, FSR@0x11, CR2.TE (0x02 bit 3)
        // gates TX, FCR2.RXFCLR (0x13 bit 0) empties the RX FIFO.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Ft9001);
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);
        assert_eq!(uart.read(0x11).unwrap(), 0x45, "REMPTY|TEMPTY|FTC idle");

        uart.write(0x06, b'x').unwrap();
        assert!(sink.lock().unwrap().is_empty(), "TE clear drops TX");

        uart.write(0x02, 0xFF).unwrap();
        uart.write(0x03, 0xFF).unwrap();
        uart.write(0x00, 0x5A).unwrap();
        uart.write(0x13, 0xFF).unwrap();
        assert_eq!(uart.read(0x02).unwrap(), 0x0C, "CR2 keeps RE|TE");
        assert_eq!(uart.read(0x03).unwrap(), 0x23, "CR1 keeps PT|PE|M");
        assert_eq!(uart.read(0x00).unwrap(), 0x5A, "BDL reads back");
        assert_eq!(uart.read(0x13).unwrap(), 0xBE, "RXFCLR is write-only");
        uart.write(0x06, b'Q').unwrap();
        assert_eq!(sink.lock().unwrap().clone(), vec![b'Q']);

        uart.rx_buffer().lock().unwrap().extend([b'A', b'B']);
        assert_eq!(uart.read(0x11).unwrap(), 0x64, "RFTS set, REMPTY clear");
        assert_eq!(uart.read(0x06).unwrap(), b'A');
        uart.write(0x13, 0x01).unwrap();
        assert_eq!(uart.read(0x11).unwrap(), 0x45, "RXFCLR emptied the FIFO");
        assert_eq!(uart.read(0x06).unwrap(), 0, "empty DRL reads 0");
    }

    #[test]
    fn ft9001_usart_irq_is_txfie_or_rxfie_with_data() {
        // Renode `FT9001_USART.UpdateInterrupts`: IRQ = TXFIE || (RXFIE &&
        // RX FIFO non-empty), as a level; reading DRL can drop it.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Ft9001);
        assert_eq!(uart.irq_line_level(), Some(false));
        assert!(uart.reads_can_deassert_irq());

        uart.write(0x13, 0x80).unwrap(); // TXFIE
        assert_eq!(uart.irq_line_level(), Some(true), "TXFIE alone asserts");
        uart.write(0x13, 0x00).unwrap();
        assert_eq!(uart.irq_line_level(), Some(false));

        uart.write(0x13, 0x20).unwrap(); // RXFIE, FIFO empty
        assert_eq!(uart.irq_line_level(), Some(false), "RXFIE needs a byte");
        uart.rx_buffer().lock().unwrap().extend([b'Q']);
        assert_eq!(uart.irq_line_level(), Some(true), "RXFIE + byte asserts");
        assert_eq!(uart.read(0x06).unwrap(), b'Q');
        assert_eq!(uart.irq_line_level(), Some(false), "DRL read drains it");

        uart.write(0x13, 0x80).unwrap();
        uart.on_node_reset();
        assert_eq!(uart.read(0x13).unwrap(), 0, "reset clears FCR2");
        assert_eq!(uart.irq_line_level(), Some(false));
    }

    #[test]
    fn npcx_uart_fifo_registers_and_level_irq() {
        // Renode `NPCX_UART`: UFTSTS/UFRSTS status, UFTCTL/UFRCTL enables,
        // IRQ = TEMPTY_EN || NXMIP_EN || (RNEMPTY_EN && RX) ||
        // (RFULL_LVL_EN && count >= RFULL_LVL_SEL), as a level.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Npcx);
        assert_eq!(uart.irq_line_level(), Some(false));
        assert!(uart.reads_can_deassert_irq());
        assert_eq!(uart.read(0x20).unwrap(), 0xD0, "NXMIP | TFIFO_EMPTY | 16");
        assert_eq!(uart.read(0x22).unwrap(), 0x00, "RX empty");
        assert_eq!(uart.read(0x26).unwrap(), 0x01, "RFULL_LVL_SEL resets to 1");

        uart.write(0x24, 0x40).unwrap(); // TEMPTY_EN
        assert_eq!(uart.read(0x24).unwrap(), 0x40);
        assert_eq!(uart.irq_line_level(), Some(true), "TEMPTY_EN alone");
        uart.write(0x24, 0x80).unwrap(); // NXMIP_EN
        assert_eq!(uart.irq_line_level(), Some(true), "NXMIP_EN alone");
        uart.write(0x24, 0x00).unwrap();
        assert_eq!(uart.irq_line_level(), Some(false));

        uart.write(0x26, 0x41).unwrap(); // RNEMPTY_EN, SEL 1
        assert_eq!(
            uart.irq_line_level(),
            Some(false),
            "RNEMPTY_EN needs a byte"
        );
        uart.rx_buffer().lock().unwrap().extend([b'x', b'y']);
        assert_eq!(uart.read(0x22).unwrap(), 0x62, "NEMPTY | FULL_LVL | 2");
        assert_eq!(uart.irq_line_level(), Some(true));
        assert_eq!(uart.read(0x02).unwrap(), b'x');
        assert_eq!(uart.irq_line_level(), Some(true), "one byte left");
        assert_eq!(uart.read(0x02).unwrap(), b'y');
        assert_eq!(uart.irq_line_level(), Some(false), "URBUF read drains it");

        uart.write(0x26, 0x23).unwrap(); // RFULL_LVL_EN, SEL 3
        uart.rx_buffer().lock().unwrap().extend([1, 2]);
        assert_eq!(uart.read(0x22).unwrap(), 0x42, "below the level");
        assert_eq!(uart.irq_line_level(), Some(false));
        uart.rx_buffer().lock().unwrap().extend([3]);
        assert_eq!(uart.irq_line_level(), Some(true), "count reached SEL");

        uart.write(0x24, 0xC0).unwrap();
        uart.on_node_reset();
        assert_eq!(uart.read(0x24).unwrap(), 0);
        assert_eq!(uart.read(0x26).unwrap(), 0x01);
        // UICTRL polled status is unchanged.
        assert_eq!(uart.read(0x04).unwrap() & 0x03, 0x03, "TBE | RBF");
    }

    #[test]
    fn test_kinetis_uart_c2_interrupt_enables() {
        // K6x UART C2 (0x03, byte register): TIE = bit 7, TCIE = bit 6,
        // RIE = bit 5 (K64P144M120SF5RM §52.3.4). TE/RE (bits 3/2) are not
        // interrupt enables.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::KinetisUart);
        uart.write(0x03, 0x0C).unwrap(); // TE | RE
        assert!(!uart.tick().irq, "TE|RE alone must not pend");
        assert_eq!(uart.read(0x03).unwrap(), 0x0C, "C2 reads back");

        uart.write(0x03, 0x0C | 0x80).unwrap(); // + TIE, TDRE is always set
        assert!(uart.tick().irq, "TIE must pend on TDRE");

        let mut uart = Uart::new_with_layout(UartRegisterLayout::KinetisUart);
        uart.write(0x03, 0x0C | 0x40).unwrap(); // + TCIE
        assert!(uart.tick().irq, "TCIE must pend on TC");

        // RIE pends only while RDRF is set, and stops once D is drained —
        // what Zephyr's uart_irq_is_pending() test checks.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::KinetisUart);
        uart.write(0x03, 0x0C | 0x20).unwrap(); // + RIE
        assert!(!uart.tick().irq, "RIE with an empty receiver must not pend");
        uart.rx_buffer().lock().unwrap().push_back(b'Q');
        assert_eq!(uart.read(0x04).unwrap() & 0x20, 0x20, "S1.RDRF set");
        assert!(uart.tick().irq, "RIE must pend on RDRF");
        assert_eq!(uart.read(0x07).unwrap(), b'Q');
        assert_eq!(
            uart.read(0x04).unwrap() & 0x20,
            0,
            "RDRF clears once drained"
        );
        assert!(!uart.tick().irq, "drained receiver must stop pending");
    }

    #[test]
    fn test_uart_lpuart_rx_sets_rdrf_and_reads_data() {
        let uart = Uart::new_with_layout(UartRegisterLayout::Lpuart);
        uart.rx_buffer().lock().unwrap().push_back(b'Z');
        // RDRF (STAT bit 21) sits at byte 2 bit 5 → read 0x06 has bit 5 set.
        assert_eq!(uart.read(0x06).unwrap(), 0xC0 | (1 << 5));
        // DATA read at 0x0C pops the byte.
        assert_eq!(uart.read(0x0C).unwrap(), b'Z');
        assert_eq!(uart.read(0x06).unwrap(), 0xC0, "RDRF clears once drained");
    }

    /// Scripted RX bytes arriving before firmware setup remain on the wire
    /// until both STM32 receiver-enable bits are set. This is the semantic the
    /// test-script `uart_injections` field depends on: an `at_start` injection
    /// precedes the first instruction, but must not become visible in DR/SR
    /// until UE and RE are enabled.
    #[test]
    fn stm32f1_rx_bytes_wait_for_ue_and_re() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        assert_eq!(uart.inject_rx_bytes(b"RS").unwrap(), 2);
        uart.advance_ticks(1);
        assert_eq!(uart.read(0x00).unwrap() & (1 << 5), 0, "disabled UE/RE");
        assert!(uart.rx_buffer().lock().unwrap().is_empty());

        // UE without RE still leaves the bytes on the wire.
        uart.write(0x0C, 1 << 3).unwrap(); // TE
        uart.write(0x0D, 1 << 5).unwrap(); // UE (CR1 bit 13)
        uart.advance_ticks(1);
        assert_eq!(uart.read(0x00).unwrap() & (1 << 5), 0, "RE is clear");

        // RE without UE also leaves the bytes on the wire.
        uart.write(0x0C, (1 << 2) | (1 << 3)).unwrap(); // RE|TE
        uart.write(0x0D, 0).unwrap(); // UE clear
        uart.advance_ticks(1);
        assert_eq!(uart.read(0x00).unwrap() & (1 << 5), 0, "UE is clear");

        // Once both enables are present, the queued bytes reach DR in order.
        uart.write(0x0D, 1 << 5).unwrap();
        uart.advance_ticks(1);
        assert_eq!(uart.read(0x00).unwrap() & (1 << 5), 1 << 5);
        assert_eq!(uart.read(0x04).unwrap(), b'R');
        assert_eq!(uart.read(0x00).unwrap() & (1 << 5), 1 << 5);
        assert_eq!(uart.read(0x04).unwrap(), b'S');
        assert_eq!(
            uart.read(0x00).unwrap() & (1 << 5),
            0,
            "RXNE clears once the queue drains"
        );
    }

    #[test]
    fn test_uart_tick_raises_irq_for_tcie() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);

        // CR1 bit 6 = TCIE for STM32F1.
        uart.write(0x0C, 1 << 6).unwrap();

        assert!(uart.tick().irq);
    }

    // ── Phase 2B.3b: event-scheduler path ────────────────────────────────
    // These exercise the same `advance_one_tick` core as `tick()` but via the
    // scheduler hooks. The hooks aren't feature-gated (only the Machine/bus
    // *callers* are), so they run in both build configs.

    #[test]
    fn event_path_arms_and_raises_own_irq_for_tcie() {
        use crate::bus::SystemBus;
        use crate::sched::EventScheduler;

        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        uart.write(0x0C, 1 << 6).unwrap(); // TCIE → active work

        // Arms exactly one WAKE; a second take is a no-op (already scheduled).
        assert_eq!(
            uart.take_scheduled_events(),
            vec![(0, super::UART_WAKE_TOKEN)]
        );
        assert!(uart.take_scheduled_events().is_empty());

        // on_event raises the UART's *own* IRQ and re-arms while TCIE is set.
        let mut sched = EventScheduler::new();
        let mut bus = SystemBus::empty();
        let r = uart.on_event(super::UART_WAKE_TOKEN, &mut sched, &mut bus);
        assert!(r.raise_own_irq, "event path must request the own-IRQ pend");
        assert_eq!(r.reschedule_delay, Some(1), "re-arm while interrupt is set");
    }

    /// STM32duino's `Serial.begin()` leaves RXNEIE set for the whole run. With
    /// an empty receive queue that enable has nothing to answer, so the UART
    /// keeps only a watch at one character time, not a wake every cycle (which
    /// held every such sketch to one-instruction CPU windows). A byte that
    /// arrives supersedes the watch with an immediate wake, so its interrupt
    /// timing is unchanged; the superseded watch fires stale and does nothing.
    #[test]
    fn idle_rxneie_watches_at_character_time_and_wakes_at_once_for_a_byte() {
        use crate::bus::SystemBus;
        use crate::sched::EventScheduler;

        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        uart.write_u32(0x08, 625).unwrap(); // BRR: 72 MHz / 115200
        uart.write_u32(0x0C, (1 << 13) | (1 << 5) | (1 << 2))
            .unwrap(); // UE|RXNEIE|RE
        let char_cycles = 625 * 10;

        // The bus fires a wake at now + 1 + delay: one character time out.
        assert_eq!(
            uart.take_scheduled_events(),
            vec![(char_cycles - 1, super::UART_WAKE_TOKEN)]
        );
        assert!(uart.take_scheduled_events().is_empty(), "already armed");

        let mut sched = EventScheduler::new();
        let mut bus = SystemBus::empty();
        // Nothing arrived: no IRQ, and the watch re-arms at the same cadence.
        let r = uart.on_event(super::UART_WAKE_TOKEN, &mut sched, &mut bus);
        assert!(!r.raise_own_irq);
        assert_eq!(r.reschedule_delay, Some(char_cycles));

        // A byte delivered through the re-harvesting path wakes next cycle.
        uart.rx_buffer().lock().unwrap().push_back(b'A');
        let wake = uart.take_scheduled_events();
        assert_eq!(wake.len(), 1);
        assert_eq!(wake[0].0, 0, "the received byte is serviced at once");
        let fresh = wake[0].1;
        assert_ne!(fresh, super::UART_WAKE_TOKEN, "a new chain generation");

        // The superseded watch is inert; the new chain raises RXNE's IRQ and
        // keeps the per-cycle cadence while the byte waits.
        let stale = uart.on_event(super::UART_WAKE_TOKEN, &mut sched, &mut bus);
        assert!(!stale.raise_own_irq);
        assert_eq!(stale.reschedule_delay, None);
        let r = uart.on_event(fresh, &mut sched, &mut bus);
        assert!(r.raise_own_irq);
        assert_eq!(r.reschedule_delay, Some(1));

        // Once the firmware reads DR the queue is empty: back to the watch.
        assert_eq!(uart.read(0x04).unwrap(), b'A');
        let r = uart.on_event(fresh, &mut sched, &mut bus);
        assert!(!r.raise_own_irq);
        assert_eq!(r.reschedule_delay, Some(char_cycles));
    }

    /// An STM32 LPUART divisor is 256 × f_ck / baud in a 20-bit BRR, so one
    /// bit lasts BRR / 256 clocks. Reading it as a USART divisor made every
    /// character 256× too long on the narrated wire (and on the wake chain).
    #[test]
    fn stm32_lpuart_bit_time_uses_the_256x_divisor() {
        let mut lpuart = Uart::new_with_layout(UartRegisterLayout::Stm32V2).set_stm32_lpuart(true);
        // 32 MHz, 115200 baud: BRR = 256 * 32e6 / 115200 = 71111 (> 16 bits).
        lpuart.write_u32(0x0C, 71_111).unwrap();
        assert_eq!(lpuart.bit_time_cycles(), Some(277));

        let mut usart = Uart::new_with_layout(UartRegisterLayout::Stm32V2);
        usart.write_u32(0x0C, 278).unwrap(); // 32 MHz / 115200
        assert_eq!(usart.bit_time_cycles(), Some(278));
    }

    #[test]
    fn event_path_stops_when_interrupt_cleared() {
        use crate::bus::SystemBus;
        use crate::sched::EventScheduler;

        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        uart.write(0x0C, 1 << 6).unwrap(); // TCIE on
        let _ = uart.take_scheduled_events();

        // Clear TCIE → next event raises no IRQ and does not re-arm.
        uart.write(0x0C, 0).unwrap();
        let mut sched = EventScheduler::new();
        let mut bus = SystemBus::empty();
        let r = uart.on_event(super::UART_WAKE_TOKEN, &mut sched, &mut bus);
        assert!(!r.raise_own_irq);
        assert_eq!(r.reschedule_delay, None, "idle UART stops scheduling");
        // And it won't re-arm itself with no active work.
        assert!(uart.take_scheduled_events().is_empty());
    }

    #[test]
    fn event_path_paces_attached_stream_rx() {
        use super::UartStreamDevice;
        use crate::bus::SystemBus;
        use crate::sched::EventScheduler;

        struct OneByte(u8);
        impl UartStreamDevice for OneByte {
            fn poll(&mut self, _elapsed_us: u32) -> Option<u8> {
                Some(self.0)
            }
        }

        let mut uart = Uart::new();
        uart.attach_stream(Box::new(OneByte(b'G')));

        // A stream attached at setup is "active work" → arms at bootstrap.
        assert_eq!(
            uart.take_scheduled_events(),
            vec![(0, super::UART_WAKE_TOKEN)]
        );

        let mut sched = EventScheduler::new();
        let mut bus = SystemBus::empty();
        let rx = uart.rx_buffer();
        uart.on_event(super::UART_WAKE_TOKEN, &mut sched, &mut bus);
        assert_eq!(rx.lock().unwrap().front().copied(), Some(b'G'));
    }

    #[test]
    fn attached_stream_observes_firmware_tx_bytes() {
        use super::UartStreamDevice;
        use std::sync::{Arc, Mutex};

        struct Recorder(Arc<Mutex<Vec<u8>>>);
        impl UartStreamDevice for Recorder {
            fn poll(&mut self, _elapsed_us: u32) -> Option<u8> {
                None
            }
            fn on_tx_byte(&mut self, byte: u8) {
                self.0.lock().unwrap().push(byte);
            }
        }

        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut uart = Uart::new(); // Stm32F1 layout
        uart.set_sink(None, false); // disable stdout echo
        uart.attach_stream(Box::new(Recorder(seen.clone())));

        // Stm32F1: writing the DR alias at offset 0x00 transmits a byte.
        uart.write(0x00, 0x42).unwrap();

        assert_eq!(*seen.lock().unwrap(), vec![0x42]);
    }

    #[test]
    fn uart_trace_snapshot_records_tx_and_rx_without_draining_buffers() {
        use super::UartStreamDevice;

        struct OneByte(Option<u8>);
        impl UartStreamDevice for OneByte {
            fn poll(&mut self, _elapsed_us: u32) -> Option<u8> {
                self.0.take()
            }
        }

        let mut uart = Uart::new();
        let sink = Arc::new(Mutex::new(Vec::new()));
        uart.set_sink(Some(sink.clone()), false);
        uart.attach_stream(Box::new(OneByte(Some(0x33))));

        uart.write(0x04, 0x42).unwrap();
        uart.tick();

        let trace = uart.trace_snapshot();
        assert_eq!(trace.len(), 2);
        assert_eq!(trace[0].direction, "tx");
        assert_eq!(trace[0].byte, 0x42);
        assert_eq!(trace[1].direction, "rx");
        assert_eq!(trace[1].byte, 0x33);
        assert_eq!(sink.lock().unwrap().as_slice(), &[0x42]);
        assert_eq!(uart.read(0x04).unwrap(), 0x33);
    }
}

#[cfg(test)]
mod v2_irq_gating_tests {
    use super::*;
    use crate::Peripheral;

    /// CR1.TE (bit 3) must not raise the UART interrupt on the v2 layout —
    /// only TXEIE (bit 7) / TCIE (bit 6) do. Silicon-pinned on the bench
    /// NUCLEO-H563ZI (2026-06-11).
    #[test]
    fn v2_te_does_not_raise_irq_txeie_does() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32V2);
        // FIFOEN | TE | RE | UE — the embassy blocking-mode CR1.
        uart.write_u32(0x00, 0x2000_000D).unwrap();
        assert!(!uart.tick().irq, "TE alone must not pend");
        uart.write_u32(0x00, 0x2000_008D).unwrap(); // + TXEIE
        assert!(uart.tick().irq, "TXEIE must pend");
        uart.write_u32(0x00, 0x2000_004D).unwrap(); // TCIE instead
        assert!(uart.tick().irq, "TCIE must pend");
    }
}

#[cfg(test)]
mod pl011_irq_tests {
    use super::*;
    use crate::Peripheral;

    const UARTEN: u32 = 1;
    const RXE: u32 = 1 << 9;
    const TXE: u32 = 1 << 8;
    const RXIM: u32 = 1 << 4;
    const TXIM: u32 = 1 << 5;

    #[test]
    fn rx_interrupt_is_masked_until_enabled_and_drops_when_data_is_read() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Pl011);
        uart.write_u32(0x30, UARTEN | RXE).unwrap();
        uart.inject_rx_bytes(b"R").unwrap();

        assert_eq!(uart.read_u32(0x3C).unwrap(), RXIM, "RIS is raw status");
        assert_eq!(uart.read_u32(0x40).unwrap(), 0, "IMSC masks the source");
        assert_eq!(uart.irq_line_level(), Some(false));

        uart.write_u32(0x38, RXIM).unwrap();
        assert_eq!(uart.read_u32(0x38).unwrap(), RXIM);
        assert_eq!(uart.read_u32(0x40).unwrap(), RXIM, "MIS is RIS & IMSC");
        assert_eq!(uart.irq_line_level(), Some(true));

        assert_eq!(uart.read_u32(0x00).unwrap(), u32::from(b'R'));
        assert_eq!(uart.read_u32(0x3C).unwrap(), 0);
        assert_eq!(uart.read_u32(0x40).unwrap(), 0);
        assert_eq!(uart.irq_line_level(), Some(false));
    }

    #[test]
    fn tx_empty_is_a_level_condition_and_icr_does_not_clear_it() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Pl011);
        uart.write_u32(0x30, UARTEN | TXE).unwrap();
        uart.write_u32(0x38, TXIM | (1 << 31)).unwrap();

        assert_eq!(
            uart.read_u32(0x38).unwrap(),
            TXIM,
            "IMSC reserved bits read zero"
        );
        assert_eq!(uart.read_u32(0x3C).unwrap(), TXIM);
        assert_eq!(uart.read_u32(0x40).unwrap(), TXIM);
        uart.write_u32(0x44, TXIM).unwrap();
        assert_eq!(uart.read_u32(0x40).unwrap(), TXIM, "TX FIFO is still empty");
        assert_eq!(uart.irq_line_level(), Some(true));
    }
}

/// Wakeup-observability gates: when may a `Uart` hold a per-cycle scheduler
/// wakeup open just to re-assert a level-triggered own-IRQ?
#[cfg(test)]
mod wakeup_observability_tests {
    use super::*;
    use crate::Peripheral;

    // ── IRQ-observability gate for the per-cycle wakeup ──────────────────
    // A `Uart` holding TXEIE/TCIE re-arms a scheduler event EVERY guest cycle
    // (`reschedule_delay: Some(1)`), which pins the whole machine's batch width
    // to 1. That is the right thing to do when someone can observe the level:
    // the machine pends the entry's `irq`. It is pure waste when the entry has
    // NO irq, because `apply_event_result` drops `raise_own_irq` on the floor —
    // and on that path `advance_one_tick` mutates nothing either. The ESP32-C3
    // is exactly that bus (chip yaml declares `uart0` with no `irq:`), where
    // this cost ~97% of all batch clamps and held the shipped display-workshop
    // lab at RTF 0.003.
    //
    // These pin the decision table so the collapse cannot come back.

    #[test]
    fn irqless_uart_holding_txeie_schedules_no_wakeups() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        uart.attach_irq_line(None); // the C3 `uart0` case
        uart.write(0x0C, 1 << 7).unwrap(); // TXEIE

        assert!(
            uart.take_scheduled_events().is_empty(),
            "an IRQ-less UART must not arm a per-cycle wakeup for a level nobody \
             can observe (the machine drops `raise_own_irq` with no entry irq)"
        );
        assert!(
            !uart.has_active_work(),
            "TXEIE alone is not 'active work' when the own-IRQ is unobservable"
        );
    }

    #[test]
    fn irq_wired_uart_holding_txeie_still_wakes_every_cycle() {
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        uart.attach_irq_line(Some(37)); // a real NVIC line (e.g. an STM32 lab)
        uart.write(0x0C, 1 << 7).unwrap(); // TXEIE

        assert_eq!(
            uart.take_scheduled_events(),
            vec![(0, UART_WAKE_TOKEN)],
            "a wired level-triggered IRQ must keep its exact legacy cadence"
        );
    }

    #[test]
    fn uart_defaults_to_wiring_its_irq_when_never_told() {
        // Buses that bypass the attach choke points (hand-built `PeripheralEntry`
        // literals) never call `attach_irq_line`. The conservative default must
        // preserve the legacy cadence — same contract as `attach_cycle_clock`.
        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        uart.write(0x0C, 1 << 7).unwrap(); // TXEIE, no attach_irq_line call
        assert!(
            uart.has_active_work(),
            "without an explicit attach, a UART must assume its IRQ is wired"
        );
    }

    #[test]
    fn irqless_uart_still_wakes_for_real_work() {
        // The gate narrows ONLY the unobservable-level arm. Anything that
        // actually mutates state or emits bytes must still be scheduled.
        struct Silent;
        impl UartStreamDevice for Silent {
            fn poll(&mut self, _elapsed_us: u32) -> Option<u8> {
                None
            }
            fn on_tx_byte(&mut self, _byte: u8) {}
        }

        let mut uart = Uart::new_with_layout(UartRegisterLayout::Stm32F1);
        uart.attach_irq_line(None);
        uart.attach_stream(Box::new(Silent));
        assert!(
            uart.has_active_work(),
            "an attached RX stream is real work (byte pacing) regardless of IRQ wiring"
        );
        assert_eq!(
            uart.take_scheduled_events(),
            vec![(0, UART_WAKE_TOKEN)],
            "stream pacing must still arm on an IRQ-less bus"
        );
    }
}
