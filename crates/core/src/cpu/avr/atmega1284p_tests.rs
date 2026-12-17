// SPDX-License-Identifier: MIT
//! ATmega1284P (8059D Tables 10-1, 11-1 and §§12, 14). Addresses here
//! are data-space addresses, except for PCs, which are byte addresses.

use super::*;
use crate::bus::SystemBus;
use labwired_config::{ChipDescriptor, SystemManifest};

fn setup() -> (Avr, SystemBus) {
    let chip = ChipDescriptor::resolve("atmega1284p", std::path::Path::new(".")).unwrap();
    let cpu = Avr::for_chip_name(&chip.name);
    assert_eq!(cpu.model, AvrModel::Atmega1284p);
    let bus = SystemBus::from_config(&chip, &SystemManifest::default()).unwrap();
    (cpu, bus)
}

fn drive(bus: &mut SystemBus, port: &str, bit: u8, level: bool) {
    let index = bus.find_peripheral_index_by_name(port).unwrap();
    assert!(bus.peripherals[index].dev.set_gpio_input(bit, level));
}

fn enter(cpu: &mut Avr, bus: &mut SystemBus, pc: u32) {
    cpu.set_flag_i(true);
    let sp = cpu.sp;
    assert!(cpu.try_take_irq(bus).unwrap(), "missing vector at {pc:#x}");
    assert_eq!(cpu.pc, pc);
    assert_eq!(cpu.sp, sp - 2);
    assert!(!cpu.flag_i());
    cpu.pop_pc(bus).unwrap();
}

#[test]
fn vector_table_has_unique_slots_and_arbitrates_by_program_address() {
    // Shared pending bits in Table 10-1 order. Include the comparator and
    // SPM slots even though the simulator has no source for those events.
    let bits = [
        1, 2, 3, 58, 4, 5, 6, 28, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 24, 22,
        23, 25, 26, 37, 38, 39, 32, 33, 34, 35,
    ];
    let mut pending = 0u64;
    for (index, &bit) in bits.iter().enumerate() {
        assert_eq!(atmega1284p_vector(bit), index as u32 + 1);
        pending |= 1 << bit;
    }
    assert_eq!(pending.count_ones(), 35);
    for &bit in &bits {
        assert_eq!(highest_priority(pending, atmega1284p_vector), bit);
        pending &= !(1 << bit);
    }
    for bit in 0..64 {
        assert_eq!(atmega1284p_vector(bit) != 0, bits.contains(&bit));
    }
}

#[test]
fn asynchronous_int_and_all_four_pin_change_groups_follow_their_own_pads() {
    let (mut cpu, mut bus) = setup();
    for addr in [0x6B, 0x6C, 0x6D, 0x73] {
        cpu.data_write(addr, 0x80, &mut bus).unwrap();
        assert_eq!(cpu.data_read(addr, &bus).unwrap(), 0x80);
    }
    cpu.data_write(0x69, 0xff, &mut bus).unwrap(); // all rising
    cpu.data_write(0x53, 5, &mut bus).unwrap(); // power down
    cpu.exec_sleep();
    assert!(!cpu.io_clock_running());
    for (group, port) in ["porta", "portb", "portc", "portd"].iter().enumerate() {
        drive(&mut bus, port, 7, true);
        cpu.sample_ext_pins(&bus);
        assert_eq!(cpu.pcifr, (2 << group) - 1);
    }
    for (n, port, bit) in [(0, "portd", 2), (1, "portd", 3), (2, "portb", 2)] {
        drive(&mut bus, port, bit, true);
        cpu.sample_ext_pins(&bus);
        assert_eq!(cpu.eifr, (2 << n) - 1);
    }
    assert_eq!(cpu.pending_irq, 0, "masked edges set flags only");
    cpu.data_write(0x68, 0xff, &mut bus).unwrap();
    cpu.data_write(0x3D, 0xff, &mut bus).unwrap();
    assert_eq!((cpu.eicra, cpu.eimsk, cpu.pcicr), (0x3f, 7, 15));
    cpu.set_flag_i(true);
    cpu.step(&mut bus, &[], &SimulationConfig::default())
        .unwrap();
    assert!(!cpu.sleeping);
    assert_eq!((cpu.pc, cpu.eifr), (4, 6));
    for pc in [8, 12, 16, 20, 24, 28] {
        enter(&mut cpu, &mut bus, pc);
    }
    assert_eq!((cpu.eifr, cpu.pcifr, cpu.pending_irq), (0, 0, 0));
    // INT2 low level requests repeatedly without setting INTF2.
    cpu.data_write(0x69, 0x0f, &mut bus).unwrap();
    drive(&mut bus, "portb", 2, false);
    for _ in 0..2 {
        cpu.sample_ext_pins(&bus);
        assert_eq!(cpu.eifr, 0);
        enter(&mut cpu, &mut bus, 12);
    }
}

#[test]
fn timer3_capture_compare_overflow_and_usart1_compete_without_aliasing() {
    let (mut cpu, mut bus) = setup();
    for addr in [0x2C, 0x39, 0x72, 0x93, 0x9C, 0x9D, 0xA0, 0xCB, 0xCF, 0xD0] {
        cpu.data_write(addr, 0xff, &mut bus).unwrap();
        assert_eq!(cpu.data_read(addr, &bus).unwrap(), 0, "{addr:#x} reserved");
    }
    // Timer3 and Timer1 each have their own high-byte latch.
    for (addr, value) in [
        (0x95, 0xff),
        (0x85, 0x12),
        (0x94, 0xf0),
        (0x84, 0x34),
        (0x99, 0xff),
        (0x98, 0xf8),
        (0x9B, 0xff),
        (0x9A, 0xfa),
        (0x71, 0xff),
        (0x91, 0x41),
        (0x6F, 0x20),
        (0x81, 0x40),
    ] {
        cpu.data_write(addr, value, &mut bus).unwrap();
    }
    assert_eq!(cpu.data_read(0x71, &bus).unwrap(), 0x27);
    assert_eq!(cpu.data_read(0x94, &bus).unwrap(), 0xf0);
    cpu.tick_io_timers(16);
    assert_eq!(
        cpu.data_read(0x95, &bus).unwrap(),
        0xff,
        "latched before wrap"
    );
    assert_eq!(cpu.data_read(0x38, &bus).unwrap(), 7);
    cpu.tick_io_timers(0x456);
    drive(&mut bus, "portb", 5, true);
    drive(&mut bus, "portd", 6, true);
    cpu.sample_mega_icp(&bus);
    cpu.sample_ext_pins(&bus);
    for (addr, expected) in [(0x96, 0x56), (0x97, 4), (0x86, 0x34), (0x87, 0x12)] {
        assert_eq!(cpu.data_read(addr, &bus).unwrap(), expected);
    }
    assert_eq!(cpu.data_read(0x38, &bus).unwrap(), 0x27);
    cpu.data_write(0xC9, 0x28, &mut bus).unwrap(); // UDRIE1, TXEN1
    cpu.mega_usart_service(&mut bus).unwrap();
    enter(&mut cpu, &mut bus, 0x30); // TIMER1_CAPT
    enter(&mut cpu, &mut bus, 0x74); // USART1_UDRE before Timer3
    cpu.data_write(0xC9, 0, &mut bus).unwrap();
    for (pc, flags) in [(0x7C, 7), (0x80, 5), (0x84, 1), (0x88, 0)] {
        enter(&mut cpu, &mut bus, pc);
        assert_eq!(cpu.data_read(0x38, &bus).unwrap(), flags);
    }
    assert_eq!(cpu.pending_irq, 0);
    cpu.tick_io_timers(65536);
    cpu.load_words(0, &[0x9AC1]); // SBI TIFR3, OCF3A (I/O 0x18)
    cpu.step(&mut bus, &[], &SimulationConfig::default())
        .unwrap();
    assert_eq!(cpu.data_read(0x38, &bus).unwrap(), 5);
    cpu.data_write(0x38, 5, &mut bus).unwrap();
    assert_eq!(cpu.pending_irq, 0);
}

#[test]
fn ctc_compare_flags_follow_equality_by_one_timer_clock() {
    let (mut cpu, mut bus) = setup();
    cpu.set_flag_i(true);
    for (base, mask) in [(0x80, 0x6f), (0x90, 0x71)] {
        cpu.data_write(base + 8, 3, &mut bus).unwrap(); // TOP
        cpu.data_write(base + 10, 1, &mut bus).unwrap();
        cpu.data_write(mask, 6, &mut bus).unwrap();
        cpu.data_write(base + 1, 0x0a, &mut bus).unwrap(); // CTC /8
    }
    assert_eq!(cpu.timer345_wake_cycles(), Some(16));
    for (clocks, count, flags) in [(15, 1, 0), (1, 2, 4), (15, 3, 4), (1, 0, 6)] {
        cpu.tick_io_timers(clocks);
        for (addr, tifr) in [(0x84, 0x36), (0x94, 0x38)] {
            assert_eq!(cpu.data_read(addr, &bus).unwrap(), count);
            assert_eq!(cpu.data_read(tifr, &bus).unwrap(), flags);
        }
    }
    cpu.data_write(0x38, 6, &mut bus).unwrap();
    // Writing TCNT3 equal to OCR3B suppresses just the upcoming comparison.
    cpu.data_write(0x94, 1, &mut bus).unwrap();
    cpu.tick_io_timers(8);
    assert_eq!(cpu.data_read(0x38, &bus).unwrap(), 0);
    assert_eq!(cpu.timer345_wake_cycles(), Some(16));
    cpu.tick_io_timers(16);
    assert_eq!(cpu.data_read(0x38, &bus).unwrap(), 2);
}

#[test]
fn timer3_dual_slope_compares_on_both_departures_from_ocr() {
    let (mut cpu, mut bus) = setup();
    cpu.set_flag_i(true);
    cpu.data_write(0x98, 10, &mut bus).unwrap();
    cpu.data_write(0x71, 2, &mut bus).unwrap();
    cpu.data_write(0x90, 1, &mut bus).unwrap(); // phase correct, TOP = 255
    cpu.data_write(0x91, 1, &mut bus).unwrap();
    for (delay, next) in [(11, 11), (490, 9)] {
        assert_eq!(cpu.timer345_wake_cycles(), Some(delay));
        cpu.tick_io_timers(delay as u32 - 1);
        assert_eq!(cpu.data_read(0x94, &bus).unwrap(), 10);
        assert_eq!(cpu.data_read(0x38, &bus).unwrap() & 2, 0);
        cpu.tick_io_timers(1);
        assert_eq!(cpu.data_read(0x94, &bus).unwrap(), next);
        assert_eq!(cpu.data_read(0x38, &bus).unwrap() & 2, 2);
        cpu.data_write(0x38, 2, &mut bus).unwrap();
    }
}

#[test]
fn pwm_outputs_land_only_on_the_eight_bonded_compare_pins() {
    let (mut cpu, mut bus) = setup();
    for ddr in [0x24, 0x2a] {
        cpu.data_write(ddr, 0xff, &mut bus).unwrap();
    }
    // Select fast PWM with one non-inverting unit at BOTTOM.
    for (reg, mode, a, b) in [
        (0x44, 3, (8, 0), (16, 0)),
        (0x80, 1, (0, 32), (0, 16)),
        (0xB0, 3, (0, 128), (0, 64)),
        (0x90, 1, (64, 0), (128, 0)),
    ] {
        if mode == 1 {
            cpu.data_write(reg + 1, 8, &mut bus).unwrap(); // WGMn2
        }
        for (com, expected) in [(0x80, a), (0x20, b), (0, (0, 0))] {
            cpu.data_write(reg, com | mode, &mut bus).unwrap();
            cpu.sync_oc_pins(&mut bus);
            let read = |addr| cpu.data_read(addr, &bus).unwrap();
            assert_eq!((read(0x23), read(0x29)), expected, "register {reg:#x}");
            assert_eq!((read(0x25), read(0x2b)), (0, 0), "PORT latches");
        }
    }
}

#[test]
fn timed_usart1_has_independent_status_and_withdraws_disabled_requests() {
    let (mut cpu, mut bus) = setup();
    assert_eq!(cpu.data_read(0xC8, &bus).unwrap(), 0x20);
    assert_eq!(cpu.data_read(0xCA, &bus).unwrap(), 6);
    cpu.data_write(0xCD, 0xff, &mut bus).unwrap();
    assert_eq!(cpu.data_read(0xCD, &bus).unwrap(), 0x0f);
    cpu.data_write(0xCD, 0, &mut bus).unwrap();
    cpu.data_write(0xC9, 0x28, &mut bus).unwrap();
    cpu.mega_usart_service(&mut bus).unwrap();
    assert_ne!(cpu.pending_irq, 0);
    cpu.data_write(0xC9, 0x08, &mut bus).unwrap();
    cpu.mega_usart_service(&mut bus).unwrap();
    assert_eq!(cpu.pending_irq, 0);
    cpu.data_write(0xCE, b'A', &mut bus).unwrap();
    cpu.data_write(0xCE, b'B', &mut bus).unwrap();
    // Two 8N1 frames, UBRR1=0, 160 clocks each.
    for (cycle, expected) in [(159, 0), (160, 0x20), (319, 0x20), (320, 0x60)] {
        cpu.cycles = cycle;
        cpu.mega_usart_service(&mut bus).unwrap();
        assert_eq!(cpu.data_read(0xC8, &bus).unwrap(), expected);
        assert_eq!(cpu.data_read(0xC0, &bus).unwrap(), 0x20);
    }
    cpu.data_write(0xC8, 0x40, &mut bus).unwrap();
    assert_eq!(cpu.data_read(0xC8, &bus).unwrap(), 0x20);
    assert!(cpu.serial_tx.is_empty());
}

#[test]
fn shared_peripherals_enter_the_1284p_slots_and_clear_the_correct_flags() {
    let (mut cpu, mut bus) = setup();
    // SPI master, SS (PB4) driven. PB0 is low and must not drop master mode.
    cpu.data_write(0x24, 0x10, &mut bus).unwrap();
    cpu.data_write(0x4C, 0xd0, &mut bus).unwrap();
    cpu.data_write(0x4E, 0x55, &mut bus).unwrap();
    cpu.mega_spi_poll(&bus);
    assert_eq!(cpu.pending_irq, 0);
    cpu.cycles += 32;
    cpu.mega_spi_poll(&bus);
    assert_eq!(cpu.data_read(0x4D, &bus).unwrap(), 0x80);
    // ADC0 single conversion, EE_READY and a TWI START.
    cpu.data_write(0x7A, 0xc8, &mut bus).unwrap();
    cpu.data_write(0x3F, 8, &mut bus).unwrap();
    cpu.sync_eeprom_irq();
    cpu.data_write(0xBC, 0xa5, &mut bus).unwrap();
    // WDT in interrupt-only mode. Tick to the first 16 ms timeout.
    cpu.data_write(0x60, 0x40, &mut bus).unwrap();
    cpu.cycles += 256_000;
    assert!(!cpu.wdt_poll(&mut bus).unwrap());
    cpu.mega_adc_poll(&bus).unwrap();
    // Start timers 0, 1 and 2, enable OVF and tick to a common wrap.
    for (control, mask) in [(0x45, 0x6E), (0x81, 0x6F), (0xB1, 0x70)] {
        cpu.data_write(mask, 1, &mut bus).unwrap();
        cpu.data_write(control, 1, &mut bus).unwrap();
    }
    cpu.tick_io_timers(65_536);
    for (pc, flag, bit) in [
        (0x20, 0x60, 0x80), // WDT
        (0x2C, 0x37, 1),    // TIMER2_OVF
        (0x3C, 0x36, 1),    // TIMER1_OVF
        (0x48, 0x35, 1),    // TIMER0_OVF
        (0x4C, 0x4D, 0x80), // SPI_STC
        (0x60, 0x7A, 0x10), // ADC
    ] {
        assert_ne!(cpu.data_read(flag, &bus).unwrap() & bit, 0);
        enter(&mut cpu, &mut bus, pc);
        assert_eq!(cpu.data_read(flag, &bus).unwrap() & bit, 0);
    }
    enter(&mut cpu, &mut bus, 0x64); // EE_READY
    cpu.data_write(0x3F, 0, &mut bus).unwrap();
    enter(&mut cpu, &mut bus, 0x68); // TWI
                                     // 8059D §19.9.2: unlike the preceding flags, TWINT survives entry.
                                     // The request persists until software acknowledges it or masks TWIE.
    assert_eq!(cpu.data_read(0xBC, &bus).unwrap(), 0x85);
    assert_eq!(cpu.pending_irq, 1 << VEC_TWI);
    cpu.data_write(0xBC, 0x95, &mut bus).unwrap(); // clear TWINT and send STOP
    assert_eq!(cpu.data_read(0xB9, &bus).unwrap(), 0xf8);
    assert_eq!(cpu.pending_irq, 0);
}
