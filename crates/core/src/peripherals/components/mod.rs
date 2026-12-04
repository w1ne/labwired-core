// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

pub mod atecc608a;
pub mod bg770a;
pub mod bt201;
pub mod can_testers;
pub mod cyw43439;
pub mod declarative_analog;
pub mod declarative_analog_mux;
pub mod declarative_artifact;
pub mod declarative_display;
pub mod declarative_display_gpio;
pub mod declarative_expr;
pub mod declarative_gpio;
pub mod declarative_h_bridge;
pub mod declarative_i2c;
mod declarative_integer;
pub mod declarative_led_matrix;
pub mod declarative_led_strip;
pub mod declarative_logic;
pub mod declarative_onewire;
pub mod declarative_part_group;
pub mod declarative_pwm_servo;
pub mod declarative_regs;
pub mod declarative_resistance;
pub mod declarative_segment_display;
pub mod declarative_spi;
pub mod declarative_stepper;
pub mod declarative_transceiver;
pub mod declarative_uart;
pub mod drv2605;
pub mod dvp_sensor;
pub mod esp32c3_esp_at;
pub mod gpio_schedule;
pub mod i2c_factory;
pub mod i80_panel;
pub mod ili9341_parallel;
pub mod inmp441;
pub mod iolink_master;
#[cfg(feature = "iolink-native")]
pub mod iolink_native;
pub mod iolink_station;
pub mod lcd1602;
pub mod max30102;
pub mod mcp2515;
pub mod microsd;
pub mod mlx90640;
/// Shared fixture for the per-controller TCA9548A coverage tests. Each I²C
/// controller family exercises the switch from its OWN test module (the
/// register offsets and command opcodes are private there), so the switch
/// topology under test lives here rather than being copied six times.
#[cfg(test)]
pub(crate) mod mux_fixture;
pub mod nau88l21;
pub mod ov3660;
pub mod pn532;
pub mod rc522;
pub mod rule_machine;
pub mod sensirion;
pub mod seven_seg_font;
pub mod shm_i2c;
pub mod sps30;
pub mod st7735_color;
pub mod st7920;
pub mod supply;
pub mod supply_domain;
pub mod tca9548a;
pub mod tcs3200;
pub mod tiol112;
pub mod tm1637_trace;
pub mod ydlidar;

pub use bg770a::QuectelBg770a;
pub use bt201::Bt201;
pub use declarative_display::{
    ili9341, pcd8544, rm67162_gpio_dc, rm67162_hw_dcx, sh1107, ssd1306, ssd1306_128x32,
    ssd1680_tricolor_290, st7789, uc8151d_tricolor_290, DcWiring, DeclarativeDisplayKit,
    GenericDisplay, PlaneView,
};
pub use declarative_gpio::DeclarativeGpioDevice;
pub use declarative_i2c::{DeclarativeI2cKit, GenericI2cDevice};
pub use declarative_led_strip::{
    apa102, ws2812, DeclarativeLedStripKit, GenericLedStrip, LedPixel,
};
pub use declarative_logic::DeclarativeLogicDevice;
pub use declarative_pwm_servo::{LedcServoDriver, McpwmServoDriver, Servo, ServoCal};
pub use declarative_spi::{DeclarativeSpiKit, GenericSpiDevice};
pub use drv2605::{Drv2605, DRV2605_ADDR};
pub use dvp_sensor::DvpSensor;
pub use i2c_factory::{
    build_external_i2c_device, build_i2c_device, build_i2c_tree, i2c_mux_child_ids,
    is_i2c_mux_type, validate_i2c_mux_topology,
};
pub use i80_panel::I80Panel;
pub use ili9341_parallel::{Ili9341Parallel, ParallelPins};
pub use iolink_master::{
    IolinkComSpeed, IolinkFrameKind, IolinkLinkState, IolinkMaster, IolinkXfer,
};
pub use lcd1602::Lcd1602;
pub use max30102::{Max30102, MAX30102_ADDR};
pub use mlx90640::{Mlx90640, ThermalScene, MLX90640_ADDR};
pub use nau88l21::Nau88l21;
pub use ov3660::{Ov3660, Ov3660Sccb, OV3660_PID, OV3660_SCCB_ADDR};
pub use rule_machine::{RuleCtx, RuleMachine};
pub use shm_i2c::ShmI2c;
pub use sps30::{Sps30, SPS30_ADDR};
pub use tca9548a::Tca9548a;

pub mod bmi270_spi;
