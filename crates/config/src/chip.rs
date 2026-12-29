// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

#![allow(dead_code)]
use crate::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    #[serde(alias = "cortex-m3", alias = "cortex-m4", alias = "cortex-m7")]
    Arm,
    #[serde(alias = "riscv32", alias = "rv32i", alias = "rv32imac")]
    RiscV,
    #[serde(alias = "xtensa-lx7", alias = "xtensa-lx6", alias = "xtensa-lx106")]
    Xtensa,
    /// AVR8 (ATmega328P / classic Arduino Nano).
    #[serde(alias = "avr8", alias = "atmega328p")]
    Avr,
    /// PIC24 / dsPIC33 16-bit MCU & DSC family (24-bit instruction words).
    #[serde(alias = "dspic33", alias = "pic24f", alias = "dspic33f")]
    Pic24,
    /// PIC18 8-bit MCU family (16-bit instruction words, byte-addressed PC).
    #[serde(alias = "pic18f")]
    Pic18,
    /// PIC16 classic mid-range 8-bit MCU (14-bit instruction words).
    #[serde(alias = "pic16f")]
    Pic16,
    /// AArch64 application cores (Armv8-A, Cortex-A53 class).
    #[serde(alias = "arm64", alias = "armv8-a")]
    Aarch64,
    /// Renesas RX 32-bit MCU family (RXv1/v2/v3 CISC, variable-length).
    #[serde(alias = "rxv3", alias = "renesas-rx")]
    Rx,
    /// MIPS32 release 2 (Microchip PIC32MZ, M5150 class).
    #[serde(alias = "mips32", alias = "mips32r2", alias = "pic32")]
    Mips,
    /// Texas Instruments MSP430 16-bit MCU family (CPU and 20-bit CPUX).
    #[serde(alias = "msp430x")]
    Msp430,
    Unknown,
}

/// What the bus does with a CPU-initiated store into this memory region.
///
/// `Allow` (the default, and what every config got before this existed) does
/// exactly what the bus always did. `Warn` commits the store and records one
/// deduplicated warning per region. `Fault` refuses the store and raises a
/// precise data fault the CPU turns into a BusFault — the way to model a ROM
/// the processor must not write (renode/renode#787).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CpuWritePolicy {
    #[default]
    Allow,
    Warn,
    Fault,
}

impl CpuWritePolicy {
    pub fn is_allow(&self) -> bool {
        matches!(self, CpuWritePolicy::Allow)
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MemoryRange {
    #[serde(deserialize_with = "deserialize_u64_lax")]
    pub base: u64,
    /// Size in BYTES. Parsed from the YAML's human form at load time.
    #[serde(
        deserialize_with = "deserialize_size",
        serialize_with = "serialize_size"
    )]
    pub size: u64,
    /// CPU-initiated store policy. Host/loader writes (ELF load, fixtures,
    /// snapshots) never pass through this.
    #[serde(default, skip_serializing_if = "CpuWritePolicy::is_allow")]
    pub cpu_writes: CpuWritePolicy,
}

/// An additional named RAM/ROM-backed memory window beyond the primary
/// `flash`/`ram`. Needed by SoCs that expose several CPU-visible memory windows
/// (e.g. the ESP32-C3's separate IRAM `0x4037C000` and flash-DROM `0x3C000000`
/// views), which real firmware links code/rodata into.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct NamedMemoryRange {
    pub name: String,
    #[serde(deserialize_with = "deserialize_u64_lax")]
    pub base: u64,
    /// Size in BYTES — same boundary parse as [`MemoryRange::size`].
    #[serde(
        deserialize_with = "deserialize_size",
        serialize_with = "serialize_size"
    )]
    pub size: u64,
    /// Optional env var naming a path to a raw binary loaded into this region at
    /// `base` (e.g. a chip's mask ROM dump). Used for copyrighted vendor blobs
    /// that can't be committed — the region stays zero-filled if unset/missing.
    #[serde(default)]
    pub image_env: Option<String>,
    /// Fill the region with 0xFF instead of 0x00.
    ///
    /// ⚠️ A FLASH REGION IS NOT A RAM HOLE. Regions install as zeros, which is
    /// right for a RAM window and WRONG for flash: an erased flash byte is
    /// 0xFF, and a blank user-data page on a real EFR32MG26 reads
    /// `ffffffff ffffffff …` (measured over SWD on BRD2709A, 2026-09-03).
    /// Without this, firmware that reads its settings page before writing one
    /// sees zeros in the twin and ones on the bench — and "is this page blank?"
    /// is the first question any persistence routine asks.
    #[serde(default)]
    pub erased: bool,
    /// Make this range a MIRROR of the window starting at `alias_of`: it holds
    /// no bytes of its own, and an access at `base + off` (`off < size`) is the
    /// access at `alias_of + off` — same backing, same peripheral, same side
    /// effects. For address-decoder aliases of one physical resource, e.g. the
    /// i.MX RT500 IDAU secure views (`0x1800_0000` FlexSPI, `0x3000_0000`
    /// SRAM, `0x5000_0000` peripherals = the non-secure address + bit 28).
    /// The translation is unconditional inside the window (unlike
    /// [`ChipDescriptor::ns_alias_offset`], which is a fallback), so a mirror
    /// must not overlap a window the chip maps for real. `image_env` and
    /// `erased` do not apply to a mirror.
    #[serde(
        default,
        deserialize_with = "deserialize_opt_u64_lax",
        skip_serializing_if = "Option::is_none"
    )]
    pub alias_of: Option<u64>,
}

/// One clock-enable bit a peripheral's clock depends on.
///
/// `reg` is a symbolic enable-register name — either a peripheral-enable
/// register ("apb1enr", "apb2enr", "ahbenr", "ahb2enr", "APBCMASK", …) or a
/// clock-source register ("cr", "crrcr", …). The bus maps it to the named
/// controller's actual offset at build time, so the same name resolves
/// correctly on F1 vs L4 vs L0 (RCC) and on SAMD21 PM / SAMD51 MCLK. A name the
/// active controller does not expose is a hard build error, never a silent
/// "never gate".
///
/// `controller` selects which peripheral owns that register (default `"rcc"`
/// preserves STM32 configs; SAMD21 uses `"pm"`).
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ClockGate {
    /// Symbolic enable-register name, e.g. "apb1enr" / "apb2enr" / "ahbenr" / "crrcr" / "APBCMASK".
    pub reg: String,
    /// Bit position within that register that must be **set** for the
    /// peripheral to be clocked, unless `active_low` is true.
    pub bit: u8,
    /// Clock controller peripheral id. Default `"rcc"` preserves STM32 configs.
    #[serde(default = "default_clock_controller")]
    pub controller: String,
    /// Set when a cleared register bit enables the peripheral (RA module stop).
    /// Defaults to the active-high convention used by existing configurations.
    #[serde(default)]
    pub active_low: bool,
}

pub(crate) fn default_clock_controller() -> String {
    "rcc".into()
}

/// A peripheral's `clock:` declaration: **every** listed clock bit must indicate
/// an enabled clock for the peripheral to answer the CPU.
///
/// One key, one mechanism. Silicon can withhold a peripheral's clock for more
/// than one reason — the bus-enable bit in an `xxxENR` register is the common
/// one, but a peripheral with its own *kernel* clock (the STM32L0 RNG runs off
/// HSI48) is equally dead when that source was never started. Both are "an RCC
/// bit that must be set", so both are entries in this one list rather than a
/// second config key and a second check somewhere else in the engine. See
/// [`crate::PeripheralConfig::clock`].
///
/// Accepts either shape in yaml, so every config written against the original
/// single-gate form keeps working verbatim:
///
/// ```yaml
/// clock: { reg: "apb1enr", bit: 21 }              # one bit
/// clock:                                          # several, all required
///   - { reg: "ahbenr", bit: 20 }
///   - { reg: "crrcr",  bit: 1  }
/// ```
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(untagged)]
pub enum ClockGates {
    /// A single required bit — the original `clock: { reg, bit }` form.
    One(ClockGate),
    /// Several required bits, ANDed together.
    All(Vec<ClockGate>),
}

impl ClockGates {
    /// Every bit this declaration requires, in declaration order.
    pub fn as_slice(&self) -> &[ClockGate] {
        match self {
            Self::One(gate) => std::slice::from_ref(gate),
            Self::All(gates) => gates.as_slice(),
        }
    }
}

/// Parsed `irq` YAML: a line number plus optional `controller@line` prefix.
#[derive(Default)]
pub(crate) struct IrqTarget {
    line: Option<u32>,
    controller: Option<String>,
}

pub(crate) fn irq_line_from_number(n: &serde_yaml::Number) -> Result<u32, String> {
    if let Some(u) = n.as_u64() {
        u32::try_from(u).map_err(|_| format!("irq: line {u} is out of range"))
    } else if let Some(i) = n.as_i64() {
        u32::try_from(i).map_err(|_| format!("irq: {i} is not a valid line number"))
    } else {
        Err(format!("irq: expected an integer line number, got {n}"))
    }
}

pub(crate) fn parse_irq_string(s: &str) -> Result<IrqTarget, String> {
    let s = s.trim();
    if let Some((controller, line)) = s.split_once('@') {
        if controller.is_empty() || line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("irq: expected controller@<line>, got `{s}`"));
        }
        let line: u32 = line
            .parse()
            .map_err(|_| format!("irq: line `{line}` is out of range"))?;
        Ok(IrqTarget {
            line: Some(line),
            controller: Some(controller.to_string()),
        })
    } else if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        let line: u32 = s
            .parse()
            .map_err(|_| format!("irq: line `{s}` is out of range"))?;
        Ok(IrqTarget {
            line: Some(line),
            controller: None,
        })
    } else {
        Err(format!(
            "irq: expected a line number or controller@line, got `{s}`"
        ))
    }
}

pub(crate) fn parse_irq_value(value: serde_yaml::Value) -> Result<IrqTarget, String> {
    match value {
        serde_yaml::Value::Null => Ok(IrqTarget::default()),
        serde_yaml::Value::Number(n) => Ok(IrqTarget {
            line: Some(irq_line_from_number(&n)?),
            controller: None,
        }),
        serde_yaml::Value::String(s) => parse_irq_string(&s),
        other => Err(format!(
            "irq: expected a line number or controller@line, got {other:?}"
        )),
    }
}

pub(crate) fn deserialize_irq_target<'de, D>(deserializer: D) -> Result<IrqTarget, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_yaml::Value::deserialize(deserializer)?;
    parse_irq_value(value).map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
pub(crate) struct PeripheralConfigWire {
    id: String,
    r#type: String,
    #[serde(deserialize_with = "deserialize_u64_lax")]
    base_address: u64,
    #[serde(default)]
    size: Option<String>,
    #[serde(default, deserialize_with = "deserialize_irq_target")]
    irq: IrqTarget,
    #[serde(default)]
    irq_controller: Option<String>,
    #[serde(default)]
    clock: Option<ClockGates>,
    #[serde(default)]
    config: HashMap<String, serde_yaml::Value>,
    #[serde(flatten)]
    extra: HashMap<String, serde_yaml::Value>,
}

/// One MMIO peripheral instance in a chip descriptor.
///
/// `irq` is a line number. `controller@line` also sets [`Self::irq_controller`]:
///
/// ```yaml
/// irq: 2
/// irq: nvic@2
/// ```
///
/// Unknown instance keys flatten into [`Self::config`]. Nested `config:` wins
/// on a colliding key:
///
/// ```yaml
/// - id: uart0
///   type: nrf52840_uart
///   base_address: 0x40002000
///   easyDMA: true
/// ```
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(from = "PeripheralConfigWire")]
pub struct PeripheralConfig {
    pub id: String,
    pub r#type: String, // "uart", "timer", "gpio", etc.
    #[serde(deserialize_with = "deserialize_u64_lax")]
    pub base_address: u64,
    #[serde(default)]
    pub size: Option<String>,
    /// IRQ line. YAML `irq: 2` or `irq: nvic@2`.
    #[serde(default)]
    pub irq: Option<u32>,
    /// Controller id from `irq: nvic@2` sugar. `None` when YAML is a bare line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_controller: Option<String>,
    /// Optional clock-gate: the declared clock bits that must ALL indicate an
    /// enabled peripheral clock. `None` → the peripheral is never gated (the
    /// safe default — existing configs and firmware remain unchanged).
    #[serde(default)]
    pub clock: Option<ClockGates>,
    /// Instance knobs. Unknown top-level keys flatten here (`easyDMA: true`).
    /// Nested `config:` wins on a colliding key.
    #[serde(default)]
    pub config: HashMap<String, serde_yaml::Value>,
}

impl From<PeripheralConfigWire> for PeripheralConfig {
    fn from(wire: PeripheralConfigWire) -> Self {
        let mut config = wire.config;
        for (key, value) in wire.extra {
            config.entry(key).or_insert(value);
        }
        Self {
            id: wire.id,
            r#type: wire.r#type,
            base_address: wire.base_address,
            size: wire.size,
            irq: wire.irq.line,
            irq_controller: wire.irq.controller.or(wire.irq_controller),
            clock: wire.clock,
            config,
        }
    }
}

/// One entry in a chip's authoritative pin map: the owning peripheral and
/// the pad number within its pin port. For a single-register GPIO port the
/// pad number is also the register bit. The label need not match the port
/// name: a board whose silkscreen labels a `gpioc` pin "PB0" resolves correctly.
///
/// `functions:` is the same table's alternate-function list, transcribed from
/// the datasheet pinout. The app codegen and the analog engine read it; GPIO
/// resolution ignores it. It is optional and unknown keys are ignored so a
/// table written for a future consumer still loads.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PinLoc {
    pub gpio: String,
    pub bit: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<PinFunction>,
}

/// One alternate function a pad can take in the chip's `pins:` table.
///
/// Only the keys the engine consumes are typed. `type: adc` carries the ADC
/// peripheral id and the input channel; every other type (`uart`, `spi`,
/// `timer`, `i2c`, `gpio`, `can`) names a peripheral and a `role` such as
/// `tx` or `sck`. Unlisted keys are ignored.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct PinFunction {
    pub r#type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peripheral: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// The analog input function of one pad: the ADC peripheral (by descriptor
/// `id`) that samples it, and the input channel number within that ADC.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AdcPinFn {
    pub peripheral: String,
    pub channel: u8,
}

/// A chip's guaranteed digital input limits, as slopes of its I/O supply plus
/// optional voltage offsets: VIL = `vil * VDD + vil_offset_v` and
/// VIH = `vih * VDD + vih_offset_v`. Zero offsets preserve ratio-only chips.
/// A pad reads low at or below VIL and high at or above VIH; the Schmitt band
/// between them keeps its previous level. A routed VDD is used at each model
/// boundary, otherwise [`ChipDescriptor::io_voltage_v`] supplies the reference.
///
/// Transcribed from the datasheet's DC characteristics (the guaranteed VIL
/// maximum and VIH minimum), never guessed: co-simulation turns a model's node
/// voltage into the level the firmware reads through these two numbers, so a
/// wrong ratio moves every edge a circuit produces.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(try_from = "GpioInputThresholdsYaml", into = "GpioInputThresholdsYaml")]
pub struct GpioInputThresholds {
    /// Supply coefficient for the highest input guaranteed to read low.
    pub vil: f64,
    /// Supply coefficient for the lowest input guaranteed to read high.
    pub vih: f64,
    /// Fixed addition to VIL, in volts. Zero for ratio-only descriptors.
    pub vil_offset_v: f64,
    /// Fixed addition to VIH, in volts. Zero for ratio-only descriptors.
    pub vih_offset_v: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GpioInputThresholdsYaml {
    vil: f64,
    vih: f64,
    #[serde(default, skip_serializing_if = "gpio_offset_is_zero")]
    vil_offset_v: f64,
    #[serde(default, skip_serializing_if = "gpio_offset_is_zero")]
    vih_offset_v: f64,
}

fn gpio_offset_is_zero(value: &f64) -> bool {
    *value == 0.0
}

impl TryFrom<GpioInputThresholdsYaml> for GpioInputThresholds {
    type Error = String;

    fn try_from(raw: GpioInputThresholdsYaml) -> Result<Self, Self::Error> {
        let GpioInputThresholdsYaml {
            vil,
            vih,
            vil_offset_v,
            vih_offset_v,
        } = raw;
        if !(vil.is_finite() && vih.is_finite() && 0.0 < vil && vil < vih && vih < 1.0) {
            return Err(format!(
                "gpio_input_thresholds must satisfy 0 < vil < vih < 1 (ratios of io_voltage_v); \
                 got vil {vil}, vih {vih}"
            ));
        }
        if !(vil_offset_v.is_finite()
            && vih_offset_v.is_finite()
            && 0.0 <= vil_offset_v
            && vil_offset_v <= vih_offset_v)
        {
            return Err(format!(
                "gpio_input_thresholds offsets must be finite and satisfy 0 <= vil_offset_v <= vih_offset_v; got {vil_offset_v}, {vih_offset_v}"
            ));
        }
        // Ordered slopes and offsets preserve VIL < VIH at every positive VDD.
        Ok(Self {
            vil,
            vih,
            vil_offset_v,
            vih_offset_v,
        })
    }
}

impl From<GpioInputThresholds> for GpioInputThresholdsYaml {
    fn from(thresholds: GpioInputThresholds) -> Self {
        Self {
            vil: thresholds.vil,
            vih: thresholds.vih,
            vil_offset_v: thresholds.vil_offset_v,
            vih_offset_v: thresholds.vih_offset_v,
        }
    }
}

/// A chip's supply supervisor, transcribed from the datasheet's "reset and
/// power control" characteristics.
///
/// The MCU is held in reset until VDD rises to [`Self::por_rising_v`] (and, with
/// a brown-out level active, to that level's `rising_v`); once running, it is
/// reset again when VDD falls below [`Self::pdr_falling_v`] (power-down) or the
/// active brown-out level's `falling_v`. The gap between each rising and falling
/// threshold is the supervisor's hysteresis.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(try_from = "SupplyMonitorYaml", into = "SupplyMonitorYaml")]
pub struct SupplyMonitor {
    /// Power-on reset release threshold, VDD rising, volts.
    pub por_rising_v: f64,
    /// Power-down reset threshold, VDD falling, volts.
    pub pdr_falling_v: f64,
    /// The brown-out levels the part offers, by name (`bor1`, `lvl0`, ...).
    pub bor_levels: std::collections::BTreeMap<String, BrownOutLevel>,
    /// The level in effect, or `None` for brown-out reset disabled (only the
    /// POR/PDR then resets the part). On parts where the level is an option
    /// byte, this is the board's programmed value; the descriptor states the
    /// factory default.
    pub bor_level: Option<String>,
}

/// One brown-out reset level: falling and rising thresholds, volts.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BrownOutLevel {
    /// VDD falling through this resets the part.
    pub falling_v: f64,
    /// VDD must be back above this before the part is released.
    pub rising_v: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SupplyMonitorYaml {
    por_rising_v: f64,
    pdr_falling_v: f64,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    bor_levels: std::collections::BTreeMap<String, BrownOutLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bor_level: Option<String>,
}

impl SupplyMonitor {
    /// The active brown-out level, if brown-out reset is enabled.
    pub fn active_bor(&self) -> Option<BrownOutLevel> {
        self.bor_level
            .as_ref()
            .and_then(|name| self.bor_levels.get(name).copied())
    }

    /// The VDD the part must reach, rising, to leave reset.
    pub fn release_v(&self) -> f64 {
        match self.active_bor() {
            Some(level) => self.por_rising_v.max(level.rising_v),
            None => self.por_rising_v,
        }
    }
}

impl TryFrom<SupplyMonitorYaml> for SupplyMonitor {
    type Error = String;

    fn try_from(raw: SupplyMonitorYaml) -> Result<Self, Self::Error> {
        let positive = |v: f64| v.is_finite() && v > 0.0;
        if !(positive(raw.pdr_falling_v)
            && positive(raw.por_rising_v)
            && raw.pdr_falling_v <= raw.por_rising_v)
        {
            return Err(format!(
                "supply_monitor needs 0 < pdr_falling_v <= por_rising_v; got pdr {} V, por {} V",
                raw.pdr_falling_v, raw.por_rising_v
            ));
        }
        for (name, level) in &raw.bor_levels {
            if !(positive(level.falling_v) && level.falling_v <= level.rising_v) {
                return Err(format!(
                    "supply_monitor.bor_levels.{name} needs 0 < falling_v <= rising_v; got {} V, \
                     {} V",
                    level.falling_v, level.rising_v
                ));
            }
        }
        if let Some(name) = &raw.bor_level {
            if !raw.bor_levels.contains_key(name) {
                let known: Vec<&str> = raw.bor_levels.keys().map(String::as_str).collect();
                return Err(format!(
                    "supply_monitor.bor_level `{name}` is not one of bor_levels ({})",
                    known.join(", ")
                ));
            }
        }
        Ok(Self {
            por_rising_v: raw.por_rising_v,
            pdr_falling_v: raw.pdr_falling_v,
            bor_levels: raw.bor_levels,
            bor_level: raw.bor_level,
        })
    }
}

impl From<SupplyMonitor> for SupplyMonitorYaml {
    fn from(monitor: SupplyMonitor) -> Self {
        Self {
            por_rising_v: monitor.por_rising_v,
            pdr_falling_v: monitor.pdr_falling_v,
            bor_levels: monitor.bor_levels,
            bor_level: monitor.bor_level,
        }
    }
}

/// `io_voltage_v`: a positive, finite supply voltage.
pub(crate) fn deserialize_io_voltage<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    let volts = Option::<f64>::deserialize(deserializer)?;
    match volts {
        Some(v) if !(v.is_finite() && v > 0.0) => Err(D::Error::custom(format!(
            "io_voltage_v must be a positive number of volts; got {v}"
        ))),
        other => Ok(other),
    }
}

/// Which family's atomic register aliases a chip implements.
///
/// Both families alias every peripheral register three more times at a 0x1000
/// stride inside the peripheral's window, and both let firmware do a bit-level
/// read-modify-write with one store. They do NOT agree on which alias means
/// what, and the two orders overlap enough that using the wrong one is silent:
/// an RP2040 SET (`+0x2000`) is an EFR32 CLR, so a driver "enabling" a clock
/// would disable it and every later access to that block would read zero.
#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum AtomicAliasFlavour {
    /// No aliases. An alias address is ordinary (usually unmapped) MMIO.
    #[default]
    None,
    /// RP2040 / RP2350: `+0x1000` XOR, `+0x2000` SET, `+0x3000` CLR
    /// (`hw_xor_bits` / `hw_set_bits` / `hw_clear_bits`, pico-sdk
    /// `hardware/address_mapped.h`). The HAL drives nearly all register setup
    /// through them, so without this an unmodified image faults on the first
    /// `hw_set_bits`.
    Rp2040,
    /// Silicon Labs EFR32/EFM32 Series 2: `+0x1000` SET, `+0x2000` CLR,
    /// `+0x3000` TGL (EFR32xG26 Reference Manual rev 1.0, "Peripheral Bit Set
    /// and Clear"; `emlib` writes `PERIPH->REG_SET = mask`). Series-2 emlib and
    /// the Gecko SDK use the aliases for essentially every enable bit — CMU
    /// clock gating, GPIO ROUTEEN, USART/EUSART enables — so a Series-2 image
    /// cannot configure a single peripheral without them.
    Efr32s2,
}

impl AtomicAliasFlavour {
    /// The op an alias index (`(addr >> 12) & 0x3`) means for this family, or
    /// `None` for index 0 (the register itself) and for a chip with no aliases.
    #[inline]
    pub fn op_for_index(self, index: u64) -> Option<AtomicAliasOp> {
        match (self, index) {
            (Self::None, _) | (_, 0) => None,
            (Self::Rp2040, 1) => Some(AtomicAliasOp::Xor),
            (Self::Rp2040, 2) => Some(AtomicAliasOp::Set),
            (Self::Rp2040, _) => Some(AtomicAliasOp::Clr),
            (Self::Efr32s2, 1) => Some(AtomicAliasOp::Set),
            (Self::Efr32s2, 2) => Some(AtomicAliasOp::Clr),
            (Self::Efr32s2, _) => Some(AtomicAliasOp::Xor),
        }
    }

    /// Whether this chip decodes atomic aliases at all.
    #[inline]
    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// The read-modify-write an atomic alias performs. `Xor` doubles as Series-2
/// TGL: toggling IS an XOR of the written mask, and keeping one op spares the
/// bus a second identical arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicAliasOp {
    /// Write XORs the bits (RP2040 `+0x1000`, EFR32 Series-2 TGL `+0x3000`).
    Xor,
    /// Write sets (ORs) the bits.
    Set,
    /// Write clears (AND-NOTs) the bits.
    Clr,
}

/// `false` / `true` / `"none"` / `"rp2040"` / `"efr32s2"`. The bool spelling is
/// what every RP2040 descriptor in the tree already carries; `true` keeps
/// meaning RP2040 rather than becoming ambiguous the day a second family
/// arrived.
pub(crate) fn deserialize_atomic_alias_flavour<'de, D>(d: D) -> Result<AtomicAliasFlavour, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BoolOrName {
        Bool(bool),
        Name(String),
    }
    match BoolOrName::deserialize(d)? {
        BoolOrName::Bool(false) => Ok(AtomicAliasFlavour::None),
        BoolOrName::Bool(true) => Ok(AtomicAliasFlavour::Rp2040),
        BoolOrName::Name(name) => match name.trim().to_ascii_lowercase().as_str() {
            "none" | "false" => Ok(AtomicAliasFlavour::None),
            "rp2040" | "rp2350" | "true" => Ok(AtomicAliasFlavour::Rp2040),
            "efr32s2" | "efm32s2" | "efr32_series2" | "efr32xg2" => Ok(AtomicAliasFlavour::Efr32s2),
            other => Err(D::Error::custom(format!(
                "unknown atomic_register_aliases '{other}'; expected false, true, rp2040 or efr32s2"
            ))),
        },
    }
}

/// `include: nrf52-common.yaml` or `include: [a.yaml, b.yaml]`.
///
/// [`ChipDescriptor::from_file`] (and path [`ChipDescriptor::resolve`]) expand
/// this relative to the including file. `serde_yaml::from_str` stores it and
/// does not load files.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum ChipInclude {
    One(String),
    Many(Vec<String>),
}

impl ChipInclude {
    fn paths(&self) -> &[String] {
        match self {
            Self::One(path) => std::slice::from_ref(path),
            Self::Many(paths) => paths.as_slice(),
        }
    }
}

/// Chip silicon descriptor (`chips/<name>.yaml`).
///
/// Path-loaded YAML may `include:` another file (or a list). Paths are relative
/// to the including file. Built-in `from_str` and bundled chips do **not**
/// expand includes — there is no filesystem.
///
/// ```yaml
/// include: nrf52-common.yaml
/// name: nrf52840
/// ```
///
/// or `include: [a.yaml, b.yaml]`. Includes load first; local keys win.
/// `peripherals` union by `id`.
/// A vendor coprocessor on the Cortex-M coprocessor interface.
#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CortexMCoprocessor {
    /// RP2350 double-precision coprocessor, p4 (current security state) and
    /// p5 (Non-secure) — RP2350 datasheet 3.6.2.
    Rp2350Dcp,
    /// RP2350 GPIO coprocessor, p0: single-cycle access to the SIO GPIO
    /// registers (RP2350 datasheet 3.6.1, pico-sdk `gpio_coproc.h`).
    Rp2350Gpioc,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChipDescriptor {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    pub name: String,
    pub arch: Arch, // Parsed from string
    /// Exact CPU core, e.g. "cortex-m3", "cortex-m33", "cortex-m0+".
    /// `Arch` collapses all Cortex-M variants into `Arm`, but some bus
    /// behavior is core-specific (bit-band aliasing exists only on M3/M4),
    /// so the precise core is carried separately. Optional for configs
    /// that predate this field.
    #[serde(default)]
    pub core: Option<String>,
    /// The clock this chip's core runs at in the simulator, in Hz — the single
    /// source of truth for every "how many cycles is a microsecond" question.
    ///
    /// Self-timing devices (DHT22, the rotary encoder, WS2812) convert their
    /// datasheet µs/ns windows to simulated cycles with this number, so it has
    /// to agree with the clock the firmware was built against or the firmware
    /// decodes noise. It used to be four inline literals and two board-name
    /// string comparisons spread over two languages; it is now declared once,
    /// here, per chip.
    ///
    /// This is the chip's *default* rate. A board that runs the part slower —
    /// the NUCLEO-L476RG never leaves the 4 MHz MSI reset clock — overrides it
    /// with [`SystemManifest::cpu_hz`].
    ///
    /// `0` means "undeclared". Every in-tree chip declares it and
    /// `every_chip_descriptor_declares_a_cpu_hz` fails the build if a new one does
    /// not, but the field stays defaulted so an out-of-tree chip YAML written before
    /// this existed still loads.
    #[serde(default, deserialize_with = "deserialize_u64_lax")]
    pub cpu_hz: u64,
    pub flash: MemoryRange,
    pub ram: MemoryRange,
    /// Offset in bytes from the flash base to the application vector table
    /// when a second-stage bootloader precedes it. The RP2040 bootrom runs a
    /// 256-byte stage-2 (boot2) blob from flash and only then enters the
    /// vector table at `flash_base + 0x100`, so set this to `0x100` for the
    /// RP2040. `0` (the default) means the vector table sits at the flash base
    /// — the usual case for STM32/nRF/etc. The simulator does not execute the
    /// stage-2 blob (flash is directly mapped); it uses this offset to find
    /// the real reset vector when the flash-base vectors are not valid.
    #[serde(default, deserialize_with = "deserialize_u64_lax")]
    pub reset_vector_offset: u64,
    /// Whether address `0x0` mirrors the flash image (the STM32 boot alias,
    /// where the reset vector is fetched through `0x0` while flash lives at
    /// `0x0800_0000`). Defaults to `true`, which is what every chip before
    /// this field got. Set it to `false` for a part whose low addresses are
    /// real memory of their own: on the i.MX RT the ITCM sits at `0x0`, and
    /// with the alias on a store there would be written into flash.
    #[serde(default = "default_true")]
    pub flash_boot_alias: bool,
    /// Non-Arm coprocessors attached to the Cortex-M core's coprocessor
    /// interface (p0..p7). Default none: every coprocessor instruction outside
    /// the FPU's p10/p11 is UNDEFINED, which is correct for most parts.
    #[serde(default)]
    pub coprocessors: Vec<CortexMCoprocessor>,
    /// Atomic register aliases: the 0x1000-strided aliases of every peripheral
    /// register that a family's HAL uses for read-modify-write without a
    /// critical section. Two families do this with the SAME stride and
    /// DIFFERENT ops, so the key names which — see [`AtomicAliasFlavour`].
    /// Accepts `false`/`true` (historical spelling: `true` == `rp2040`) or the
    /// flavour name. Default: none, i.e. an alias address is unmapped MMIO and
    /// faults, which is correct for STM32/nRF/etc.
    #[serde(default, deserialize_with = "deserialize_atomic_alias_flavour")]
    pub atomic_register_aliases: AtomicAliasFlavour,
    /// Non-secure peripheral alias window. When set, an MMIO access that maps
    /// to no peripheral window but whose address plus this offset DOES map to
    /// one is served by that peripheral — the TrustZone NS alias of a secure
    /// peripheral map.
    ///
    /// The nRF54L family exposes every peripheral twice: the secure alias at
    /// `0x5000_0000+` (the devicetree default this chip YAML maps) and the
    /// non-secure alias exactly `0x1000_0000` below it
    /// (`USE_NON_SECURE_ADDRESS_MAP`). An NS firmware image addresses
    /// `0x400D_8200` where the mapped descriptor says `0x500D_8200`; without
    /// this key those accesses map to nothing. The offset is applied ONLY as a
    /// fallback for addresses that are otherwise unmapped, so it can never
    /// shadow a peripheral the chip declares, and a chip that omits the key is
    /// byte-identical to before. Accepts an integer or the same
    /// `"0x…"`/`_`-separated string forms as `base_address`.
    /// Series 2 EFR32 places the NS view above the mapped secure view,
    /// so its translation is negative. This does not model access permissions.
    #[serde(
        default,
        deserialize_with = "deserialize_ns_offset",
        skip_serializing_if = "Option::is_none"
    )]
    pub ns_alias_offset: Option<i64>,
    /// Extra CPU-visible memory windows beyond `flash`/`ram` (e.g. ESP32 IRAM
    /// and flash-DROM). Empty for chips with a simple two-region map.
    #[serde(default)]
    pub memory_regions: Vec<NamedMemoryRange>,
    pub peripherals: Vec<PeripheralConfig>,
    /// Authoritative pin → GPIO map. When present, pin resolution uses this map
    /// instead of parsing the label letter; an undeclared pin fails to resolve
    /// (no silent standard-layout fallback). Absent → standard STM32/Nordic parse.
    #[serde(default)]
    pub pins: std::collections::BTreeMap<String, PinLoc>,
    /// Pad label → the ADC input that samples it, transcribed from the
    /// datasheet pinout (e.g. `PA0: { peripheral: adc1, channel: 0 }`).
    ///
    /// A part that already transcribes its pin table can instead record the
    /// same fact as an `adc` function on the pad ([`PinLoc::functions`]);
    /// [`ChipDescriptor::analog_pin_table`] is the union the router uses.
    ///
    /// Kept apart from [`Self::pins`] on purpose. `pins:` is the AUTHORITATIVE
    /// GPIO map: once a chip declares it, every pad not listed stops resolving
    /// (see `chip_pins_ratchet`). Recording analog functions there would force
    /// a full GPIO transcription on every chip that only wants its ADC inputs
    /// named, or silently break every pad left out.
    ///
    /// Absent on a chip means "no analog pad is modelled", not "channel 0":
    /// the co-simulation `board.analog.<pad>_volts` path refuses such a pad
    /// rather than guessing, because the pad → channel assignment differs
    /// between families (PA0 is ADC1_IN0 on an F401 and ADC1_IN5 on an L476).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub analog_pins: std::collections::BTreeMap<String, AdcPinFn>,
    /// The supply the chip's GPIO pads run from, in volts (5.0 on an ATmega328P
    /// Nano, 3.3 on the STM32 boards). This is the reference for
    /// [`Self::gpio_input_thresholds`] when no circuit routes the actual VDD.
    ///
    /// Absent means "not transcribed", and nothing defaults it: a board that
    /// runs the part at another supply would get thresholds for the wrong rail.
    #[serde(
        default,
        deserialize_with = "deserialize_io_voltage",
        skip_serializing_if = "Option::is_none"
    )]
    pub io_voltage_v: Option<f64>,
    /// Datasheet digital input limits, as supply slopes plus optional offsets.
    ///
    /// Co-simulation needs them to turn a voltage routed to
    /// `board.gpio_in.<pad>` into the level the firmware reads. A chip without
    /// them refuses such a route when the session is built, naming this key,
    /// rather than comparing against a made-up midpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpio_input_thresholds: Option<GpioInputThresholds>,
    /// Explicit electrical/pulse limits for a separate reset pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_input: Option<crate::ResetInputConfig>,
    /// The chip's supply supervisor: power-on / power-down reset and
    /// brown-out reset thresholds, from the datasheet.
    ///
    /// Only consulted when a board routes its VDD net into the engine
    /// (`board.power.vdd_volts`); absent means the chip cannot be held in
    /// reset by its supply, and such a route is refused rather than guessed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supply_monitor: Option<SupplyMonitor>,
    /// Path-loaded YAML only (`include: common.yaml` or a list). Built-in
    /// `from_str` does not expand includes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<ChipInclude>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ExternalDevice {
    pub id: String,
    pub r#type: String,
    /// What this device hangs off. Normally a controller peripheral id
    /// (`"uart1"`, `"i2c1"`), but it may also name ANOTHER external device's
    /// `id` — that is how a slave is placed behind an I²C bus switch
    /// (TCA9548A). The loader resolves the peripheral name first; only if no
    /// peripheral answers to it does it look for a matching external device.
    pub connection: String,
    /// Downstream channel on the device named by `connection`, when that device
    /// is a bus switch (TCA9548A: 0..=7). Meaningless — and ignored — when
    /// `connection` names a controller.
    ///
    /// Optional so every pre-existing manifest deserializes and behaves
    /// exactly as before. `None` behind a switch means channel 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u8>,
    /// Physical signal-to-pad route for a bus-attached device. Signal names
    /// are transport-generic (`sda`/`scl`, `mosi`/`miso`/`sck`, `tx`/`rx`)
    /// while pad labels stay target-native (`GPIO4`, `PB7`, ...).
    ///
    /// The schema keeps this optional so fixed-pin targets can remain concise;
    /// target-specific loaders decide when a transport requires it. In
    /// particular, ESP32-C3 I²C rejects a missing route because its GPIO matrix
    /// makes the controller-to-pad wiring runtime-configurable.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub route: BTreeMap<String, String>,
    #[serde(default)]
    pub config: HashMap<String, serde_yaml::Value>,
}

/// Reject `config_overrides` on the YAML wire before Serde collapses an absent
/// field, `{}`, and `null` into the same empty `HashMap`. Programmatic callers
/// cannot express that distinction, but every user-facing environment manifest
/// passes through [`EnvironmentManifest::from_file`].
pub(crate) fn reject_explicit_node_config_overrides(wire: &serde_yaml::Value) -> Result<()> {
    let nodes_key = serde_yaml::Value::String("nodes".to_string());
    let overrides_key = serde_yaml::Value::String("config_overrides".to_string());
    let Some(nodes) = wire
        .as_mapping()
        .and_then(|manifest| manifest.get(&nodes_key))
        .and_then(serde_yaml::Value::as_sequence)
    else {
        return Ok(());
    };

    for (index, node) in nodes.iter().enumerate() {
        if node
            .as_mapping()
            .is_some_and(|node| node.contains_key(&overrides_key))
        {
            anyhow::bail!(
                "Environment manifest nodes[{index}].config_overrides is unsupported in environment schema 1.0"
            );
        }
    }

    Ok(())
}

pub(crate) fn validate_environment_interconnect_config(
    index: usize,
    interconnect: &InterconnectConfig,
) -> Result<()> {
    let kind = interconnect.r#type.as_str();
    match kind {
        "uart_cross_link" => {
            reject_unknown_interconnect_config_keys(
                index,
                kind,
                &interconnect.config,
                &["node_a_uart", "node_b_uart", "direction"],
            )?;
            crate::UartLinkDirection::from_interconnect_config(&interconnect.config)
                .with_context(|| format!("interconnects[{index}].config"))?;
            optional_nonempty_interconnect_string(
                index,
                kind,
                &interconnect.config,
                "node_a_uart",
            )?;
            optional_nonempty_interconnect_string(
                index,
                kind,
                &interconnect.config,
                "node_b_uart",
            )?;
        }
        "uart_network" => {
            if interconnect.nodes.len() < 2 {
                anyhow::bail!("uart_network: requires at least two nodes");
            }
            crate::UartNetworkConfig::from_interconnect_config(&interconnect.config)
                .with_context(|| format!("interconnects[{index}]"))?;
        }
        "world_analog" => {
            crate::WorldAnalogConfig::from_interconnect(interconnect)
                .with_context(|| format!("interconnects[{index}]"))?;
        }
        "gpio_net" | "world_spi" | "world_i2c" | "world_pwm" => {
            let cfg = crate::GpioNetConfig::from_interconnect(interconnect)
                .with_context(|| format!("interconnects[{index}]"))?;
            let mut members: Vec<&str> = cfg.members.iter().map(|m| m.node.as_str()).collect();
            members.sort_unstable();
            members.dedup();
            let mut listed: Vec<&str> = interconnect.nodes.iter().map(String::as_str).collect();
            listed.sort_unstable();
            listed.dedup();
            if members != listed {
                anyhow::bail!(
                    "interconnects[{index}]: gpio_net nodes {listed:?} must be exactly the nodes that own a member {members:?}"
                );
            }
        }
        "can_bus" => {
            reject_unknown_interconnect_config_keys(
                index,
                kind,
                &interconnect.config,
                &["peripheral", "endpoints", "bitrate", "id", "timed"],
            )?;
            optional_nonempty_interconnect_string(index, kind, &interconnect.config, "id")?;
            if interconnect
                .config
                .get("timed")
                .is_some_and(|v| !v.is_bool())
            {
                anyhow::bail!("interconnects[{index}]: can_bus config.timed must be a boolean");
            }
            if let Some(bitrate) = interconnect.config.get("bitrate") {
                // Classic CAN runs from 10 kbit/s up to 1 Mbit/s
                // (ISO 11898-2 high-speed physical layer).
                match bitrate.as_u64() {
                    Some(b) if (10_000..=1_000_000).contains(&b) => {}
                    _ => anyhow::bail!(
                        "interconnects[{index}]: can_bus config.bitrate must be an integer bit rate from 10000 to 1000000"
                    ),
                }
            }
            let has_peripheral = interconnect
                .config
                .get("peripheral")
                .and_then(serde_yaml::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .is_some();
            let has_endpoints = interconnect
                .config
                .get("endpoints")
                .and_then(serde_yaml::Value::as_mapping)
                .is_some();
            if !has_peripheral && !has_endpoints {
                anyhow::bail!("can_bus: missing nonblank config.peripheral");
            }
        }
        "egress" => {
            reject_unknown_interconnect_config_keys(
                index,
                kind,
                &interconnect.config,
                &[
                    "uart",
                    "transport",
                    "url",
                    "topic",
                    "encoding",
                    "buffer_max",
                ],
            )?;
            optional_nonempty_interconnect_string(index, kind, &interconnect.config, "uart")?;
            let transport = optional_nonempty_interconnect_string(
                index,
                kind,
                &interconnect.config,
                "transport",
            )?
            .unwrap_or("tcp");
            let url =
                optional_nonempty_interconnect_string(index, kind, &interconnect.config, "url")?;
            if url.is_none() {
                anyhow::bail!("egress: missing 'url'");
            }
            let topic =
                optional_nonempty_interconnect_string(index, kind, &interconnect.config, "topic")?;
            match transport {
                "tcp" | "http" => {
                    if topic.is_some() {
                        anyhow::bail!(
                            "interconnects[{index}].config.topic is supported only for egress transport mqtt"
                        );
                    }
                }
                "mqtt" => {
                    if topic.is_none() {
                        anyhow::bail!("egress: mqtt needs 'topic'");
                    }
                }
                other => anyhow::bail!("egress: unknown transport '{other}'"),
            }
            let encoding = optional_nonempty_interconnect_string(
                index,
                kind,
                &interconnect.config,
                "encoding",
            )?
            .unwrap_or("raw");
            if !matches!(encoding, "raw" | "ndjson-trace" | "frames-json") {
                anyhow::bail!("egress: unknown encoding '{encoding}'");
            }
            if let Some(buffer_max) = interconnect.config.get("buffer_max") {
                let Some(buffer_max) = buffer_max.as_u64() else {
                    anyhow::bail!(
                        "interconnects[{index}].config.buffer_max must be a positive integer"
                    );
                };
                if buffer_max == 0 || usize::try_from(buffer_max).is_err() {
                    anyhow::bail!(
                        "interconnects[{index}].config.buffer_max must be a positive integer"
                    );
                }
            }
        }
        // One shared BLE air for the listed nodes, stepped in time lockstep so
        // connections (150 µs request/response) work between them.
        "ieee802154_air" => {
            reject_unknown_interconnect_config_keys(index, kind, &interconnect.config, &[])?;
            if interconnect.nodes.is_empty() {
                anyhow::bail!("ieee802154_air: requires at least one firmware node");
            }
        }
        "ble_air" => {
            reject_unknown_interconnect_config_keys(
                index,
                kind,
                &interconnect.config,
                &["drop_collisions", "loss_probability"],
            )?;
            if interconnect
                .config
                .get("drop_collisions")
                .is_some_and(|v| !v.is_bool())
            {
                anyhow::bail!(
                    "interconnects[{index}]: ble_air config.drop_collisions must be a boolean"
                );
            }
            if let Some(value) = interconnect.config.get("loss_probability") {
                if !value.as_f64().is_some_and(|p| (0.0..=1.0).contains(&p)) {
                    anyhow::bail!(
                        "interconnects[{index}]: ble_air loss_probability must be in [0,1]"
                    );
                }
            }
            if interconnect.nodes.is_empty() {
                anyhow::bail!("ble_air: requires at least one node");
            }
        }
        // A scripted BLE central ("phone") on the listed nodes' air.
        "ble_central" => {
            reject_unknown_interconnect_config_keys(
                index,
                kind,
                &interconnect.config,
                &[
                    "id",
                    "target_name",
                    "target_service",
                    "target_address",
                    "interval",
                    "supervision_timeout",
                    "script",
                ],
            )?;
            if interconnect.nodes.is_empty() {
                anyhow::bail!("ble_central: requires at least one node");
            }
            optional_nonempty_interconnect_string(index, kind, &interconnect.config, "id")?;
            if let Some(script) = interconnect.config.get("script") {
                if !script.is_sequence() {
                    anyhow::bail!("interconnects[{index}].config.script must be a list of steps");
                }
            }
        }
        other => anyhow::bail!("unsupported interconnect type '{other}'"),
    }
    Ok(())
}

pub(crate) fn reject_unknown_interconnect_config_keys(
    index: usize,
    kind: &str,
    config: &HashMap<String, serde_yaml::Value>,
    allowed: &[&str],
) -> Result<()> {
    let mut unknown: Vec<_> = config
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .collect();
    unknown.sort();
    if let Some(key) = unknown.first() {
        anyhow::bail!("interconnects[{index}].config.{key} is not supported for {kind}");
    }
    Ok(())
}

pub(crate) fn optional_nonempty_interconnect_string<'a>(
    index: usize,
    kind: &str,
    config: &'a HashMap<String, serde_yaml::Value>,
    key: &str,
) -> Result<Option<&'a str>> {
    let Some(value) = config.get(key) else {
        return Ok(None);
    };
    let Some(value) = value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        anyhow::bail!("interconnects[{index}].config.{key} must be a non-empty string for {kind}");
    };
    Ok(Some(value))
}

pub(crate) fn yaml_str_key(key: &str) -> serde_yaml::Value {
    serde_yaml::Value::String(key.to_string())
}

/// `from_str` accepts `size: 1024` as a string field; `from_value` does not.
/// Walk mappings and stringify numeric `size` so include-merge can deserialize
/// without a YAML text round-trip.
pub(crate) fn coerce_yaml_size_numbers(value: &mut serde_yaml::Value) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            let size_key = yaml_str_key("size");
            if let Some(serde_yaml::Value::Number(n)) = map.get(&size_key) {
                let s = n.to_string();
                map.insert(size_key, serde_yaml::Value::String(s));
            }
            for (_, v) in map.iter_mut() {
                coerce_yaml_size_numbers(v);
            }
        }
        serde_yaml::Value::Sequence(seq) => {
            for v in seq {
                coerce_yaml_size_numbers(v);
            }
        }
        _ => {}
    }
}

pub(crate) fn mapping_field<'a>(value: &'a serde_yaml::Value, key: &str) -> Option<&'a str> {
    value.as_mapping()?.get(yaml_str_key(key))?.as_str()
}

pub(crate) fn take_includes(doc: &mut serde_yaml::Value) -> Result<Vec<String>> {
    let Some(map) = doc.as_mapping_mut() else {
        return Ok(Vec::new());
    };
    let Some(value) = map.remove(yaml_str_key("include")) else {
        return Ok(Vec::new());
    };
    if matches!(value, serde_yaml::Value::Null) {
        return Ok(Vec::new());
    }
    let include: ChipInclude =
        serde_yaml::from_value(value).context("include must be a string or a list of strings")?;
    Ok(include.paths().to_vec())
}

pub(crate) fn merge_seq_by(
    base: serde_yaml::Value,
    overlay: serde_yaml::Value,
    field: &str,
) -> Result<serde_yaml::Value> {
    let mut items = match base {
        serde_yaml::Value::Null => Vec::new(),
        serde_yaml::Value::Sequence(seq) => seq,
        other => anyhow::bail!("expected a sequence while merging {field}, got {other:?}"),
    };
    let overlay = match overlay {
        serde_yaml::Value::Null => return Ok(serde_yaml::Value::Sequence(items)),
        serde_yaml::Value::Sequence(seq) => seq,
        other => anyhow::bail!("expected a sequence while merging {field}, got {other:?}"),
    };
    for item in overlay {
        if let Some(id) = mapping_field(&item, field).map(str::to_string) {
            if let Some(existing) = items
                .iter_mut()
                .find(|entry| mapping_field(entry, field) == Some(id.as_str()))
            {
                *existing = item;
                continue;
            }
        }
        items.push(item);
    }
    Ok(serde_yaml::Value::Sequence(items))
}

pub(crate) fn merge_yaml_maps(
    base: serde_yaml::Value,
    overlay: serde_yaml::Value,
) -> serde_yaml::Value {
    let mut map = match base {
        serde_yaml::Value::Mapping(map) => map,
        _ => serde_yaml::Mapping::new(),
    };
    if let serde_yaml::Value::Mapping(overlay) = overlay {
        for (key, value) in overlay {
            map.insert(key, value);
        }
    }
    serde_yaml::Value::Mapping(map)
}

pub(crate) fn merge_chip_yaml(
    base: serde_yaml::Value,
    overlay: serde_yaml::Value,
) -> Result<serde_yaml::Value> {
    let mut base_map = match base {
        serde_yaml::Value::Mapping(map) => map,
        serde_yaml::Value::Null => serde_yaml::Mapping::new(),
        other => anyhow::bail!("chip YAML must be a mapping, got {other:?}"),
    };
    let overlay_map = match overlay {
        serde_yaml::Value::Mapping(map) => map,
        serde_yaml::Value::Null => return Ok(serde_yaml::Value::Mapping(base_map)),
        other => anyhow::bail!("chip YAML must be a mapping, got {other:?}"),
    };
    for (key, value) in overlay_map {
        let key_name = key.as_str().unwrap_or("");
        let merged = match key_name {
            "include" => continue,
            "peripherals" => merge_seq_by(
                base_map.remove(&key).unwrap_or(serde_yaml::Value::Null),
                value,
                "id",
            )?,
            "memory_regions" => merge_seq_by(
                base_map.remove(&key).unwrap_or(serde_yaml::Value::Null),
                value,
                "name",
            )?,
            "pins" | "analog_pins" => merge_yaml_maps(
                base_map.remove(&key).unwrap_or(serde_yaml::Value::Null),
                value,
            ),
            _ => value,
        };
        base_map.insert(key, merged);
    }
    Ok(serde_yaml::Value::Mapping(base_map))
}

pub(crate) fn expand_chip_includes(
    path: &Path,
    content: &str,
    stack: &mut Vec<PathBuf>,
) -> Result<serde_yaml::Value> {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if stack.contains(&canon) {
        anyhow::bail!("cycle detected in chip YAML include of {}", path.display());
    }
    stack.push(canon);
    let result = (|| {
        let mut doc: serde_yaml::Value =
            serde_yaml::from_str(content).context("Failed to parse Chip Descriptor YAML")?;
        let includes = take_includes(&mut doc)?;
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut merged = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
        for rel in includes {
            let inc_path = dir.join(&rel);
            if !inc_path.is_file() {
                anyhow::bail!("chip YAML include not found: {}", inc_path.display());
            }
            let inc_content = std::fs::read_to_string(&inc_path).with_context(|| {
                format!("Failed to read chip YAML include {}", inc_path.display())
            })?;
            let included = expand_chip_includes(&inc_path, &inc_content, stack)?;
            merged = merge_chip_yaml(merged, included)?;
        }
        merge_chip_yaml(merged, doc)
    })();
    stack.pop();
    result
}

impl ChipDescriptor {
    /// Every pad this part can hand to an ADC, with the peripheral and channel
    /// that sample it.
    ///
    /// Two descriptor tables can carry the answer, and both are datasheet
    /// truth transcribed from the same pinout:
    ///
    /// * `analog_pins:` — the dedicated table, valid on a chip that declares no
    ///   authoritative `pins:` map, and the only place to name an analog pad
    ///   whose GPIO port is not transcribed.
    /// * `pins: { <pad>: { functions: [{ type: adc, peripheral, channel }] } }`
    ///   — the pin table's own alternate-function list, already present on
    ///   parts that transcribe their full pinout.
    ///
    /// The union is what the analog router uses, so a part that publishes an
    /// ADC function in its pin table needs no duplicate `analog_pins:` block.
    /// `analog_pins:` wins when both name a pad, and [`Self::analog_pin_conflicts`]
    /// reports the disagreement rather than letting one table silently win.
    pub fn analog_pin_table(&self) -> std::collections::BTreeMap<String, AdcPinFn> {
        let mut table = std::collections::BTreeMap::new();
        for (pad, loc) in &self.pins {
            for function in &loc.functions {
                if function.r#type != "adc" {
                    continue;
                }
                let (Some(peripheral), Some(channel)) = (&function.peripheral, function.channel)
                else {
                    continue;
                };
                table.insert(
                    pad.clone(),
                    AdcPinFn {
                        peripheral: peripheral.clone(),
                        channel,
                    },
                );
            }
        }
        for (pad, pin) in &self.analog_pins {
            table.insert(pad.clone(), pin.clone());
        }
        table
    }

    /// Pads that `analog_pins:` and the `pins:` alternate-function list assign
    /// to different ADC inputs, as `(pad, analog_pins, pin_functions)`.
    ///
    /// A descriptor that answers "which channel samples this pad?" twice with
    /// two different numbers is a transcription bug, not a preference. Keeping
    /// the check here lets a test fail on the file instead of a board silently
    /// converting the wrong node.
    pub fn analog_pin_conflicts(&self) -> Vec<(String, AdcPinFn, AdcPinFn)> {
        let mut conflicts = Vec::new();
        for (pad, explicit) in &self.analog_pins {
            let Some(loc) = self.pins.get(pad) else {
                continue;
            };
            for function in &loc.functions {
                if function.r#type != "adc" {
                    continue;
                }
                let (Some(peripheral), Some(channel)) = (&function.peripheral, function.channel)
                else {
                    continue;
                };
                let derived = AdcPinFn {
                    peripheral: peripheral.clone(),
                    channel,
                };
                if &derived != explicit {
                    conflicts.push((pad.clone(), explicit.clone(), derived));
                }
            }
        }
        conflicts
    }

    /// Is this an ESP32-S2 (Xtensa LX7) part?
    ///
    /// The S2 is a single-core LX7 with a different memory/peripheral map from
    /// both the classic dual-core ESP32 and the S3. Keep its constructor
    /// dispatch explicit so it cannot fall through to the classic ESP32 bank.
    pub fn is_esp32s2(&self) -> bool {
        self.arch == Arch::Xtensa && self.name.starts_with("esp32s2")
    }

    /// Is this an ESP32-S3 (Xtensa LX7) part?
    ///
    /// The S3 needs its own memory map — DROM 0x3C00_xxxx, DRAM 0x3FC8_xxxx,
    /// IROM 0x4200_xxxx, IRAM 0x4037_xxxx — and the classic ESP32 (LX6) setup
    /// loads none of an S3 image's segments. Every caller that has to choose
    /// between those two setups asks this question, and the answer lives here
    /// because it was previously answered twice, differently:
    /// `crates/wasm` matched `name.starts_with("esp32s3")` and the CLI's `test`
    /// command matched `name == "esp32s3"` exactly. So `esp32s3-zero` — a
    /// shipped board variant — booted in the browser and died with a memory
    /// violation under `labwired test`, and no S3 board variant could be
    /// covered by a CLI gate at all.
    pub fn is_esp32s3(&self) -> bool {
        self.arch == Arch::Xtensa && self.name.starts_with("esp32s3")
    }

    /// Is this an Espressif Xtensa part (classic ESP32 or an S3 variant)?
    ///
    /// Those get the code-built ESP32 memory map, mask-ROM thunks at
    /// `0x4000_0000` and a second core. Any other Xtensa chip — e.g. the
    /// imported Renode sample controller, whose RAM sits at `0x4000_0000` —
    /// must get none of that: its bus comes from its own descriptor.
    pub fn is_espressif_xtensa(&self) -> bool {
        self.arch == Arch::Xtensa && self.name.starts_with("esp32")
    }

    /// Is this an ESP8266EX (single-core Xtensa LX106, CALL0 ABI) part?
    ///
    /// Not an [`Self::is_espressif_xtensa`] part: the ESP8266 has neither the
    /// ESP32 memory map nor a second core, so every dispatch site asks this
    /// first and builds the code-wired ESP8266 bank instead
    /// (`system::xtensa::configure_xtensa_esp8266`).
    pub fn is_esp8266(&self) -> bool {
        self.arch == Arch::Xtensa && self.name.starts_with("esp8266")
    }

    pub fn from_file<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path)?;

        if path.extension().is_some_and(|ext| ext == "json") {
            let ir: labwired_ir::IrDevice = serde_json::from_str(&content)
                .with_context(|| format!("Failed to parse Strict IR from {:?}", path))?;
            Ok(Self::from(ir))
        } else {
            let parsed: serde_yaml::Value =
                serde_yaml::from_str(&content).context("Failed to parse Chip Descriptor YAML")?;
            if !parsed
                .as_mapping()
                .is_some_and(|m| m.contains_key(yaml_str_key("include")))
            {
                return serde_yaml::from_str(&content)
                    .context("Failed to parse Chip Descriptor YAML");
            }
            let mut stack = Vec::new();
            let mut value = expand_chip_includes(path, &content, &mut stack)?;
            // YAML `size: 1024` is a number; `PeripheralConfig.size` is a
            // string (`"1024"` / `"1KB"`). `from_str` coerces; `from_value`
            // does not. Coerce in-place so we never round-trip through text.
            coerce_yaml_size_numbers(&mut value);
            serde_yaml::from_value(value).context("Failed to parse Chip Descriptor YAML")
        }
    }

    /// Resolve a `chip:` field. A bare name (`stm32f103`) is one of the chips
    /// bundled with the CLI; anything containing a separator or a YAML
    /// extension is a path relative to `base_dir`, for custom silicon.
    ///
    /// Built-in names exist so a project onboarding LabWired does not have to
    /// vendor a copy of our chip descriptor — a copy that silently keeps the
    /// bugs we have since fixed.
    pub fn resolve(spec: &str, base_dir: &Path) -> Result<Self> {
        Self::resolve_with(spec, base_dir, &|_| None)
    }

    /// Like [`Self::resolve`], but bare names not found among the built-ins are
    /// offered to `plugin_chips` (chip name → embedded YAML) before giving up.
    /// Built-ins win over plugin chips; path-like specs bypass the closure
    /// entirely; plugin YAML is parsed with the same [`ChipDescriptor`] schema
    /// as built-ins.
    pub fn resolve_with(
        spec: &str,
        base_dir: &Path,
        plugin_chips: &dyn Fn(&str) -> Option<&'static str>,
    ) -> Result<Self> {
        if is_builtin_chip_spec(spec) {
            let builtin = embedded_chip_yaml(spec);
            let source = if builtin.is_some() {
                "built-in"
            } else {
                "plugin"
            };
            if let Some(yaml) = builtin.or_else(|| plugin_chips(spec)) {
                return serde_yaml::from_str(yaml)
                    .with_context(|| format!("Failed to parse {source} chip descriptor '{spec}'"));
            }
            if MOVED_CHIP_NAMES.contains(&spec) {
                anyhow::bail!(
                    "chip '{spec}' is not part of the open catalog; it requires labwired-pro"
                );
            }
            anyhow::bail!(
                "unknown built-in chip '{spec}'. Available: {}. \
                 To use your own descriptor, give a path such as './chip.yaml'.",
                BUILTIN_CHIP_NAMES.join(", ")
            );
        }
        Self::from_file(base_dir.join(spec))
    }
}

/// True when `spec` names a built-in chip rather than a descriptor file.
pub fn is_builtin_chip_spec(spec: &str) -> bool {
    !spec.contains('/')
        && !spec.contains('\\')
        && !spec.ends_with(".yaml")
        && !spec.ends_with(".yml")
        && !spec.ends_with(".json")
}

// BUILTIN_CHIP_NAMES + embedded_chip_yaml(), generated from configs/chips/ by
// build.rs. They used to be two hand-written lists that had to agree with each
// other and with the directory; the directory is now the registry, so there is
// nothing left to keep in step. See build.rs for why ci-fixture-* is excluded.
include!(concat!(env!("OUT_DIR"), "/builtin_chips.rs"));

/// Chips that moved to the private `labwired-ip` repo. Kept so users get a
/// pointed error instead of "unknown chip". Empty until the first chip
/// migrates; `resolve`/`resolve_with` check it before the unknown-chip error.
pub const MOVED_CHIP_NAMES: &[&str] = &[];

impl From<labwired_ir::IrDevice> for ChipDescriptor {
    fn from(ir: labwired_ir::IrDevice) -> Self {
        let ir_arch = ir.arch.to_uppercase();
        let arch = match ir_arch.as_str() {
            "CM3" | "CM4" | "CM7" | "ARM" => Arch::Arm,
            "RISCV" | "RV32" => Arch::RiscV,
            "XTENSA" | "LX7" | "LX6" | "LX106" => Arch::Xtensa,
            _ => Arch::Arm, // Default to Arm for CMSIS-SVD
        };
        // CMSIS-SVD carries the exact core ("CM3", "CM4", "CM33", ...);
        // preserve it so core-specific bus behavior (bit-band) can be gated.
        let core = ir_arch
            .strip_prefix("CM")
            .map(|rest| format!("cortex-m{}", rest.to_lowercase()));

        let flash = ir
            .memory_regions
            .get("FLASH")
            .map(|r| MemoryRange {
                base: r.base,
                // r.size is already a byte count; it used to be formatted to
                // "<n>B" purely so this field could hold a String, then parsed
                // straight back at every read. That round-trip is gone.
                size: r.size,
                cpu_writes: CpuWritePolicy::Allow,
            })
            .unwrap_or(MemoryRange {
                base: 0,
                size: 0,
                cpu_writes: CpuWritePolicy::Allow,
            });

        let ram = ir
            .memory_regions
            .get("RAM")
            .map(|r| MemoryRange {
                base: r.base,
                // r.size is already a byte count; it used to be formatted to
                // "<n>B" purely so this field could hold a String, then parsed
                // straight back at every read. That round-trip is gone.
                size: r.size,
                cpu_writes: CpuWritePolicy::Allow,
            })
            .unwrap_or(MemoryRange {
                base: 0,
                size: 0,
                cpu_writes: CpuWritePolicy::Allow,
            });

        Self {
            schema_version: default_schema_version(),
            name: ir.name,
            arch,
            core,
            // An SVD/IR document describes a register map, not a clock tree —
            // it has no core frequency to carry over. `0` is the honest answer
            // ("undeclared"); attach sites keep their historical default for it
            // rather than inventing a number here.
            cpu_hz: 0,
            flash,
            ram,
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: ir
                .peripherals
                .into_values()
                .map(|p| {
                    let ir_p_name = p.name.clone();
                    let ir_p_base = p.base_address;
                    PeripheralConfig {
                        id: ir_p_name,
                        r#type: "strict_ir_internal".to_string(),
                        base_address: ir_p_base,
                        size: None,
                        irq: None,
                        irq_controller: None,
                        clock: None,
                        config: std::collections::HashMap::from([(
                            "internal_ir_peripheral".to_string(),
                            serde_yaml::to_value(p).unwrap(),
                        )]),
                    }
                })
                .collect(),
            pins: std::collections::BTreeMap::new(),
            analog_pins: Default::default(),
            io_voltage_v: None,
            gpio_input_thresholds: None,
            reset_input: None,
            supply_monitor: None,
            include: None,
        }
    }
}

#[cfg(test)]
#[path = "lib_pin_map_tests.rs"]
mod pin_map_tests;

#[cfg(test)]
#[path = "lib_builtin_chip_tests.rs"]
mod builtin_chip_tests;

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod cpu_writes_tests {
    use super::*;

    #[test]
    fn memory_range_defaults_to_allow() {
        let r: MemoryRange = serde_yaml::from_str("base: 0x08000000\nsize: \"1MB\"\n").unwrap();
        assert_eq!(r.cpu_writes, CpuWritePolicy::Allow);
    }

    #[test]
    fn memory_range_parses_fault_and_warn() {
        let r: MemoryRange =
            serde_yaml::from_str("base: 0x08000000\nsize: \"1MB\"\ncpu_writes: fault\n").unwrap();
        assert_eq!(r.cpu_writes, CpuWritePolicy::Fault);
        let w: MemoryRange =
            serde_yaml::from_str("base: 0x20000000\nsize: \"96KB\"\ncpu_writes: warn\n").unwrap();
        assert_eq!(w.cpu_writes, CpuWritePolicy::Warn);
    }

    #[test]
    fn allow_is_not_serialized() {
        let r = MemoryRange {
            base: 0x0800_0000,
            size: 1024,
            cpu_writes: CpuWritePolicy::Allow,
        };
        let s = serde_yaml::to_string(&r).unwrap();
        assert!(!s.contains("cpu_writes"), "{s}");
        let f = MemoryRange {
            base: 0x0800_0000,
            size: 1024,
            cpu_writes: CpuWritePolicy::Fault,
        };
        let s = serde_yaml::to_string(&f).unwrap();
        assert!(s.contains("cpu_writes: fault"), "{s}");
    }
}
