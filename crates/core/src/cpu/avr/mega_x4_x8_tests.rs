// SPDX-License-Identifier: MIT
//! Data addresses and byte PCs from DS40002071A Tables 9-1, 20-3/4
//! and DS40002074A Tables 12-4, 24-2/3. Exercise the CPU's MMIO decoder.

use super::*;
use crate::bus::SystemBus;
use labwired_config::{ChipDescriptor, SystemManifest};

fn setup(name: &str) -> (Avr, SystemBus) {
    let chip = ChipDescriptor::resolve(name, std::path::Path::new(".")).unwrap();
    let cpu = Avr::for_chip_name(&chip.name);
    let bus = SystemBus::from_config(&chip, &SystemManifest::default()).unwrap();
    (cpu, bus)
}

fn drive(bus: &mut SystemBus, port: &str, bit: u8, high: bool) {
    let i = bus.find_peripheral_index_by_name(port).unwrap();
    assert!(bus.peripherals[i].dev.set_gpio_input(bit, high));
}

fn enter(cpu: &mut Avr, bus: &mut SystemBus, expected: u32) {
    let sp = cpu.sp;
    cpu.set_flag_i(true);
    assert!(cpu.wake_pending());
    assert!(cpu.try_take_irq(bus).unwrap());
    assert_eq!((cpu.pc, cpu.sp, cpu.flag_i()), (expected, sp - 2, false));
    cpu.pop_pc(bus).unwrap();
}

#[test]
fn part_names_and_vector_sets_do_not_leak_between_siblings() {
    assert_eq!(
        AvrModel::from_chip_name("simavr-atmega644"),
        AvrModel::Atmega644
    );
    assert_eq!(AvrModel::from_chip_name("ATmega644P"), AvrModel::Atmega644p);
    assert_ne!(
        AvrModel::from_chip_name("ATmega644PA"),
        AvrModel::Atmega644p
    );
    assert_ne!(AvrModel::from_chip_name("ATmega168PB"), AvrModel::Atmega168);
    assert!(!AvrModel::Atmega644.has_usart1());
    // Simultaneous requests in *hardware* priority order, including
    // comparator/SPM slots even though neither has an event source.
    let x4 = [
        1, 2, 3, 58, 4, 5, 6, 28, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 24, 22,
        23, 25, 26, 37, 38, 39,
    ];
    let x8: Vec<_> = (1..=26).collect();
    for (name, order) in [("atmega644p", x4.as_slice()), ("atmega168", x8.as_slice())] {
        let (mut cpu, mut bus) = setup(name);
        assert!(!cpu.has_timer3());
        let mut pending = u64::MAX;
        for (index, &bit) in order.iter().enumerate() {
            // Reapply synthetic flags after each ISR synchronizes its unit.
            cpu.pending_irq = pending;
            assert_eq!(cpu.next_irq(), bit);
            enter(&mut cpu, &mut bus, index as u32 * 4);
            pending &= !(1 << bit);
        }
        cpu.pending_irq = pending;
        cpu.set_flag_i(true);
        assert!(!cpu.wake_pending(), "{name} woke on a nonexistent source");
        assert!(!cpu.try_take_irq(&mut bus).unwrap());
    }
}

#[test]
fn no_phantom_gpio_timer3_or_extra_usart_registers() {
    for name in ["atmega644p", "atmega168"] {
        let (mut cpu, mut bus) = setup(name);
        for addr in [
            0x2c, 0x38, 0x5b, 0x5c, 0x71, 0x72, 0x83, 0x8c, 0x90, 0x91, 0x94, 0x98, 0xa0, 0xc3,
            0xcb, 0xcf, 0xd0, 0xd8, 0xff,
        ] {
            cpu.data_write(addr, 0xff, &mut bus).unwrap();
            assert_eq!(cpu.data_read(addr, &bus).unwrap(), 0, "{name} {addr:#x}");
        }
        assert_eq!(cpu.data_read(0xc0, &bus).unwrap(), 0x20);
        assert_eq!(cpu.data_read(0xc2, &bus).unwrap(), 6);
        for (reg, expected) in [(0x6f, 0x27), (0x80, 0xf3), (0x7b, 0x47)] {
            cpu.data_write(reg, 0xff, &mut bus).unwrap();
            assert_eq!(cpu.data_read(reg, &bus).unwrap(), expected);
        }
        assert!(cpu.data_write(cpu.ramend + 1, 1, &mut bus).is_err());
        assert!(cpu.fetch_word(cpu.flash.len() as u32).is_err());
    }
    let (mut cpu, mut bus) = setup("atmega168");
    for addr in (0x20..=0x22).chain(0xc8..=0xce).chain([0x73]) {
        cpu.data_write(addr, 0xff, &mut bus).unwrap();
        assert_eq!(cpu.data_read(addr, &bus).unwrap(), 0);
    }
    let portc = bus.find_peripheral_index_by_name("portc").unwrap();
    assert!(!bus.peripherals[portc].dev.set_gpio_input(7, true));
    for reg in [0x27, 0x28, 0x6c] {
        cpu.data_write(reg, 0xff, &mut bus).unwrap();
        assert_eq!(cpu.data_read(reg, &bus).unwrap(), 0x7f);
    }
    cpu.data_write(0x26, 0x81, &mut bus).unwrap();
    assert_eq!(cpu.data_read(0x26, &bus).unwrap(), 0x7e);
    assert_eq!(cpu.data_read(0x28, &bus).unwrap(), 0x7e);
}

#[test]
fn power_down_distinguishes_asynchronous_int2_from_clocked_int0() {
    let (mut cpu, mut bus) = setup("atmega644p");
    for (addr, val) in [(0x69, 0xff), (0x3d, 0xff), (0x53, 5)] {
        cpu.data_write(addr, val, &mut bus).unwrap();
    }
    assert_eq!((cpu.eicra, cpu.eimsk), (0x3f, 7));
    cpu.set_flag_i(true);
    cpu.exec_sleep();
    drive(&mut bus, "portb", 2, true);
    cpu.step(&mut bus, &[], &SimulationConfig::default())
        .unwrap();
    assert_eq!((cpu.sleeping, cpu.pc, cpu.eifr), (false, 0x0c, 0));

    let (mut cpu, mut bus) = setup("atmega168");
    for (addr, val) in [
        (0x69, 0xff),
        (0x3d, 0xff),
        (0x68, 0xff),
        (0x6d, 4),
        (0x53, 5),
    ] {
        cpu.data_write(addr, val, &mut bus).unwrap();
    }
    assert_eq!((cpu.eicra, cpu.eimsk, cpu.pcicr), (15, 3, 7));
    cpu.set_flag_i(true);
    cpu.exec_sleep();
    drive(&mut bus, "portd", 2, true);
    cpu.step(&mut bus, &[], &SimulationConfig::default())
        .unwrap();
    assert_eq!((cpu.sleeping, cpu.pc, cpu.eifr), (false, 0x14, 0));
}

#[test]
fn pin_change_masks_watch_each_port_in_device_order_and_latch_while_masked() {
    for (name, ports, first) in [
        (
            "atmega644p",
            &["porta", "portb", "portc", "portd"][..],
            0x10,
        ),
        ("atmega168", &["portb", "portc", "portd"][..], 0x0c),
    ] {
        let (mut cpu, mut bus) = setup(name);
        for (group, port) in ports.iter().enumerate() {
            let addr = [0x6b, 0x6c, 0x6d, 0x73][group];
            cpu.data_write(addr, 2, &mut bus).unwrap();
            drive(&mut bus, port, 0, true);
            cpu.sample_ext_pins(&bus);
            assert_eq!(cpu.pcifr, (1 << group) - 1);
            drive(&mut bus, port, 1, true);
            cpu.sample_ext_pins(&bus);
            assert_eq!(cpu.pcifr, (2 << group) - 1);
        }
        assert_eq!(cpu.pending_irq, 0);
        cpu.data_write(0x68, 0xff, &mut bus).unwrap();
        cpu.data_write(0x3b, 2, &mut bus).unwrap(); // W1C just PCIF1
        for group in (0..ports.len()).filter(|&n| n != 1) {
            enter(&mut cpu, &mut bus, first + group as u32 * 4);
        }
        assert_eq!((cpu.pcifr, cpu.pending_irq), (0, 0));
    }
}

#[test]
fn timer1_captures_only_the_bonded_pad_and_compares_one_clock_after_equality() {
    let pd6 = ("portd", 6);
    let pb0 = ("portb", 0);
    for (name, icp, wrong, pc) in [
        ("atmega644p", pd6, pb0, 0x30),
        ("atmega168", pb0, pd6, 0x28),
    ] {
        let (mut cpu, mut bus) = setup(name);
        for (addr, value) in [(0x88, 3), (0x8a, 1), (0x6f, 0x26), (0x81, 0x4a)] {
            cpu.data_write(addr, value, &mut bus).unwrap();
        }
        cpu.set_flag_i(true);
        assert_eq!(cpu.timer1_wake_cycles(), Some(16));
        cpu.tick_io_timers(15);
        drive(&mut bus, wrong.0, wrong.1, true);
        cpu.sample_ext_pins(&bus);
        assert_eq!(cpu.data_read(0x36, &bus).unwrap(), 0);
        drive(&mut bus, icp.0, icp.1, true);
        cpu.sample_ext_pins(&bus);
        assert_eq!(cpu.data_read(0x86, &bus).unwrap(), 1);
        cpu.tick_io_timers(1);
        assert_eq!(cpu.data_read(0x36, &bus).unwrap(), 0x24);
        enter(&mut cpu, &mut bus, pc);
        enter(&mut cpu, &mut bus, pc + 8);
        cpu.data_write(0x84, 1, &mut bus).unwrap();
        cpu.tick_io_timers(23);
        assert_eq!(cpu.data_read(0x36, &bus).unwrap(), 0);
        cpu.tick_io_timers(1);
        assert_eq!(cpu.data_read(0x84, &bus).unwrap(), 0);
        enter(&mut cpu, &mut bus, pc + 4);
        assert_eq!(cpu.pending_irq, 0);
    }
}

#[test]
fn fast_pwm_drives_only_the_six_compare_pads_and_preserves_latches() {
    for (name, masks) in [
        (
            "atmega644p",
            [(8, 0), (16, 0), (0, 32), (0, 16), (0, 128), (0, 64)],
        ),
        (
            "atmega168",
            [(0, 64), (0, 32), (2, 0), (4, 0), (8, 0), (0, 8)],
        ),
    ] {
        let (mut cpu, mut bus) = setup(name);
        for ddr in [0x24, 0x2a] {
            cpu.data_write(ddr, 0xff, &mut bus).unwrap();
        }
        cpu.data_write(0x81, 8, &mut bus).unwrap();
        for (n, expected) in masks.into_iter().enumerate() {
            let (reg, mode) = [(0x44, 3), (0x80, 1), (0xb0, 3)][n / 2];
            cpu.data_write(reg, mode | [0x80, 0x20][n % 2], &mut bus)
                .unwrap();
            cpu.sync_oc_pins(&mut bus);
            let read = |addr| cpu.data_read(addr, &bus).unwrap();
            assert_eq!((read(0x23), read(0x29)), expected, "{name} unit {n}");
            assert_eq!((read(0x25), read(0x2b)), (0, 0));
            cpu.data_write(reg, 0, &mut bus).unwrap();
            cpu.sync_oc_pins(&mut bus);
        }
    }
}

#[test]
fn adc_timing_mux_reference_and_result_lock_are_independent() {
    for (name, code, pc, bandgap) in [
        ("atmega1284p", 400, 0x60, 0x5e),
        ("atmega644p", 400, 0x60, 0x5e),
        ("atmega168", 930, 0x54, 0x4e),
    ] {
        let (mut cpu, mut bus) = setup(name);
        let adc = bus.find_peripheral_index_by_name("adc").unwrap();
        assert!(bus.peripherals[adc].dev.set_adc_channel_input(7, 1000));
        cpu.data_write(0x7c, 0xc7, &mut bus).unwrap(); // REFS=11: 2.56 V or 1.1 V
        cpu.data_write(0x7a, 0xcf, &mut bus).unwrap(); // single, interrupt, /128
        cpu.cycles = 26 * 128 - 1;
        cpu.mega_adc_poll(&bus).unwrap();
        assert_eq!((cpu.adcsra & 0x50, cpu.pending_irq), (0x40, 0));
        cpu.cycles += 1;
        cpu.mega_adc_poll(&bus).unwrap();
        assert_eq!(cpu.adcsra & 0x50, 0x10);
        enter(&mut cpu, &mut bus, pc);
        assert_eq!(cpu.adcsra & 0x10, 0);
        let lo = cpu.data_read(0x78, &bus).unwrap();
        cpu.data_write(0x7c, bandgap, &mut bus).unwrap();
        cpu.data_write(0x7a, 0xcf, &mut bus).unwrap();
        cpu.cycles += 14 * 128;
        cpu.mega_adc_poll(&bus).unwrap();
        let hi = cpu.data_read(0x79, &bus).unwrap();
        assert_eq!(
            u16::from_le_bytes([lo, hi]),
            code,
            "ADCL locked the old result"
        );
        assert_ne!(cpu.pending_irq, 0);
        cpu.data_write(0x7a, 0xdf, &mut bus).unwrap(); // W1C and restart
        assert_eq!(cpu.pending_irq, 0);
        cpu.cycles += 14 * 128;
        cpu.mega_adc_poll(&bus).unwrap();
        assert_eq!((cpu.adcl, cpu.adch), (225, 0), "bandgap at 5 V");
        cpu.data_write(0x7c, 0x48, &mut bus).unwrap();
        cpu.data_write(0x7a, 0xdf, &mut bus).unwrap();
        cpu.cycles += 14 * 128;
        cpu.mega_adc_poll(&bus).unwrap();
        assert_eq!((cpu.adcl, cpu.adch), (0, 0), "no 328P temperature sensor");
    }
}

#[test]
fn spi_master_ss_mode_fault_and_transfer_time_use_the_right_pad_and_slot() {
    for (name, ss, pc) in [("atmega644p", 4, 0x4c), ("atmega168", 2, 0x44)] {
        let (mut cpu, mut bus) = setup(name);
        drive(&mut bus, "portb", ss, true); // all other inputs low
        cpu.data_write(0x4c, 0xd0, &mut bus).unwrap();
        cpu.data_write(0x4e, 0xa5, &mut bus).unwrap();
        cpu.cycles = 31;
        cpu.mega_spi_poll(&bus);
        assert_eq!(cpu.data_read(0x4d, &bus).unwrap(), 0);
        cpu.cycles += 1;
        cpu.mega_spi_poll(&bus);
        assert_eq!(cpu.data_read(0x4d, &bus).unwrap(), 0x80);
        enter(&mut cpu, &mut bus, pc);
        assert_eq!(cpu.data_read(0x4d, &bus).unwrap(), 0);
        drive(&mut bus, "portb", ss, false);
        cpu.mega_spi_poll(&bus);
        assert_eq!(cpu.data_read(0x4c, &bus).unwrap(), 0xc0);
        enter(&mut cpu, &mut bus, pc);
    }
}

#[test]
fn last_eeprom_byte_survives_reset_and_ready_follows_the_write() {
    for (name, high, pc) in [("atmega644p", 7, 0x64), ("atmega168", 1, 0x58)] {
        let (mut cpu, mut bus) = setup(name);
        for (addr, value) in [
            (0x42, 0xff),
            (0x41, 0xff),
            (0x40, 0x3c),
            (0x3f, 4),
            (0x3f, 10),
        ] {
            cpu.data_write(addr, value, &mut bus).unwrap();
        }
        assert_eq!(cpu.data_read(0x42, &bus).unwrap(), high);
        cpu.cycles = 54_399; // 3.4 ms at 16 MHz, less one clock
        cpu.sync_eeprom_irq();
        assert_eq!(cpu.pending_irq, 0);
        cpu.cycles += 1;
        cpu.sync_eeprom_irq();
        enter(&mut cpu, &mut bus, pc);
        cpu.reset(&mut bus).unwrap();
        for (addr, value) in [(0x42, high), (0x41, 0xff), (0x3f, 1)] {
            cpu.data_write(addr, value, &mut bus).unwrap();
        }
        assert_eq!(cpu.data_read(0x40, &bus).unwrap(), 0x3c);
    }
}

#[test]
fn watchdog_and_twi_start_use_different_slots_on_each_part() {
    for (name, wdt, twi) in [("atmega644p", 0x20, 0x68), ("atmega168", 0x18, 0x60)] {
        let (mut cpu, mut bus) = setup(name);
        assert_eq!(cpu.data_read(0xba, &bus).unwrap(), 0xfe);
        cpu.data_write(0xbd, 0xff, &mut bus).unwrap();
        assert_eq!(cpu.data_read(0xbd, &bus).unwrap(), 0xfe);
        cpu.data_write(0xbc, 0xa4, &mut bus).unwrap(); // START, TWIE clear
        assert_eq!(cpu.data_read(0xb9, &bus).unwrap(), 8);
        assert_eq!(cpu.pending_irq, 0);
        cpu.data_write(0xbc, 5, &mut bus).unwrap(); // unmask without clearing TWINT
        cpu.data_write(0x60, 0x40, &mut bus).unwrap();
        cpu.cycles = 256_000;
        assert!(!cpu.wdt_poll(&mut bus).unwrap());
        enter(&mut cpu, &mut bus, wdt);
        assert_eq!(cpu.data_read(0x60, &bus).unwrap() & 0x80, 0);
        enter(&mut cpu, &mut bus, twi);
        assert_eq!(cpu.data_read(0xbc, &bus).unwrap(), 0x85);
        enter(&mut cpu, &mut bus, twi); // TWINT is still asserted
        cpu.data_write(0xbc, 0x95, &mut bus).unwrap(); // STOP
        assert_eq!(cpu.pending_irq, 0);
    }
}

#[test]
fn timer0_and_timer2_compare_deadlines_include_the_prescaler_and_blocked_tick() {
    for (name, t0_pc, t2_pc) in [("atmega644p", 0x40, 0x24), ("atmega168", 0x38, 0x1c)] {
        let (mut cpu, mut bus) = setup(name);
        cpu.set_flag_i(true);
        for (reg, mask) in [(0x44, 0x6e), (0xb0, 0x70)] {
            cpu.data_write(reg + 3, 5, &mut bus).unwrap();
            cpu.data_write(reg + 4, 2, &mut bus).unwrap();
            cpu.data_write(reg, 2, &mut bus).unwrap(); // CTC
            cpu.data_write(reg + 1, 2, &mut bus).unwrap(); // /8
            cpu.data_write(mask, 7, &mut bus).unwrap();
        }
        // Compare B after leaving 2, A after leaving 5, no overflow.
        for (t2, t0, count) in [(t2_pc + 4, t0_pc + 4, 3), (t2_pc, t0_pc, 0)] {
            cpu.set_flag_i(true);
            assert_eq!(cpu.timer0_wake_cycles(), Some(24));
            assert_eq!(cpu.timer2_wake_cycles(), Some(24));
            cpu.tick_io_timers(23);
            assert_eq!((cpu.tifr0, cpu.tifr2), (0, 0));
            assert_eq!(cpu.timer0_wake_cycles(), Some(1));
            assert_eq!(cpu.timer2_wake_cycles(), Some(1));
            cpu.tick_io_timers(1);
            assert_eq!((cpu.tcnt0, cpu.tcnt2), (count, count));
            enter(&mut cpu, &mut bus, t2);
            enter(&mut cpu, &mut bus, t0);
        }
        for reg in [0x46, 0xb2] {
            cpu.data_write(reg, 2, &mut bus).unwrap();
        }
        cpu.set_flag_i(true);
        assert_eq!(cpu.timer0_wake_cycles(), Some(32));
        assert_eq!(cpu.timer2_wake_cycles(), Some(32));
        cpu.tick_io_timers(32);
        assert_eq!((cpu.tifr0, cpu.tifr2), (2, 2));
    }
}

#[test]
fn dual_slope_timer0_and_timer2_hit_on_both_slopes_and_wrap_at_bottom() {
    for name in ["atmega644p", "atmega168"] {
        let (mut cpu, mut bus) = setup(name);
        cpu.set_flag_i(true);
        for (reg, mask) in [(0x44, 0x6e), (0xb0, 0x70)] {
            cpu.data_write(reg + 3, 10, &mut bus).unwrap();
            cpu.data_write(reg + 4, 4, &mut bus).unwrap();
            cpu.data_write(reg, 1, &mut bus).unwrap();
            cpu.data_write(reg + 1, 9, &mut bus).unwrap(); // WGM 5, /1
            cpu.data_write(mask, 7, &mut bus).unwrap();
        }
        for (delay, count, flag) in [(5, 5, 4), (6, 9, 2), (6, 3, 4), (3, 0, 1)] {
            assert_eq!(cpu.timer0_wake_cycles(), Some(delay));
            assert_eq!(cpu.timer2_wake_cycles(), Some(delay));
            for _ in 1..delay {
                cpu.tick_io_timers(1);
                assert_eq!((cpu.tifr0, cpu.tifr2), (0, 0));
            }
            cpu.tick_io_timers(1);
            assert_eq!((cpu.tcnt0, cpu.tcnt2), (count, count));
            assert_eq!((cpu.tifr0, cpu.tifr2), (flag, flag));
            cpu.data_write(0x35, flag, &mut bus).unwrap();
            cpu.data_write(0x37, flag, &mut bus).unwrap();
        }
        cpu.tick_io_timers(20_003);
        assert_eq!((cpu.tcnt0, cpu.tcnt2), (3, 3));
        assert_eq!((cpu.tifr0, cpu.tifr2), (7, 7));
    }
}

#[test]
fn writing_top_blocks_the_clear_but_not_later_matches_or_max_overflow() {
    for name in ["atmega644p", "atmega168"] {
        let (mut cpu, mut bus) = setup(name);
        cpu.set_flag_i(true);
        // CTC, TOP = 5, compare B above TOP. Write the counter to TOP
        // while stopped. One pass through MAX must precede normal CTC.
        for (reg, val) in [
            (0x47, 5),
            (0x48, 7),
            (0x46, 5),
            (0x44, 2),
            (0x45, 1),
            (0xb3, 5),
            (0xb4, 7),
            (0xb2, 5),
            (0xb0, 2),
            (0xb1, 1),
            (0x88, 5),
            (0x8a, 7),
            (0x84, 5),
            (0x81, 9),
            (0x6e, 7),
            (0x6f, 7),
            (0x70, 7),
        ] {
            cpu.data_write(reg, val, &mut bus).unwrap();
        }
        cpu.tick_io_timers(1);
        assert_eq!((cpu.tcnt0, cpu.t1.tcnt, cpu.tcnt2), (6, 6, 6));
        assert_eq!(cpu.timer0_wake_cycles(), Some(2));
        assert_eq!(cpu.timer1_wake_cycles(), Some(2));
        assert_eq!(cpu.timer2_wake_cycles(), Some(2));
        cpu.tick_io_timers(2);
        assert_eq!((cpu.tifr0, cpu.t1.tifr, cpu.tifr2), (4, 4, 4));
        cpu.tick_io_timers(247);
        assert_eq!((cpu.tcnt0, cpu.t1.tcnt, cpu.tcnt2), (255, 255, 255));
        assert_eq!((cpu.tifr0, cpu.t1.tifr, cpu.tifr2), (4, 4, 4));
        cpu.tick_io_timers(1);
        assert_eq!((cpu.tifr0, cpu.t1.tifr, cpu.tifr2), (5, 4, 5));
        cpu.tick_io_timers(65535 - 256);
        assert_eq!((cpu.t1.tcnt, cpu.t1.tifr), (65535, 4));
        cpu.tick_io_timers(1);
        assert_eq!((cpu.t1.tcnt, cpu.t1.tifr), (0, 5));
        cpu.data_write(0x36, 7, &mut bus).unwrap();
        cpu.tick_io_timers(6);
        assert_eq!((cpu.t1.tcnt, cpu.t1.tifr), (0, 2));
    }
}

const FAMILY: [&str; 3] = ["atmega1284p", "atmega644p", "atmega168"];

#[test]
fn variable_pwm_top_write_misses_the_turn_and_the_compare() {
    for name in ["atmega644p", "atmega168", "atmega1284p"] {
        for mode in [1, 3] {
            // WGM 5 and 7
            let (mut cpu, mut bus) = setup(name);
            for base in [0x44, 0xb0] {
                for (offset, value) in [(0, mode), (3, 5), (2, 5), (1, 9)] {
                    cpu.data_write(base + offset, value, &mut bus).unwrap();
                }
            }
            cpu.tick_io_timers(1);
            assert_eq!(
                (cpu.tcnt0, cpu.tcnt2, cpu.tifr0, cpu.tifr2),
                (6, 6, 0, 0),
                "{name}"
            );
            cpu.tick_io_timers(250);
            assert_eq!((cpu.tcnt0, cpu.tcnt2, cpu.tifr0, cpu.tifr2), (0, 0, 1, 1));
            cpu.tick_io_timers(6);
            let next = if mode == 1 { 4 } else { 0 };
            assert_eq!((cpu.tcnt0, cpu.tcnt2), (next, next));
        }
    }
}

#[test]
fn masked_falling_capture_latches_before_unmask() {
    for (name, base, port, bit, mask) in [
        ("atmega168", 0x80, "portb", 0, 0x6f),
        ("atmega644p", 0x80, "portd", 6, 0x6f),
        ("atmega1284p", 0x80, "portd", 6, 0x6f),
        ("atmega1284p", 0x90, "portb", 5, 0x71),
    ] {
        let (mut cpu, mut bus) = setup(name);
        cpu.data_write(base + 1, 1, &mut bus).unwrap();
        cpu.tick_io_timers(17);
        for high in [true, false] {
            drive(&mut bus, port, bit, high);
            cpu.sample_ext_pins(&bus);
            cpu.sample_mega_icp(&bus);
        }
        assert_eq!(cpu.data_read(base + 6, &bus).unwrap(), 17);
        assert_eq!(cpu.pending_irq, 0);
        cpu.data_write(mask, 32, &mut bus).unwrap();
        assert_ne!(cpu.pending_irq, 0);
    }
}

#[test]
fn icr_is_writable_only_as_top() {
    for name in FAMILY {
        let (mut cpu, mut bus) = setup(name);
        for base in [0x80, 0x90] {
            if base == 0x90 && name != "atmega1284p" {
                continue;
            }
            for (mode, low) in [(24, 5), (0, 9)] {
                cpu.data_write(base + 1, mode, &mut bus).unwrap();
                cpu.data_write(base + 7, low, &mut bus).unwrap();
                cpu.data_write(base + 6, low, &mut bus).unwrap();
                assert_eq!(cpu.data_read(base + 6, &bus).unwrap(), 5);
                assert_eq!(cpu.data_read(base + 7, &bus).unwrap(), 5);
            }
        }
    }
}

#[test]
fn late_rx_takes_a_whole_frame_from_arrival() {
    for name in FAMILY {
        let (mut cpu, mut bus) = setup(name);
        cpu.data_write(0xc1, 0x90, &mut bus).unwrap();
        cpu.cycles = 1000;
        assert_eq!(bus.deliver_uart_rx_named("usart0", &[0xab]).unwrap(), 1);
        for (now, rxc) in [(1000, 0), (1159, 0), (1160, 128)] {
            cpu.cycles = now;
            assert_eq!(cpu.data_read(0xc0, &bus).unwrap() & 128, rxc);
        }
        assert_eq!(cpu.data_read(0xc6, &bus).unwrap(), 0xab);
    }
}

#[test]
fn usart_tx_can_wake_idle_only() {
    for name in FAMILY {
        for mode in [5, 3, 1] {
            let (mut cpu, mut bus) = setup(name);
            cpu.data_write(0xc1, 0x48, &mut bus).unwrap();
            cpu.data_write(0xc6, 65, &mut bus).unwrap();
            cpu.data_write(0x53, mode, &mut bus).unwrap();
            cpu.set_flag_i(true);
            cpu.exec_sleep();
            for _ in 0..161 {
                cpu.step(&mut bus, &[], &SimulationConfig::default())
                    .unwrap();
            }
            assert_eq!(cpu.sleeping, mode != 1);
            assert_eq!(cpu.serial_tx.len(), usize::from(mode == 1));
        }
    }
}

#[test]
fn watchdog_discards_adc_state() {
    for name in FAMILY {
        let (mut cpu, mut bus) = setup(name);
        cpu.data_write(0x60, 8, &mut bus).unwrap();
        cpu.cycles = 255999;
        cpu.data_write(0x7c, 0x5e, &mut bus).unwrap();
        cpu.data_write(0x7a, 0xcf, &mut bus).unwrap();
        cpu.cycles = 256000;
        assert!(cpu.wdt_poll(&mut bus).unwrap());
        assert_eq!(
            (cpu.admux, cpu.adcsra, cpu.adcl, cpu.adch, cpu.pending_irq),
            (0, 0, 0, 0, 0)
        );
    }
}

#[test]
fn faster_clock_select_does_not_replay_old_cycles() {
    for name in FAMILY {
        let (mut cpu, mut bus) = setup(name);
        for (cs, n) in [(5, 61), (2, 2), (1, 1)] {
            for addr in [0x45, 0x81, 0xb1, 0x91] {
                cpu.data_write(addr, cs, &mut bus).unwrap();
            }
            cpu.tick_io_timers(n);
        }
        assert_eq!((cpu.tcnt0, cpu.t1.tcnt, cpu.tcnt2), (1, 1, 1));
        assert_eq!(
            cpu.data_read(0x94, &bus).unwrap(),
            u8::from(name == "atmega1284p")
        );
    }
}

#[test]
fn prtim3_freezes_counter_and_deadline() {
    let (mut cpu, mut bus) = setup("atmega1284p");
    cpu.set_flag_i(true);
    for (addr, v) in [(0x98, 5), (0x91, 1), (0x71, 2), (0x65, 1)] {
        cpu.data_write(addr, v, &mut bus).unwrap();
    }
    assert_eq!(cpu.timer345_wake_cycles(), None);
    cpu.data_write(0x94, 7, &mut bus).unwrap();
    drive(&mut bus, "portb", 5, true);
    cpu.sample_mega_icp(&bus);
    drive(&mut bus, "portb", 5, false);
    cpu.sample_mega_icp(&bus);
    assert_eq!(cpu.data_read(0x38, &bus).unwrap(), 0);
    cpu.tick_io_timers(10);
    assert_eq!(cpu.data_read(0x94, &bus).unwrap(), 0);
    cpu.data_write(0x65, 0, &mut bus).unwrap();
    assert_eq!(cpu.timer345_wake_cycles(), Some(6));
}

#[test]
fn out_to_pin_read_needs_one_clock() {
    for name in FAMILY {
        let (mut cpu, mut bus) = setup(name);
        cpu.data_write(0x24, 1, &mut bus).unwrap();
        // LDI r16,1 / OUT PORTB,r16 / IN r17,PINB / IN r18,PINB
        // OUT PINB,r16 toggles low. NOP before IN r19,PINB lets it settle.
        cpu.load_words(0, &[0xe001, 0xb905, 0xb113, 0xb123, 0xb903, 0x0000, 0xb133]);
        for _ in 0..7 {
            cpu.step(&mut bus, &[], &SimulationConfig::default())
                .unwrap();
        }
        assert_eq!(&cpu.r[17..20], &[0, 1, 0]);
    }
}

#[test]
fn idle_pwm_pcint_matches_stepped_wake() {
    fn run(skip: bool) -> (u64, u8, u8) {
        let (mut cpu, mut bus) = setup("atmega168");
        // Establish OC0A high before arming PCINT22. No timer IRQ is enabled.
        for (addr, value) in [(0x2a, 64), (0x47, 32), (0x44, 0x83), (0x45, 1)] {
            cpu.data_write(addr, value, &mut bus).unwrap();
        }
        let config = SimulationConfig::default();
        cpu.load_words(0x100, &[0, 0, 0x9588, 0xcfff]);
        cpu.pc = 0x100;
        cpu.step(&mut bus, &[], &config).unwrap();
        for (addr, value) in [(0x6d, 64), (0x68, 4), (0x53, 1)] {
            cpu.data_write(addr, value, &mut bus).unwrap();
        }
        cpu.step(&mut bus, &[], &config).unwrap();
        cpu.data_write(0x3b, 4, &mut bus).unwrap();
        cpu.set_flag_i(true);
        cpu.step(&mut bus, &[], &config).unwrap();
        assert!(cpu.sleeping);
        while cpu.cycles < 100 && cpu.pc != 0x14 {
            if skip {
                if let Some(n) = cpu.idle_fast_forward_budget(&bus) {
                    cpu.fast_forward_idle_cycles(n.min(100 - cpu.cycles));
                }
            }
            cpu.step(&mut bus, &[], &config).unwrap();
        }
        assert_eq!(cpu.pc, 0x14, "PCINT2 vector, skip={skip}");
        let pd = cpu.data_read(0x29, &bus).unwrap();
        assert_eq!(pd & 64, 0);
        (cpu.cycles, cpu.tcnt0, pd)
    }
    let stepped = run(false);
    assert_eq!(run(true), stepped);
}

#[test]
fn adc_switch_to_asserted_timer_flag_triggers_once() {
    for name in ["atmega1284p", "atmega644p", "atmega168"] {
        let (mut cpu, mut bus) = setup(name);
        cpu.load_words(0, &[0; 80]);
        let config = SimulationConfig::default();
        // Arm on TOV0, then let Timer0 set OCF0A without overflowing.
        for (addr, value) in [(0x7b, 4), (0x7a, 0xa0), (0x47, 2), (0x45, 1)] {
            cpu.data_write(addr, value, &mut bus).unwrap();
        }
        for _ in 0..5 {
            cpu.step(&mut bus, &[], &config).unwrap();
        }
        assert_eq!(cpu.data_read(0x35, &bus).unwrap() & 3, 2);
        assert_eq!(cpu.data_read(0x7a, &bus).unwrap() & 0x50, 0);
        cpu.data_write(0x7b, 3, &mut bus).unwrap();
        cpu.step(&mut bus, &[], &config).unwrap();
        assert_eq!(cpu.data_read(0x7a, &bus).unwrap() & 0x40, 0x40, "{name}");
        for _ in 0..52 {
            cpu.step(&mut bus, &[], &config).unwrap();
        }
        assert_eq!(cpu.data_read(0x7a, &bus).unwrap() & 0x50, 0x10);
        cpu.data_write(0x7b, 3, &mut bus).unwrap();
        cpu.step(&mut bus, &[], &config).unwrap();
        assert_eq!(cpu.data_read(0x7a, &bus).unwrap() & 0x50, 0x10);
    }
}

#[test]
fn atmega168_siblings_keep_geometry_without_exact_decoder() {
    for suffix in ["A", "P", "PA", "PB"] {
        for prefix in ["", "simavr-"] {
            let name = format!("{prefix}ATmega168{suffix}");
            let cpu = Avr::for_chip_name(&name);
            assert_ne!(cpu.model, AvrModel::Atmega168);
            assert_eq!(
                cpu.geometry(),
                Avr::for_chip_name("atmega168").geometry(),
                "{name}"
            );
        }
    }
}
