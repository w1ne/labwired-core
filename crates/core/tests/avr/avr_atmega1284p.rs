// SPDX-License-Identifier: MIT
//! Real avr-libc reset code and handlers, built by scripts/build_atmega1284p_parity.sh.
//! The PCs below are byte addresses (twice the program addresses in 8059D Table 10-1).

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cpu::{Avr, AvrModel};
use labwired_core::Machine;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const CHIP: &str = "atmega1284p";
const IMPORTED: &str = "onboarding/simavr-atmega1284p";
const POSITIVE: &str = "atmega1284p-parity.elf";
const WRONG_PORT: &str = "atmega1284p-parity-wrong-port.elf";

fn boot(system: &str, fixture: &str, console: Arc<Mutex<Vec<u8>>>) -> Machine<Avr> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join(format!("configs/systems/{system}.yaml"));
    let manifest = SystemManifest::from_file(&path).unwrap();
    let chip = ChipDescriptor::from_file(path.parent().unwrap().join(&manifest.chip)).unwrap();
    assert_eq!(chip.name, manifest.name);
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let uart = manifest.debug_uart.as_deref().expect("explicit console");
    assert_eq!(uart, "usart0");
    assert!(bus.attach_uart_tx_sink_named(uart, console.clone(), false));
    let mut cpu = Avr::for_chip_name(&chip.name);
    cpu.set_serial_sink(console);
    assert_eq!(cpu.model, AvrModel::Atmega1284p);
    assert_eq!(
        (cpu.flash.len(), cpu.sram.len(), cpu.sp),
        (131072, 16384, 0x40ff)
    );
    assert_eq!(
        (chip.flash.size, chip.ram.base, chip.ram.size),
        (131072, 0x100, 16384)
    );
    assert!(!cpu.model.three_byte_pc());
    assert_eq!(cpu.model.eeprom_size(), 4096);
    let elf = std::fs::read(root.join("tests/fixtures/avr").join(fixture)).unwrap();
    cpu.load_program_image(&labwired_loader::load_elf_bytes(&elf).unwrap());
    Machine::new(cpu, bus)
}

fn output(m: &Machine<Avr>, port: &str, pin: u8) -> Option<bool> {
    let i = m.bus.find_peripheral_index_by_name(port).unwrap();
    m.bus.peripherals[i].dev.read_gpio_output(pin)
}

fn exercise(
    system: &str,
    fixture: &str,
    input: &str,
    status: &[u8],
    echo: &[u8],
    expected_pcs: &[u32],
) {
    let tx0 = Arc::new(Mutex::new(Vec::new()));
    let tx1 = Arc::new(Mutex::new(Vec::new()));
    let mut m = boot(system, fixture, tx0.clone());
    assert!(m
        .bus
        .attach_uart_tx_sink_named("usart1", tx1.clone(), false));
    assert!(m.bus.find_peripheral_index_by_name("usart2").is_none());
    assert!(m.bus.find_peripheral_index_by_name("porte").is_none());

    let mut injected = false;
    let mut vectors = Vec::new();
    let mut toggles = Vec::new();
    let mut last = None;
    for _ in 0..15_000 {
        m.step().expect("execute ATmega1284P firmware");
        if m.cpu.pc < 0x8c {
            vectors.push(m.cpu.pc);
        }
        let now = output(&m, "portb", 1);
        if last.is_some() && now != last {
            toggles.push(m.cpu.cycles);
        }
        last = now;
        if !injected && m.cpu.serial_tx == b"R" {
            assert_eq!(m.bus.deliver_uart_rx_named(input, &[0xa5]).unwrap(), 1);
            injected = true;
        }
    }

    assert!(injected, "no ready byte, pc={:#x}", m.cpu.pc);
    assert_eq!(vectors, expected_pcs, "handler entry addresses");
    assert_eq!(*tx0.lock().unwrap(), status);
    assert_eq!(m.cpu.serial_tx, status, "only USART0 reaches the console");
    assert_eq!(*tx1.lock().unwrap(), echo);
    assert_eq!(output(&m, "porta", 0), Some(status == b"RK"));
    assert_eq!(output(&m, "portb", 2), Some(true));
    assert_eq!(output(&m, "portc", 7), Some(fixture == WRONG_PORT));
    assert_eq!(output(&m, "portd", 7), Some(fixture == POSITIVE));
    assert_eq!(toggles.len(), 3);
    for pair in toggles.windows(2) {
        // Interrupt entry waits for the current instruction to retire.
        assert!((3198..=3202).contains(&(pair[1] - pair[0])), "{toggles:?}");
    }
}

#[test]
fn atmega1284p_firmware_echoes_usart1_after_three_timer3_compares() {
    // INT2, PCINT3, USART1_RX, TIMER3_COMPA x3, USART1_UDRE, USART1_TX.
    for system in [CHIP, IMPORTED] {
        exercise(
            system,
            POSITIVE,
            "usart1",
            b"RK",
            &[0xa5],
            &[0x0c, 0x1c, 0x70, 0x80, 0x80, 0x80, 0x74, 0x78],
        );
    }
}

#[test]
fn atmega1284p_wrong_port_firmware_enters_pcint2_instead_of_pcint3() {
    exercise(
        CHIP,
        WRONG_PORT,
        "usart1",
        b"RC",
        &[],
        &[0x0c, 0x18, 0x70, 0x80, 0x80, 0x80],
    );
}

#[test]
fn atmega1284p_same_byte_on_usart0_cannot_trigger_usart1_echo() {
    exercise(
        CHIP,
        POSITIVE,
        "usart0",
        b"R0",
        &[],
        &[0x0c, 0x1c, 0x50, 0x80, 0x80, 0x80],
    );
}

#[test]
fn atmega1284p_imported_polled_usart0_smoke_still_completes() {
    let console = Arc::new(Mutex::new(Vec::new()));
    let mut m = boot(IMPORTED, "atmega1284p-io-smoke.elf", console.clone());
    let mut edges = 0;
    let mut last = None;
    // 19 frames at UBRR0=103 take 316,160 core clocks, mostly polling UDRE0.
    for _ in 0..220_000 {
        m.step().unwrap();
        let now = output(&m, "porta", 0);
        if last.is_some() && now != last {
            edges += 1;
        }
        last = now;
    }
    assert_eq!(m.cpu.serial_as_str(), "M1284P IO bits=7F\r\n");
    assert_eq!(*console.lock().unwrap(), m.cpu.serial_tx);
    assert_eq!(m.cpu.sram[0x24], 0x7f);
    assert!(edges >= 2);
}
