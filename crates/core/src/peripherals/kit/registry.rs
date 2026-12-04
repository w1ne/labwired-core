// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! The single source of truth for migrated peripherals.
//!
//! To add or migrate a peripheral: implement [`super::PeripheralKit`] for
//! it (typically as a unit struct living next to the model), expose a
//! `pub static` instance, and append it to the [`kits`] slice below. The
//! peripheral_kit_gate test verifies each entry is well-formed and unique;
//! the manifest generator (`labwired-peripherals-manifest`) iterates this
//! slice to produce `peripherals-manifest.json` for the playground.

use super::PeripheralKit;
use crate::peripherals::components;

/// All peripherals that have migrated to the [`PeripheralKit`] contract.
/// Peripherals not listed here still use the legacy hand-written arms in
/// `bus/mod.rs` — both paths coexist during migration.
pub static KITS: &[&'static dyn PeripheralKit] = &[
    &components::esp32c3_esp_at::ESP_AT_KIT,
    &components::bg770a::BG770A_KIT,
    &components::declarative_uart::NEO6M_KIT,
    &components::ydlidar::YDLIDAR_KIT,
    &components::declarative_i2c::ADXL345_I2C_KIT,
    &components::declarative_i2c::INA219_KIT,
    &components::declarative_i2c::ADS1115_KIT,
    &components::declarative_i2c::DS3231_KIT,
    &components::declarative_gpio::HX711_KIT,
    &components::declarative_i2c::BNO055_KIT,
    &components::declarative_uart::HC05_KIT,
    &components::declarative_spi::NRF24L01_KIT,
    &components::microsd::MICROSD_KIT,
    &components::st7920::ST7920_KIT,
    &components::mcp2515::MCP2515_KIT,
    &components::declarative_i2c::MPU6050_KIT,
    &components::declarative_i2c::MMA8451Q_KIT,
    &components::declarative_i2c::BME280_KIT,
    &components::declarative_i2c::AHT20_KIT,
    &components::declarative_i2c::BMP280_KIT,
    &components::declarative_i2c::PCF8574_KIT,
    &components::rc522::RC522_KIT,
    &components::atecc608a::ATECC608A_KIT,
    &components::pn532::PN532_KIT,
    &components::declarative_spi::LORA_SX1278_KIT,
    &components::declarative_uart::SIM800L_KIT,
    // BT201 (Jieli KT1025A) dual-mode Bluetooth module: hand-written, because
    // the part has link state and a transparent data path, not a table.
    &components::bt201::BT201_KIT,
    // CYW43439 (Pico W radio): gSPI on the RP2040/RP2350 PIO, bit level.
    &components::cyw43439::CYW43439_KIT,
    &components::declarative_display::SSD1306_KIT,
    &components::declarative_display::SSD1306_128X32_KIT,
    &components::declarative_display::SH1107_KIT,
    &components::declarative_display::ILI9341_KIT,
    &components::declarative_display::ILI9488_KIT,
    &components::declarative_display::RM67162_KIT,
    &components::declarative_display::ST7789_KIT,
    &components::inmp441::INMP441_KIT,
    &components::ili9341_parallel::ILI9341_PARALLEL_KIT,
    // OV3660 camera: SCCB on I²C plus DVP frames into the ESP32-S3 LCD_CAM.
    &components::ov3660::OV3660_KIT,
    &components::declarative_display::SSD1680_TRICOLOR_290_KIT,
    &components::declarative_display::UC8151D_TRICOLOR_290_KIT,
    &components::declarative_spi::SN74HC165_KIT,
    &components::declarative_spi::HC595_7SEG_KIT,
    &components::declarative_display::PCD8544_KIT,
    &components::iolink_master::IOLINK_MASTER_KIT,
    &components::tiol112::TIOL112_KIT,
    // The analog plants. Every one of these was a hand-written Rust model until
    // the `analog_source` primitive grew a `formula:` (the two that ARE
    // equations — a CdS power law and an NTC beta equation) and more than one
    // stimulus channel (the LiPo charger). Their descriptors live in
    // configs/devices/*.yaml; the models are deleted, and
    // `analog_plant_migration_parity` sweeps each one's full input range
    // against the arithmetic the deleted model performed.
    &components::declarative_analog::NTC_THERMISTOR_KIT,
    &components::declarative_analog::TMP36_KIT,
    &components::declarative_analog::MCP9700_KIT,
    &components::declarative_analog::MCP9701_KIT,
    &components::declarative_analog::POTENTIOMETER_KIT,
    &components::declarative_analog::LIPO_CHARGER_KIT,
    &components::declarative_analog::LDR_KIT,
    &components::declarative_analog::MQ6_KIT,
    &components::declarative_analog::GP2Y0A21_KIT,
    &components::declarative_analog::SOIL_MOISTURE_KIT,
    &components::declarative_spi::HC595_KIT,
    &components::declarative_i2c::VL53L1X_KIT,
    // Leo air-quality board sensors (ESP32-C3 I²C).
    &components::declarative_i2c::SCD41_KIT,
    &components::declarative_i2c::SGP41_KIT,
    &components::sps30::SPS30_KIT,
    &components::declarative_i2c::LSM303AGR_ACCEL_KIT,
    &components::declarative_i2c::LSM303AGR_MAG_KIT,
    &components::declarative_spi::MAX7219_KIT,
    &components::lcd1602::LCD1602_KIT,
    // Declarative I²C devices — model lives entirely in configs/devices/*.yaml,
    // interpreted by the generic GenericI2cDevice (zero per-part Rust). VEML7700
    // was migrated here from a hand-written model; the model survives only as the
    // byte-parity oracle (components::veml7700, #[cfg(test)]).
    &components::declarative_i2c::SHT31_KIT,
    &components::declarative_i2c::MCP9808_KIT,
    &components::declarative_i2c::BH1750_KIT,
    &components::declarative_i2c::VEML7700_KIT,
    // TMP102 (register-pointer + drift) and PCA9685 (byte register file + servo
    // observable) were migrated from hand-written models; those survive only as
    // the byte-parity oracles (pca9685_tmp102_parity.rs).
    &components::declarative_i2c::TMP102_KIT,
    &components::declarative_i2c::PCA9685_KIT,
    // VCNL4010: declarative from the start, no hand-written predecessor.
    &components::declarative_i2c::VCNL4010_KIT,
    // VL53L0X: migrated from a hand-written model that is DELETED, not kept as
    // an oracle — its ready flag latched forever with no conversion time, so an
    // oracle would be asserting the bug. See vl53l0x_migration_parity.rs.
    &components::declarative_i2c::VL53L0X_KIT,
    // AS5600 / SHT30 / AT24C256: Tier-1 migrations. Each hand-written model is
    // DELETED, not kept as an oracle — every one of them had a behaviour the
    // descriptor deliberately changes (configuration writes that vanished, an
    // opcode that was never decoded, a page write that never wrapped). See the
    // `*_migration_parity.rs` tests.
    &components::declarative_i2c::AS5600_KIT,
    &components::declarative_i2c::SHT30_KIT,
    &components::declarative_i2c::AT24C256_KIT,
    // TMP117: the same migration. Its model is deleted rather than kept as an
    // oracle — DATA_READY was raised by the arrival of a host stimulus rather
    // than by a conversion, so an oracle would be asserting that. See
    // tmp117_migration_parity.rs.
    &components::declarative_i2c::TMP117_KIT,
    // The Tier-1 gap ports. Each names the primitive its datasheet needed:
    // INA219 a derived source (POWER is a product of two channels), ADS1115 a
    // `source_from` mux (CONVERSION follows CONFIG's MUX bits), MMA8451Q a
    // per-field `scale_from` plus the inverted `zero_unless` standby gate,
    // FXOS8700 the `auto_increment_map` hybrid jump, MLX90614 an SMBus PEC over
    // the whole transaction and a little-endian response word. Their models are
    // DELETED rather than kept as oracles — each had a behaviour that changed
    // deliberately, so an oracle would be asserting it. See the
    // `*_migration_parity.rs` tests.
    &components::declarative_i2c::FXOS8700_KIT,
    &components::declarative_i2c::MLX90614_KIT,
    // Declarative SPI devices — model lives entirely in configs/devices/*.yaml,
    // interpreted by the generic GenericSpiDevice (zero per-part Rust).
    &components::declarative_spi::ADXL345_KIT,
    &components::declarative_spi::BMA400_KIT,
    &components::declarative_spi::MAX31855_KIT,
    &components::declarative_led_strip::APA102_KIT,
    // Migrated from i2c_factory-only → universal kit attach (any MCU).
    &components::declarative_i2c::BMI270_KIT,
    &components::bmi270_spi::BMI270_SPI_KIT,
    &components::max30102::MAX30102_KIT,
    &components::declarative_i2c::CAP1188_KIT,
    &components::drv2605::DRV2605_KIT,
    &components::nau88l21::NAU88L21_KIT,
    &components::mlx90640::MLX90640_KIT,
    // GPIO-group actuators migrated off from_config residual arms.
    &components::servo::SERVO_KIT,
    &components::declarative_led_strip::WS2812_KIT,
    &components::declarative_stepper::STEPPER_KIT,
    &components::h_bridge_motor::H_BRIDGE_MOTOR_KIT,
    // Host-side CAN tools (were residual from_config arms).
    // ams-OSRAM TCS3200 programmable color light-to-frequency converter.
    &components::tcs3200::TCS3200_KIT,
    &components::can_testers::CAN_DIAGNOSTIC_TESTER_KIT,
    &components::can_testers::CAN_UDS_TESTER_KIT,
    &components::can_testers::CAN_LOG_PLAYER_KIT,
    &components::can_testers::CAN_BRIDGE_KIT,
];

/// Every kit: the hand-written [`KITS`] above, plus one derived automatically
/// from each `configs/devices/*.yaml` descriptor that [`KITS`] does not already
/// cover.
///
/// The second half is the part that matters. A descriptor attaches without a
/// kit — `bus::external_devices` finds it on its own — so a part ported to a
/// declarative primitive used to RUN while being absent from
/// `peripherals-manifest.json`, which is the only thing the browser palette
/// reads. Nothing failed: the six parts that sat in that hole
/// (`keypad`, `dht22`, `rotary_encoder`, `hc-sr04`, `dc-motor`, `bldc-motor`)
/// each passed every test they had. `hx711` was in the manifest only because
/// somebody hand-wrote a wrapper for it.
///
/// Deriving the entry instead of hand-writing it means a new YAML part cannot
/// fall out again: it is in the manifest by being a descriptor, not by
/// somebody remembering the second step.
///
/// De-duplication is by `device_type`, and [`KITS`] WINS. A part that already
/// has a hand-written kit (every declarative I²C / SPI / display device does)
/// keeps it, so its manifest bytes and its position in the manifest array are
/// unchanged — only genuinely unrepresented descriptors are appended.
static DERIVED_KITS: std::sync::LazyLock<Vec<Box<dyn PeripheralKit>>> =
    std::sync::LazyLock::new(|| {
        let mut out: Vec<Box<dyn PeripheralKit>> = Vec::new();
        let mut seen: std::collections::HashSet<String> = KITS
            .iter()
            .map(|k| k.metadata().device_type.to_string())
            .collect();
        for yaml in labwired_config::embedded_device_yamls() {
            // A descriptor that does not parse is a build-breaking bug in an
            // in-tree file, not a runtime condition to route around: the
            // `every_embedded_descriptor_is_a_kit` gate would report it as a
            // missing part with no way to see why. Say which file, and stop.
            let descriptor = labwired_config::DeviceDescriptor::from_yaml(yaml)
                .expect("in-tree configs/devices descriptor must parse");
            if seen.insert(descriptor.r#type.clone()) {
                out.push(
                    super::declarative::kit_for_descriptor(&descriptor)
                        .expect("in-tree configs/devices descriptor must yield a kit"),
                );
            }
        }
        out
    });

// The boxes above own derived built-ins for the process lifetime; references
// remain stable without leaking either kits or their nested metadata.
static ALL_KITS: std::sync::LazyLock<Vec<&'static dyn PeripheralKit>> =
    std::sync::LazyLock::new(|| {
        let mut out = KITS.to_vec();
        out.extend(DERIVED_KITS.iter().map(|kit| kit.as_ref()));
        out
    });

/// Borrow the registry slice.
pub fn kits() -> &'static [&'static dyn PeripheralKit] {
    &ALL_KITS
}

/// Build a data-driven analog source through the existing PeripheralKit
/// registry. Co-simulation callers name the same canonical `device_type` used
/// by system manifests; this does not create a second part registry.
pub fn build_analog_source(
    device_type: &str,
    channel: u8,
) -> anyhow::Result<Box<dyn crate::bus::sim_inputs::AnalogSource>> {
    let kit = kits()
        .iter()
        .find(|kit| kit.metadata().device_type == device_type)
        .ok_or_else(|| anyhow::anyhow!("unknown analog-source device type '{device_type}'"))?;
    kit.build_analog_source(channel)?.ok_or_else(|| {
        anyhow::anyhow!("device type '{device_type}' is not a registered analog_source")
    })
}

/// Legacy `type:` spellings that predate the canonical `device_type` and are
/// still accepted. These used to be understood only by the ESP32-classic attach
/// arm, which meant the same manifest resolved on one chip and was skipped as
/// "unsupported" on every other — resolving them here instead makes them mean
/// the same thing on every MCU. Nothing in the repo emits them; the list exists
/// so a hand-written manifest that already worked keeps working, and it should
/// not grow.
const TYPE_ALIASES: &[(&str, &str)] = &[
    ("epd-2in9-tricolor", "ssd1680_tricolor_290"),
    ("gxepd2_290_c90c", "ssd1680_tricolor_290"),
    ("epd-2in9-uc8151d", "uc8151d_tricolor_290"),
    // DRV2605L is the same die / register map for simulation purposes.
    ("drv2605l", "drv2605"),
    // Underscore spelling of the parallel ILI9341 kit.
    ("ili9341_16bit", "ili9341-16bit"),
    // Hobby servo calibrations as top-level type strings.
    ("sg90", "servo"),
    ("mg996r", "servo"),
    ("mg995", "servo"),
    ("mg90s", "servo"),
    // WS2812 synonym for neopixel kit.
    ("ws2812", "neopixel"),
    // Stepper family aliases share a generic pin-driven primitive.
    ("a4988", "stepper"),
    ("drv8825", "stepper"),
    ("tmc2209", "stepper"),
    ("nema17", "stepper"),
    ("uln2003", "stepper"),
    ("stepper-28byj48", "stepper"),
    // H-bridge family.
    ("tb6612", "l298n"),
    ("l293d", "l298n"),
    ("bts7960", "l298n"),
    ("ibt-2", "l298n"),
    ("ibt2", "l298n"),
    // A fader is a pot. Same three-terminal carbon track and the same wiper
    // voltage the ADC reads; only the mechanism the human touches differs, and
    // the catalog keeps them apart for the BODY (an 88mm fader is not a 9.53mm
    // trimmer), not for the electrical model.
    ("slide-potentiometer", "potentiometer"),
    // 240x240 glass on the same ST7789 kit as the 170x320 catalog module;
    // crop comes from twin config (col_offset/row_offset/cols/rows).
    ("st7789-240x240", "st7789-170x320"),
    // CAN diagnostic one-shot injector alias.
    ("uds-diagnostic-tester", "can-diagnostic-tester"),
];

/// Calibration defaults for aliases; explicit placement values take precedence.
const ALIAS_PARAM_DEFAULTS: &[(&str, &str, &str)] = &[
    ("tmc2209", "microsteps", "16"),
    ("a4988", "mode", "step_dir"),
    ("drv8825", "mode", "step_dir"),
    ("tmc2209", "mode", "step_dir"),
    ("nema17", "mode", "step_dir"),
    ("uln2003", "mode", "coil"),
    ("stepper-28byj48", "mode", "coil"),
];
pub(crate) fn alias_param_default(alias: &str, key: &str) -> Option<&'static str> {
    ALIAS_PARAM_DEFAULTS
        .iter()
        .find(|(a, k, _)| *a == alias && *k == key)
        .map(|(_, _, v)| *v)
}

/// Resolve a `device_type` spelling to its canonical form.
///
/// This is the ONE home for alias resolution. Anything that decides "is this
/// binding the device I want?" must go through here rather than matching the
/// legacy spelling itself — a second copy of the table is invisible until
/// somebody authors a manifest with the one row that copy left out, and then
/// the device is simply not found. Unknown spellings pass through unchanged so
/// the caller's own "not found" path still reports the string the author wrote.
pub fn canonical_device_type(device_type: &str) -> &str {
    TYPE_ALIASES
        .iter()
        .find(|(alias, _)| *alias == device_type)
        .map_or(device_type, |(_, canonical)| *canonical)
}

/// Every `device_type` spelling the engine accepts — canonical kit types plus
/// the legacy aliases. Ordered and de-duplicated.
pub fn known_device_types() -> Vec<String> {
    let mut out: Vec<String> = kits()
        .iter()
        .map(|k| k.metadata().device_type.to_string())
        .chain(TYPE_ALIASES.iter().map(|(alias, _)| alias.to_string()))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Lookup a kit by the `device_type` string used in `system.yaml`.
pub fn lookup(device_type: &str) -> Option<&'static dyn PeripheralKit> {
    let canonical = canonical_device_type(device_type);
    kits()
        .iter()
        .copied()
        .find(|k| k.metadata().device_type == canonical)
}
