// SPDX-License-Identifier: MIT
//! Real avr-libc reset code and handlers. See scripts/build_mega_parity.sh.
//! PCs are byte addresses, twice the program addresses in DS40002071A
//! Table 9-1 and DS40002074A Table 12-4.

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cpu::{Avr, AvrModel};
use labwired_core::Machine;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const IMPORTED: &str = "onboarding/simavr-atmega168";

fn boot(system: &str, fixture: &str, console: Arc<Mutex<Vec<u8>>>) -> Machine<Avr> {
    boot_with_devices(system, fixture, console, Vec::new())
}

fn boot_with_devices(
    system: &str,
    fixture: &str,
    console: Arc<Mutex<Vec<u8>>>,
    devices: Vec<labwired_config::ExternalDevice>,
) -> Machine<Avr> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join(format!("configs/systems/{system}.yaml"));
    let mut manifest = SystemManifest::from_file(&path).unwrap();
    manifest.external_devices.extend(devices);
    let chip = ChipDescriptor::from_file(path.parent().unwrap().join(&manifest.chip)).unwrap();
    assert_eq!(chip.name, manifest.name);
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    assert_eq!(manifest.debug_uart.as_deref(), Some("usart0"));
    assert!(bus.attach_uart_tx_sink_named("usart0", console.clone(), false));
    let mut cpu = Avr::for_chip_name(&chip.name);
    cpu.take_bus_i2c_slaves(&mut bus);
    cpu.set_serial_sink(console);
    let (model, flash, ram, eeprom) = match system {
        "atmega644p" => (AvrModel::Atmega644p, 65536, 4096, 2048),
        "atmega168" | IMPORTED => (AvrModel::Atmega168, 16384, 1024, 512),
        _ => unreachable!(),
    };
    assert_eq!(cpu.model, model);
    assert_eq!(cpu.model.eeprom_size(), eeprom);
    assert!(!cpu.model.three_byte_pc());
    assert_eq!((cpu.flash.len(), cpu.sram.len()), (flash, ram));
    assert_eq!(usize::from(cpu.sp), 0xff + ram);
    assert_eq!(chip.flash.size as usize, flash);
    assert_eq!(chip.ram.base, 0x100);
    assert_eq!(chip.ram.size as usize, ram);
    let elf = std::fs::read(root.join("tests/fixtures/avr").join(fixture)).unwrap();
    cpu.load_program_image(&labwired_loader::load_elf_bytes(&elf).unwrap());
    Machine::new(cpu, bus)
}

#[test]
fn firmware_reads_sd_idle_response_and_bme280_id_on_independent_buses() {
    for (name, ss) in [("atmega644p", "PB4"), ("atmega168", "PB2")] {
        // Change just the CS wiring or just the sensor address. The same
        // firmware reports each observed byte, even on a failed address.
        for (cs, address, expected) in [
            (ss, 0x76, [1, 0x58, 0x60]),
            ("PB0", 0x76, [0, 0x58, 0x60]), // no selected device drives MISO
            (ss, 0x77, [1, 0x20, 0xff]),    // SLA+W NACK, no ID
        ] {
            let devices = serde_yaml::from_str(&format!(
                r#"
- id: sd
  type: microsd
  connection: spi
  config: {{ cs_pin: {cs} }}
- id: sensor
  type: bme280
  connection: i2c
  config: {{ i2c_address: {address} }}
"#
            ))
            .unwrap();
            let tx = Arc::new(Mutex::new(Vec::new()));
            let mut m = boot_with_devices(name, &format!("{name}-buses.elf"), tx.clone(), devices);
            assert_eq!(m.cpu.i2c_slaves.len(), 1);
            for _ in 0..20_000 {
                m.step().unwrap();
            }
            assert_eq!(
                m.cpu.serial_tx, expected,
                "{name} CS={cs} addr={address:#x}"
            );
            assert_eq!(*tx.lock().unwrap(), expected);
        }
    }
}

fn output(m: &Machine<Avr>, port: &str, bit: u8) -> Option<bool> {
    let index = m.bus.find_peripheral_index_by_name(port).unwrap();
    m.bus.peripherals[index].dev.read_gpio_output(bit)
}

fn exercise(system: &str, pcint: (&str, u8), rx: &str, byte: u8, pcs: &[u32], status: &[u8]) {
    let tx0 = Arc::new(Mutex::new(Vec::new()));
    let tx1 = Arc::new(Mutex::new(Vec::new()));
    let dual = system == "atmega644p";
    let fixture = if dual {
        "atmega644p-parity.elf"
    } else {
        "atmega168-parity.elf"
    };
    let mut m = boot(system, fixture, tx0.clone());
    assert_eq!(
        m.bus
            .attach_uart_tx_sink_named("usart1", tx1.clone(), false),
        dual
    );
    assert_eq!(m.bus.find_peripheral_index_by_name("porta").is_some(), dual);
    for port in ["usart2", "porte"] {
        assert!(m.bus.find_peripheral_index_by_name(port).is_none());
    }
    let int = if dual { ("portb", 2) } else { ("portd", 2) };
    let mut injected = false;
    let mut vectors = Vec::new();
    let mut edges = Vec::new();
    let mut last = None;
    for _ in 0..15_000 {
        m.step().unwrap();
        if m.cpu.pc < if dual { 0x7c } else { 0x68 } {
            vectors.push(m.cpu.pc);
        }
        let now = output(&m, "portb", 1);
        if last.is_some() && now != last {
            edges.push(m.cpu.cycles);
        }
        last = now;
        if !injected && m.cpu.serial_tx == b"R" {
            // INTn must win simultaneous requests even though INT2's
            // internal pending bit is higher than every PCINT bit.
            for (port, bit) in [pcint, int] {
                let i = m.bus.find_peripheral_index_by_name(port).unwrap();
                assert!(m.bus.peripherals[i].dev.set_gpio_input(bit, true));
            }
            assert_eq!(m.bus.deliver_uart_rx_named(rx, &[byte]).unwrap(), 1);
            injected = true;
        }
    }
    assert!(injected, "no ready frame, PC={:#x}", m.cpu.pc);
    assert_eq!(vectors, pcs, "{system} ISR entries");
    assert_eq!(m.cpu.serial_tx, status);
    assert_eq!(*tx0.lock().unwrap(), status);
    let accepted = status.ends_with(b"K");
    let echo = if dual && accepted { vec![byte] } else { vec![] };
    assert_eq!(*tx1.lock().unwrap(), echo);
    assert_eq!(output(&m, "portd", 4), Some(accepted));
    assert_eq!(edges.len(), 3);
    for pair in edges.windows(2) {
        assert!((3198..=3202).contains(&(pair[1] - pair[0])), "{edges:?}");
    }
}

#[test]
fn atmega644p_usart1_echo_after_int2_pcint3_and_timer1() {
    for byte in [0xa5, 0x39] {
        exercise(
            "atmega644p",
            ("portd", 7),
            "usart1",
            byte,
            &[0x0c, 0x1c, 0x70, 0x34, 0x34, 0x34, 0x74, 0x78],
            b"RK",
        );
    }
}

#[test]
fn atmega168_usart_echo_after_int0_pcint1_and_timer1() {
    for system in ["atmega168", IMPORTED] {
        for byte in [0xa5, 0x39] {
            exercise(
                system,
                ("portc", 5),
                "usart0",
                byte,
                &[0x04, 0x10, 0x48, 0x2c, 0x2c, 0x2c, 0x4c, 0x50],
                &[b'R', byte, b'K'],
            );
        }
    }
}

#[test]
fn wrong_pin_group_or_uart_produces_an_explicit_rejection_without_an_echo() {
    exercise(
        "atmega644p",
        ("portc", 5),
        "usart1",
        0xa5,
        &[0x0c, 0x18, 0x70, 0x34, 0x34, 0x34],
        b"RC",
    );
    exercise(
        "atmega644p",
        ("portd", 7),
        "usart0",
        0xa5,
        &[0x0c, 0x1c, 0x50, 0x34, 0x34, 0x34],
        b"R0",
    );
    exercise(
        "atmega168",
        ("portd", 7),
        "usart0",
        0xa5,
        &[0x04, 0x14, 0x48, 0x2c, 0x2c, 0x2c],
        b"RD",
    );
}

#[test]
fn atmega168_imported_polled_console_finishes_at_9600_baud() {
    let tx = Arc::new(Mutex::new(Vec::new()));
    let mut m = boot(IMPORTED, "atmega168-io-smoke.elf", tx.clone());
    let mut last = None;
    let mut edges = 0;
    for _ in 0..220_000 {
        m.step().unwrap();
        let now = output(&m, "portb", 5);
        if last.is_some() && last != now {
            edges += 1;
        }
        last = now;
    }
    assert!(edges >= 2);
    assert_eq!(m.cpu.sram[0x22], 0x7f);
    assert_eq!(m.cpu.serial_tx, b"M168 IO bits=7F\r\n");
    assert_eq!(*tx.lock().unwrap(), m.cpu.serial_tx);
}
