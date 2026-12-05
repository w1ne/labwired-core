// SPDX-License-Identifier: MIT
//! Bridge controls must follow physical pads across register layouts and muxes.

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::{DevicePins, SystemBus};
use labwired_core::peripherals::components::declarative_h_bridge::HBridge;
use labwired_core::Bus;
use std::path::PathBuf;

fn manifest(chip: &str, part: &str, controls: &str) -> SystemManifest {
    SystemManifest::from_yaml(&format!(
        "name: bridge-pads\nchip: {chip}\nexternal_devices:\n  - id: drive\n    type: {part}\n    connection: gpio\n    config: {controls}\n"
    ))
    .unwrap()
}

fn bridge(chip: &str, part: &str, controls: &str) -> SystemBus {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let desc = ChipDescriptor::from_file(root.join(format!("configs/chips/{chip}.yaml"))).unwrap();
    SystemBus::from_config(&desc, &manifest(chip, part, controls)).unwrap()
}

fn effort(bus: &SystemBus) -> f32 {
    bus.observed_of::<HBridge>().next().unwrap().effort()
}

#[test]
fn ra4m1_p100_samples_physical_pad_not_packed_output_bit() {
    for (part, controls) in [
        ("l298n", "{IN1: P100, IN2: P101}"),
        ("ibt2", "{RPWM: P100, LPWM: P101, LEN: VCC, REN: VCC}"),
    ] {
        let mut bus = bridge("ra4m1", part, controls);
        let (addr, bit) = SystemBus::resolve_pin_odr_pub(&bus, "P100").unwrap();
        assert_eq!(bit, 16);
        bus.write_u32(addr, (1 << 16) | 3).unwrap();
        assert_eq!(bus.known_pad_bit(addr, 0), Some(true));
        assert_eq!(bus.known_pad_bit(addr, 1), Some(false));
        assert_eq!(effort(&bus), 1.0, "{part}");
        bus.write_u32(addr, (1 << 17) | 3).unwrap();
        assert_eq!(effort(&bus), -1.0, "{part}");
    }
}

#[test]
fn esp32s3_high_bank_pads_are_independent_of_low_bank() {
    let gpio = 0x6000_4000;
    for (part, controls) in [
        ("l298n", "{IN1: GPIO40, IN2: GPIO41}"),
        ("ibt2", "{RPWM: GPIO40, LPWM: GPIO41, LEN: VCC, REN: VCC}"),
    ] {
        let mut bus = SystemBus::new();
        bus.add_peripheral(
            "gpio",
            gpio,
            0x1000,
            None,
            Box::new(labwired_core::peripherals::esp32s3::gpio::Esp32s3Gpio::new()),
        );
        labwired_core::system::xtensa::attach_esp32_external_devices(
            &mut bus,
            &manifest("esp32s3", part, controls),
        )
        .unwrap();
        for pin in [8, 9, 40, 41] {
            bus.write_u32(gpio + 0x554 + pin * 4, 256).unwrap();
        }
        bus.write_u32(gpio + 0x2c, 0x300).unwrap();
        bus.write_u32(gpio + 0x10, 0x100).unwrap();
        assert_eq!(bus.known_pad_bit(gpio + 0x10, 40), Some(true));
        assert_eq!(bus.known_pad_bit(gpio + 0x10, 41), Some(false));
        assert_eq!(effort(&bus), 1.0, "{part}");
        bus.write_u32(gpio + 0x20, 0x300).unwrap();
        bus.write_u32(gpio + 0x04, 0x200).unwrap();
        assert_eq!(
            effort(&bus),
            1.0,
            "{part}: low bank must not affect high bank"
        );
        bus.write_u32(gpio + 0x10, 0x200).unwrap();
        assert_eq!(effort(&bus), -1.0, "{part}");
    }
}

#[test]
fn avr_lowercase_ports_do_not_share_terminal_identity() {
    for (a, b) in [("PB0", "PD0"), ("pb0", "pd0")] {
        let mut bus = bridge("atmega328p", "l298n", &format!("{{IN1: {a}, IN2: {b}}}"));
        let (a_addr, a_bit) = SystemBus::resolve_pin_odr_pub(&bus, a).unwrap();
        let (b_addr, b_bit) = SystemBus::resolve_pin_odr_pub(&bus, b).unwrap();
        bus.write_u8(a_addr - 1, 1).unwrap();
        bus.write_u8(b_addr - 1, 1).unwrap();
        bus.write_u8(a_addr, 1).unwrap();
        assert_eq!(
            (
                bus.known_pad_bit(a_addr, a_bit),
                bus.known_pad_bit(b_addr, b_bit)
            ),
            (Some(true), Some(false))
        );
        assert_eq!(effort(&bus), 1.0, "{a}/{b}");
        bus.write_u8(a_addr, 0).unwrap();
        bus.write_u8(b_addr, 1).unwrap();
        assert_eq!(effort(&bus), -1.0, "{a}/{b}");
    }
}

#[test]
fn two_terminals_wired_to_the_same_pad_follow_it_together() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GPIO2}");
    bus.write_u32(0x4001_4014, 5).unwrap();
    bus.write_u32(0xd000_0024, 1 << 2).unwrap();
    for level in [1 << 2, 0, 1 << 2] {
        bus.write_u32(0xd000_0010, level).unwrap();
        assert_eq!(effort(&bus), 0.0);
    }
    assert!(bus.observed_of::<HBridge>().next().unwrap().is_commanded());
}

#[test]
fn nordic_numbered_ports_reach_normal_bridge_mode() {
    let mut bus = bridge("nrf52840", "l298n", "{IN1: P0.04, IN2: P0.05}");
    bus.write_u32(0x5000_0514, (1 << 4) | (1 << 5)).unwrap();
    bus.write_u32(0x5000_0504, 1 << 4).unwrap();
    assert_eq!(bus.known_pad_bit(0x5000_0504, 4), Some(true));
    assert_eq!(bus.known_pad_bit(0x5000_0504, 5), Some(false));
    assert_eq!(effort(&bus), 1.0);
    bus.write_u32(0x5000_0504, 1 << 5).unwrap();
    assert_eq!(effort(&bus), -1.0);
}

#[test]
fn rp2040_mux_changes_are_sampled_in_the_same_write() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    for pin in 2..=4 {
        bus.write_u32(0x4001_4004 + 8 * pin, 5).unwrap();
    }
    bus.write_u32(0xd000_0024, 0b11100).unwrap();
    bus.write_u32(0xd000_0014, 0b10100).unwrap();
    assert_eq!(effort(&bus), 1.0);
    bus.write_u32(0x4001_4014, 4).unwrap(); // GP2: PWM instead of SIO
    assert_eq!(bus.known_pad_bit(0xd000_0010, 2), Some(false));
    assert_eq!(effort(&bus), 0.0);
    bus.write_u32(0x4001_4014, 5).unwrap();
    assert_eq!(effort(&bus), 1.0);
}

#[test]
fn rp2040_floating_startup_and_pulled_up_enable() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    assert!(!bus.observed_of::<HBridge>().next().unwrap().is_commanded());
    bus.tick_peripherals_fully();
    assert!(!bus.observed_of::<HBridge>().next().unwrap().is_commanded());
    for pin in 2..=4 {
        bus.write_u32(0x4001_4004 + 8 * pin, 5).unwrap();
    }
    bus.write_u32(0xd000_0024, 0b1100).unwrap();
    bus.write_u32(0xd000_0014, 0b0100).unwrap();
    assert_eq!(effort(&bus), 0.0);
    bus.write_u32(0x4001_c014, 0x5a).unwrap(); // GP4 internal pull-up
    assert_eq!(bus.read_u32(0xd000_0004).unwrap() & 16, 16);
    assert_eq!(effort(&bus), 1.0);
    assert!(SystemBus::drive_pin_input(&mut bus, "GP4", false));
    bus.tick_peripherals_fully();
    assert_eq!(effort(&bus), 0.0, "an external low overrides the pull-up");
    assert!(SystemBus::drive_pin_input(&mut bus, "GP4", true));
    bus.tick_peripherals_fully();
    assert_eq!(effort(&bus), 1.0);
}

#[test]
fn rp2040_pull_down_does_not_command_a_bridge() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    bus.write_u32(0x4001_c014, 0x56).unwrap(); // pull-down
    assert!(!bus.observed_of::<HBridge>().next().unwrap().is_commanded());
    bus.write_u32(0x4001_4004 + 8 * 4, 5).unwrap();
    bus.write_u32(0xd000_0024, 1 << 4).unwrap(); // actively drive low
    assert!(bus.observed_of::<HBridge>().next().unwrap().is_commanded());
}

#[test]
fn external_pad_drive_updates_bridge_without_per_cycle_tick() {
    let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    for pin in 2..=4 {
        bus.write_u32(0x4001_4004 + 8 * pin, 5).unwrap();
    }
    bus.write_u32(0xd000_0024, 0b1100).unwrap();
    bus.write_u32(0xd000_0014, 0b0100).unwrap();
    bus.write_u32(0x4001_c014, 0x5a).unwrap(); // GP4 internal pull-up
    assert_eq!(effort(&bus), 1.0);
    assert!(SystemBus::drive_pin_input(&mut bus, "GP4", false));
    assert_eq!(
        effort(&bus),
        0.0,
        "external pad change must reach the bridge immediately on walk-free buses"
    );
    assert!(SystemBus::drive_pin_input(&mut bus, "GP4", true));
    assert_eq!(effort(&bus), 1.0);
}

#[test]
fn h_bridge_does_not_force_cycle_accurate_or_pin_tick_interval() {
    let mut baseline = SystemBus::new();
    baseline.legacy_walk_disabled = true;

    let mut rp_bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
    assert!(
        !rp_bus.requires_cycle_accurate(),
        "passive H-bridge pad watcher must not pin the CPU to cycle-accurate stepping"
    );
    rp_bus.legacy_walk_disabled = true;
    assert_eq!(
        rp_bus.max_safe_tick_interval(),
        baseline.max_safe_tick_interval(),
        "passive H-bridge pad watcher must not pin max_safe_tick_interval to 1"
    );
    assert_eq!(
        rp_bus.per_cycle_tick_is_trivial(),
        baseline.per_cycle_tick_is_trivial(),
        "passive H-bridge pad watcher must preserve the walk-free per-cycle fast path"
    );

    let mut esp_bus = bridge(
        "esp32",
        "tb6612",
        "{AIN1: GPIO25, AIN2: GPIO26, PWMA: GPIO27, BIN1: GPIO16, BIN2: GPIO17, PWMB: GPIO18, STBY: GPIO19}",
    );
    assert!(!esp_bus.requires_cycle_accurate());
    esp_bus.legacy_walk_disabled = true;
    assert_eq!(
        esp_bus.max_safe_tick_interval(),
        baseline.max_safe_tick_interval()
    );
    assert_eq!(
        esp_bus.per_cycle_tick_is_trivial(),
        baseline.per_cycle_tick_is_trivial()
    );
}

#[test]
fn resident_stimulus_and_scheduled_edge_update_bridge_in_both_attachment_orders() {
    use labwired_core::bus::{BusResidentDevice, DevicePins};
    use labwired_core::sim_input::{InputChannel, SimInput, SimInputError};

    #[derive(Debug)]
    struct ScheduledPinDriver {
        addr: u64,
        bit: u8,
        deadline: u64,
        fired: bool,
    }
    impl SimInput for ScheduledPinDriver {
        fn input_channels(&self) -> &[InputChannel] {
            &[]
        }
        fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
            self.require_channel(key, value).map(|_| ())
        }
    }
    impl BusResidentDevice for ScheduledPinDriver {
        fn service(&mut self, _pins: &mut dyn DevicePins, _now: u64) {}
        fn needs_per_cycle_service(&self) -> bool {
            false
        }
        fn next_edge_deadline_cycle(&self, _now: u64, _interval: u64) -> Option<u64> {
            (!self.fired).then_some(self.deadline)
        }
        fn service_scheduled_edges(&mut self, pins: &mut dyn DevicePins, now: u64, _interval: u64) {
            if !self.fired && now >= self.deadline {
                self.fired = true;
                pins.present_pad_bit(
                    self.addr,
                    self.bit,
                    "sched-driver",
                    false,
                    labwired_core::pins::DriveStrength::Hard,
                );
            }
        }
        fn id(&self) -> &str {
            "sched-driver"
        }
        fn as_sim_input(&mut self) -> &mut dyn SimInput {
            self
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    // 1) Stimulus flushing (`flush_gpio_device_inputs`) in both attachment orders.
    for bridge_first in [true, false] {
        let chip = format!(
            "{}/configs/chips/rp2040.yaml",
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .display()
        );
        let devices = if bridge_first {
            "  - id: bridge\n    type: l298n\n    connection: gpio\n    config: {IN1: GP2, IN2: GP3, ENA: GP4}\n  - id: btn\n    type: pushbutton\n    connection: gpio\n    config: {pin: GP4, active_high: false}\n"
        } else {
            "  - id: btn\n    type: pushbutton\n    connection: gpio\n    config: {pin: GP4, active_high: false}\n  - id: bridge\n    type: l298n\n    connection: gpio\n    config: {IN1: GP2, IN2: GP3, ENA: GP4}\n"
        };
        let yaml = format!("name: test\nchip: {chip}\nexternal_devices:\n{devices}");
        let manifest: SystemManifest = serde_yaml::from_str(&yaml).unwrap();
        let chip_desc = ChipDescriptor::from_file(std::path::Path::new(&chip)).unwrap();
        let mut bus = SystemBus::from_config(&chip_desc, &manifest).unwrap();
        for pin in 2..=4 {
            bus.write_u32(0x4001_4004 + 8 * pin, 5).unwrap();
        }
        bus.write_u32(0xd000_0024, 0b1100).unwrap();
        bus.write_u32(0xd000_0014, 0b0100).unwrap();
        bus.write_u32(0x4001_c014, 0x5a).unwrap(); // GP4 pull-up
        assert_eq!(effort(&bus), 1.0, "bridge_first={bridge_first} initial");
        bus.set_input(Some("btn"), "pressed", 1.0).unwrap();
        assert_eq!(
            effort(&bus),
            0.0,
            "bridge_first={bridge_first}: button stimulus must reach bridge immediately"
        );
        bus.set_input(Some("btn"), "pressed", 0.0).unwrap();
        assert_eq!(
            effort(&bus),
            1.0,
            "bridge_first={bridge_first}: button release must reach bridge immediately"
        );
    }

    // 2) Resident scheduled-edge service (`service_resident_scheduled_edges`) in both orders.
    for bridge_first in [true, false] {
        let mut bus = bridge("rp2040", "l298n", "{IN1: GP2, IN2: GP3, ENA: GP4}");
        for pin in 2..=4 {
            bus.write_u32(0x4001_4004 + 8 * pin, 5).unwrap();
        }
        bus.write_u32(0xd000_0024, 0b1100).unwrap();
        bus.write_u32(0xd000_0014, 0b0100).unwrap();
        bus.write_u32(0x4001_c014, 0x5a).unwrap(); // GP4 pull-up
        assert_eq!(effort(&bus), 1.0);
        let driver: Box<dyn BusResidentDevice> = Box::new(ScheduledPinDriver {
            addr: 0xd000_0004, // RP2040 SIO GPIO_IN
            bit: 4,
            deadline: 10,
            fired: false,
        });
        if bridge_first {
            bus.gpio_devices.push(driver);
        } else {
            bus.gpio_devices.insert(0, driver);
        }
        let (cpu, _nvic) = labwired_core::system::cortex_m::configure_cortex_m(&mut bus);
        let mut machine = labwired_core::Machine::new(cpu, bus);
        let mut image = labwired_core::memory::ProgramImage::new(0x101, labwired_core::Arch::Arm);
        let mut flash = vec![0u8; 0x104];
        flash[0..4].copy_from_slice(&0x2000_4000u32.to_le_bytes());
        flash[4..8].copy_from_slice(&0x0000_0101u32.to_le_bytes());
        flash[0x100..0x102].copy_from_slice(&0xE7FEu16.to_le_bytes()); // b .
        image.add_segment(0, flash);
        machine.load_firmware(&image).unwrap();
        for _ in 0..32 {
            machine.step().unwrap();
        }
        assert_eq!(
            effort(&machine.bus),
            0.0,
            "bridge_first={bridge_first}: scheduled resident drive must update bridge"
        );
    }
}

#[test]
fn nrf52_pwm_scheduler_event_updates_bridge_without_net_or_capture() {
    use labwired_core::memory::ProgramImage;
    use labwired_core::system::cortex_m::configure_cortex_m;
    use labwired_core::{Arch, Machine};

    const P0: u64 = 0x5000_0000;
    const OUTCLR: u64 = 0x50C;
    const DIRSET: u64 = 0x518;
    const PWM0: u64 = 0x4001_C000;
    const TASKS_SEQSTART0: u64 = 0x008;
    const ENABLE: u64 = 0x500;
    const MODE: u64 = 0x504;
    const COUNTERTOP: u64 = 0x508;
    const PRESCALER: u64 = 0x50C;
    const DECODER: u64 = 0x510;
    const SEQ0_PTR: u64 = 0x520;
    const SEQ0_CNT: u64 = 0x524;
    const PSEL_OUT0: u64 = 0x560;
    const SEQ_RAM: u64 = 0x2000_1000;

    let mut bus = bridge("nrf52840", "l298n", "{IN1: P0.02, IN2: P0.03}");
    let (cpu, _nvic) = configure_cortex_m(&mut bus);
    let mut m = Machine::new(cpu, bus);
    let mut image = ProgramImage::new(0x101, Arch::Arm);
    let mut flash = vec![0u8; 0x104];
    flash[0..4].copy_from_slice(&0x2000_4000u32.to_le_bytes());
    flash[4..8].copy_from_slice(&0x0000_0101u32.to_le_bytes());
    flash[0x100..0x102].copy_from_slice(&0xE7FEu16.to_le_bytes()); // b .
    image.add_segment(0, flash);
    m.load_firmware(&image).unwrap();

    // Drive P0.02 and P0.03 low as outputs, then hand P0.02 to PWM0 (50% duty,
    // 100 ticks at 16 MHz = 400 CPU cycles at 64 MHz) with no net or logic capture.
    m.bus.write_u32(P0 + DIRSET, (1 << 2) | (1 << 3)).unwrap();
    m.bus.write_u32(P0 + OUTCLR, (1 << 2) | (1 << 3)).unwrap();
    m.bus.write_u32(PWM0 + PSEL_OUT0, 2).unwrap();
    m.bus.write_u32(PWM0 + MODE, 0).unwrap();
    m.bus.write_u32(PWM0 + PRESCALER, 0).unwrap();
    m.bus.write_u32(PWM0 + COUNTERTOP, 100).unwrap();
    m.bus.write_u32(PWM0 + DECODER, 2).unwrap(); // Individual
    for (i, v) in [50u16, 0, 0, 0].iter().enumerate() {
        let at = SEQ_RAM + 2 * i as u64;
        m.bus.write_u8(at, (*v & 0xFF) as u8).unwrap();
        m.bus.write_u8(at + 1, (*v >> 8) as u8).unwrap();
    }
    m.bus.write_u32(PWM0 + SEQ0_PTR, SEQ_RAM as u32).unwrap();
    m.bus.write_u32(PWM0 + SEQ0_CNT, 4).unwrap();
    m.bus.write_u32(PWM0 + ENABLE, 1).unwrap();
    m.bus.write_u32(PWM0 + TASKS_SEQSTART0, 1).unwrap();

    let (mut saw_high, mut saw_low) = (false, false);
    for _ in 0..2000 {
        m.step().unwrap();
        let e = effort(&m.bus);
        if e > 0.5 {
            saw_high = true;
        } else {
            saw_low = true;
        }
        if saw_high && saw_low {
            break;
        }
    }
    assert!(
        saw_high && saw_low,
        "scheduler-driven nRF52 PWM pad transitions must update HBridge even without a net or capture (saw_high={saw_high}, saw_low={saw_low})"
    );
}
