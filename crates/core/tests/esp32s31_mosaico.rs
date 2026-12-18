// SPDX-License-Identifier: MIT
//! Real ROM + IDF app. Keep both vendor inputs outside the repository.
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::{
    boot::esp32s31_rom::STACK_TOP,
    bus::SystemBus,
    logic_capture::LogicSource,
    system::riscv_smp::{build_riscv_smp_machine, RiscvSmpLayout},
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[test]
fn v1_press_release() {
    check_board(1, true, "Hardware version: v1.0");
}

#[test]
fn unsupported_revision() {
    check_board(3, true, "Unsupported hardware version: v3.0");
}

#[test]
fn released_button() {
    check_board(1, false, "Hardware version: v1.0");
}

#[test]
fn blank_user_data() {
    // app_main checks bsp_led_init() == ESP_ERR_NOT_SUPPORTED (0x106)
    // before logging this warning and continuing with button events.
    check_board(0, true, "Status LED unavailable");
}

// Vendor ROM/app stay outside the repo. A missing input skips, unless
// LABWIRED_REQUIRE_FIRMWARE=1 turns the skip into a hard failure.
fn vendor_input(var: &str) -> Option<PathBuf> {
    let path = std::env::var_os(var)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    if path.as_ref().is_some_and(|p| p.is_file()) {
        return path;
    }
    assert!(
        std::env::var("LABWIRED_REQUIRE_FIRMWARE").as_deref() != Ok("1"),
        "{var} missing but LABWIRED_REQUIRE_FIRMWARE=1"
    );
    eprintln!("Skipping S31 boot: {var} unset or missing");
    None
}

fn check_board(major: u8, press: bool, expected: &str) {
    let (Some(_rom), Some(path)) = (
        vendor_input("LABWIRED_ESP32S31_ROM"),
        vendor_input("LABWIRED_MOSAICO_ELF"),
    ) else {
        return;
    };
    let bytes = std::fs::read(&path).unwrap();
    let image = labwired_loader::load_elf_bytes(&bytes).unwrap();
    let chip = ChipDescriptor::from_file("../../configs/chips/esp32s31.yaml").unwrap();
    let mut system = SystemManifest::from_file("../../configs/systems/esp-mosaico.yaml").unwrap();
    if major != 1 {
        let efuse = system
            .peripherals
            .iter_mut()
            .find(|p| p.id == "efuse")
            .unwrap();
        efuse.config.insert(
            "user_data".into(),
            serde_yaml::to_value([0, major]).unwrap(),
        );
    }
    let mut bus = SystemBus::from_config(&chip, &system).unwrap();
    let uart = Arc::new(Mutex::new(Vec::new()));
    assert!(bus.attach_uart_tx_sink_named("uart0", uart.clone(), false));
    let peripheral = bus.find_peripheral_index_by_name("gpio").unwrap();
    let mut m = build_riscv_smp_machine(bus, &RiscvSmpLayout::ESP32S31);
    m.load_firmware(&image).unwrap();
    labwired_core::boot::esp32s31_rom::map_sibling_header(&mut m.bus, &bytes, &path).unwrap();
    m.cpu.pc = image.entry_point as u32;
    m.cpu.x[2] = STACK_TOP;
    let advance = |m: &mut labwired_core::Machine<labwired_core::cpu::RiscV>, until| {
        while m.total_cycles < until {
            m.step().unwrap();
        }
    };
    advance(&mut m, 55_000_000);
    assert!(!m.cpu_secondary.as_ref().unwrap().halted);
    assert_eq!(
        m.bus.peripherals[peripheral].dev.read_gpio_input(7),
        Some(true)
    );
    m.logic_watch(&[Some(LogicSource::Pad { peripheral, pin: 3 })]);
    if press {
        m.set_input_on("button", "pressed", 1.).unwrap();
    }
    advance(&mut m, 71_000_000);
    assert_eq!(
        m.bus.peripherals[peripheral].dev.read_gpio_input(7),
        Some(!press)
    );
    let down = m.logic_channel_edge_counts()[0];
    if press {
        m.set_input_on("button", "pressed", 0.).unwrap();
    }
    advance(&mut m, 87_000_000);
    let edges = m.logic_channel_edge_counts()[0];
    let log = String::from_utf8_lossy(&uart.lock().unwrap()).into_owned();
    eprintln!("v{major} press={press} down={down} total={edges}\n{log}");
    assert!(log.contains(expected) && log.contains("Registered AI button"));
    assert_eq!(log.contains("AI: BUTTON_PRESS_DOWN"), press);
    assert_eq!(log.contains("AI: BUTTON_PRESS_UP"), press);
    let pass = major == 1 && press;
    assert_eq!((down, edges), if pass { (1, 2) } else { (0, 0) });
    assert_eq!(log.contains("Hardware version: v1.0") && edges >= 2, pass);
}

// Exercise the wake path in CI even when both vendor ELFs are absent.
#[test]
fn low_level_wake_survives_ack_until_release() {
    use labwired_core::{peripherals::esp32c3::gpio::Esp32c3Gpio, Peripheral};
    let mut gpio = Esp32c3Gpio::for_esp32s31();
    // gpio_reg.h PIN7.INT_ENA[13], INT_TYPE[9:7], GPIO_STATUS_W1TC,
    // GPIO_INT_0. interrupts.h ETS_GPIO_INTR0_SOURCE.
    gpio.set_pin_input(7, true);
    gpio.write_u32(0x110, (1 << 13) | (4 << 7)).unwrap();
    assert!(gpio.matrix_irq_sources().is_empty());
    gpio.set_pin_input(7, false);
    assert_eq!(gpio.matrix_irq_sources(), vec![61]);
    gpio.write_u32(0x7c, 1 << 7).unwrap();
    assert_eq!(gpio.read_u32(0xa4).unwrap(), 1 << 7);
    gpio.set_pin_input(7, true);
    assert!(gpio.matrix_irq_sources().is_empty());
}
