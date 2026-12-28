// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! An `onewire_device` part placed on an MCU GPIO pad, driven through the
//! machine clock (w1ne/labwired#4668 defect 1).
//!
//! Before the generic attach arm, `SystemBus::from_config` failed for any
//! `primitive: onewire_device` placement with "unknown primitive". Here the
//! host side of the bus is the MCU output register of PC0 (the level the
//! firmware drives, a released line reading high), and the line is read back
//! through the PC0 input register the CPU loads. Time moves only through
//! `Machine::advance`.
//!
//! Host timing is the standard-speed master timing of the Maxim DS18B20
//! datasheet rev. 6 (reset >= 480 us, presence sampled 70 us after release,
//! write-1 low 6 us, write-0 low 60 us, read sampled 15 us after the fall).

use super::tier2_device_pins::{machine_with_devices, pad, placed, run, IdleCpu};
use labwired_core::{Bus, Machine};

/// `configs/systems/nucleo-l476rg.yaml` runs the core at `cpu_hz: 4_000_000`.
const CYCLES_PER_US: u64 = 4;
const DQ: &str = "PC0";

/// Dallas/Maxim CRC-8 (x^8 + x^5 + x^4 + 1, LSB first), written here from the
/// datasheet so the test does not trust the engine's own CRC.
fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        let mut b = byte;
        for _ in 0..8 {
            let mix = (crc ^ b) & 1;
            crc >>= 1;
            if mix != 0 {
                crc ^= 0x8C;
            }
            b >>= 1;
        }
    }
    crc
}

/// The bus master, bit-banging PC0 through the MCU output register.
struct Host {
    m: Machine<IdleCpu>,
    odr: (u64, u8),
}

impl Host {
    fn new(m: Machine<IdleCpu>) -> Self {
        let odr = labwired_core::bus::SystemBus::resolve_pin_odr_pub(&m.bus, DQ)
            .expect("PC0 is a GPIO output on this chip");
        let mut host = Self { m, odr };
        host.configure_open_drain();
        host.drive(true);
        host.wait(1_000);
        host
    }
    /// What firmware does first. An L476 pad resets to analog, or to input once
    /// a device pull-up is attached, and neither drives the line from ODR.
    fn configure_open_drain(&mut self) {
        let (odr, bit) = self.odr;
        let port = odr - 0x14;
        let moder = self.m.bus.read_u32(port).expect("MODER reads back");
        let moder = (moder & !(3 << (2 * bit))) | (1 << (2 * bit));
        let otyper = self.m.bus.read_u32(port + 4).expect("OTYPER reads back");
        self.m.bus.write_u32(port + 4, otyper | (1 << bit)).unwrap();
        self.m.bus.write_u32(port, moder).unwrap();
    }
    fn drive(&mut self, high: bool) {
        let (addr, bit) = self.odr;
        let word = self.m.bus.read_u32(addr).expect("ODR reads back");
        let word = if high {
            word | (1 << bit)
        } else {
            word & !(1 << bit)
        };
        self.m.bus.write_u32(addr, word).expect("ODR write");
    }
    fn wait(&mut self, us: u64) {
        run(&mut self.m, us * CYCLES_PER_US);
    }
    fn line(&mut self) -> bool {
        pad(&mut self.m, DQ)
    }
    /// Reset pulse; returns whether a presence pulse was seen.
    fn reset(&mut self) -> bool {
        self.drive(false);
        self.wait(480);
        self.drive(true);
        self.wait(70);
        let presence = !self.line();
        self.wait(410);
        presence
    }
    fn write_bit(&mut self, bit: bool) {
        self.drive(false);
        if bit {
            self.wait(6);
            self.drive(true);
            self.wait(64);
        } else {
            self.wait(60);
            self.drive(true);
            self.wait(10);
        }
    }
    fn read_bit(&mut self) -> bool {
        self.drive(false);
        self.wait(6);
        self.drive(true);
        self.wait(9);
        let bit = self.line();
        self.wait(55);
        bit
    }
    fn write(&mut self, byte: u8) {
        for bit in 0..8 {
            self.write_bit(byte >> bit & 1 == 1);
        }
    }
    fn read(&mut self) -> u8 {
        (0..8).fold(0, |byte, bit| byte | (u8::from(self.read_bit()) << bit))
    }
    fn read_n(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.read()).collect()
    }
}

fn ds18b20_on_pc0(config: &[(&str, serde_yaml::Value)]) -> Host {
    let mut cfg = vec![("dq_pin", serde_yaml::Value::from(DQ))];
    cfg.extend_from_slice(config);
    let mut probe = placed("probe", "ds18b20", &cfg);
    probe.connection = "gpio".to_string();
    Host::new(machine_with_devices(vec![probe], None))
}

#[test]
fn reset_gets_a_presence_pulse_on_the_mcu_input() {
    let mut host = ds18b20_on_pc0(&[]);
    assert!(host.line(), "an idle, released DQ line reads high");
    assert!(
        host.reset(),
        "no presence pulse on PC0: the onewire_device is not attached to the pad"
    );
    assert!(host.line(), "the presence pulse ends and DQ is released");
}

#[test]
fn read_rom_returns_family_serial_and_crc() {
    let mut host = ds18b20_on_pc0(&[(
        "serial_number",
        serde_yaml::Value::from(0x0102_0304_0506u64),
    )]);
    assert!(host.reset());
    host.write(0x33); // READ ROM
    let rom = host.read_n(8);
    assert_eq!(rom[0], 0x28, "DS18B20 family code");
    assert_eq!(
        &rom[1..7],
        &[0x06, 0x05, 0x04, 0x03, 0x02, 0x01],
        "48-bit serial, LSB first"
    );
    assert_eq!(rom[7], crc8(&rom[..7]), "ROM CRC-8");
}

#[test]
fn convert_t_at_25_c_then_read_scratchpad() {
    // Start elsewhere so the stimulus write, not the default, sets 25 °C.
    let mut host = ds18b20_on_pc0(&[("temperature_c", serde_yaml::Value::from(10.0))]);
    host.m
        .bus
        .set_input(Some("probe"), "temperature", 25.0)
        .expect("probe/temperature is a runtime stimulus channel");

    assert!(host.reset());
    host.write(0xCC); // SKIP ROM
    host.write(0x44); // CONVERT T
    assert!(!host.read_bit(), "read slots return 0 while converting");
    host.wait(760_000); // 750 ms at the power-on 12-bit resolution
    assert!(
        host.read_bit(),
        "read slots return 1 once the conversion is done"
    );

    assert!(host.reset());
    host.write(0xCC);
    host.write(0xBE); // READ SCRATCHPAD
    let pad = host.read_n(9);
    assert_eq!(pad[0], 0x90, "TEMP_LSB for +25 °C (0x0190)");
    assert_eq!(pad[1], 0x01, "TEMP_MSB for +25 °C (0x0190)");
    assert_eq!(pad[8], crc8(&pad[..8]), "scratchpad CRC-8");
}

#[test]
fn disconnected_probe_gives_no_presence_pulse() {
    let mut host = ds18b20_on_pc0(&[]);
    assert!(host.reset(), "positive control: connected probe answers");
    host.m
        .bus
        .set_input(Some("probe"), "connected", 0.0)
        .expect("probe/connected is a runtime stimulus channel");
    assert!(!host.reset(), "a disconnected probe must not pull DQ low");
    host.write(0x33);
    assert_eq!(host.read_n(8), vec![0xFF; 8], "DQ stays released");
}

/// The arm is the primitive's, not one part's: a manifest-carried pack with
/// its own family code attaches the same way.
#[test]
fn a_part_pack_onewire_device_attaches_on_the_gpio_path() {
    let pack = labwired_config::DeviceDescriptor::from_yaml(
        "schema: labwired.part/v1\n\
         type: test_onewire_probe\n\
         behavior:\n  primitive: onewire_device\n  pins: { DQ: dq_pin }\n  \
         onewire: { family_code: 0x7E, serial_number: 0x0000000000AB, \
         registers: [{ name: R0, reset: 0x5A }], \
         functions: [{ opcode: 0xBE, name: READ, reply: [R0] }] }\n",
    )
    .expect("pack parses");
    let mut probe = placed("pack_probe", "test_onewire_probe", &[("dq_pin", DQ.into())]);
    probe.connection = "gpio".to_string();
    let mut host = Host::new(machine_with_devices(vec![probe], Some(pack)));
    assert!(host.reset());
    host.write(0x33);
    let rom = host.read_n(8);
    assert_eq!(rom[0], 0x7E);
    assert_eq!(rom[1], 0xAB);
    assert_eq!(rom[7], crc8(&rom[..7]));
}

#[test]
fn f103_direction_only_reset_releases_pb0_with_odr_low() {
    use labwired_config::{ChipDescriptor, SystemManifest};

    let configs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../configs");
    let mut manifest =
        SystemManifest::from_file(&configs.join("systems/stm32f103-bare.yaml")).unwrap();
    let chip = ChipDescriptor::from_file(&configs.join("chips/stm32f103.yaml")).unwrap();
    assert_eq!(chip.cpu_hz, 72_000_000);
    let mut probe = placed("probe", "ds18b20", &[("dq_pin", "PB0".into())]);
    probe.connection = "gpio".into();
    manifest.external_devices.push(probe);
    let mut bus = labwired_core::bus::SystemBus::from_config(&chip, &manifest).unwrap();
    bus.write_u32(0x4002_1018, 1 << 3).unwrap(); // RCC_APB2ENR.IOPBEN
    let mut m = Machine::new(IdleCpu::default(), bus);
    const CRL: u64 = 0x4001_0C00;
    let input = m.bus.read_u32(CRL).unwrap();
    assert_eq!(input & 0xf, 4); // floating input
    run(&mut m, 72 * 1000);
    assert!(pad(&mut m, "PB0"), "released bus must idle high");

    // OneWire drives zero by enabling the output and releases by switching
    // back to input. ODR stays zero throughout both edges.
    for low_us in [60, 480] {
        m.bus.write_u32(CRL, (input & !0xf) | 3).unwrap();
        run(&mut m, 72 * low_us);
        assert!(!pad(&mut m, "PB0"));
        m.bus.write_u32(CRL, input).unwrap();
        run(&mut m, 72 * 10);
        assert!(pad(&mut m, "PB0"), "released before the presence window");
        run(&mut m, 72 * 60);
        assert_eq!(!pad(&mut m, "PB0"), low_us == 480, "low for {low_us} us");
        run(&mut m, 72 * 410);
        assert!(pad(&mut m, "PB0"), "line must recover after presence");
    }
}
