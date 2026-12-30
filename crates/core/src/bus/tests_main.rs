// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Unit tests for [`crate::bus::SystemBus`] (split out of bus/mod.rs).

use super::*;
use labwired_config::{
    Access, ChipDescriptor, PeripheralDescriptor, RegisterDescriptor, SystemManifest, TimingAction,
    TimingDescriptor, TimingTrigger,
};
use std::path::PathBuf;

#[test]
fn esp32s3_spi_latches_display_dc_from_gpio_output() {
    use crate::peripherals::esp32s3::gpio::Esp32s3Gpio;
    use crate::peripherals::esp32s3::gpspi::Esp32s3Spi;
    use crate::peripherals::spi::SpiDevice;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    struct DcSpy(Arc<AtomicBool>);
    impl SpiDevice for DcSpy {
        fn transfer(&mut self, _mosi: u8) -> u8 {
            0
        }
        fn cs_pin(&self) -> &str {
            "GPIO10"
        }
        fn dc_source(&self) -> Option<(u64, u8)> {
            Some((0x6000_4004, 11))
        }
        fn set_dc_level(&mut self, level: bool) {
            self.0.store(level, Ordering::SeqCst);
        }
    }

    let observed = Arc::new(AtomicBool::new(false));
    let mut spi = Esp32s3Spi::new(21);
    spi.push_device(Box::new(DcSpy(observed.clone())));

    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "gpio",
        0x6000_4000,
        0x1000,
        None,
        Box::new(Esp32s3Gpio::new()),
    );
    bus.add_peripheral("spi2_s3", 0x6002_4000, 0x1000, None, Box::new(spi));
    bus.refresh_peripheral_index();
    crate::Bus::write_u32(&mut bus, 0x6000_4004, 1 << 11).unwrap();
    let spi_index = bus.find_peripheral_index_by_name("spi2_s3").unwrap();

    bus.maybe_latch_dc(spi_index);

    assert!(observed.load(Ordering::SeqCst));
}

#[test]
fn gpio_edge_snapshot_skips_generic_gpio_without_edge_observers() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[derive(Debug)]
    struct EdgeObserver;

    impl crate::Peripheral for EdgeObserver {
        fn read(&self, _offset: u64) -> crate::SimResult<u8> {
            Ok(0)
        }

        fn write(&mut self, _offset: u64, _value: u8) -> crate::SimResult<()> {
            Ok(())
        }

        fn observes_gpio_edges(&self) -> bool {
            true
        }
    }

    #[derive(Debug)]
    struct CountedGpio(Arc<AtomicUsize>);

    impl crate::Peripheral for CountedGpio {
        fn read(&self, _offset: u64) -> crate::SimResult<u8> {
            Ok(0)
        }

        fn write(&mut self, _offset: u64, _value: u8) -> crate::SimResult<()> {
            Ok(())
        }

        fn read_gpio_input_word(&self) -> u32 {
            self.0.fetch_add(1, Ordering::SeqCst);
            0
        }
    }

    fn bus_with_observer(include_observer: bool) -> (SystemBus, Arc<AtomicUsize>) {
        let mut bus = SystemBus::empty();
        let gpio_reads = Arc::new(AtomicUsize::new(0));
        bus.add_peripheral(
            "gpio",
            0x6000_4000,
            0x1000,
            None,
            Box::new(CountedGpio(gpio_reads.clone())),
        );
        if include_observer {
            bus.add_peripheral("edge-observer", 0x1000, 0x100, None, Box::new(EdgeObserver));
        }
        (bus, gpio_reads)
    }

    let (mut without_observer, gpio_reads_without_observer) = bus_with_observer(false);
    without_observer.tick_peripherals_fully();
    assert_eq!(
        gpio_reads_without_observer.load(Ordering::SeqCst),
        0,
        "a generic GPIO name alone must not trigger per-tick input polling"
    );

    let (mut with_observer, gpio_reads_with_observer) = bus_with_observer(true);
    with_observer.tick_peripherals_fully();
    assert_eq!(
        gpio_reads_with_observer.load(Ordering::SeqCst),
        1,
        "GPIO edge observers still need the input snapshot"
    );
}

#[test]
fn gpio_edges_are_raised_at_the_write_and_do_not_block_the_fast_path() {
    use std::sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    };

    #[derive(Debug)]
    struct Port(Arc<AtomicU32>);
    impl crate::Peripheral for Port {
        fn read(&self, _offset: u64) -> crate::SimResult<u8> {
            Ok(0)
        }
        fn write(&mut self, _offset: u64, value: u8) -> crate::SimResult<()> {
            self.0.store(u32::from(value), Ordering::SeqCst);
            Ok(())
        }
        fn read_gpio_input_word(&self) -> u32 {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[derive(Debug)]
    struct Sink(Arc<Mutex<Vec<(u8, u8, u8)>>>);
    impl crate::Peripheral for Sink {
        fn read(&self, _offset: u64) -> crate::SimResult<u8> {
            Ok(0)
        }
        fn write(&mut self, _offset: u64, _value: u8) -> crate::SimResult<()> {
            Ok(())
        }
        fn observes_gpio_edges(&self) -> bool {
            true
        }
        fn observe_gpio_change(&mut self, changes: &[(u8, u8, u8)]) -> bool {
            self.0.lock().unwrap().extend_from_slice(changes);
            false
        }
    }

    let levels = Arc::new(AtomicU32::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SystemBus::empty();
    bus.add_peripheral("gpio0", 0x5000_0000, 0x1000, None, Box::new(Port(levels)));
    bus.add_peripheral("sink", 0x1000, 0x100, None, Box::new(Sink(seen.clone())));
    bus.legacy_walk_disabled = true;
    // Only meaningful where the scheduler can delete the walk.
    assert_eq!(
        bus.per_cycle_tick_is_trivial(),
        cfg!(feature = "event-scheduler"),
        "an edge observer must not pin the per-cycle tick"
    );

    // First tick adopts the baseline; nothing has moved.
    bus.tick_peripherals_fully();
    assert!(seen.lock().unwrap().is_empty());

    // A pulse inside one window: both transitions are seen, in order, with no
    // tick in between.
    bus.write_u8(0x5000_0000, 1).unwrap();
    bus.write_u8(0x5000_0000, 0).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(0, 0, 1), (0, 0, 0)]);

    // A write to an unrelated peripheral raises nothing.
    bus.write_u8(0x1000, 7).unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);

    // A level change that bypassed the write choke is still caught by the
    // next tick, exactly once.
    bus.write_u8(0x5000_0000, 4).unwrap();
    bus.tick_peripherals_fully();
    bus.tick_peripherals_fully();
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(seen.lock().unwrap()[2], (0, 2, 1));
}

#[test]
fn timer_poll_coalesce_uses_peripheral_access_class_not_chip_names() {
    let mut bus = SystemBus::new();
    // Systimer model owns ESP register map; bus only sees MmioAccessClass.
    bus.add_peripheral(
        "systimer",
        0x6002_3000,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32s3::systimer::Systimer::new(
            160_000_000,
        )),
    );
    // Default StubPeripheral is SideEffecting (CPU-agnostic default).
    bus.add_peripheral(
        "gpio",
        0x6000_4000,
        0x1000,
        None,
        Box::new(crate::peripherals::stub::StubPeripheral::new(0x1000)),
    );
    let sys_idx = bus.find_peripheral_index_by_name("systimer").unwrap();
    let gpio_idx = bus.find_peripheral_index_by_name("gpio").unwrap();

    bus.reset_mmio_activity_counters();
    for i in 1..=3 {
        bus.note_mmio_activity(sys_idx, 0x04);
        assert!(
            !bus.take_timer_poll_coalesce_eligible(0x1000),
            "split time_us_64 ({i}/3 TIMERAW loads) must not skip"
        );
        bus.reset_mmio_activity_counters();
    }
    bus.note_mmio_activity(sys_idx, 0x04);
    assert!(
        bus.take_timer_poll_coalesce_eligible(0x1000),
        "a second time_us_64 (4th consecutive timer-only access) should coalesce"
    );

    // Four split reads in straight-line code (pico-sdk alarm handler:
    // `time_us_64`, then one more TIMERAWL load in `ta_set_timeout`) never
    // come back to a site, so they are not a polling loop.
    for site in [0x2000, 0x2004, 0x2006, 0x2040, 0x2044] {
        bus.reset_mmio_activity_counters();
        bus.note_mmio_activity(sys_idx, 0x04);
        assert!(
            !bus.take_timer_poll_coalesce_eligible(site),
            "a split timer read at new site {site:#x} must not skip"
        );
    }
    // The same streak coalesces as soon as a read comes back to a site.
    bus.reset_mmio_activity_counters();
    bus.note_mmio_activity(sys_idx, 0x04);
    assert!(bus.take_timer_poll_coalesce_eligible(0x2040));
    // A side-effecting access ends the streak and forgets its sites.
    bus.reset_mmio_activity_counters();
    bus.note_mmio_activity(gpio_idx, 0x00);
    assert!(!bus.take_timer_poll_coalesce_eligible(0x2040));
    for i in 1..=3 {
        bus.reset_mmio_activity_counters();
        bus.note_mmio_activity(sys_idx, 0x04);
        assert!(
            !bus.take_timer_poll_coalesce_eligible(0x2040),
            "after a side effect the loop needs four reads again ({i}/3)"
        );
    }

    bus.reset_mmio_activity_counters();
    bus.note_mmio_activity(sys_idx, 0x04); // poll class (model decides)
    bus.note_mmio_activity(sys_idx, 0x44); // poll class
    assert!(
        bus.take_timer_poll_coalesce_eligible(0x1000),
        "pure freerunning-timer polls should coalesce"
    );

    bus.reset_mmio_activity_counters();
    bus.note_mmio_activity(sys_idx, 0x04);
    bus.note_mmio_activity(sys_idx, 0x44);
    bus.note_mmio_activity(gpio_idx, 0x00); // side-effecting
    assert!(!bus.take_timer_poll_coalesce_eligible(0x1000));
}

/// Resource metrics P1: successful RAM/flash/extra_mem accesses increment
/// memory counters; peri MMIO increments `peripheral_accesses` only (no
/// double-count as memory).
#[test]
fn access_counts_track_memory_and_peripheral_separately() {
    use crate::Bus;

    let mut bus = SystemBus::new();
    // SystemBus::new places RAM at 0x2000_0000 and a gpio peripheral at
    // 0x4001_0800. Flash is at 0x0.
    assert_eq!(bus.access_counts(), (0, 0, 0));

    let _ = bus.read_u32(0x2000_0000).expect("ram read");
    let _ = bus.read_u8(0x0000_0010).expect("flash read");
    bus.write_u32(0x2000_0100, 0xA5A5_A5A5).expect("ram write");
    bus.write_u8(0x2000_0104, 0x5A).expect("ram byte write");

    let (reads, writes, peri) = bus.access_counts();
    assert_eq!(
        reads,
        2,
        "one ram word + one flash byte read; counts={:?}",
        bus.access_counts()
    );
    assert_eq!(
        writes,
        2,
        "two ram writes; counts={:?}",
        bus.access_counts()
    );
    assert_eq!(peri, 0, "no MMIO yet; counts={:?}", bus.access_counts());

    // GPIO on default bus: 0x4001_0800.
    let _ = bus.read_u32(0x4001_0800).expect("gpio read");
    bus.write_u32(0x4001_0800, 0x1).expect("gpio write");
    let (reads2, writes2, peri2) = bus.access_counts();
    assert_eq!(reads2, reads, "peri must not count as memory_reads");
    assert_eq!(writes2, writes, "peri must not count as memory_writes");
    assert_eq!(peri2, 2, "one peri read + one peri write");

    let taken = bus.take_access_counts();
    assert_eq!(taken, (reads2, writes2, peri2));
    assert_eq!(bus.access_counts(), (0, 0, 0));
}

/// A run stuck polling one register reports it: back-to-back accesses to one
/// peripheral offset accumulate, any other register restarts the streak.
#[test]
fn mmio_poll_streak_names_the_register_being_polled() {
    use crate::Bus;

    let mut bus = SystemBus::new();
    assert_eq!(bus.mmio_poll_streak(), None);
    // GPIO on the default bus: 0x4001_0800. Offset 0x08 is a plain register.
    bus.write_u32(0x4001_0800, 0x1).expect("gpio write");
    for _ in 0..5 {
        let _ = bus.read_u32(0x4001_0808).expect("gpio read");
    }
    let (name, offset, count, _) = bus.mmio_poll_streak().expect("a streak");
    assert_eq!((name.as_str(), offset), ("gpioa", 0x08));
    assert_eq!(count, 5);

    let _ = bus.read_u32(0x4001_0800).expect("gpio read");
    let (_, offset, count, _) = bus.mmio_poll_streak().expect("a streak");
    assert_eq!((offset, count), (0x00, 1), "another register restarts it");
}

/// `max_safe_tick_interval`: 1 while the legacy walk is live (the default
/// bus), the batching recommendation once the walk is deleted, and back to
/// 1 when a non-relaxable device (test-only HC-SR04 legacy pin) is present.
#[test]
fn max_safe_tick_interval_relaxes_only_walk_deleted_buses() {
    let mut bus = SystemBus::new();
    assert_eq!(bus.max_safe_tick_interval(), 1, "legacy walk → stay exact");

    bus.legacy_walk_disabled = true;
    let relaxed = bus.max_safe_tick_interval();
    if cfg!(feature = "event-scheduler") {
        assert_eq!(relaxed, RECOMMENDED_TICK_INTERVAL);
    } else {
        assert_eq!(relaxed, 1, "feature-off builds never batch");
    }

    let descriptor = labwired_config::DeviceDescriptor::embedded("hc-sr04")
        .unwrap()
        .unwrap();
    let device = crate::peripherals::components::declarative_gpio::DeclarativeGpioDevice::new(
        "dist".into(),
        &descriptor,
        vec![crate::peripherals::components::declarative_gpio::BoundPin {
            role: "TRIG".into(),
            addr: 0x4800_0014,
            bit: 0,
        }],
        vec![crate::peripherals::components::declarative_gpio::BoundPin {
            role: "ECHO".into(),
            addr: 0x4800_0010,
            bit: 1,
        }],
        1_000_000,
        crate::peripherals::components::declarative_i2c::owned_channels(&descriptor),
    )
    .unwrap();
    bus.gpio_devices.push(Box::new(device));
    assert_eq!(
        bus.max_safe_tick_interval(),
        relaxed,
        "HC-SR04 is relaxable (its edges become scheduler events)"
    );
    bus.resident_scheduling_disabled = true;
    assert_eq!(
        bus.max_safe_tick_interval(),
        1,
        "the test-only legacy-pin override must force interval 1"
    );
}

/// Host CAN test devices are serviced on the tick grid, even when their
/// controller uses the scheduler. Their normal timeout cadence must not change
/// when a browser asks for the recommended interval.
#[test]
fn can_tester_recommendation_preserves_tick_counted_timeout() {
    let mut bus = SystemBus::new();
    bus.legacy_walk_disabled = true;
    let relaxed = bus.max_safe_tick_interval();
    let mut tester = CanUdsTester::new("tester".into(), "not-yet-attached".into());
    tester.max_ticks = 3;
    bus.can_uds_testers.push(tester);
    let interval = bus.max_safe_tick_interval();
    for cycle in 1..=4 {
        bus.current_cycle = cycle;
        if cycle % u64::from(interval) == 0 {
            bus.service_can_uds_testers();
        }
    }
    assert_eq!(bus.can_uds_testers[0].ticks, 4);
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Failed);
    assert!(bus.can_uds_testers[0]
        .failure
        .as_deref()
        .unwrap()
        .contains("3 tester ticks"));
    bus.can_uds_testers.clear();
    assert_eq!(
        bus.max_safe_tick_interval(),
        relaxed,
        "unattached systems retain their batching default"
    );
}

#[test]
fn one_shot_can_tester_keeps_its_service_grid_without_overriding_forced_intervals() {
    let mut bus = SystemBus::new();
    bus.legacy_walk_disabled = true;
    bus.can_diagnostic_testers.push(CanDiagnosticTester {
        id: "tester".into(),
        connection: "fdcan1".into(),
        request_id: 0x7e0,
        request_data: vec![3, 0x22, 0xf1, 0x90],
        sent: false,
    });
    assert_eq!(bus.max_safe_tick_interval(), 1);
    assert_eq!(
        bus.clamp_peripheral_tick_interval(1024),
        1024,
        "an explicit diagnostic interval remains an explicit choice"
    );
}

/// `derive_walk_deletable`: an all-scheduler / inert bus derives deletion;
/// a single walk-dependent peripheral (native Timer, or an unknown model
/// keeping the conservative default) pins the walk on.
#[test]
fn derive_walk_deletable_is_conservative() {
    use crate::peripherals::spi::{Spi, SpiRegisterLayout};
    use crate::peripherals::stub::StubPeripheral;
    use crate::peripherals::timer::Timer;

    // Start from a truly empty peripheral set (`new()` pre-populates a few).
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    assert!(bus.derive_walk_deletable(), "empty bus derives deletion");

    // Scheduler-driven (SPI) + inert stub: still deletable.
    bus.add_peripheral(
        "spi1",
        0x4001_3000,
        0x400,
        None,
        Box::new(Spi::new_with_layout(SpiRegisterLayout::Stm32)),
    );
    bus.add_peripheral(
        "syscfg",
        0x4001_0000,
        0x400,
        None,
        Box::new(StubPeripheral::new(0)),
    );
    assert!(
        bus.derive_walk_deletable(),
        "scheduler + inert-stub bus is walk-independent"
    );

    // Add a native Timer pinned to legacy mode (its `tick()` counts once
    // CEN is set — walk work reachable via MMIO). The bus must NOT derive
    // deletion. (`add_peripheral` attaches the cycle clock, which under
    // `event-scheduler` migrates the timer to the scheduler — detach it
    // so this test keeps pinning the conservative legacy-walker default.)
    bus.add_peripheral("tim2", 0x4000_0000, 0x400, None, Box::new(Timer::new()));
    let tim_idx = bus.find_peripheral_index_by_name("tim2").unwrap();
    bus.peripherals[tim_idx]
        .dev
        .as_any_mut()
        .unwrap()
        .downcast_mut::<Timer>()
        .unwrap()
        .force_legacy_walk();
    assert!(
        !bus.derive_walk_deletable(),
        "a legacy-walk native timer is walk-dependent — walk must stay on"
    );
}

/// The default `needs_legacy_walk() == true` makes an unknown/native model
/// (here the fixed-value `TagPeripheral`, which does not override it) pin the
/// walk on — the conservative default that prevents silently starving a
/// peripheral of ticks.
#[test]
fn derive_walk_deletable_defaults_conservative_for_unknown_models() {
    let mut bus = SystemBus::new();
    bus.peripherals.clear();
    bus.add_peripheral(
        "tag",
        0x4002_0000,
        0x400,
        None,
        Box::new(TagPeripheral(0xAB)),
    );
    assert!(
        !bus.derive_walk_deletable(),
        "a model that doesn't prove walk-independence keeps the walk"
    );
}

/// Minimal fixed-value peripheral for routing tests: reads return a
/// constant tag byte, writes are ignored.
#[derive(Debug)]
struct TagPeripheral(u8);
impl crate::Peripheral for TagPeripheral {
    fn read(&self, _offset: u64) -> crate::SimResult<u8> {
        Ok(self.0)
    }
    fn write(&mut self, _offset: u64, _value: u8) -> crate::SimResult<()> {
        Ok(())
    }
}

fn declarative_descriptor(timing: Option<Vec<TimingDescriptor>>) -> PeripheralDescriptor {
    PeripheralDescriptor {
        peripheral: "test".to_string(),
        version: "1.0".to_string(),
        registers: vec![
            RegisterDescriptor {
                id: "CTRL".to_string(),
                address_offset: 0x00,
                size: 32,
                access: Access::ReadWrite,
                reset_value: 0,
                fields: vec![],
                side_effects: None,
            },
            RegisterDescriptor {
                id: "STATUS".to_string(),
                address_offset: 0x04,
                size: 32,
                access: Access::ReadWrite,
                reset_value: 0,
                fields: vec![],
                side_effects: None,
            },
        ],
        interrupts: None,
        timing,
    }
}

#[test]
fn declarative_peripherals_enter_legacy_tick_set_only_while_events_are_pending() {
    let mut bus = SystemBus::empty();
    bus.add_peripheral(
        "idle_declarative",
        0x1000,
        0x100,
        None,
        Box::new(crate::peripherals::declarative::GenericPeripheral::new(
            declarative_descriptor(None),
        )),
    );
    assert!(
        bus.legacy_tick_indices.is_empty(),
        "declarative peripherals with no timing events should not be in the hot tick set"
    );

    bus.add_peripheral(
        "delayed_declarative",
        0x2000,
        0x100,
        None,
        Box::new(crate::peripherals::declarative::GenericPeripheral::new(
            declarative_descriptor(Some(vec![TimingDescriptor {
                id: "set-status".to_string(),
                trigger: TimingTrigger::Write {
                    register: "CTRL".to_string(),
                    value: Some(1),
                    mask: None,
                },
                delay_cycles: 0,
                action: TimingAction::SetBits {
                    register: "STATUS".to_string(),
                    bits: 1,
                },
                interrupt: None,
            }])),
        )),
    );
    assert!(
        bus.legacy_tick_indices.is_empty(),
        "write-triggered declarative timing is inactive until firmware writes the trigger"
    );

    bus.write_u32(0x2000, 1).unwrap();
    assert!(
        bus.peripherals[1].dev.legacy_tick_active(),
        "the declarative write should schedule a pending timing event"
    );
    assert_eq!(
        bus.legacy_tick_indices,
        vec![1],
        "write-triggered timing should activate only the touched C3/S3 peripheral entry"
    );

    bus.tick_peripherals_fully();
    assert_eq!(bus.read_u32(0x2004).unwrap(), 1);
    assert!(
        bus.legacy_tick_indices.is_empty(),
        "one-shot declarative timing should leave the hot tick set after it drains"
    );
}

#[test]
fn an_inactive_walk_model_is_deleted_and_restored_when_enabled() {
    #[derive(Debug)]
    struct ToggleWalk {
        active: bool,
    }
    impl crate::Peripheral for ToggleWalk {
        fn read(&self, _offset: u64) -> SimResult<u8> {
            Ok(0)
        }
        fn write(&mut self, _offset: u64, value: u8) -> SimResult<()> {
            self.active = value != 0;
            Ok(())
        }
        fn legacy_tick_active(&self) -> bool {
            self.active
        }
        fn legacy_tick_dynamic(&self) -> bool {
            true
        }
    }

    let mut bus = SystemBus::empty();
    bus.add_peripheral(
        "toggle-walk",
        0x1000,
        0x100,
        None,
        Box::new(ToggleWalk { active: false }),
    );
    bus.legacy_walk_disabled = bus.derive_walk_deletable();
    assert!(
        bus.legacy_walk_disabled,
        "an inactive walk-capable model must not keep the walk alive"
    );
    assert!(bus.legacy_tick_indices.is_empty());

    bus.write_u8(0x1000, 1).unwrap();
    assert!(
        !bus.legacy_walk_disabled,
        "enabling the model must bring the walk back"
    );
    assert_eq!(bus.legacy_tick_indices, vec![0]);

    bus.write_u8(0x1000, 0).unwrap();
    assert!(
        bus.legacy_walk_disabled,
        "disabling the last walk-capable model must delete the walk again"
    );
    assert!(bus.legacy_tick_indices.is_empty());

    bus.add_peripheral(
        "new-toggle-walk",
        0x2000,
        0x100,
        None,
        Box::new(ToggleWalk { active: true }),
    );
    assert!(
        !bus.legacy_walk_disabled,
        "adding an active walk-capable model must restore the walk"
    );
    assert_eq!(bus.legacy_tick_indices, vec![1]);
}

/// Two dynamic models that go idle with no bus write between them (a system
/// reset clears both enables): the first one leaving deletes the walk, and
/// the second then stays in the tick index. The walk must step over it; a
/// regression here is a hang, not a failed assertion.
#[test]
fn two_dynamic_models_going_idle_in_one_pass_end_the_walk() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[derive(Debug)]
    struct SharedWalk(Arc<AtomicBool>);
    impl crate::Peripheral for SharedWalk {
        fn read(&self, _offset: u64) -> SimResult<u8> {
            Ok(0)
        }
        fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
            Ok(())
        }
        fn legacy_tick_active(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
        fn legacy_tick_dynamic(&self) -> bool {
            true
        }
    }

    let active = Arc::new(AtomicBool::new(true));
    let mut bus = SystemBus::empty();
    for (name, base) in [("first", 0x1000), ("second", 0x2000)] {
        bus.add_peripheral(
            name,
            base,
            0x100,
            None,
            Box::new(SharedWalk(active.clone())),
        );
    }
    assert_eq!(bus.legacy_tick_indices, vec![0, 1]);
    assert!(!bus.legacy_walk_disabled);

    active.store(false, Ordering::Relaxed);
    bus.tick_peripherals_fully();
    assert!(
        bus.legacy_walk_disabled,
        "both models are idle, so the walk is deleted"
    );
}

#[test]
fn structurally_walk_free_models_do_not_enter_the_legacy_tick_index() {
    #[derive(Debug)]
    struct WalkFree;
    impl crate::Peripheral for WalkFree {
        fn read(&self, _offset: u64) -> SimResult<u8> {
            Ok(0)
        }
        fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
            Ok(())
        }
        fn needs_legacy_walk(&self) -> bool {
            false
        }
    }

    let mut bus = SystemBus::empty();
    bus.add_peripheral("walk-free", 0x1000, 0x100, None, Box::new(WalkFree));

    assert!(bus.legacy_tick_indices.is_empty());
    assert_eq!(bus.legacy_tick_candidate_mask, vec![false]);
    bus.legacy_walk_disabled = true;
    assert!(!bus.refresh_legacy_tick_index(0));
    assert!(bus.legacy_tick_indices.is_empty());
    assert!(bus.legacy_walk_disabled);
    assert!(bus.derive_walk_deletable());
}

fn event_scheduler_feature_enabled() -> bool {
    cfg!(feature = "event-scheduler")
}

#[test]
fn scheduler_peripherals_follow_build_mode_legacy_tick_index() {
    #[derive(Debug)]
    struct SchedulerPeripheral;
    impl crate::Peripheral for SchedulerPeripheral {
        fn read(&self, _offset: u64) -> SimResult<u8> {
            Ok(0)
        }

        fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
            Ok(())
        }

        fn needs_legacy_walk(&self) -> bool {
            false
        }

        fn legacy_tick_active(&self) -> bool {
            true
        }

        fn uses_scheduler(&self) -> bool {
            true
        }
    }

    let mut bus = SystemBus::empty();
    bus.add_peripheral("sched", 0x1000, 0x100, None, Box::new(SchedulerPeripheral));

    let scheduler_enabled = event_scheduler_feature_enabled();
    let expected_indices = if scheduler_enabled {
        Vec::new()
    } else {
        vec![0]
    };
    assert_eq!(bus.legacy_tick_candidate_mask, vec![!scheduler_enabled]);
    assert!(
        bus.legacy_tick_indices == expected_indices,
        "scheduler-owned peripherals use the event scheduler when enabled and their active legacy fallback otherwise"
    );
    bus.legacy_walk_disabled = true;
    bus.legacy_tick_indices.clear();
    assert_eq!(bus.refresh_legacy_tick_index(0), !scheduler_enabled);
    assert_eq!(bus.legacy_walk_disabled, scheduler_enabled);
    assert!(
        bus.legacy_tick_indices == expected_indices,
        "refresh must preserve the build-specific scheduler or legacy fallback path"
    );
}

#[test]
fn dynamic_scheduler_mode_transition_respects_build_mode() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    #[derive(Debug)]
    struct DynamicScheduler(Arc<AtomicBool>, Arc<AtomicBool>);
    impl crate::Peripheral for DynamicScheduler {
        fn read(&self, _offset: u64) -> SimResult<u8> {
            Ok(0)
        }

        fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
            Ok(())
        }

        fn needs_legacy_walk(&self) -> bool {
            true
        }

        fn legacy_tick_active(&self) -> bool {
            self.1.load(Ordering::Relaxed)
        }

        fn legacy_tick_dynamic(&self) -> bool {
            true
        }

        fn uses_scheduler(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
    }

    let scheduler_enabled = event_scheduler_feature_enabled();
    let scheduler_mode = Arc::new(AtomicBool::new(false));
    let tick_active = Arc::new(AtomicBool::new(false));
    let mut bus = SystemBus::empty();
    bus.add_peripheral(
        "dynamic-scheduler",
        0x1000,
        0x100,
        None,
        Box::new(DynamicScheduler(
            Arc::clone(&scheduler_mode),
            Arc::clone(&tick_active),
        )),
    );
    bus.legacy_walk_disabled = bus.derive_walk_deletable();
    assert!(bus.legacy_walk_disabled);
    assert!(bus.legacy_tick_indices.is_empty());
    assert_eq!(bus.legacy_tick_candidate_mask, vec![true]);

    // Mirrors SysTick switching to scheduler mode when its cycle clock
    // attaches, while a stale legacy activity predicate still reports work.
    scheduler_mode.store(true, Ordering::Relaxed);
    tick_active.store(true, Ordering::Relaxed);
    assert_eq!(bus.refresh_legacy_tick_index(0), !scheduler_enabled);
    assert_eq!(bus.legacy_walk_disabled, scheduler_enabled);
    assert_eq!(
        bus.legacy_tick_indices,
        if scheduler_enabled {
            Vec::new()
        } else {
            vec![0]
        }
    );
}

#[test]
fn c3_and_s3_interrupt_routing_caches_are_separate() {
    let mut bus = SystemBus::empty();
    assert!(!bus.irq_fabric.esp32c3.routing);
    assert!(!bus.irq_fabric.esp32s3.routing);

    bus.irq_fabric.esp32c3.routing = true;
    bus.refresh_peripheral_index();
    assert!(bus.irq_fabric.esp32c3.routing);
    assert_eq!(bus.irq_fabric.esp32c3.system_idx, None);
    assert_eq!(bus.irq_fabric.esp32c3.interrupt_core0_idx, None);
    assert!(
        !bus.irq_fabric.esp32s3.routing,
        "enabling C3 RISC-V routing must not imply an S3 intmatrix model"
    );

    bus.add_peripheral(
        "system",
        0x600C_0000,
        0x1000,
        None,
        Box::new(crate::peripherals::declarative::GenericPeripheral::new(
            declarative_descriptor(None),
        )),
    );
    bus.add_peripheral(
        "interrupt_core0",
        0x600C_2000,
        0x1000,
        None,
        Box::new(crate::peripherals::declarative::GenericPeripheral::new(
            declarative_descriptor(None),
        )),
    );
    assert_eq!(bus.irq_fabric.esp32c3.system_idx, Some(0));
    assert_eq!(bus.irq_fabric.esp32c3.interrupt_core0_idx, Some(1));
    assert!(
        !bus.irq_fabric.esp32s3.routing,
        "adding C3 interrupt banks must not imply an S3 intmatrix model"
    );

    bus.add_peripheral(
        "intmatrix",
        0x600C_2000,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32s3::intmatrix::Esp32s3IntMatrix::new()),
    );
    assert!(
        bus.irq_fabric.esp32s3.routing,
        "S3 routing should be cached only when the S3 intmatrix peripheral is present"
    );
    assert!(
        bus.irq_fabric.esp32c3.routing,
        "adding S3 routing must not clear the independent C3 routing flag"
    );
}

#[test]
fn missing_clock_fault_suppresses_access_and_counts() {
    let mut bus = SystemBus::new();
    let base = 0x4000_0000u64;
    bus.add_peripheral("usart1", base, 0x400, None, Box::new(TagPeripheral(0xAB)));

    // Normally clocked: reads the peripheral's tag bytes.
    assert_eq!(bus.read_u32(base).unwrap(), 0xABAB_ABAB);

    bus.inject_missing_clock("usart1").unwrap();
    assert_eq!(bus.missing_clock_suppressed("usart1"), 0);

    // Now the access is suppressed: reads 0, and the fault is recorded fired.
    assert_eq!(bus.read_u32(base).unwrap(), 0);
    assert!(bus.missing_clock_suppressed("usart1") > 0);

    // An unknown peripheral is an error, not a silent no-op.
    assert!(bus.inject_missing_clock("nope").is_err());
}

/// Routing must be a pure function of the address — never of access
/// history. A broad catch-all window with a narrower twin layered inside
/// it (the ESP32-S3 low-MMIO + per-peripheral twin pattern) must route
/// the twin's addresses to the twin even when the immediately preceding
/// access touched a broad-window-only address (which seeds the hint
/// cache with the broad entry — containment alone must not let it
/// short-circuit the canonical last-start-wins search).
#[test]
fn pin_labels_parse_for_both_vendor_forms() {
    // STM32 letter ports.
    assert_eq!(
        SystemBus::parse_stm32_pin("PC7"),
        Some(("gpioc".to_string(), 7))
    );
    assert_eq!(SystemBus::parse_stm32_pin("PA16"), None); // STM32 ports stop at 15
                                                          // Nordic numbered ports: nRF52840 P0.00-P0.31, P1.00-P1.15.
    assert_eq!(
        SystemBus::parse_stm32_pin("P0.04"),
        Some(("gpio0".to_string(), 4))
    );
    assert_eq!(
        SystemBus::parse_stm32_pin("P1.15"),
        Some(("gpio1".to_string(), 15))
    );
    assert_eq!(SystemBus::parse_stm32_pin("P0.32"), None);
    assert_eq!(SystemBus::parse_stm32_pin("P0."), None);
}

/// The second-chance route entry (`prev_route`) must never change WHICH
/// peripheral an address routes to: routing is a pure function of the address
/// (greatest start wins, equal starts to the last registered). A stale
/// second-chance entry for the broad window must not win an address the
/// nested twin owns, however the accesses interleave. Checked against a
/// brute-force oracle over many access orders, and the entry is shown to
/// engage (so this is not passing because the cache is never hit).
#[test]
fn second_chance_route_is_history_independent() {
    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "broad",
        0x7000_0000,
        0x8000,
        None,
        Box::new(TagPeripheral(0xBB)),
    );
    bus.add_peripheral(
        "narrow",
        0x7000_4000,
        0x1000,
        None,
        Box::new(TagPeripheral(0xAA)),
    );
    bus.add_peripheral(
        "other",
        0x7100_0000,
        0x100,
        None,
        Box::new(TagPeripheral(0xCC)),
    );

    // Oracle: among windows containing addr, greatest base wins; equal bases
    // resolve to the later-registered entry.
    let oracle = |bus: &SystemBus, addr: u64| -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, p) in bus.peripherals.iter().enumerate() {
            if addr >= p.base && addr < p.base + p.size {
                match best {
                    Some(b) if bus.peripherals[b].base > p.base => {}
                    _ => best = Some(i),
                }
            }
        }
        best
    };

    let addrs = [
        0x7000_0008, // broad only
        0x7000_4000, // narrow (nested)
        0x7000_4FFC, // narrow, last word
        0x7000_5000, // broad again, just past narrow
        0x7100_0010, // other
        0x7000_7FF0, // broad, far end
        0x7200_0000, // unmapped
    ];
    // Every ordered pair and a long pseudo-random walk, so both cache entries
    // are primed with every window before each lookup.
    let mut seq: Vec<u64> = Vec::new();
    for &a in &addrs {
        for &b in &addrs {
            seq.extend([a, b, a, b]);
        }
    }
    let mut x: u32 = 0x1234_5678;
    for _ in 0..2000 {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        seq.push(addrs[(x as usize) % addrs.len()]);
    }
    for &addr in &seq {
        assert_eq!(
            bus.find_peripheral_index(addr),
            oracle(&bus, addr),
            "route for {addr:#x} depended on access history"
        );
    }

    // Anti-vacuity: alternating two windows leaves the other one in
    // prev_route, so the second-chance path is really exercised above.
    let other = bus.find_peripheral_index(0x7100_0010);
    let broad = bus.find_peripheral_index(0x7000_0008);
    assert_eq!(bus.last_route.get().map(|r| r.3), broad);
    assert_eq!(bus.prev_route.get().map(|r| r.3), other);
    assert_eq!(bus.find_peripheral_index(0x7100_0010), other);
    assert_eq!(
        bus.last_route.get().map(|r| r.3),
        other,
        "a second-chance hit swaps the two entries"
    );
}

#[test]
fn overlapping_windows_route_history_independently() {
    let mut bus = SystemBus::new();
    // Broad catch-all: 0x7000_0000..0x7000_8000, reads 0xBB.
    bus.add_peripheral(
        "broad",
        0x7000_0000,
        0x8000,
        None,
        Box::new(TagPeripheral(0xBB)),
    );
    // Narrow twin layered inside: 0x7000_4000..0x7000_5000, reads 0xAA.
    bus.add_peripheral(
        "narrow",
        0x7000_4000,
        0x1000,
        None,
        Box::new(TagPeripheral(0xAA)),
    );

    // Cold route: twin wins its window.
    assert_eq!(
        bus.read_u8(0x7000_4000).unwrap(),
        0xAA,
        "cold: twin owns it"
    );

    // Poison the hint with the broad entry, then re-route a twin address.
    assert_eq!(
        bus.read_u8(0x7000_0008).unwrap(),
        0xBB,
        "broad-only address"
    );
    assert_eq!(
        bus.read_u8(0x7000_4FFC).unwrap(),
        0xAA,
        "hint poisoned by broad entry must not hijack the twin's window"
    );

    // resolve_window must agree with dispatch, in both hint states.
    assert_eq!(bus.read_u8(0x7000_0008).unwrap(), 0xBB); // re-poison
    assert_eq!(
        bus.resolve_window(0x7000_4000),
        Some((0x7000_4000, 0x1000)),
        "resolve_window must return the twin, not the hinted broad entry"
    );

    // Addresses in the broad window above the twin still go broad —
    // including right after a twin access (reverse poisoning), and the
    // fallback must pick the GREATEST containing start, not the
    // first-registered entry.
    assert_eq!(bus.read_u8(0x7000_4000).unwrap(), 0xAA);
    assert_eq!(
        bus.read_u8(0x7000_5000).unwrap(),
        0xBB,
        "past the twin's end the broad window resumes"
    );

    // next_window_start: the twin's start bounds the broad window's
    // uniform service region (used by the coverage probe's baseline).
    assert_eq!(bus.next_window_start(0x7000_0000), Some(0x7000_4000));
    assert_eq!(
        bus.next_window_start(0x7000_4000),
        Some(0xE000_E010),
        "above the twin the next start is the default bus's systick"
    );
}

#[test]
fn test_system_bus_from_config_declarative() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip_path = root.join("tests/fixtures/test_chip_declarative.yaml");
    let manifest_path = root.join("tests/fixtures/test_system_declarative.yaml");

    let chip = ChipDescriptor::from_file(&chip_path).unwrap();
    let manifest = SystemManifest::from_file(&manifest_path).unwrap();

    let bus = SystemBus::from_config(&chip, &manifest).expect("Failed to create bus from config");

    // Verify TIMER1 is present at 0x40001000
    let found = bus
        .peripherals
        .iter()
        .find(|p| p.name == "TIMER1")
        .expect("TIMER1 not found");
    assert_eq!(found.base, 0x40001000);
    assert_eq!(found.size, 1024);

    // Verify we can read/write to it through the bus
    // Address 0x40001000 + 0x00 = CTRL register (reset value 0)
    let ctrl_val = bus.read_u32(0x40001000).unwrap();
    assert_eq!(ctrl_val, 0);

    // Address 0x40001000 + 0x04 = COUNT register
    let mut bus = bus;
    bus.write_u32(0x40001004, 0x12345678).unwrap();
    let count_val = bus.read_u32(0x40001004).unwrap();
    assert_eq!(count_val, 0x12345678);
}

#[test]
fn test_system_bus_resolves_descriptor_path_relative_to_chip_file() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip_path = root.join("tests/fixtures/test_chip_declarative.yaml");
    let manifest_path = root.join("tests/fixtures/test_system_declarative.yaml");

    let mut chip = ChipDescriptor::from_file(&chip_path).unwrap();
    let mut manifest = SystemManifest::from_file(&manifest_path).unwrap();

    // Simulate a descriptor path that is relative to chip.yaml location.
    if let Some(path) = chip.peripherals[0].config.get_mut("path") {
        *path = serde_yaml::Value::String("test_timer_descriptor.yaml".to_string());
    }
    manifest.chip = chip_path.to_string_lossy().into_owned();

    let bus = SystemBus::from_config(&chip, &manifest).expect("Failed to create bus from config");

    let found = bus
        .peripherals
        .iter()
        .find(|p| p.name == "TIMER1")
        .expect("TIMER1 not found");
    assert_eq!(found.base, 0x40001000);
}

#[test]
fn test_from_config_attaches_adxl345_external_device_to_i2c() {
    use labwired_config::{
        Arch, ChipDescriptor, ExternalDevice, MemoryRange, PeripheralConfig, SystemManifest,
    };
    use std::collections::HashMap;

    let chip = ChipDescriptor {
        schema_version: "1.0".to_string(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        coprocessors: Vec::new(),
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        ns_alias_offset: None,
        memory_regions: Vec::new(),
        name: "stm32f103-test".to_string(),
        cpu_hz: 0,
        arch: Arch::Arm,
        core: None,
        flash: MemoryRange {
            base: 0x0800_0000,
            size: 64000,
            cpu_writes: labwired_config::CpuWritePolicy::Allow,
        },
        ram: MemoryRange {
            base: 0x2000_0000,
            size: 20000,
            cpu_writes: labwired_config::CpuWritePolicy::Allow,
        },
        peripherals: vec![PeripheralConfig {
            id: "i2c1".to_string(),
            r#type: "i2c".to_string(),
            base_address: 0x4000_5400,
            size: Some("1KB".to_string()),
            irq: Some(31),
            irq_controller: None,
            clock: None,
            config: HashMap::new(),
        }],
        pins: Default::default(),
        analog_pins: Default::default(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: None,
        supply_monitor: None,
        include: None,
    };

    let mut config = HashMap::new();
    config.insert(
        "i2c_address".to_string(),
        serde_yaml::Value::Number(0x53.into()),
    );
    let manifest = SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        walk_deleted: Some(false),
        schema_version: "1.0".to_string(),
        name: "adxl345-test".to_string(),
        chip: "../chips/stm32f103.yaml".to_string(),
        cpu_hz: None,
        memory_overrides: HashMap::new(),
        external_devices: vec![ExternalDevice {
            id: "adxl345".to_string(),
            r#type: "adxl345".to_string(),
            connection: "i2c1".to_string(),
            channel: None,
            route: Default::default(),
            config,
        }],
        board_io: Vec::new(),
        debug_uart: None,
        wifi_ap: None,
        peripherals: Vec::new(),
    };

    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let i2c_idx = bus.find_peripheral_index_by_name("i2c1").unwrap();
    let any = bus.peripherals[i2c_idx].dev.as_any_mut().unwrap();
    let i2c = any.downcast_mut::<crate::peripherals::i2c::I2c>().unwrap();
    assert_eq!(i2c.attached_devices().len(), 1);

    #[derive(Debug)]
    struct ToggleWalk(bool);
    impl crate::Peripheral for ToggleWalk {
        fn read(&self, _offset: u64) -> SimResult<u8> {
            Ok(0)
        }
        fn write(&mut self, _offset: u64, value: u8) -> SimResult<()> {
            self.0 = value != 0;
            Ok(())
        }
        fn legacy_tick_active(&self) -> bool {
            self.0
        }
        fn legacy_tick_dynamic(&self) -> bool {
            true
        }
    }

    bus.add_peripheral(
        "toggle-walk",
        0x5000,
        0x100,
        None,
        Box::new(ToggleWalk(false)),
    );
    bus.write_u8(0x5000, 1).unwrap();
    bus.write_u8(0x5000, 0).unwrap();
    assert!(
        !bus.legacy_walk_disabled,
        "manifest walk_deleted: false must pin the legacy walk on after dynamic activity drains"
    );
}

#[test]
fn test_esp32c3_i2c_device_requires_declared_physical_route() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/esp32c3.yaml"))
        .expect("read ESP32-C3 chip descriptor");
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "c3-i2c-route-required"
chip: "../chips/esp32c3.yaml"
external_devices:
  - id: "bmp280"
    type: "bmp280"
    connection: "i2c0"
    config:
      i2c_address: 0x76
"#,
    )
    .expect("parse route-less C3 manifest");

    let err = match SystemBus::from_config(&chip, &manifest) {
        Ok(_) => panic!("ESP32-C3 I2C must reject a route-less external device"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("route.sda") && err.to_string().contains("route.scl"),
        "error must tell the author exactly which physical signals are required: {err:#}"
    );
}

/// Hobby servo twins attach via a dedicated `from_config` arm so the UI can
/// poll shaft angle through `get_actuator_states`.
#[test]
fn test_from_config_attaches_servo_with_part_id() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/esp32.yaml"))
        .expect("read ESP32 chip descriptor");
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "servo-twin"
chip: "../chips/esp32.yaml"
external_devices:
  - id: "srv1"
    type: "servo"
    connection: "gpio"
    config:
      signal_pin: "GPIO5"
      model: "sg90"
board_io: []
"#,
    )
    .expect("parse servo manifest");

    let bus = SystemBus::from_config(&chip, &manifest).expect("build bus with servo");
    let servos: Vec<&crate::peripherals::components::declarative_pwm_servo::Servo> =
        bus.observed_of().collect();
    assert_eq!(servos.len(), 1, "one servo twin attached");
    assert_eq!(servos[0].id(), "srv1");
    assert_eq!(servos[0].pin(), 5);
    // Until commanded, parks at min_angle (0° for sg90).
    assert_eq!(servos[0].angle_degrees(), 0.0);
    servos[0].apply_duty_fraction(0.075);
    assert!(
        (servos[0].angle_degrees() - 94.7).abs() < 1.0,
        "sg90 mid duty → ~94.7°, got {}",
        servos[0].angle_degrees()
    );
}

/// ESP32-C3 servos follow LEDC duty the same way: ESP32Servo's `write()` is a
/// `ledcWrite` (DUTY, then `CONF1.DUTY_START`) on the C3 LEDC.
#[test]
fn test_from_config_c3_servo_follows_ledc_duty() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/esp32c3.yaml"))
        .expect("read ESP32-C3 chip descriptor");
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "c3-servo-twin"
chip: "../chips/esp32c3.yaml"
external_devices:
  - id: "M1"
    type: "servo"
    connection: "gpio"
    config:
      signal_pin: "GPIO7"
      model: "sg90"
board_io: []
"#,
    )
    .expect("parse C3 servo manifest");
    let mut bus = SystemBus::from_config(&chip, &manifest).expect("build C3 bus with servo");

    const LEDC: u64 = 0x6001_9000;
    const GPIO: u64 = 0x6000_4000;
    // ledcSetup(ch 2, 50 Hz, 14 bit) on timer 1, channel bound to timer 1.
    bus.write_u32(LEDC + 0xA0 + 8, 14).unwrap();
    bus.write_u32(LEDC + 2 * 0x14, 1).unwrap();
    // Route LEDC low-speed channel 2 to GPIO7 and enable its output driver.
    // The servo was attached before firmware configured this matrix route.
    bus.write_u32(GPIO + 0x24, 1 << 7).unwrap();
    bus.write_u32(GPIO + 0x554 + 4 * 7, 45 + 2).unwrap();
    // ESP32Servo write(angle) on a 500..2400 us attach: ticks = us * 2^14 / 20000.
    for angle in [155u32, 46, 25] {
        let us = 500 + angle * 1900 / 180;
        let ticks = us * 16384 / 20000;
        bus.write_u32(LEDC + 2 * 0x14 + 0x08, ticks << 4).unwrap();
        bus.write_u32(LEDC + 2 * 0x14 + 0x0C, 1 << 31).unwrap();
        let servos: Vec<&crate::peripherals::components::declarative_pwm_servo::Servo> =
            bus.observed_of().collect();
        assert_eq!(servos.len(), 1);
        assert!(
            (servos[0].angle_degrees() - angle as f32).abs() < 1.0,
            "write({angle}) -> shaft {}",
            servos[0].angle_degrees()
        );
    }
}

/// Parallel ILI9341 (`ili9341-16bit` / `ili9341_16bit`) attaches as a GPIO
/// observer twin. Distinct from SPI kit type `ili9341`.
#[test]
fn test_from_config_attaches_ili9341_16bit_parallel_panel() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Classic ESP32: `install_gpio_observer` wires its GPIO output observer.
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/esp32.yaml"))
        .expect("read ESP32 chip descriptor");

    for type_str in ["ili9341-16bit", "ili9341_16bit"] {
        let manifest: SystemManifest = serde_yaml::from_str(&format!(
            r#"
name: "ili9341-16bit-twin"
chip: "../chips/esp32.yaml"
external_devices:
  - id: "tft"
    type: "{type_str}"
    connection: "gpio"
    config:
      cs_pin: "GPIO15"
      rs_pin: "GPIO2"
      wr_pin: "GPIO4"
      rd_pin: "GPIO5"
      rst_pin: "GPIO33"
      db0_pin: "GPIO12"
      db1_pin: "GPIO13"
      db2_pin: "GPIO14"
      db3_pin: "GPIO16"
      db4_pin: "GPIO17"
      db5_pin: "GPIO18"
      db6_pin: "GPIO19"
      db7_pin: "GPIO21"
      db8_pin: "GPIO22"
      db9_pin: "GPIO23"
      db10_pin: "GPIO25"
      db11_pin: "GPIO26"
      db12_pin: "GPIO27"
      db13_pin: "GPIO32"
      db14_pin: "GPIO34"
      db15_pin: "GPIO35"
board_io: []
"#
        ))
        .expect("parse ili9341-16bit manifest");

        let bus = SystemBus::from_config(&chip, &manifest)
            .unwrap_or_else(|e| panic!("build bus with {type_str}: {e:#}"));
        let panels: Vec<&crate::peripherals::components::ili9341_parallel::Ili9341Parallel> =
            bus.observed_of().collect();
        assert_eq!(
            panels.len(),
            1,
            "one parallel panel attached for type '{type_str}'"
        );
        let panel = panels[0];
        assert_eq!(panel.id(), "tft");
        let pins = panel.pins();
        assert_eq!(pins.cs, 15);
        assert_eq!(pins.rs, 2);
        assert_eq!(pins.wr, 4);
        assert_eq!(pins.rd, Some(5));
        assert_eq!(pins.rst, 33);
        assert_eq!(pins.db[0], 12);
        assert_eq!(pins.db[15], 35);
        assert_eq!(panel.dimensions(), (240, 320));
        assert_eq!(panel.ink_bytes(), 0, "fresh panel has no paint");

        // Inspect join must surface the panel as declared ili9341-16bit with a
        // framebuffer artifact (empty until firmware paints).
        let devices = bus.inspect_devices(None, &crate::inspect::InspectOpts::default());
        let tft = devices
            .iter()
            .find(|d| d.id == "tft")
            .unwrap_or_else(|| panic!("inspect missing tft for type '{type_str}'"));
        assert_eq!(
            tft.device_type.as_deref(),
            Some(type_str),
            "declared type must match manifest"
        );
        assert!(tft.declared, "panel must join to external_devices decl");
        assert_eq!(tft.attachment.transport, "gpio");
        let fb = tft
            .artifacts
            .iter()
            .find(|a| a.kind == "framebuffer")
            .expect("framebuffer artifact");
        assert_eq!(fb.meta["w"], 240);
        assert_eq!(fb.meta["h"], 320);
        assert_eq!(
            fb.meta["format"],
            crate::inspect::artifact_format::RGB565_BE
        );
        assert_eq!(fb.meta["painted_bytes"], 0);
    }
}

/// The `rotary_encoder` external device dispatches through the DECLARATIVE
/// device path (`configs/devices/rotary_encoder.yaml`, `gpio_device` primitive)
/// rather than a hand-written `from_config` arm. This locks that seam: a
/// rotary device in a system.yaml must still land a generic GPIO device on the bus
/// with its CLK/DT pins resolved from the descriptor's pin bindings — byte for
/// byte what the deleted arm produced.
#[test]
fn test_from_config_attaches_rotary_encoder_via_declarative_descriptor() {
    use crate::peripherals::components::declarative_gpio::DeclarativeGpioDevice;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f103.yaml")).unwrap();
    for type_str in ["rotary_encoder", "rotary-encoder"] {
        for pins in ["clk_pin: PA0\n      dt_pin: PA1", ""] {
            let manifest: SystemManifest = serde_yaml::from_str(&format!(
                r#"
name: rotary-declarative
chip: ../chips/stm32f103.yaml
external_devices:
  - id: knob
    type: {type_str}
    connection: gpio
    config:
      {pins}
      cpu_hz: 1500001
board_io: []
"#
            ))
            .unwrap();
            let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
            // STM32F103 GPIOA is clock gated until firmware enables IOPAEN.
            bus.write_u32(0x4002_1018, 1 << 2).unwrap();
            assert_eq!(bus.gpio_devices_of::<DeclarativeGpioDevice>().count(), 1);
            let (idr, a) = SystemBus::resolve_pin_idr(&bus, "PA0").unwrap();
            let (_, b) = SystemBus::resolve_pin_idr(&bus, "PA1").unwrap();
            bus.gpio_devices[0]
                .as_sim_input()
                .set_input("position", 1.0)
                .unwrap();
            // The stimulus lands between boundaries: the part is deadline
            // serviced, so the first boundary after it anchors, and the one
            // after that presents (exactly the tick the old per-cycle walk used).
            bus.set_current_cycle(6);
            let _ = bus.tick_peripherals_fully();
            bus.service_resident_scheduled_edges();
            for (now, expected) in [
                (7, 3),
                (3006, 3),
                (3007, 2),
                (6007, 0),
                (9007, 1),
                (12007, 3),
            ] {
                bus.set_current_cycle(now);
                let _ = bus.tick_peripherals_fully();
                // The due-edge point `Machine::advance` runs at each boundary.
                bus.service_resident_scheduled_edges();
                let word = bus.read_u32(idr).unwrap();
                assert_eq!(
                    ((word >> a) & 1) | (((word >> b) & 1) << 1),
                    expected,
                    "{type_str} at {now}"
                );
            }
        }
    }
}

#[test]
fn rotary_attach_requires_only_input_pads_on_a_partial_pin_map() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f746.yaml")).unwrap();
    for config in ["{}", "{ clk_pin: PA0, dt_pin: PA1 }"] {
        let manifest: SystemManifest = serde_yaml::from_str(&format!(
            r#"
name: rotary-partial-map
chip: ../chips/stm32f746.yaml
external_devices:
  - id: knob
    type: rotary_encoder
    connection: gpio
    config: {config}
"#
        ))
        .unwrap();
        let bus = SystemBus::from_config(&chip, &manifest).unwrap();
        assert_eq!(bus.gpio_devices.len(), 1);
        assert!(SystemBus::resolve_pin_idr(&bus, "PA0").is_some());
        assert!(SystemBus::resolve_pin_odr(&bus, "PA0").is_none());
    }
}

/// The `keypad` external device dispatches through the DECLARATIVE device path
/// (`configs/devices/keypad.yaml`, `gpio_device` primitive). This locks that seam: a
/// keypad in a system.yaml must land a generic GPIO device on the bus with its four
/// ROW pins resolved to GPIO outputs (ODR) and four COLUMN pins to inputs (IDR),
/// exactly what the deleted hand-written arm produced.
#[test]
fn test_from_config_attaches_keypad_via_declarative_descriptor() {
    use crate::peripherals::components::declarative_gpio::DeclarativeGpioDevice;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f103.yaml"))
        .expect("read STM32F103 chip descriptor");
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "keypad-declarative"
chip: "../chips/stm32f103.yaml"
external_devices:
  - id: "pad"
    type: "keypad"
    connection: "gpio"
    config:
      row_pins: ["PA0", "PA1", "PA2", "PA3"]
      col_pins: ["PA4", "PA5", "PA6", "PA7"]
board_io: []
"#,
    )
    .expect("parse keypad manifest");

    let bus = SystemBus::from_config(&chip, &manifest).expect("build bus with keypad");
    let pads: Vec<&DeclarativeGpioDevice> =
        bus.gpio_devices_of::<DeclarativeGpioDevice>().collect();
    assert_eq!(pads.len(), 1, "exactly one generic keypad attached");
    assert_eq!(crate::bus::BusResidentDevice::id(pads[0]), "pad");
    // Verify actual row/column wiring through MMIO, not private implementation fields.
    let mut bus = bus;
    // STM32F103 GPIOA starts clock-gated; firmware must enable IOPAEN.
    bus.write_u32(0x4002_1018, 1 << 2).unwrap();
    // PA0-PA3 push-pull outputs, PA4-PA7 inputs with a pull (up, by the high
    // half of ODR below). After reset all are inputs, which drive no row.
    bus.write_u32(0x4001_0800, 0x8888_2222).unwrap();
    bus.set_input(Some("pad"), "key", 9.0).unwrap();
    for row in 0..4 {
        bus.write_u32(0x4001_080c, 0b1111_0000 | (0b1111 & !(1 << row)))
            .unwrap();
        let cols = (bus.read_u32(0x4001_0808).unwrap() >> 4) & 15;
        assert_eq!(cols, if row == 2 { 13 } else { 15 });
    }
}

/// A keypad descriptor with the wrong number of pins is rejected with the same
/// message the hand-written arm gave — the declarative path preserves the
/// validation, keyed on the config field name.
#[test]
fn test_declarative_keypad_rejects_wrong_pin_count() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f103.yaml"))
        .expect("read STM32F103 chip descriptor");
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "keypad-bad"
chip: "../chips/stm32f103.yaml"
external_devices:
  - id: "pad"
    type: "keypad"
    connection: "gpio"
    config:
      row_pins: ["PA0", "PA1", "PA2"]
      col_pins: ["PA4", "PA5", "PA6", "PA7"]
board_io: []
"#,
    )
    .expect("parse keypad manifest");

    let err = match SystemBus::from_config(&chip, &manifest) {
        Ok(_) => panic!("3-row keypad must be rejected"),
        Err(e) => e.to_string(),
    };
    assert!(
        err.contains("expects exactly 4 'row_pins'") && err.contains("got 3"),
        "error must name the field and count: {err}"
    );
}

/// DHT aliases attach the generic GPIO engine with resolved host/output pads,
/// configured clock and metadata-seeded physical channels.
#[test]
fn test_from_config_attaches_dht22_via_declarative_descriptor() {
    use crate::peripherals::components::declarative_gpio::DeclarativeGpioDevice;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f103.yaml"))
        .expect("read STM32F103 chip descriptor");
    // Both `type:` spellings must resolve to the same declarative descriptor.
    for type_str in ["dht22", "am2302"] {
        let manifest: SystemManifest = serde_yaml::from_str(&format!(
            r#"
name: "dht22-declarative"
chip: "../chips/stm32f103.yaml"
external_devices:
  - id: "sensor"
    type: "{type_str}"
    connection: "gpio"
    config:
      data_pin: "PA8"
      cpu_hz: 8000000
      temperature_c: 25.0
      humidity_pct: 60.0
board_io: []
"#
        ))
        .expect("parse dht22 manifest");

        let bus = SystemBus::from_config(&chip, &manifest).expect("build bus with dht22");
        let sensors: Vec<&DeclarativeGpioDevice> =
            bus.gpio_devices_of::<DeclarativeGpioDevice>().collect();
        assert_eq!(
            sensors.len(),
            1,
            "exactly one GPIO descriptor attached for type '{type_str}'"
        );
        let s = sensors[0];
        assert_eq!(s.id(), "sensor");
        let (odr, _) = SystemBus::resolve_pin_odr(&bus, "PA8").unwrap();
        assert!(s.edge_service_addrs().contains(&odr));
        assert_eq!(s.cpu_hz(), 8_000_000);
        assert_eq!(s.input_value("temperature"), Some(25.0));
        assert_eq!(s.input_value("humidity"), Some(60.0));
    }
}

/// HC aliases attach the generic GPIO engine with tick-grid schedules and
/// metadata-seeded distance, without a dedicated sensor collection.
#[test]
fn test_from_config_attaches_hcsr04_via_declarative_descriptor() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f103.yaml"))
        .expect("read STM32F103 chip descriptor");
    for type_str in ["hc-sr04", "hcsr04"] {
        let manifest: SystemManifest = serde_yaml::from_str(&format!(
            r#"
name: "hcsr04-declarative"
chip: "../chips/stm32f103.yaml"
external_devices:
  - id: "dist"
    type: "{type_str}"
    connection: "gpio"
    config:
      trig_pin: "PA8"
      echo_pin: "PA9"
      cpu_hz: 8000000
      distance_cm: 30.0
board_io: []
"#
        ))
        .expect("parse hc-sr04 manifest");

        let bus = SystemBus::from_config(&chip, &manifest).expect("build bus with hc-sr04");
        let sensors: Vec<_> = bus.gpio_devices_of::<crate::peripherals::components::declarative_gpio::DeclarativeGpioDevice>().collect();
        assert_eq!(sensors.len(), 1);
        let s = sensors[0];
        assert_eq!(s.id(), "dist");
        let (odr, _) = SystemBus::resolve_pin_odr(&bus, "PA8").unwrap();
        assert!(s.edge_service_addrs().contains(&odr));
        assert!(s.has_grid_schedules());
        assert_eq!(s.cpu_hz(), 8_000_000);
        assert_eq!(s.input_value("distance"), Some(30.0));
    }
}

#[test]
fn curated_esp32c3_i2c_manifests_declare_physical_routes() {
    #[derive(serde::Deserialize)]
    struct DeviceInventory {
        #[serde(default)]
        external_devices: Vec<labwired_config::ExternalDevice>,
    }

    // Upgrade inventory: every curated C3 system that attaches an I²C
    // device must declare the physical pair. Keep this explicit list next
    // to the runtime gate so adding a route-less demo cannot silently
    // restore controller-only behavior.
    const MANIFESTS: &[&str] = &[
        "configs/systems/esp32c3-oled-demo.yaml",
        "configs/systems/esp32c3-oled-128x32-workshop.yaml",
        "configs/systems/esp32c3-mlx90640-thermal.yaml",
        "examples/esp32c3-mlx90640-thermal/system.yaml",
        "examples/esp32c3-mlx90640-thermal/system-fault.yaml",
        "examples/esp32c3-mlx90640-thermal/system-iolink.yaml",
        "examples/esp32c3-mlx90640-thermal/system-iolink-fault.yaml",
        "examples/esp32c3-leo-airquality/system.yaml",
        "examples/esp32c3-leo-airquality/system-fresh.yaml",
        "examples/esp32c3-leo-airquality/system-stuffy.yaml",
    ];

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut routed_devices = 0usize;
    for rel in MANIFESTS {
        let source = std::fs::read_to_string(root.join(rel))
            .unwrap_or_else(|err| panic!("read curated C3 manifest {rel}: {err}"));
        let inventory: DeviceInventory = serde_yaml::from_str(&source)
            .unwrap_or_else(|err| panic!("parse curated C3 manifest {rel}: {err}"));
        for device in inventory
            .external_devices
            .iter()
            .filter(|device| device.connection == "i2c0")
        {
            crate::peripherals::esp32c3::i2c::C3I2cPadRoute::from_manifest_route(
                &device.route,
            )
            .unwrap_or_else(|err| {
                panic!(
                    "curated C3 manifest {rel} external device '{}' has no usable physical I2C route: {err:#}",
                    device.id
                )
            });
            routed_devices += 1;
        }
    }
    assert!(
        routed_devices > 0,
        "the C3 route upgrade inventory must exercise at least one I2C device"
    );
}

#[test]
fn test_esp32c3_i2c_gpio_matrix_distinguishes_gpio45_from_gpio67() {
    use labwired_config::ExternalDevice;
    use std::collections::{BTreeMap, HashMap};

    const GPIO_BASE: u64 = 0x6000_4000;
    const GPIO_ENABLE_W1TS: u64 = 0x24;
    const GPIO_FUNC_IN_SEL: u64 = 0x154;
    const GPIO_FUNC_OUT_SEL: u64 = 0x554;
    const MATRIX_INPUT_SELECT: u32 = 1 << 6;
    const I2C_SCL_SIGNAL: u32 = 53;
    const I2C_SDA_SIGNAL: u32 = 54;
    const I2C_BASE: u64 = 0x6001_3000;
    const I2C_INT_RAW: u64 = 0x20;
    const I2C_REG_CTR: u64 = 0x04;
    const I2C_REG_DATA: u64 = 0x1C;
    const I2C_REG_CMD0: u64 = 0x58;
    const I2C_INT_NACK: u32 = 1 << 10;
    const I2C_INT_TRANS_COMPLETE: u32 = 1 << 7;

    fn route(sda: u8, scl: u8) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("sda".to_string(), format!("GPIO{sda}")),
            ("scl".to_string(), format!("GPIO{scl}")),
        ])
    }

    fn build_bus(route: BTreeMap<String, String>) -> SystemBus {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let chip = ChipDescriptor::from_file(root.join("../../configs/chips/esp32c3.yaml"))
            .expect("read ESP32-C3 chip descriptor");
        let mut config = HashMap::new();
        config.insert(
            "i2c_address".to_string(),
            serde_yaml::Value::Number(0x3C.into()),
        );
        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "c3-physical-i2c-route".to_string(),
            chip: "../chips/esp32c3.yaml".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: vec![ExternalDevice {
                id: "oled".to_string(),
                r#type: "oled-ssd1306-128x32".to_string(),
                connection: "i2c0".to_string(),
                channel: None,
                route,
                config,
            }],
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };
        let mut bus = SystemBus::from_config(&chip, &manifest).expect("construct C3 bus");
        let i2c_idx = bus
            .find_peripheral_index_by_name("i2c0")
            .expect("C3 I2C0 must be present");
        bus.peripherals[i2c_idx]
            .dev
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<crate::peripherals::esp32c3::i2c::Esp32c3I2c>())
            .expect("C3 behavioral I2C0")
            .force_legacy_walk();
        bus
    }

    fn configure_wire_begin_equivalent(bus: &mut SystemBus, sda: u8, scl: u8) {
        bus.write_u32(GPIO_BASE + GPIO_ENABLE_W1TS, (1 << sda) | (1 << scl))
            .expect("enable I2C pads");
        bus.write_u32(
            GPIO_BASE + GPIO_FUNC_OUT_SEL + u64::from(sda) * 4,
            I2C_SDA_SIGNAL,
        )
        .expect("route SDA output");
        bus.write_u32(
            GPIO_BASE + GPIO_FUNC_OUT_SEL + u64::from(scl) * 4,
            I2C_SCL_SIGNAL,
        )
        .expect("route SCL output");
        bus.write_u32(
            GPIO_BASE + GPIO_FUNC_IN_SEL + u64::from(I2C_SDA_SIGNAL) * 4,
            MATRIX_INPUT_SELECT | u32::from(sda),
        )
        .expect("route SDA input");
        bus.write_u32(
            GPIO_BASE + GPIO_FUNC_IN_SEL + u64::from(I2C_SCL_SIGNAL) * 4,
            MATRIX_INPUT_SELECT | u32::from(scl),
        )
        .expect("route SCL input");
    }

    fn probe_oled_address(bus: &mut SystemBus) -> u32 {
        let cmd = |opcode: u32, byte_num: u32| (opcode << 11) | byte_num;
        bus.write_u32(I2C_BASE + I2C_REG_CMD0, cmd(6, 0))
            .expect("RSTART");
        bus.write_u32(I2C_BASE + I2C_REG_CMD0 + 4, cmd(1, 1))
            .expect("WRITE address");
        bus.write_u32(I2C_BASE + I2C_REG_CMD0 + 8, cmd(2, 0))
            .expect("STOP");
        bus.write_u32(I2C_BASE + I2C_REG_DATA, 0x78)
            .expect("OLED address byte");
        bus.write_u32(I2C_BASE + I2C_REG_CTR, 1 << 5)
            .expect("start I2C transaction");
        for _ in 0..1_000_000 {
            let flags = bus.read_u32(I2C_BASE + I2C_INT_RAW).unwrap();
            if flags & I2C_INT_TRANS_COMPLETE != 0 {
                return flags;
            }
            bus.tick_peripherals_fully();
        }
        panic!("C3 I2C address probe did not complete");
    }

    // A physical OLED on GPIO4/5 must not be reached by a firmware route
    // to GPIO6/7; the exact same controller/address starts ACKing only
    // after the `Wire.begin(4, 5)`-equivalent GPIO-matrix writes.
    let mut physical_45_wrong_67 = build_bus(route(4, 5));
    configure_wire_begin_equivalent(&mut physical_45_wrong_67, 6, 7);
    assert_ne!(
        probe_oled_address(&mut physical_45_wrong_67) & I2C_INT_NACK,
        0,
        "GPIO6/7 must NACK an OLED physically wired to GPIO4/5"
    );
    let mut physical_45_right_45 = build_bus(route(4, 5));
    configure_wire_begin_equivalent(&mut physical_45_right_45, 4, 5);
    assert_eq!(
        probe_oled_address(&mut physical_45_right_45) & I2C_INT_NACK,
        0,
        "GPIO4/5 must ACK an OLED physically wired to GPIO4/5"
    );

    // Reverse the physical circuit as well: this proves the pair is not
    // metadata and that GPIO6/7 has its own observable electrical path.
    let mut physical_67_wrong_45 = build_bus(route(6, 7));
    configure_wire_begin_equivalent(&mut physical_67_wrong_45, 4, 5);
    assert_ne!(
        probe_oled_address(&mut physical_67_wrong_45) & I2C_INT_NACK,
        0,
        "GPIO4/5 must NACK an OLED physically wired to GPIO6/7"
    );
    let mut physical_67_right_67 = build_bus(route(6, 7));
    configure_wire_begin_equivalent(&mut physical_67_right_67, 6, 7);
    assert_eq!(
        probe_oled_address(&mut physical_67_right_67) & I2C_INT_NACK,
        0,
        "GPIO6/7 must ACK an OLED physically wired to GPIO6/7"
    );
}

/// ESP32-C3 attaches SPI externals through the PeripheralKit registry (not
/// the Xtensa-only `attach_esp32_external_devices`). UC8151D must be in that
/// registry — otherwise stats-display's panel is silently dropped and the
/// twin stays blank forever.
#[test]
fn test_from_config_attaches_uc8151d_to_esp32c3_spi2() {
    use labwired_config::{ChipDescriptor, SystemManifest};

    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/esp32c3.yaml"))
        .expect("load esp32c3.yaml");
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: c3-uc8151d-attach
chip: "../chips/esp32c3.yaml"
cpu_hz: 160_000_000
external_devices:
  - id: "ep"
    type: "uc8151d_tricolor_290"
    connection: "spi2"
    config:
      cs_pin: "GPIO7"
      dc_pin: "GPIO2"
"#,
    )
    .expect("parse system manifest");

    let bus = SystemBus::from_config(&chip, &manifest).expect("build C3 bus with uc8151d");
    let spi_idx = bus
        .find_peripheral_index_by_name("spi2")
        .expect("spi2 must be registered on esp32c3");
    let any = bus.peripherals[spi_idx].dev.as_any().unwrap();
    let spi = any
        .downcast_ref::<crate::peripherals::esp32c3::spi::Esp32c3Spi>()
        .expect("spi2 must be Esp32c3Spi");
    assert_eq!(
        spi.attached_devices().len(),
        1,
        "uc8151d_tricolor_290 must attach to spi2 via PeripheralKit (blank twin = kit missing)"
    );
    assert_eq!(
        spi.attached_devices()[0].cs_pin(),
        "GPIO7",
        "panel CS must come from system.yaml config.cs_pin"
    );
}

/// The ESP32-C3 wiring both external-I²C attach tests share: an `esp32c3_i2c`
/// i2c0 at 0x6001_3000 plus the GPIO matrix block, on a minimal RISC-V chip.
fn esp32c3_i2c0_chip(name: &str) -> ChipDescriptor {
    use labwired_config::{Arch, MemoryRange, PeripheralConfig};
    use std::collections::HashMap;

    ChipDescriptor {
        schema_version: "1.0".to_string(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        coprocessors: Vec::new(),
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        ns_alias_offset: None,
        memory_regions: Vec::new(),
        name: name.to_string(),
        cpu_hz: 0,
        arch: Arch::RiscV,
        core: None,
        flash: MemoryRange {
            base: 0x4200_0000,
            size: 4000000,
            cpu_writes: labwired_config::CpuWritePolicy::Allow,
        },
        ram: MemoryRange {
            base: 0x3FC8_0000,
            size: 400000,
            cpu_writes: labwired_config::CpuWritePolicy::Allow,
        },
        peripherals: vec![
            PeripheralConfig {
                id: "i2c0".to_string(),
                r#type: "esp32c3_i2c".to_string(),
                base_address: 0x6001_3000,
                size: Some("4KB".to_string()),
                irq: None,
                irq_controller: None,
                config: HashMap::new(),
                clock: None,
            },
            PeripheralConfig {
                id: "gpio".to_string(),
                r#type: "esp32c3_gpio".to_string(),
                base_address: 0x6000_4000,
                size: Some("4KB".to_string()),
                irq: None,
                irq_controller: None,
                config: HashMap::new(),
                clock: None,
            },
        ],
        pins: Default::default(),
        analog_pins: Default::default(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: None,
        supply_monitor: None,
        include: None,
    }
}

/// The attach manifest both external-I²C tests share: an external device on
/// `connection: "i2c0"` and the arduino-style SDA=GPIO4 / SCL=GPIO5 route.
/// (Named apart from the `manifest_with_external_device` error-path helper.)
fn esp32c3_i2c0_manifest(
    id: &str,
    ty: &str,
    config: std::collections::HashMap<String, serde_yaml::Value>,
) -> SystemManifest {
    use labwired_config::ExternalDevice;
    use std::collections::{BTreeMap, HashMap};

    SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        walk_deleted: Some(false),
        schema_version: "1.0".to_string(),
        name: format!("esp32c3-{ty}-test"),
        chip: "../chips/esp32c3.yaml".to_string(),
        cpu_hz: None,
        memory_overrides: HashMap::new(),
        external_devices: vec![ExternalDevice {
            id: id.to_string(),
            r#type: ty.to_string(),
            connection: "i2c0".to_string(),
            channel: None,
            route: BTreeMap::from([
                ("sda".to_string(), "GPIO4".to_string()),
                ("scl".to_string(), "GPIO5".to_string()),
            ]),
            config,
        }],
        board_io: Vec::new(),
        debug_uart: None,
        wifi_ap: None,
        peripherals: Vec::new(),
    }
}

/// `Wire.begin(4, 5)`-equivalent GPIO-matrix setup: both output and input
/// paths must select the manifest's physical pads before an attached device
/// can answer.
fn gpio_matrix_wire_begin(bus: &mut SystemBus) {
    bus.write_u32(0x6000_4000 + 0x24, (1 << 4) | (1 << 5))
        .unwrap();
    bus.write_u32(0x6000_4000 + 0x554 + 4 * 4, 54).unwrap();
    bus.write_u32(0x6000_4000 + 0x554 + 5 * 4, 53).unwrap();
    bus.write_u32(0x6000_4000 + 0x154 + 54 * 4, (1 << 6) | 4)
        .unwrap();
    bus.write_u32(0x6000_4000 + 0x154 + 53 * 4, (1 << 6) | 5)
        .unwrap();
}

/// Wire the pads, downcast the registered `i2c0` to the behavioral C3
/// controller and pin it off the scheduler. These tests drive the bit engine
/// directly via `tick_elapsed` (the legacy walk path) with no Machine event
/// loop, so the direct drive must advance the engine (byte-identical to the
/// scheduler path, which a Machine drives via `drain_scheduler_events`).
fn drive_c3_i2c(bus: &mut SystemBus) -> &mut crate::peripherals::esp32c3::i2c::Esp32c3I2c {
    gpio_matrix_wire_begin(bus);
    let i2c_idx = bus
        .find_peripheral_index_by_name("i2c0")
        .expect("i2c0 must be registered");
    let any = bus.peripherals[i2c_idx].dev.as_any_mut().unwrap();
    let i2c = any
        .downcast_mut::<crate::peripherals::esp32c3::i2c::Esp32c3I2c>()
        .expect("i2c0 must be the behavioral Esp32c3I2c controller");
    i2c.force_legacy_walk();
    i2c
}

/// Clock the command list bit-by-bit over simulated cycles to completion.
fn run_c3_i2c_to_completion(i2c: &mut crate::peripherals::esp32c3::i2c::Esp32c3I2c) {
    for _ in 0..1_000_000 {
        if !i2c.engine_active() {
            break;
        }
        i2c.tick_elapsed(64);
    }
    assert!(!i2c.engine_active(), "C3 I2C bit engine must complete");
}

/// Wiring guard for the ESP32-C3 behavioral I²C: a chip yaml declaring
/// `i2c0` as `esp32c3_i2c` plus a system manifest declaring a BMP280 on
/// `connection: "i2c0"` must attach that slave to the behavioral controller
/// AND let a register-driven write-then-read transaction reach it. This is
/// the path the MLX90640 will use (different device type, same wiring).
#[test]
fn test_from_config_attaches_bmp280_to_esp32c3_i2c0() {
    use std::collections::HashMap;

    let chip = esp32c3_i2c0_chip("esp32c3-i2c-test");
    let mut config = HashMap::new();
    config.insert(
        "i2c_address".to_string(),
        serde_yaml::Value::Number(0x76.into()),
    );
    let manifest = esp32c3_i2c0_manifest("bmp280", "bmp280", config);

    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let i2c = drive_c3_i2c(&mut bus);

    // Drive the canonical register-pointer read of the BMP280 chip-id
    // (0xD0 → 0x58), exactly as C3 firmware would, through the controller's
    // registers: RSTART; WRITE 2 (addr+W, ptr); RSTART; WRITE 1 (addr+R);
    // READ 1; STOP. Opcodes: 6=RSTART, 1=WRITE, 3=READ, 2=STOP.
    i2c.write_u32(0x58, 6 << 11).unwrap(); // CMD0 RSTART
    i2c.write_u32(0x5C, (1 << 11) | 2).unwrap(); // CMD1 WRITE 2
    i2c.write_u32(0x60, 6 << 11).unwrap(); // CMD2 RSTART
    i2c.write_u32(0x64, (1 << 11) | 1).unwrap(); // CMD3 WRITE 1
    i2c.write_u32(0x68, (3 << 11) | 1).unwrap(); // CMD4 READ 1
    i2c.write_u32(0x6C, 2 << 11).unwrap(); // CMD5 STOP
    i2c.write_u32(0x1C, 0xEC).unwrap(); // addr+W (0x76<<1)
    i2c.write_u32(0x1C, 0xD0).unwrap(); // pointer = chip-id
    i2c.write_u32(0x1C, 0xED).unwrap(); // addr+R
    i2c.write_u32(0x04, 1 << 5).unwrap(); // TRANS_START

    run_c3_i2c_to_completion(i2c);

    // Address must have matched (no NACK at bit 10) and the chip-id byte
    // must round-trip out of the RX FIFO.
    let int_raw = i2c.read_u32(0x20).unwrap();
    assert_eq!(
        int_raw & (1 << 10),
        0,
        "BMP280 must ACK; INT_RAW=0x{int_raw:08x}"
    );
    assert_eq!(
        i2c.read_u32(0x1C).unwrap(),
        0x58,
        "BMP280 CHIP_ID must round-trip through the bus-attached controller"
    );
}

/// Wiring + reachability guard for the MLX90640 thermal camera on the
/// ESP32-C3 behavioral I²C0: a system manifest declaring an `mlx90640` on
/// `connection: "i2c0"` must attach it at 0x33 AND let a register-driven
/// 16-bit-addressed read reach an EEPROM word. We read the gainEE word at
/// EEPROM address 0x2430 (== 0x2400 + 48), which the linearized calibration
/// fixes to 6000, exercising the 16-bit register-address protocol over the
/// real bus-attached controller.
#[test]
fn test_from_config_attaches_mlx90640_to_esp32c3_i2c0_and_reads_eeprom() {
    use std::collections::HashMap;

    let chip = esp32c3_i2c0_chip("esp32c3-mlx-test");
    let mut config = HashMap::new();
    config.insert(
        "i2c_address".to_string(),
        serde_yaml::Value::Number(0x33.into()),
    );
    config.insert(
        "ambient_c".to_string(),
        serde_yaml::Value::Number(25.0.into()),
    );
    let manifest = esp32c3_i2c0_manifest("thermal_cam", "mlx90640", config);

    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let i2c = drive_c3_i2c(&mut bus);

    // 16-bit-addressed read of EEPROM word 0x2430: write the 2-byte big-
    // endian register address (0x24, 0x30), repeated-start, read 2 bytes
    // (MSB first). Opcodes: 6=RSTART, 1=WRITE, 3=READ, 2=STOP.
    i2c.write_u32(0x58, 6 << 11).unwrap(); // CMD0 RSTART
    i2c.write_u32(0x5C, (1 << 11) | 3).unwrap(); // CMD1 WRITE 3 (addr+W, addr_hi, addr_lo)
    i2c.write_u32(0x60, 6 << 11).unwrap(); // CMD2 RSTART
    i2c.write_u32(0x64, (1 << 11) | 1).unwrap(); // CMD3 WRITE 1 (addr+R)
    i2c.write_u32(0x68, (3 << 11) | 2).unwrap(); // CMD4 READ 2 (one 16-bit word)
    i2c.write_u32(0x6C, 2 << 11).unwrap(); // CMD5 STOP
    i2c.write_u32(0x1C, 0x66).unwrap(); // addr+W (0x33<<1)
    i2c.write_u32(0x1C, 0x24).unwrap(); // reg addr high byte
    i2c.write_u32(0x1C, 0x30).unwrap(); // reg addr low byte
    i2c.write_u32(0x1C, 0x67).unwrap(); // addr+R (0x33<<1 | 1)
    i2c.write_u32(0x04, 1 << 5).unwrap(); // TRANS_START

    run_c3_i2c_to_completion(i2c);

    let int_raw = i2c.read_u32(0x20).unwrap();
    assert_eq!(
        int_raw & (1 << 10),
        0,
        "MLX90640 at 0x33 must ACK; INT_RAW=0x{int_raw:08x}"
    );
    let hi = i2c.read_u32(0x1C).unwrap();
    let lo = i2c.read_u32(0x1C).unwrap();
    let word = (hi << 8) | lo;
    assert_eq!(
        word, 6000,
        "MLX90640 gainEE EEPROM word (0x2430) must round-trip the 16-bit \
         register protocol through the bus-attached C3 controller"
    );
}

#[test]
fn test_from_config_can_diagnostic_tester_injects_frame_into_fdcan() {
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: "h563-test"
arch: "arm"
core: "cortex-m33"
flash:
  base: 0x08000000
  size: "128KB"
ram:
  base: 0x20000000
  size: "64KB"
peripherals:
  - id: "fdcan1"
    type: "fdcan"
    base_address: 0x4000A400
    size: "4KB"
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "uds-tester"
chip: "unused"
external_devices:
  - id: "uds_tester"
    type: "can-diagnostic-tester"
    connection: "fdcan1"
    config:
      request_id: "0x7E0"
      request_data: "03 22 F1 90"
board_io: []
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    assert_eq!(bus.can_diagnostic_testers.len(), 1);

    // Still in INIT: tester retries but cannot inject into a stopped FDCAN.
    bus.tick_peripherals_fully();
    {
        let idx = bus.find_peripheral_index_by_name("fdcan1").unwrap();
        let fdcan = bus.peripherals[idx]
            .dev
            .as_any()
            .unwrap()
            .downcast_ref::<crate::peripherals::fdcan::Fdcan>()
            .unwrap();
        assert!(fdcan.trace_snapshot("fdcan1").is_empty());
    }

    // Leave INIT; next bus tick lets the reusable tester drive the CAN frame.
    bus.write_u32(0x4000_A400 + 0x018, 0).unwrap();
    bus.tick_peripherals_fully();
    let idx = bus.find_peripheral_index_by_name("fdcan1").unwrap();
    let fdcan = bus.peripherals[idx]
        .dev
        .as_any()
        .unwrap()
        .downcast_ref::<crate::peripherals::fdcan::Fdcan>()
        .unwrap();
    let trace = fdcan.trace_snapshot("fdcan1");
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].direction, "rx");
    assert_eq!(trace[0].id, 0x7E0);
    assert_eq!(trace[0].data, vec![0x03, 0x22, 0xF1, 0x90]);
    assert!(bus.can_diagnostic_testers[0].sent);
}

/// Pure FSM walk: FirstFrame → (ECU FlowControl) → ConsecutiveFrame →
/// (ECU positive response) → Done, driving the tester's state machine by
/// feeding ECU frames manually (no peripheral, no bus tick). This exercises
/// the exact observe/advance logic `service_can_uds_testers` reuses.
#[test]
fn uds_tester_fsm_drives_ff_fc_cf_response() {
    let mut t = CanUdsTester::new("t".into(), "bxcan1".into());
    assert_eq!(t.state, CanUdsTesterState::Start);
    assert_eq!(t.request_id, 0x111);
    assert_eq!(t.reply_id, 0x222);

    // Start: the next frame to inject is the FirstFrame; on a (simulated)
    // accepted inject the FSM advances to AwaitFc.
    assert_eq!(t.first_frame, CanUdsTester::DEFAULT_FIRST_FRAME.to_vec());
    t.state = CanUdsTesterState::AwaitFc;

    // A non-FlowControl frame, or one on the wrong id, does not unblock.
    assert!(t.observe_ecu_frame(0x999, &[0x30, 0x00, 0x00]).is_none());
    assert!(t.observe_ecu_frame(0x222, &[0x06, 0x67]).is_none());
    assert_eq!(t.state, CanUdsTesterState::AwaitFc);

    // ECU FlowControl (0x30..) on reply_id → returns the ConsecutiveFrame.
    let cf = t
        .observe_ecu_frame(0x222, &[0x30, 0x00, 0x00, 0, 0, 0, 0, 0])
        .expect("FlowControl unblocks the ConsecutiveFrame");
    assert_eq!(cf, CanUdsTester::DEFAULT_CONSECUTIVE_FRAME.to_vec());

    // Simulate the accepted CF inject.
    t.state = CanUdsTesterState::AwaitResp;

    // A wrong response (negative / different service) does not complete.
    assert!(t.observe_ecu_frame(0x222, &[0x03, 0x7F, 0x27]).is_none());
    assert_eq!(t.state, CanUdsTesterState::AwaitResp);

    // SecurityAccess positive single-frame response → Done.
    assert!(t
        .observe_ecu_frame(0x222, &[0x06, 0x67, 0x01, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE])
        .is_none());
    assert_eq!(t.state, CanUdsTesterState::Done);
    assert!(t.is_terminal());
}

/// Script-driven AwaitResp must decode the CAN-FD *escape* SingleFrame
/// (`0x00 LL <payload>`, length in byte 1, payload from byte 2), not just
/// the classic SF (`0x0L`). The H563 ECU runs ISO-TP in FD mode and answers
/// a 20-byte ReadDataByIdentifier as one 0x00-escape SF; the old parser read
/// the low nibble of 0x00 as length 0 and completed with an empty payload
/// ("got []"). Regression for the h563-uds-ecu smoke.
#[test]
fn scripted_tester_decodes_fd_escape_single_frame() {
    let mut t = CanUdsTester::new("t".into(), "fdcan1".into());
    t.reply_id = 0x7E8;
    t.script = vec![UdsStep {
        send: vec![0x22, 0xF1, 0x90],
        expect: vec![Some(0x62), Some(0xF1), Some(0x90)],
        expect_nrc: None,
        delay_us: 0,
    }];
    t.step_idx = 0;
    t.state = CanUdsTesterState::AwaitResp;

    // ECU FD escape SF: byte0 = 0x00, real length = 0x14 (20) in byte1,
    // payload 62 F1 90 + 17-byte VIN string.
    let mut resp = vec![0x00, 0x14, 0x62, 0xF1, 0x90];
    resp.extend_from_slice(b"LABWIRED-H563-UDS");
    assert!(t.observe_ecu_frame(0x7E8, &resp).is_none());
    assert_eq!(
        t.state,
        CanUdsTesterState::Done,
        "FD escape SF must decode the full payload and match step 0"
    );
    assert!(t.is_terminal());
}

/// A malformed SingleFrame (FD escape with no length byte, or a declared
/// length the frame does not actually carry) must fail with a clear
/// "malformed"/"truncated" reason — not be silently decoded as a short or
/// empty payload that then reads as an ordinary response mismatch.
#[test]
fn scripted_tester_rejects_malformed_single_frame() {
    let mk = || {
        let mut t = CanUdsTester::new("t".into(), "fdcan1".into());
        t.reply_id = 0x7E8;
        t.script = vec![UdsStep {
            send: vec![0x22, 0xF1, 0x90],
            expect: vec![Some(0x62), Some(0xF1), Some(0x90)],
            expect_nrc: None,
            delay_us: 0,
        }];
        t.state = CanUdsTesterState::AwaitResp;
        t
    };

    // FD escape SF (byte0 = 0x00) with no length byte.
    let mut t = mk();
    assert!(t.observe_ecu_frame(0x7E8, &[0x00]).is_none());
    assert_eq!(t.state, CanUdsTesterState::Failed);
    assert!(
        t.failure.as_deref().unwrap_or("").contains("malformed"),
        "expected a malformed-frame reason, got {:?}",
        t.failure
    );

    // SF that declares 20 payload bytes but carries only one.
    let mut t = mk();
    assert!(t.observe_ecu_frame(0x7E8, &[0x00, 0x14, 0x62]).is_none());
    assert_eq!(t.state, CanUdsTesterState::Failed);
    assert!(
        t.failure.as_deref().unwrap_or("").contains("truncated"),
        "expected a truncated-frame reason, got {:?}",
        t.failure
    );
}

/// End-to-end against a real `BxCan` registered on the bus and configured
/// (valid BTR + accept-0x111 filter, NORMAL mode — no loopback) so
/// `deliver_rx` accepts the tester's frames. We drive the full bus tick:
/// FF → (ECU emits FlowControl) → CF → (ECU emits positive response) → Done.
/// The ECU's "transmit" side is modeled by pushing frames into the bxCAN's
/// public `tx_frames`, which the tester drains exactly as it would for a
/// firmware-driven controller in normal mode.
#[test]
fn uds_tester_completes_against_real_bxcan() {
    use crate::peripherals::bxcan::BxCan;

    // bxCAN register offsets (RM0008 §24.9) addressed via the bus.
    const MCR: u64 = 0x000;
    const BTR: u64 = 0x01C;
    const FMR: u64 = 0x200;
    const FM1R: u64 = 0x204;
    const FS1R: u64 = 0x20C;
    const FFA1R: u64 = 0x214;
    const FA1R: u64 = 0x21C;
    const FBANK: u64 = 0x240;
    const VALID_BTR: u32 = 0x00DC_0009; // valid TS1/TS2, no loopback bit.

    let base: u64 = 0x4000_6400;
    let mut bus = SystemBus::empty();
    bus.add_peripheral("bxcan1", base, 0x400, None, Box::new(BxCan::new()));

    // Bring the controller up in NORMAL mode and install a bank-0 mask
    // filter accepting exactly 0x111 into FIFO0.
    bus.write_u32(base + MCR, 1).unwrap(); // INRQ: request init
    bus.write_u32(base + BTR, VALID_BTR).unwrap(); // valid timing, NOT loopback
    bus.write_u32(base + FMR, 1).unwrap(); // FINIT: filter init
    bus.write_u32(base + FS1R, 0x1).unwrap(); // bank0 32-bit
    bus.write_u32(base + FM1R, 0x0).unwrap(); // bank0 mask mode
    bus.write_u32(base + FFA1R, 0x0).unwrap(); // bank0 -> FIFO0
    bus.write_u32(base + FBANK, (0x111u32) << 21).unwrap(); // F0R1
    bus.write_u32(base + FBANK + 4, (0x111u32) << 21).unwrap(); // F0R2 mask
    bus.write_u32(base + FA1R, 0x1).unwrap(); // bank0 active
    bus.write_u32(base + FMR, 0x0).unwrap(); // clear FINIT: filters live
    bus.write_u32(base + MCR, 0).unwrap(); // leave init -> running (normal)

    bus.can_uds_testers
        .push(CanUdsTester::new("uds".into(), "bxcan1".into()));

    // Tick 1: tester injects the FirstFrame (filter accepts) → AwaitFc.
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::AwaitFc);

    // The injected FF landed in the ECU's RX FIFO0 (filter-accepted).
    {
        let idx = bus.find_peripheral_index_by_name("bxcan1").unwrap();
        let bx = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<BxCan>()
            .unwrap();
        // ECU "transmits" a FlowControl frame in normal mode (id = reply_id).
        bx.tx_frames.push_back(crate::network::CanFrame::classic(
            0x222,
            vec![0x30, 0x00, 0x00, 0, 0, 0, 0, 0],
        ));
    }

    // Tick 2: tester drains the FlowControl and injects the CF → AwaitResp.
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::AwaitResp);

    // ECU "transmits" the SecurityAccess positive single-frame response.
    {
        let idx = bus.find_peripheral_index_by_name("bxcan1").unwrap();
        let bx = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<BxCan>()
            .unwrap();
        bx.tx_frames.push_back(crate::network::CanFrame::classic(
            0x222,
            vec![0x06, 0x67, 0x01, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE],
        ));
    }

    // Tick 3: tester observes the positive response → Done.
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// End-to-end against a real `Fdcan` registered on the bus and brought to
/// normal mode (CCCR.INIT cleared, TEST.LBCK = 0) so `receive_frame`
/// accepts the tester's frames. We drive a script-driven exchange where the
/// ECU responds with a multi-frame FirstFrame + CF, exercising the
/// FlowControl-delivery path on FDCAN — the same gap class that #343
/// identified on the analogous bxCAN path.
///
/// Exchange (script: `send = "22 F1 90"`, `expect = "62 F1 90"`):
/// 1. Tick 1 (Start): tester sends SF ReadDataById request → AwaitResp.
/// 2. ECU replies with a FirstFrame (13-byte response) via `tx_frames`.
/// 3. Tick 2 (AwaitResp → AwaitMultiResp): tester sees the FF, transitions,
///    and MUST inject a FlowControl ([0x30, 0x00, 0x00]) via `receive_frame`.
/// 4. ECU replies with the ConsecutiveFrame.
/// 5. Tick 3 (AwaitMultiResp → Done): PDU reassembled and matched.
///
/// The discriminating assertion is the presence of a FlowControl entry
/// (`first_byte & 0xF0 == 0x30`) in the FDCAN "rx" trace after tick 2,
/// proving `receive_frame` was called — not merely that Done was reached.
#[test]
fn uds_tester_completes_against_real_fdcan() {
    use crate::peripherals::fdcan::Fdcan;

    // FDCAN1 on H563: RM0481 base 0x4000_A400.
    const FDCAN_BASE: u64 = 0x4000_A400;
    const REG_CCCR: u64 = 0x018; // CCCR offset within the peripheral window

    let mut bus = SystemBus::empty();
    bus.add_peripheral("fdcan1", FDCAN_BASE, 0x1000, None, Box::new(Fdcan::new()));

    // Bring FDCAN to normal mode (mirrors fdcan_start in h563-uds-ecu/main.c):
    //   Step 1: assert INIT + CCE (config unlock).
    bus.write_u32(FDCAN_BASE + REG_CCCR, 0x3).unwrap();
    //   Step 2: clear INIT — CCE clears with it (capture13: 0xA2→0xA0).
    bus.write_u32(FDCAN_BASE + REG_CCCR, 0x0).unwrap();
    // CCCR now reads 0x0: bus_active = true, receive_frame will accept frames.

    // Script step: ReadDataByIdentifier 0xF190 (3 bytes), expect prefix 62 F1 90.
    // The response is multi-frame (13 bytes), so the tester must send a
    // FlowControl when the ECU sends its FirstFrame.
    let mut tester = CanUdsTester::new("uds".into(), "fdcan1".into());
    tester.request_id = 0x7E0;
    tester.reply_id = 0x7E8;
    tester.script = vec![UdsStep {
        send: vec![0x22, 0xF1, 0x90],
        expect: SystemBus::parse_expect("62 F1 90"),
        expect_nrc: None,
        delay_us: 0,
    }];
    bus.can_uds_testers.push(tester);

    // Tick 1: script-driven Start → tester sends SF request (3 bytes fit in SF)
    // → AwaitResp (no pending CFs for a SF request).
    bus.service_can_uds_testers();
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitResp,
        "state must be AwaitResp after tester sends its SF request"
    );

    // Record trace length after tick 1 so the FC check ignores the SF request.
    let trace_len_before = {
        let idx = bus.find_peripheral_index_by_name("fdcan1").unwrap();
        let fd = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<Fdcan>()
            .unwrap();
        fd.trace_snapshot("fdcan1").len()
    };

    // ECU "transmits" a FirstFrame: 13-byte (0x0D) response, 6 payload bytes
    // in the FF (62 F1 90 = RDBI positive response prefix + 3 VIN chars).
    {
        let idx = bus.find_peripheral_index_by_name("fdcan1").unwrap();
        let fd = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<Fdcan>()
            .unwrap();
        fd.tx_frames.push_back(crate::network::CanFrame::classic(
            0x7E8,
            vec![0x10, 0x0D, 0x62, 0xF1, 0x90, 0x31, 0x32, 0x33],
        ));
    }

    // Tick 2: tester drains the ECU FirstFrame → observe_ecu_frame_script sees
    // a 0x10 frame in AwaitResp, sets state = AwaitMultiResp, and returns the
    // FlowControl payload [0x30, 0x00, 0x00].
    // service_can_uds_testers picks that up in the AwaitMultiResp branch and
    // MUST call receive_frame to inject it onto the FDCAN.
    bus.service_can_uds_testers();
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitMultiResp,
        "state must be AwaitMultiResp after receiving ECU FirstFrame"
    );

    // Discriminating assertion: a FlowControl frame (first byte & 0xF0 == 0x30)
    // with the tester's request_id (0x7E0) must appear as an "rx" entry in the
    // FDCAN trace after tick 1.  An absent FC means the tester silently dropped
    // the CTS signal — the FDCAN analogue of the bxCAN #343 bug.
    {
        let idx = bus.find_peripheral_index_by_name("fdcan1").unwrap();
        let fd = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<Fdcan>()
            .unwrap();
        let trace = fd.trace_snapshot("fdcan1");
        let new_frames = &trace[trace_len_before..];
        assert!(
            new_frames.iter().any(|f| {
                f.direction == "rx"
                    && f.id == 0x7E0
                    && f.data.first().map(|b| b & 0xF0 == 0x30).unwrap_or(false)
            }),
            "FlowControl (0x30 nibble) must appear in FDCAN rx trace after ECU FirstFrame; \
             new frames after tick 1: {:?}",
            new_frames
                .iter()
                .map(|f| (f.direction.as_str(), f.id, f.data.clone()))
                .collect::<Vec<_>>()
        );
    }

    // ECU "transmits" the ConsecutiveFrame carrying the remaining 7 bytes.
    // 13 - 6 (from FF) = 7 bytes in the CF.
    {
        let idx = bus.find_peripheral_index_by_name("fdcan1").unwrap();
        let fd = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<Fdcan>()
            .unwrap();
        fd.tx_frames.push_back(crate::network::CanFrame::classic(
            0x7E8,
            vec![0x21, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x30],
        ));
    }

    // Tick 3: tester drains the CF, PDU buf reaches the declared 13 bytes,
    // complete_response matches the expect prefix → Done.
    bus.service_can_uds_testers();
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::Done,
        "state must be Done after CF received and PDU matched"
    );
}

/// Config parsing: a `uds-tester` external device populates a
/// `CanUdsTester` with the configured ids and payloads.
#[test]
fn uds_tester_parsed_from_config() {
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: "f103"
arch: "arm"
core: "cortex-m3"
flash:
  base: 0x08000000
  size: "128KB"
ram:
  base: 0x20000000
  size: "20KB"
peripherals:
  - id: "bxcan1"
    type: "bxcan"
    base_address: 0x40006400
    size: "1KB"
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "uds-multiframe"
chip: "f103"
external_devices:
  - id: "uds_node"
    type: "uds-tester"
    connection: "bxcan1"
    config:
      request_id: "0x111"
      reply_id: "0x222"
      first_frame: "10 0B 27 01 5A 11 22 33"
      consecutive_frame: "21 44 55 66 77 88 55 55"
board_io: []
"#,
    )
    .unwrap();
    let bus = SystemBus::from_config(&chip, &manifest).unwrap();
    assert_eq!(bus.can_uds_testers.len(), 1);
    let t = &bus.can_uds_testers[0];
    assert_eq!(t.request_id, 0x111);
    assert_eq!(t.reply_id, 0x222);
    assert_eq!(t.first_frame, CanUdsTester::DEFAULT_FIRST_FRAME.to_vec());
    assert_eq!(
        t.consecutive_frame,
        CanUdsTester::DEFAULT_CONSECUTIVE_FRAME.to_vec()
    );
    assert_eq!(t.state, CanUdsTesterState::Start);
}

/// Minimal F103 chip yaml reused across UDS script tests.
const MIN_F103_CHIP: &str = r#"
name: "f103"
arch: "arm"
core: "cortex-m3"
flash:
  base: 0x08000000
  size: "128KB"
ram:
  base: 0x20000000
  size: "20KB"
peripherals:
  - id: "bxcan1"
    type: "bxcan"
    base_address: 0x40006400
    size: "1KB"
"#;

#[test]
fn uds_script_parses_send_expect_and_wildcards() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "uds-script"
chip: "f103"
external_devices:
  - id: "uds-tester"
    type: "uds-tester"
    connection: "bxcan1"
    config:
      request_id: "0x111"
      reply_id: "0x222"
      script:
        - send: "11 01"
          expect: "51 01"
        - send: "27 01"
          expect: "67 01 .."
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let t = &bus.can_uds_testers[0];
    assert_eq!(t.script.len(), 2);
    assert_eq!(t.script[0].send, vec![0x11, 0x01]);
    assert_eq!(t.script[0].expect, vec![Some(0x51), Some(0x01)]);
    assert_eq!(t.script[1].expect, vec![Some(0x67), Some(0x01), None]); // .. = wildcard
}

#[test]
fn uds_script_parses_optional_expect_nrc() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "uds-script-opts"
chip: "f103"
external_devices:
  - id: "uds-tester"
    type: "uds-tester"
    connection: "bxcan1"
    config:
      request_id: "0x111"
      reply_id: "0x222"
      script:
        - send: "28 03"
          expect: "68 03"
          expect_nrc: "0x22"
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let step = &bus.can_uds_testers[0].script[0];
    assert_eq!(step.expect_nrc, Some(0x22));
}

#[test]
fn uds_legacy_config_becomes_one_step_script() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "uds-legacy"
chip: "f103"
external_devices:
  - id: "uds_node"
    type: "uds-tester"
    connection: "bxcan1"
    config:
      request_id: "0x111"
      reply_id: "0x222"
      first_frame: "10 0B 27 01 5A 11 22 33"
      consecutive_frame: "21 44 55 66 77 88 55 55"
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let t = &bus.can_uds_testers[0];
    assert_eq!(t.script.len(), 1);
    assert_eq!(t.script[0].expect, vec![Some(0x06), Some(0x67)]);
    assert_eq!(
        t.script[0].send,
        vec![0x27, 0x01, 0x5A, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]
    );
    assert_eq!(t.script[0].expect_nrc, None);
}

/// Config parsing: a `can-player` external device with inline `data:`
/// attaches a `CanLogPlayer` to the bus with the parsed frames.
#[test]
fn can_player_from_config_attaches_replayer() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "can-player-attach"
chip: "f103"
external_devices:
  - id: "p"
    type: "can-player"
    connection: "bxcan1"
    config:
      data: "(1.0) can0 123#11\n"
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let bus = SystemBus::from_config(&chip, &manifest).unwrap();
    assert_eq!(bus.can_log_players.len(), 1);
    assert_eq!(bus.can_log_players[0].frames.len(), 1);
}

/// Config parsing: a `can-player` device whose `connection` doesn't name
/// a real peripheral on the bus fails with an error naming the device.
#[test]
fn can_player_from_config_errors_on_missing_connection() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "can-player-bad-conn"
chip: "f103"
external_devices:
  - id: "p"
    type: "can-player"
    connection: "nope"
    config:
      data: "(1.0) can0 123#11\n"
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let err = expect_from_config_error(&chip, &manifest);
    let msg = err.to_string();
    assert!(msg.contains("can-player 'p'"), "unexpected error: {msg}");
}

/// Config parsing: a `can-player` device with neither `path` nor `data`
/// (post config-crate path-inlining, only `data` ever reaches core)
/// fails with an error naming both keys.
#[test]
fn can_player_from_config_errors_when_neither_path_nor_data_present() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "can-player-no-data"
chip: "f103"
external_devices:
  - id: "p"
    type: "can-player"
    connection: "bxcan1"
    config: {}
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let err = expect_from_config_error(&chip, &manifest);
    let msg = err.to_string();
    assert!(msg.contains("path"), "unexpected error: {msg}");
    assert!(msg.contains("data"), "unexpected error: {msg}");
}

/// Config parsing: an explicit `ticks_per_second:` on a `can-player`
/// device actually reaches the attached `CanLogPlayer` — two frames 1.0s
/// apart at 2 ticks/sec rebase to ticks 0 and 2.
#[test]
fn can_player_from_config_honors_ticks_per_second_override() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "can-player-tps"
chip: "f103"
external_devices:
  - id: "p"
    type: "can-player"
    connection: "bxcan1"
    config:
      ticks_per_second: 2
      data: "(1.0) can0 123#11\n(2.0) can0 123#22\n"
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let bus = SystemBus::from_config(&chip, &manifest).unwrap();
    assert_eq!(bus.can_log_players[0].frames.len(), 2);
    assert_eq!(bus.can_log_players[0].frames[0].0, 0);
    assert_eq!(bus.can_log_players[0].frames[1].0, 2);
}

/// Config parsing: omitting `ticks_per_second:` defaults to
/// 1_000_000 ticks/sec — two frames 100µs apart rebase to tick 100.
#[test]
fn can_player_from_config_defaults_ticks_per_second() {
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "can-player-tps-default"
chip: "f103"
external_devices:
  - id: "p"
    type: "can-player"
    connection: "bxcan1"
    config:
      data: "(10.000000) can0 123#11\n(10.000100) can0 123#22\n"
board_io: []
"#,
    )
    .unwrap();
    let chip: ChipDescriptor = serde_yaml::from_str(MIN_F103_CHIP).unwrap();
    let bus = SystemBus::from_config(&chip, &manifest).unwrap();
    assert_eq!(bus.can_log_players[0].frames.len(), 2);
    assert_eq!(bus.can_log_players[0].frames[0].0, 0);
    assert_eq!(bus.can_log_players[0].frames[1].0, 100);
}

/// Parse a minimal chip yaml with the given header lines (name/arch/core).
fn bit_band_test_chip(header: &str, gpio_base: &str, gpio_profile: &str) -> ChipDescriptor {
    let yaml = format!(
        r#"
{header}
flash:
  base: 0x08000000
  size: "128KB"
ram:
  base: 0x20000000
  size: "64KB"
peripherals:
  - id: "gpiox"
    type: "gpio"
    base_address: {gpio_base}
    size: "1KB"
    config:
      profile: "{gpio_profile}"
"#
    );
    serde_yaml::from_str(&yaml).expect("test chip yaml must parse")
}

fn empty_manifest() -> SystemManifest {
    SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        walk_deleted: Some(false),
        schema_version: "1.0".to_string(),
        name: "bit-band-test".to_string(),
        chip: "unused".to_string(),
        cpu_hz: None,
        memory_overrides: std::collections::HashMap::new(),
        external_devices: Vec::new(),
        board_io: Vec::new(),
        debug_uart: None,
        wifi_ap: None,
        peripherals: Vec::new(),
    }
}

#[test]
fn bus_from_config_installs_external_devices_dc_motor() {
    // Mirror of config::canonical_external_motor_device_resolves_through_typed_boundary,
    // but through the runtime seam: canvas emits `external_devices: type: dc-motor`,
    // DeclarativeDeviceKit claims it and no-ops attach, then `install_motor_models`
    // (via from_config) converts the placement into a real plant. Pins match
    // `dc-motor-test` so GPIO resolve succeeds on this stub chip.
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: motor-test
arch: arm
core: cortex-m4
flash: { base: 0x08000000, size: "64KB" }
ram: { base: 0x20000000, size: "32KB" }
peripherals:
  - id: gpioa
    type: gpio
    base_address: 0x48000000
    size: "1KB"
    config: { profile: stm32v2 }
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: dc-motor-external-test
chip: unused
external_devices:
  - id: wheel
    type: dc-motor
    connection: gpio
    config:
      resistance_ohm: 1.0
      inductance_h: 0.001
      torque_constant_nm_per_a: 0.1
      back_emf_constant_v_per_rad_s: 0.1
      rotor_inertia_kg_m2: 0.01
      viscous_friction_nm_per_rad_s: 0.001
      supply_voltage_v: 12.0
      load_torque_nm: 0.0
      encoder_cpr: 16
      pwm_pin: PA0
      direction_pin: PA1
      brake_pin: PA2
      enable_pin: PA3
      encoder_a_pin: PA4
      encoder_b_pin: PA5
      encoder_index_pin: PA6
      fault_pin: PA7
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).expect(
        "external_devices dc-motor must construct: kit no-ops attach, install_motor_models builds plant",
    );
    assert_eq!(
        bus.motor_snapshots().len(),
        1,
        "plant must be installed from external_devices"
    );
    assert_eq!(bus.motor_snapshots()[0].id, "wheel");

    bus.write_u32(0x4800_0000, 0x55).unwrap(); // PA0..PA3 output mode
    bus.write_u32(0x4800_0014, 0b1011).unwrap(); // PWM, direction, enable
    bus.set_current_cycle(100);
    bus.tick_peripherals_with_costs();
    let snap = bus.motor_snapshots();
    assert!(snap[0].speed_rpm > 0.0);
    assert_eq!(snap[0].control_state, "forward");
}

#[test]
fn bus_motor_dc_accepts_rail_tied_controls_without_encoders() {
    // Direction tied to a powered logic rail, brake to ground, no encoder wires:
    // hardware must still instantiate and respond to PWM/enable GPIO controls.
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: motor-rail-test
arch: arm
core: cortex-m4
flash: { base: 0x08000000, size: "64KB" }
ram: { base: 0x20000000, size: "32KB" }
peripherals:
  - id: gpioa
    type: gpio
    base_address: 0x48000000
    size: "1KB"
    config: { profile: stm32v2 }
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: dc-motor-rail-test
chip: unused
motor_models:
  - kind: dc
    id: wheel
    resistance_ohm: 1.0
    inductance_h: 0.001
    torque_constant_nm_per_a: 0.1
    back_emf_constant_v_per_rad_s: 0.1
    rotor_inertia_kg_m2: 0.01
    viscous_friction_nm_per_rad_s: 0.001
    supply_voltage_v: 12.0
    load_torque_nm: 0.0
    encoder_cpr: 16
    pwm_pin: PA0
    direction_pin: 3V3
    brake_pin: GND
    enable_pin: PA3
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest)
        .expect("rail-tied direction/brake and omitted encoders must construct");
    assert_eq!(bus.motor_snapshots().len(), 1);

    // Reject a floating/unsupported control label with an explicit diagnostic.
    let mut bad = manifest.clone();
    let labwired_config::MotorModelConfig::Dc(config) = &mut bad.motor_models[0] else {
        unreachable!()
    };
    config.direction_pin = Some("FLOATING_NET".to_owned());
    let err = match SystemBus::from_config(&chip, &bad) {
        Ok(_) => panic!("floating control net must fail construction"),
        Err(error) => error.to_string(),
    };
    assert!(
        err.contains("FLOATING_NET") && err.contains("unsupported or floating"),
        "{err}"
    );

    // PWM + enable high, direction constant-true, brake constant-false → forward.
    bus.write_u32(0x4800_0000, 0x41).unwrap(); // PA0/PA3 output mode
    bus.write_u32(0x4800_0014, 0b1001).unwrap(); // PA0 pwm, PA3 enable
    bus.set_current_cycle(100);
    bus.tick_peripherals_with_costs();
    let snap = bus.motor_snapshots();
    assert!(
        snap[0].speed_rpm > 0.0,
        "motor must respond with rail-tied direction"
    );
    assert_eq!(snap[0].control_state, "forward");
}

#[test]
fn bus_motor_dc_runs_with_no_brake_or_enable_pin() {
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: motor-test
arch: arm
core: cortex-m4
flash: { base: 0x08000000, size: "64KB" }
ram: { base: 0x20000000, size: "32KB" }
peripherals:
  - id: gpioa
    type: gpio
    base_address: 0x48000000
    size: "1KB"
    config: { profile: stm32v2 }
"#,
    )
    .unwrap();
    // brake_pin / enable_pin / encoder pins are ABSENT: the twin must run
    // always-enabled, never-brake, and with no feedback (the H-bridge case,
    // where EN is the PWM and the bridge gates the drive itself).
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: dc-motor-no-enable
chip: unused
motor_models:
  - kind: dc
    id: wheel
    resistance_ohm: 1.0
    inductance_h: 0.001
    torque_constant_nm_per_a: 0.1
    back_emf_constant_v_per_rad_s: 0.1
    rotor_inertia_kg_m2: 0.01
    viscous_friction_nm_per_rad_s: 0.001
    supply_voltage_v: 12.0
    load_torque_nm: 0.0
    encoder_cpr: 16
    pwm_pin: PA0
    direction_pin: PA1
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    bus.write_u32(0x4800_0000, 0x05).unwrap(); // PA0/PA1 output mode
    bus.write_u32(0x4800_0014, 0b0011).unwrap(); // PWM + direction, no enable bit
    bus.set_current_cycle(100);
    bus.tick_peripherals_with_costs();
    let snapshot = bus.motor_snapshots();
    assert_eq!(snapshot[0].control_state, "forward");
    assert!(
        snapshot[0].speed_rpm > 0.0,
        "no enable pin must mean always enabled"
    );
    // The peak is the post-hoc equivalent of the CLI's latched assertion:
    // final-state speed alone cannot prove a transient band was ever reached.
    assert!(snapshot[0].speed_rpm_peak_abs >= snapshot[0].speed_rpm.abs());
    assert!(snapshot[0].speed_rpm_peak_abs > 0.0);

    // Command zero drive (no enable/brake pin, so the bus selects Reverse at
    // duty 0 -- a closed winding, not a literal Coast) and service across
    // several windows: the stored winding current first kicks the speed up,
    // then the speed decays. The accumulated peak must stay above the decayed
    // final speed; a snapshot-time copy of |speed_rpm| cannot do that.
    bus.write_u32(0x4800_0014, 0b0000).unwrap();
    bus.set_current_cycle(100 + 200_000);
    bus.tick_peripherals_with_costs();
    let kicked = bus.motor_snapshots();
    assert!(kicked[0].speed_rpm_peak_abs >= snapshot[0].speed_rpm.abs());
    bus.set_current_cycle(100 + 200_000 + 400_000_000);
    bus.tick_peripherals_with_costs();
    let decayed = bus.motor_snapshots();
    assert!(
        decayed[0].speed_rpm_peak_abs > decayed[0].speed_rpm.abs(),
        "peak must survive the decay to stand in for the latched assertion"
    );
    assert!(decayed[0].speed_rpm_peak_abs >= snapshot[0].speed_rpm.abs());
}

#[test]
fn bus_motor_dc_samples_gpio_and_advances_only_with_simulated_time() {
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: motor-test
arch: arm
core: cortex-m4
flash: { base: 0x08000000, size: "64KB" }
ram: { base: 0x20000000, size: "32KB" }
peripherals:
  - id: gpioa
    type: gpio
    base_address: 0x48000000
    size: "1KB"
    config: { profile: stm32v2 }
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: dc-motor-test
chip: unused
motor_models:
  - kind: dc
    id: wheel
    resistance_ohm: 1.0
    inductance_h: 0.001
    torque_constant_nm_per_a: 0.1
    back_emf_constant_v_per_rad_s: 0.1
    rotor_inertia_kg_m2: 0.01
    viscous_friction_nm_per_rad_s: 0.001
    supply_voltage_v: 12.0
    load_torque_nm: 0.0
    encoder_cpr: 16
    pwm_pin: PA0
    direction_pin: PA1
    brake_pin: PA2
    enable_pin: PA3
    encoder_a_pin: PA4
    encoder_b_pin: PA5
    encoder_index_pin: PA6
    fault_pin: PA7
"#,
    )
    .unwrap();
    let mut invalid = manifest.clone();
    let labwired_config::MotorModelConfig::Dc(config) = &mut invalid.motor_models[0] else {
        unreachable!()
    };
    config.pwm_pin = "PZ99".to_owned();
    let error = match SystemBus::from_config(&chip, &invalid) {
        Ok(_) => panic!("unresolved motor pin must fail construction"),
        Err(error) => error,
    };
    assert!(
        error.to_string().contains("pwm") && error.to_string().contains("PZ99"),
        "{}",
        error
    );

    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    bus.write_u32(0x4800_0000, 0x55).unwrap(); // PA0..PA3 output mode
    bus.write_u32(0x4800_0014, 0b1011).unwrap(); // PWM, direction, enable

    let initial = bus.motor_snapshots();
    bus.tick_peripherals_with_costs();
    assert_eq!(initial, bus.motor_snapshots(), "zero delta must be paused");

    bus.set_current_cycle(100);
    let (mut interrupts, mut costs) = (Vec::new(), Vec::new());
    bus.tick_peripherals_fully_into(&mut interrupts, &mut costs);
    let advanced = bus.motor_snapshots();
    assert!(advanced[0].speed_rpm > 0.0);
    assert_eq!(advanced[0].control_state, "forward");
    assert_eq!(
        bus.read_u32(0x4800_0010).unwrap() & (1 << 6),
        1 << 6,
        "encoder index must be visible through GPIO IDR"
    );

    bus.write_u32(0x4800_0014, 0b1001).unwrap(); // reverse
    bus.set_current_cycle(200);
    bus.tick_peripherals_with_costs();
    assert_eq!(bus.motor_snapshots()[0].control_state, "reverse");

    bus.write_u32(0x4800_0014, 0b1101).unwrap(); // brake wins
    bus.set_current_cycle(300);
    bus.tick_peripherals_with_costs();
    assert_eq!(bus.motor_snapshots()[0].control_state, "brake");

    bus.write_u32(0x4800_0014, 0b0001).unwrap(); // disabled
    bus.set_current_cycle(400);
    bus.tick_peripherals_with_costs();
    assert_eq!(bus.motor_snapshots()[0].control_state, "coast");
    bus.set_motor_stalled("wheel", true).unwrap();
    bus.set_current_cycle(500);
    bus.tick_peripherals_with_costs();
    assert_ne!(
        bus.read_u32(0x4800_0010).unwrap() & (1 << 7),
        0,
        "stalled motor fault must be firmware-visible"
    );

    let mut slower_clock_manifest = manifest.clone();
    let labwired_config::MotorModelConfig::Dc(config) = &mut slower_clock_manifest.motor_models[0]
    else {
        unreachable!()
    };
    config.simulation_clock_hz = 40_000_000;
    let mut slower_clock = SystemBus::from_config(&chip, &slower_clock_manifest).unwrap();
    slower_clock.write_u32(0x4800_0000, 0x55).unwrap();
    slower_clock.write_u32(0x4800_0014, 0b1011).unwrap();
    slower_clock.set_current_cycle(100);
    slower_clock.tick_peripherals_with_costs();
    assert!(
        slower_clock.motor_snapshots()[0].current_a.unwrap() > advanced[0].current_a.unwrap() * 1.9,
        "the authoritative configured clock must scale simulator delta"
    );
}

#[test]
fn bus_motor_bldc_samples_tim1_six_gates_and_is_deterministic() {
    fn build() -> SystemBus {
        let chip: ChipDescriptor = serde_yaml::from_str(
            r#"
name: bldc-test
arch: arm
core: cortex-m4
flash: { base: 0x08000000, size: "64KB" }
ram: { base: 0x20000000, size: "32KB" }
peripherals:
  - { id: gpioa, type: gpio, base_address: 0x48000000, size: "1KB", config: { profile: stm32v2 } }
  - { id: gpiob, type: gpio, base_address: 0x48000400, size: "1KB", config: { profile: stm32v2 } }
  - { id: tim1, type: timer, base_address: 0x40012c00, size: "1KB", config: { advanced: true } }
"#,
        )
        .unwrap();
        let manifest: SystemManifest = serde_yaml::from_str(
            r#"
name: bldc
chip: unused
motor_models:
  - kind: bldc
    id: spindle
    resistance_ohm: 1.0
    inductance_h: 0.001
    torque_constant_nm_per_a: 0.1
    back_emf_constant_v_per_rad_s: 0.1
    rotor_inertia_kg_m2: 0.01
    viscous_friction_nm_per_rad_s: 0.001
    supply_voltage_v: 24.0
    load_torque_nm: 0.0
    encoder_cpr: 16
    pole_pairs: 2
    phase_a_high_pin: PA8
    phase_a_low_pin: PB13
    phase_b_high_pin: PA9
    phase_b_low_pin: PB14
    phase_c_high_pin: PA10
    phase_c_low_pin: PB15
    enable_pin: PA0
    hall_a_pin: PA1
    hall_b_pin: PA2
    hall_c_pin: PA3
    encoder_a_pin: PA4
    encoder_b_pin: PA5
    encoder_index_pin: PA6
    motor_fault_pin: PA7
    inverter_fault_pin: PB7
"#,
        )
        .unwrap();
        SystemBus::from_config(&chip, &manifest).unwrap()
    }
    fn configure_pwm(bus: &mut SystemBus) {
        bus.write_u32(0x4800_0000, 1).unwrap(); // PA0 output, feedback pads input
        bus.write_u32(0x4800_0014, 1).unwrap(); // inverter enable
        bus.write_u32(0x4001_2c2c, 99).unwrap(); // ARR
        bus.write_u32(0x4001_2c38, 25).unwrap(); // CH2: complementary low
        bus.write_u32(0x4001_2c3c, 75).unwrap(); // CH3: main high
        bus.write_u32(0x4001_2c18, 0x6060).unwrap(); // CH1/2 PWM1
        bus.write_u32(0x4001_2c1c, 0x0060).unwrap(); // CH3 PWM1
        bus.write_u32(0x4001_2c20, 0x0550).unwrap(); // CH2/3 + complements
        bus.write_u32(0x4001_2c00, 1).unwrap(); // CEN
    }
    fn drive(bus: &mut SystemBus) {
        configure_pwm(bus);
        bus.write_u32(0x4001_2c44, 1 << 15).unwrap(); // MOE
        bus.set_current_cycle(bus.current_cycle + 100);
        bus.tick_peripherals_with_costs();
    }

    let mut first = build();
    let mut second = build();
    assert!(
        first
            .list_inputs()
            .iter()
            .any(|(component, channel)| component == "spindle" && channel.key == "stall"),
        "BLDC stall injection must be discoverable through the generic input API"
    );
    first.set_input(Some("spindle"), "stall", 1.0).unwrap();
    assert_eq!(first.motor_snapshots()[0].faults, ["stalled"]);
    first.set_input(Some("spindle"), "stall", 0.0).unwrap();
    assert!(first.motor_snapshots()[0].faults.is_empty());
    assert_eq!(
        first.next_motor_service_deadline_cycle(),
        Some(first.current_cycle + 4096),
        "active motors must bound batching and idle fast-forward"
    );
    configure_pwm(&mut first);
    first.set_current_cycle(100);
    first.tick_peripherals_with_costs();
    assert_eq!(
        first.motor_snapshots()[0].phase_currents_a,
        Some([0.0; 3]),
        "MOE-off inverter must not drive the plant"
    );
    assert_eq!(first.motor_snapshots()[0].control_state, "off:moe");
    configure_pwm(&mut second);
    second.set_current_cycle(100);
    second.tick_peripherals_with_costs();
    drive(&mut first);
    drive(&mut second);
    assert_eq!(first.motor_snapshots(), second.motor_snapshots());
    let snapshot = first.motor_snapshots().remove(0);
    assert!(snapshot.phase_currents_a.unwrap().iter().any(|i| *i != 0.0));
    assert_ne!(first.read_u32(0x4800_0010).unwrap() & 0b1110, 0);
    first.write_u32(0x4001_2c20, 0x0d50).unwrap(); // CH3 complementary polarity overlap
    first.set_current_cycle(first.current_cycle + 100);
    first.tick_peripherals_with_costs();
    assert_ne!(
        first.read_u32(0x4800_0410).unwrap() & (1 << 7),
        0,
        "inverter fault must be firmware-visible"
    );
    assert_eq!(first.motor_snapshots()[0].control_state, "fault:inverter");

    let mut stopped = build();
    configure_pwm(&mut stopped);
    stopped.write_u32(0x4001_2c20, 0).unwrap(); // CEN alone retains the output gate state.
    stopped.write_u32(0x4001_2c00, 0).unwrap();
    stopped.write_u32(0x4001_2c44, 1 << 15).unwrap();
    stopped.set_current_cycle(100);
    stopped.tick_peripherals_with_costs();
    assert_eq!(
        stopped.motor_snapshots()[0].control_state,
        "off:timer-stopped"
    );

    let mut unsupported = build();
    configure_pwm(&mut unsupported);
    unsupported.write_u32(0x4001_2c18, 0).unwrap();
    unsupported.write_u32(0x4001_2c44, 1 << 15).unwrap();
    unsupported.set_current_cycle(100);
    unsupported.tick_peripherals_with_costs();
    assert_eq!(
        unsupported.motor_snapshots()[0].control_state,
        "fault:integration"
    );
    assert_eq!(unsupported.motor_snapshots()[0].phase_currents_a, None);
    assert!(unsupported.motor_snapshots()[0]
        .faults
        .iter()
        .any(|fault| fault.contains("unsupported enabled timer output mode")));

    let mut external_off = build();
    configure_pwm(&mut external_off);
    external_off.write_u32(0x4800_0014, 0).unwrap();
    external_off.write_u32(0x4001_2c44, 1 << 15).unwrap();
    external_off.set_current_cycle(100);
    external_off.tick_peripherals_with_costs();
    assert_eq!(
        external_off.motor_snapshots()[0].control_state,
        "off:external-enable"
    );

    fn batching_fixture(mut bus: SystemBus) -> SystemBus {
        configure_pwm(&mut bus);
        bus.write_u32(0x4001_2c2c, 9).unwrap(); // ARR: 10 timer ticks
        bus.write_u32(0x4001_2c28, 3).unwrap(); // PSC: 4 CPU cycles/timer tick
        bus.write_u32(0x4001_2c24, 1).unwrap(); // nonzero CNT
        bus.write_u32(0x4001_2c34, 2).unwrap(); // CH1 edge
        bus.write_u32(0x4001_2c38, 5).unwrap(); // CH2 edge
        bus.write_u32(0x4001_2c3c, 8).unwrap(); // CH3 edge
        bus.write_u32(0x4001_2c44, 1 << 15).unwrap(); // MOE
        bus.write_u32(0x4800_0014, 0).unwrap(); // hold external enable off
        bus.set_current_cycle(3);
        bus.tick_peripherals_with_costs(); // establish nonzero PSC phase
        bus.write_u32(0x4800_0014, 1).unwrap();
        bus
    }

    let mut lumped = batching_fixture(build());
    let mut partitioned = batching_fixture(build());
    lumped.set_current_cycle(lumped.current_cycle + 97);
    lumped.tick_peripherals_with_costs();
    for cycles in [13, 29, 55] {
        partitioned.set_current_cycle(partitioned.current_cycle + cycles);
        partitioned.tick_peripherals_with_costs();
    }
    let lumped = lumped.motor_snapshots().remove(0);
    let partitioned = partitioned.motor_snapshots().remove(0);
    assert_eq!(lumped.control_state, partitioned.control_state);
    assert_eq!(lumped.faults, partitioned.faults);
    const BATCHING_TOLERANCE: f64 = 1e-7;
    for (left, right) in lumped
        .phase_currents_a
        .unwrap()
        .into_iter()
        .zip(partitioned.phase_currents_a.unwrap())
        .chain([
            (lumped.position_rad, partitioned.position_rad),
            (lumped.speed_rpm, partitioned.speed_rpm),
            (lumped.torque_nm, partitioned.torque_nm),
        ])
    {
        assert!(
            (left - right).abs() <= BATCHING_TOLERANCE,
            "lumped {left} != partitioned {right}"
        );
    }

    let mut resync_a = batching_fixture(build());
    let mut resync_b = batching_fixture(build());
    resync_a.write_u32(0x4800_0014, 0).unwrap();
    resync_b.write_u32(0x4800_0014, 0).unwrap();
    resync_a.set_current_cycle(resync_a.current_cycle + 5);
    resync_a.tick_peripherals_with_costs();
    resync_b.set_current_cycle(resync_b.current_cycle + 11);
    resync_b.tick_peripherals_with_costs();
    for bus in [&mut resync_a, &mut resync_b] {
        bus.write_u32(0x4001_2c28, 1).unwrap(); // new PSC
        bus.write_u32(0x4001_2c2c, 11).unwrap(); // new ARR
        bus.write_u32(0x4001_2c14, 1).unwrap(); // UG resets prescaler phase
        bus.write_u32(0x4001_2c24, 7).unwrap(); // explicit nonzero CNT
        bus.write_u32(0x4800_0014, 1).unwrap();
        bus.set_current_cycle(bus.current_cycle + 41);
        bus.tick_peripherals_with_costs();
    }
    let resync_a = resync_a.motor_snapshots().remove(0);
    let resync_b = resync_b.motor_snapshots().remove(0);
    for (left, right) in resync_a
        .phase_currents_a
        .unwrap()
        .into_iter()
        .zip(resync_b.phase_currents_a.unwrap())
        .chain([
            (resync_a.position_rad, resync_b.position_rad),
            (resync_a.speed_rpm, resync_b.speed_rpm),
            (resync_a.torque_nm, resync_b.torque_nm),
        ])
    {
        assert!(
            (left - right).abs() <= BATCHING_TOLERANCE,
            "phase reconfiguration failed to resync: {left} != {right}"
        );
    }

    let mut frozen = batching_fixture(build());
    frozen.write_u32(0x4001_2c28, 0).unwrap();
    frozen.write_u32(0x4001_2c2c, 9).unwrap();
    frozen.write_u32(0x4001_2c24, 9).unwrap();
    frozen.write_u32(0x4001_2c0c, 1).unwrap(); // UIE
    frozen.set_current_cycle(frozen.current_cycle + 1);
    frozen.tick_peripherals_with_costs(); // timer wraps and UIF freezes it
    frozen.set_current_cycle(frozen.current_cycle + 1);
    frozen.tick_peripherals_with_costs(); // runtime observes freeze transition
    assert_eq!(frozen.read_u32(0x4001_2c24).unwrap(), 0);
    let held_phase = frozen.motor_pwm_phase("spindle").unwrap();
    for _ in 0..3 {
        frozen.set_current_cycle(frozen.current_cycle + 7);
        frozen.tick_peripherals_with_costs();
        assert_eq!(frozen.read_u32(0x4001_2c24).unwrap(), 0);
        assert_eq!(frozen.motor_pwm_phase("spindle").unwrap(), held_phase);
    }
    frozen.write_u32(0x4001_2c10, 0).unwrap(); // clear UIF
    frozen.set_current_cycle(frozen.current_cycle + 1);
    frozen.tick_peripherals_with_costs();
    assert_eq!(frozen.read_u32(0x4001_2c24).unwrap(), 1);
    assert_eq!(frozen.motor_pwm_phase("spindle").unwrap(), (1, 0));

    let mut machine = crate::Machine::new(PcCpu::default(), build());
    machine.config.peripheral_tick_interval = 10_000;
    machine.bus.config.peripheral_tick_interval = 10_000;
    for (start, cycles, expected_anchor) in
        [(0, 4096, 4096), (4096, 4096, 8192), (8192, 1808, 10_000)]
    {
        machine
            .commit_advance_boundary(
                crate::machine::ExecutionMode::RunBatch,
                start,
                crate::machine::CoreProgress {
                    primary_steps: cycles,
                    secondary_steps: 0,
                    timed_cycles: None,
                    internally_committed_cycles: false,
                },
                false,
            )
            .unwrap();
        assert_eq!(machine.bus.motor_service_anchor(), expected_anchor);
    }

    let mut coincident = crate::Machine::new(PcCpu::default(), build());
    coincident.config.peripheral_tick_interval = 8192;
    coincident.bus.config.peripheral_tick_interval = 8192;
    for (start, expected_anchor) in [(0, 4096), (4096, 8192)] {
        coincident
            .commit_advance_boundary(
                crate::machine::ExecutionMode::RunBatch,
                start,
                crate::machine::CoreProgress {
                    primary_steps: 4096,
                    secondary_steps: 0,
                    timed_cycles: None,
                    internally_committed_cycles: false,
                },
                false,
            )
            .unwrap();
        assert_eq!(coincident.bus.motor_service_anchor(), expected_anchor);
    }
}

/// Cortex-M33 parts (STM32H5/WBA) have no bit-band feature and map real
/// peripherals inside 0x4200_0000-0x43FF_FFFF. Word accesses there must
/// reach the peripheral model, never be alias-translated.
#[test]
fn from_config_m33_gpio_in_alias_range_receives_word_accesses() {
    let chip = bit_band_test_chip(
        "name: \"m33-test\"\narch: \"arm\"\ncore: \"cortex-m33\"",
        "0x42020400",
        "stm32v2",
    );
    let mut bus = SystemBus::from_config(&chip, &empty_manifest()).unwrap();

    // Go through the `crate::Bus` trait — the CPU's access path, where
    // bit-band translation lives (the inherent methods skip it).
    // BSRR (V2 offset 0x18): set pin 0.
    crate::Bus::write_u32(&mut bus, 0x4202_0418, 0x0000_0001)
        .expect("BSRR word write must reach the GPIO model, not bit-band");
    // ODR (V2 offset 0x14) must show the pin high.
    let odr = crate::Bus::read_u32(&bus, 0x4202_0414)
        .expect("ODR word read must reach the GPIO model, not bit-band");
    assert_eq!(odr & 1, 1, "GPIO BSRR write was shadowed by bit-band alias");
}

/// Cortex-M3 parts (STM32F1) DO have the bit-band feature: word accesses
/// to the 0x4200_0000 alias region must keep translating to single-bit
/// operations on the underlying 0x4000_0000 peripheral registers.
#[test]
fn from_config_m3_bit_band_alias_still_translates() {
    let chip = bit_band_test_chip(
        "name: \"m3-test\"\narch: \"arm\"\ncore: \"cortex-m3\"",
        "0x40011000",
        "stm32f1",
    );
    let mut bus = SystemBus::from_config(&chip, &empty_manifest()).unwrap();

    // Alias word for GPIOC_ODR (0x4001100C) bit 0:
    // 0x42000000 + (0x1100C * 32) + (0 * 4) = 0x42220180.
    // Trait path (`crate::Bus`) — the CPU's access path with bit-band.
    crate::Bus::write_u32(&mut bus, 0x4222_0180, 1)
        .expect("bit-band alias write must translate on M3");
    let odr = crate::Bus::read_u32(&bus, 0x4001_100C).unwrap();
    assert_eq!(odr & 1, 1, "bit-band alias write must set ODR bit 0");
    assert_eq!(
        crate::Bus::read_u32(&bus, 0x4222_0180).unwrap(),
        1,
        "bit-band alias read must return the physical bit"
    );
}

/// Bit-band gating matrix: only M3/M4 cores have the feature. Absent
/// core info on an Arm chip preserves the historical default (enabled)
/// for configs that predate the `core` field.
#[test]
fn from_config_bit_band_gated_on_core() {
    let manifest = empty_manifest();
    let cases: &[(&str, bool)] = &[
        ("core: \"cortex-m3\"", true),
        ("core: \"cortex-m4\"", true),
        ("core: \"cortex-m0+\"", false),
        ("core: \"cortex-m7\"", false),
        ("core: \"cortex-m23\"", false),
        ("core: \"cortex-m33\"", false),
        ("", true), // absent core on Arm: historical default
    ];
    for (core_line, expected) in cases {
        let header = format!("name: \"gate-test\"\narch: \"arm\"\n{core_line}");
        let chip = bit_band_test_chip(&header, "0x40011000", "stm32f1");
        let bus = SystemBus::from_config(&chip, &manifest).unwrap();
        assert_eq!(
            bus.bit_band_enabled, *expected,
            "bit_band_enabled mismatch for chip header {header:?}"
        );
    }
}

fn chip_with_i2c_and_uart() -> labwired_config::ChipDescriptor {
    use labwired_config::{Arch, MemoryRange, PeripheralConfig};
    use std::collections::HashMap;

    labwired_config::ChipDescriptor {
        schema_version: "1.0".to_string(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        coprocessors: Vec::new(),
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        ns_alias_offset: None,
        memory_regions: Vec::new(),
        name: "stm32f103-test".to_string(),
        cpu_hz: 0,
        arch: Arch::Arm,
        core: None,
        flash: MemoryRange {
            base: 0x0800_0000,
            size: 64000,
            cpu_writes: labwired_config::CpuWritePolicy::Allow,
        },
        ram: MemoryRange {
            base: 0x2000_0000,
            size: 20000,
            cpu_writes: labwired_config::CpuWritePolicy::Allow,
        },
        peripherals: vec![
            PeripheralConfig {
                id: "i2c1".to_string(),
                r#type: "i2c".to_string(),
                base_address: 0x4000_5400,
                size: Some("1KB".to_string()),
                irq: Some(31),
                irq_controller: None,
                clock: None,
                config: HashMap::new(),
            },
            PeripheralConfig {
                id: "uart1".to_string(),
                r#type: "uart".to_string(),
                base_address: 0x4000_3800,
                size: Some("1KB".to_string()),
                irq: Some(37),
                irq_controller: None,
                clock: None,
                config: HashMap::new(),
            },
        ],
        pins: Default::default(),
        analog_pins: Default::default(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: None,
        supply_monitor: None,
        include: None,
    }
}

fn manifest_with_external_device(
    r#type: &str,
    connection: &str,
    config: std::collections::HashMap<String, serde_yaml::Value>,
) -> labwired_config::SystemManifest {
    labwired_config::SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        walk_deleted: Some(false),
        schema_version: "1.0".to_string(),
        name: "adxl345-test".to_string(),
        chip: "../chips/stm32f103.yaml".to_string(),
        cpu_hz: None,
        memory_overrides: std::collections::HashMap::new(),
        external_devices: vec![labwired_config::ExternalDevice {
            id: "sensor1".to_string(),
            r#type: r#type.to_string(),
            connection: connection.to_string(),
            channel: None,
            route: Default::default(),
            config,
        }],
        board_io: Vec::new(),
        debug_uart: None,
        wifi_ap: None,
        peripherals: Vec::new(),
    }
}

fn assert_external_device_error_contains_context(
    err: anyhow::Error,
    ext_type: &str,
    connection: &str,
) {
    let message = err.to_string();
    assert!(
        message.contains("sensor1"),
        "error missing external device id: {message}"
    );
    assert!(
        message.contains(ext_type),
        "error missing external device type: {message}"
    );
    assert!(
        message.contains(connection),
        "error missing external device connection: {message}"
    );
}

fn expect_from_config_error(
    chip: &labwired_config::ChipDescriptor,
    manifest: &labwired_config::SystemManifest,
) -> anyhow::Error {
    match SystemBus::from_config(chip, manifest) {
        Ok(_) => panic!("expected SystemBus::from_config to reject manifest"),
        Err(err) => err,
    }
}

#[test]
fn test_from_config_errors_for_missing_external_device_connection() {
    let chip = chip_with_i2c_and_uart();
    let manifest =
        manifest_with_external_device("adxl345", "missing-i2c", std::collections::HashMap::new());

    let err = expect_from_config_error(&chip, &manifest);

    assert_external_device_error_contains_context(err, "adxl345", "missing-i2c");
}

#[test]
fn test_from_config_errors_for_external_device_on_non_i2c_connection() {
    let chip = chip_with_i2c_and_uart();
    let manifest =
        manifest_with_external_device("adxl345", "uart1", std::collections::HashMap::new());

    let err = expect_from_config_error(&chip, &manifest);

    assert_external_device_error_contains_context(err, "adxl345", "uart1");
}

#[test]
fn test_from_config_errors_on_unsupported_external_device_type() {
    let chip = chip_with_i2c_and_uart();
    let mut config = std::collections::HashMap::new();
    config.insert(
        "i2c_address".to_string(),
        serde_yaml::Value::Number(0x48.into()),
    );
    // Use a clearly-fictional device type — tmp102/adxl345/etc. are all
    // real components now, so we need something the factory will refuse.
    let manifest = manifest_with_external_device("definitely_not_a_device", "i2c1", config);

    // An unattachable declaration is a hard error (same policy as the Xtensa
    // path): a green run with a silently missing device proves nothing.
    let err = expect_from_config_error(&chip, &manifest);
    let msg = format!("{err:#}");
    assert!(
        msg.contains("definitely_not_a_device"),
        "error must name the offending type, got: {msg}"
    );
}

#[test]
fn test_from_config_errors_for_invalid_external_device_i2c_address() {
    for value in [
        serde_yaml::Value::String("0x53".to_string()),
        serde_yaml::Value::Number(0x80.into()),
    ] {
        let chip = chip_with_i2c_and_uart();
        let mut config = std::collections::HashMap::new();
        config.insert("i2c_address".to_string(), value);
        let manifest = manifest_with_external_device("adxl345", "i2c1", config);

        let err = expect_from_config_error(&chip, &manifest);

        assert_external_device_error_contains_context(err, "adxl345", "i2c1");
    }
}

#[test]
fn test_system_bus_memory_observer() {
    use std::sync::Arc;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct MockObserver {
        writes: Arc<Mutex<Vec<(u64, u8, u8)>>>,
    }

    impl crate::SimulationObserver for MockObserver {
        fn on_step_end(&self, _cycles: u32, _registers: &[u32]) {}
        fn on_memory_write(&self, addr: u64, old: u8, new: u8) {
            self.writes.lock().unwrap().push((addr, old, new));
        }
    }

    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SystemBus::new();
    bus.add_observer(Arc::new(MockObserver {
        writes: writes.clone(),
    }));

    // Write to RAM (e.g., 0x20000000)
    bus.write_u8(0x20000000, 0xAA).unwrap();
    {
        let w = writes.lock().unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0], (0x20000000, 0, 0xAA));
    }

    // Write to Peripheral (e.g., UART at 0x4000C000)
    bus.write_u8(0x4000C000, 0xBB).unwrap();
    {
        let w = writes.lock().unwrap();
        assert_eq!(w.len(), 2);
        assert_eq!(w[1], (0x4000C000, 0xC0, 0xBB));
    }
}

#[test]
fn test_wide_ram_store_observation_is_explicit_and_exact() {
    use std::sync::{Arc, Mutex};
    #[derive(Debug)]
    struct Observer(Arc<Mutex<Vec<(u64, u8, u8)>>>);
    impl crate::SimulationObserver for Observer {
        fn on_step_end(&self, _: u32, _: &[u32]) {}
        fn on_memory_write(&self, addr: u64, old: u8, new: u8) {
            self.0.lock().unwrap().push((addr, old, new));
        }
    }
    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SystemBus::new();
    bus.add_observer(Arc::new(Observer(writes.clone())));
    let addr = bus.ram.base_addr;
    assert!(!bus.config.observe_wide_ram_stores);
    bus.write_u16(addr, 0x2211).unwrap();
    bus.write_u32(addr + 4, 0x44332211).unwrap();
    assert!(writes.lock().unwrap().is_empty());
    bus.config.observe_wide_ram_stores = true;
    bus.write_u16(addr, 0xbbaa).unwrap();
    bus.write_u32(addr + 4, 0x88776655).unwrap();
    assert_eq!(
        *writes.lock().unwrap(),
        vec![
            (addr, 0x11, 0xaa),
            (addr + 1, 0x22, 0xbb),
            (addr + 4, 0x11, 0x55),
            (addr + 5, 0x22, 0x66),
            (addr + 6, 0x33, 0x77),
            (addr + 7, 0x44, 0x88),
        ]
    );
    assert_eq!(bus.ram.read_u16(addr), Some(0xbbaa));
    assert_eq!(bus.ram.read_u32(addr + 4), Some(0x88776655));
    writes.lock().unwrap().clear();
    // Same-valued stores are committed stores too.
    bus.write_u16(addr, 0xbbaa).unwrap();
    bus.write_u32(addr + 4, 0x88776655).unwrap();
    assert_eq!(writes.lock().unwrap().len(), 6);
    assert!(writes
        .lock()
        .unwrap()
        .iter()
        .all(|(_, old, new)| old == new));
    writes.lock().unwrap().clear();
    let last = addr + bus.ram.data.len() as u64 - 1;
    assert!(bus.write_u16(last, 0xffff).is_err());
    assert!(bus.write_u32(last, 0xffffffff).is_err());
    // Existing byte fallback commits the in-range byte before the next byte
    // faults. Report those real byte writes, never a fabricated wide commit.
    assert_eq!(
        *writes.lock().unwrap(),
        vec![(last, 0, 0xff), (last, 0xff, 0xff)]
    );
    writes.lock().unwrap().clear();
    // Flash keeps its existing behavior even with RAM tracing enabled.
    bus.write_u16(bus.flash.base_addr, 0x1234).unwrap();
    bus.write_u32(bus.flash.base_addr + 4, 0x56789abc).unwrap();
    assert!(writes.lock().unwrap().is_empty());
    bus.config.observe_wide_ram_stores = false;
    bus.write_u16(addr, 0).unwrap();
    bus.write_u32(addr + 4, 0).unwrap();
    assert!(writes.lock().unwrap().is_empty());
}

#[test]
fn test_flash_boot_alias_read_and_write() {
    let mut bus = SystemBus {
        lab_nrf_air: None,
        flash: LinearMemory::new_erased(256, 0x0800_0000),
        memory_policy: crate::bus::memory_policy::MemoryPolicyState::default(),
        memory_policy_bypass: false,
        debug_watches: Vec::new(),
        debug_watch_hit: Cell::new(None),
        debug_watch_host_bypass: std::cell::Cell::new(false),
        ram: LinearMemory::new(256, 0x2000_0000),
        extra_mem: Vec::new(),
        peripherals: Vec::new(),
        debug_schemas: std::collections::BTreeMap::new(),
        external_device_decls: Vec::new(),
        semihost: SemihostState::new(),
        nvic: None,
        observers: Vec::new(),
        config: crate::SimulationConfig::default(),
        cpu_hz: 0,
        riscv_profile: crate::cpu::RiscVCoreProfile::Esp32C3,
        riscv_clint: None,
        riscv_plic: None,
        riscv_pfic: false,
        c6_flash_size: None,
        native_code_identity: crate::bus::construct::next_native_code_identity(),
        bit_band_enabled: true,
        armv6m: false,
        armv8m_baseline: false,
        pending_cpu_irqs: [0; 2],
        esp32s3_irq_audit: None,
        dport_idx: None,
        esp32c3_io_mux_idx: None,
        esp32c3_gpio_idx: None,
        rp2040_io_bank0_idx: None,
        rp2040_sio_idx: None,
        pad_control_links: Vec::new(),
        rtc_io_link: None,
        pad_claim_links: Default::default(),
        pin_port_ids: Vec::new(),
        shared_pads: Default::default(),
        rcc_idx: None,
        clock_gating_bypass: false,
        fault_unclocked: std::collections::HashMap::new(),
        flash_thunks: std::collections::HashMap::new(),
        peripheral_ranges: Vec::new(),
        legacy_tick_indices: Vec::new(),
        bus_tick_indices: Vec::new(),
        scheduler_driver_indices: Vec::new(),
        irq_input_receiver_indices: Vec::new(),
        exti_line_driver_indices: Vec::new(),
        matrix_source_scratch: Vec::new(),
        peripheral_hint: Cell::new(None),
        last_route: Cell::new(None),
        prev_route: Cell::new(None),
        last_gap: Cell::new(None),
        extra_mem_gap: Cell::new(None),
        last_gpio_in: None,
        gpio_port_idx: None,
        current_cycle: 0,
        cycle_clock: crate::CycleClock::default(),
        pending_schedule: Vec::new(),
        parked_level_events: Vec::new(),
        freerunning_timer_poll_mmio: std::cell::Cell::new(0),
        timer_poll_carry: std::cell::Cell::new(0),
        timer_poll_sites: std::cell::Cell::new([None; 8]),
        side_effecting_mmio: std::cell::Cell::new(0),
        batch_stop: Default::default(),
        memory_reads: std::cell::Cell::new(0),
        memory_writes: std::cell::Cell::new(0),
        peripheral_accesses: std::cell::Cell::new(0),
        poll_streak: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
        legacy_walk_disabled: false,
        legacy_walk_pinned_on: false,
        max_peripheral_tick_interval: None,
        legacy_tick_candidate_mask: Vec::new(),
        legacy_tick_peer_write_indices: Vec::new(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        rp2350_dcp: None,
        rp2350_gpioc: false,
        ns_alias_offset: None,
        mem_aliases: Vec::new(),
        resident_tick_interval_override: None,
        gpio_devices: Vec::new(),
        gpio_devices_borrowed: false,
        physical_pad_watchers_dirty: false,
        device_pin_pads: Vec::new(),
        device_output_observers: Vec::new(),
        device_open_drain_nets: Default::default(),
        observed: Vec::new(),
        motors: Vec::new(),
        live_numeric: None,
        ina219_senses: Vec::new(),
        motor_cycle_anchor: 0,
        servo_sample_due: u64::MAX,
        external_mechanical_frontier: None,
        external_mechanical_inputs: Vec::new(),
        analog_inputs: Vec::new(),
        analog_muxes: Vec::new(),
        spi_cs_watches: Vec::new(),
        can_diagnostic_testers: Vec::new(),
        can_uds_testers: Vec::new(),
        can_log_players: Vec::new(),
        can_bridges: Vec::new(),
        irq_fabric: InterruptFabric::default(),
        esp32c3_sensitive_idx: None,
        esp32c3_pms: None,
        pms_write_bypass: false,
        esp32c3_pms_armed: false,
        flash_models_ops: false,
        gpio_edge_observers: false,
        timer_capture_wired: false,
        wire_inputs_live: false,
        pad_watch_live: false,
        resident_scheduling_disabled: false,
        flash_error_flags_idx: None,
        u5_program_gate_idx: None,
        nrf52_nvmc_idx: None,
        flash_store_owner_idx: None,
        samd51_nvmctrl_idx: None,
        bus_trace: bus_trace::new_log(),
        logic_tap: crate::logic_capture::LogicTap::new(),
        pin_map: std::collections::HashMap::new(),
        analog_pin_map: std::collections::HashMap::new(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: crate::reset_input::ResetInputState::default(),
        supply: crate::power::SupplySupervisor::default(),
        supply_domains: Default::default(),
    };

    bus.flash.write_u8(0x0800_0000, 0x12);
    bus.flash.write_u8(0x0800_0001, 0x34);

    // Read through aliased 0x0000_0000 boot window.
    assert_eq!(bus.read_u8(0x0000_0000).unwrap(), 0x12);
    assert_eq!(bus.read_u8(0x0000_0001).unwrap(), 0x34);

    // Write through alias and verify backing flash changed.
    bus.write_u8(0x0000_0001, 0xAB).unwrap();
    assert_eq!(bus.flash.read_u8(0x0800_0001), Some(0xAB));
}

/// Build a bus with a 1 KiB flash region (erased to 0xFF, like real silicon
/// after erase) and an H5 FLASH register peripheral at 0x4002_2000, with the
/// opt-in program-error gate set to `gate`.
fn h5_flash_bus(gate: bool) -> SystemBus {
    let mut flash = LinearMemory::new_erased(0x400, 0x0800_0000);
    // Erased state is all-ones; the gate's not-erased check keys off this.
    flash.data.iter_mut().for_each(|b| *b = 0xFF);
    let mut bus = SystemBus {
        lab_nrf_air: None,
        flash,
        memory_policy: crate::bus::memory_policy::MemoryPolicyState::default(),
        memory_policy_bypass: false,
        debug_watches: Vec::new(),
        debug_watch_hit: Cell::new(None),
        debug_watch_host_bypass: std::cell::Cell::new(false),
        ram: LinearMemory::new(256, 0x2000_0000),
        extra_mem: Vec::new(),
        peripherals: vec![PeripheralEntry {
            name: "flash".to_string(),
            base: 0x4002_2000,
            size: 0x400,
            irq: None,
            dev: Box::new(
                crate::peripherals::flash::Flash::new_with_layout(
                    crate::peripherals::flash::FlashRegisterLayout::Stm32H5,
                )
                .with_error_flags(gate),
            ),
            ticks_remaining: 0,
            clock_gate: None,
        }],
        debug_schemas: std::collections::BTreeMap::new(),
        external_device_decls: Vec::new(),
        semihost: SemihostState::new(),
        nvic: None,
        observers: Vec::new(),
        config: crate::SimulationConfig::default(),
        cpu_hz: 0,
        riscv_profile: crate::cpu::RiscVCoreProfile::Esp32C3,
        riscv_clint: None,
        riscv_plic: None,
        riscv_pfic: false,
        c6_flash_size: None,
        native_code_identity: crate::bus::construct::next_native_code_identity(),
        bit_band_enabled: false,
        armv6m: false,
        armv8m_baseline: false,
        pending_cpu_irqs: [0; 2],
        esp32s3_irq_audit: None,
        dport_idx: None,
        esp32c3_io_mux_idx: None,
        esp32c3_gpio_idx: None,
        rp2040_io_bank0_idx: None,
        rp2040_sio_idx: None,
        pad_control_links: Vec::new(),
        rtc_io_link: None,
        pad_claim_links: Default::default(),
        pin_port_ids: Vec::new(),
        shared_pads: Default::default(),
        rcc_idx: None,
        clock_gating_bypass: false,
        fault_unclocked: std::collections::HashMap::new(),
        flash_thunks: std::collections::HashMap::new(),
        peripheral_ranges: Vec::new(),
        legacy_tick_indices: Vec::new(),
        bus_tick_indices: Vec::new(),
        scheduler_driver_indices: Vec::new(),
        irq_input_receiver_indices: Vec::new(),
        exti_line_driver_indices: Vec::new(),
        matrix_source_scratch: Vec::new(),
        peripheral_hint: Cell::new(None),
        last_route: Cell::new(None),
        prev_route: Cell::new(None),
        last_gap: Cell::new(None),
        extra_mem_gap: Cell::new(None),
        last_gpio_in: None,
        gpio_port_idx: None,
        current_cycle: 0,
        cycle_clock: crate::CycleClock::default(),
        pending_schedule: Vec::new(),
        parked_level_events: Vec::new(),
        freerunning_timer_poll_mmio: std::cell::Cell::new(0),
        timer_poll_carry: std::cell::Cell::new(0),
        timer_poll_sites: std::cell::Cell::new([None; 8]),
        side_effecting_mmio: std::cell::Cell::new(0),
        batch_stop: Default::default(),
        memory_reads: std::cell::Cell::new(0),
        memory_writes: std::cell::Cell::new(0),
        peripheral_accesses: std::cell::Cell::new(0),
        poll_streak: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
        legacy_walk_disabled: false,
        legacy_walk_pinned_on: false,
        max_peripheral_tick_interval: None,
        legacy_tick_candidate_mask: Vec::new(),
        legacy_tick_peer_write_indices: Vec::new(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        rp2350_dcp: None,
        rp2350_gpioc: false,
        ns_alias_offset: None,
        mem_aliases: Vec::new(),
        resident_tick_interval_override: None,
        gpio_devices: Vec::new(),
        gpio_devices_borrowed: false,
        physical_pad_watchers_dirty: false,
        device_pin_pads: Vec::new(),
        device_output_observers: Vec::new(),
        device_open_drain_nets: Default::default(),
        observed: Vec::new(),
        motors: Vec::new(),
        live_numeric: None,
        ina219_senses: Vec::new(),
        motor_cycle_anchor: 0,
        servo_sample_due: u64::MAX,
        external_mechanical_frontier: None,
        external_mechanical_inputs: Vec::new(),
        analog_inputs: Vec::new(),
        analog_muxes: Vec::new(),
        spi_cs_watches: Vec::new(),
        can_diagnostic_testers: Vec::new(),
        can_uds_testers: Vec::new(),
        can_log_players: Vec::new(),
        can_bridges: Vec::new(),
        irq_fabric: InterruptFabric::default(),
        esp32c3_sensitive_idx: None,
        esp32c3_pms: None,
        pms_write_bypass: false,
        esp32c3_pms_armed: false,
        flash_models_ops: false,
        gpio_edge_observers: false,
        timer_capture_wired: false,
        wire_inputs_live: false,
        pad_watch_live: false,
        resident_scheduling_disabled: false,
        flash_error_flags_idx: None,
        u5_program_gate_idx: None,
        nrf52_nvmc_idx: None,
        flash_store_owner_idx: None,
        samd51_nvmctrl_idx: None,
        bus_trace: bus_trace::new_log(),
        logic_tap: crate::logic_capture::LogicTap::new(),
        pin_map: std::collections::HashMap::new(),
        analog_pin_map: std::collections::HashMap::new(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: crate::reset_input::ResetInputState::default(),
        supply: crate::power::SupplySupervisor::default(),
        supply_domains: Default::default(),
    };
    bus.rebuild_peripheral_ranges();
    bus
}

fn read_nssr(bus: &SystemBus) -> u32 {
    use crate::peripherals::flash::h5::NSSR_OFF;
    bus.read_u32(0x4002_2000 + NSSR_OFF).unwrap()
}

/// Enable NSCR.PG on the H5 FLASH peripheral so the write-buffer machine
/// programs (silicon requires PG for a flash-region write to land).
fn h5_set_pg(bus: &mut SystemBus) {
    use crate::peripherals::flash::h5;
    bus.write_u32(0x4002_2000 + h5::NSCR_OFF, h5::NSCR_PG)
        .unwrap();
}

#[test]
fn h5_gate_on_full_quadword_commits_as_and() {
    use crate::peripherals::flash::h5;
    let mut bus = h5_flash_bus(true);
    assert!(bus.flash_error_flags_idx.is_some(), "gate index cached");
    h5_set_pg(&mut bus);
    // Pre-load the quad-word at 0x08000020 with 0xAA in the first lane so the
    // commit must AND with it (flash only flips 1→0). Write the lower 15
    // lanes via the buffer first... but to exercise the AND we re-program a
    // committed quad-word below; here verify a clean commit from erased.
    for i in 0..16u64 {
        bus.write_u8(0x0800_0020 + i, 0x33).unwrap();
    }
    // 0xFF (erased) & 0x33 = 0x33 — full quad-word committed.
    for i in 0..16u64 {
        assert_eq!(bus.flash.read_u8(0x0800_0020 + i), Some(0x33));
    }
    assert_ne!(read_nssr(&bus) & h5::NSSR_EOP, 0, "EOP set on commit");
    assert_eq!(read_nssr(&bus) & h5::NSSR_WBNE, 0, "WBNE clear on commit");
}

#[test]
fn h5_gate_on_partial_quadword_buffers_no_commit() {
    use crate::peripherals::flash::h5;
    let mut bus = h5_flash_bus(true);
    h5_set_pg(&mut bus);
    // Only 4 of 16 bytes: still buffering, flash unchanged, WBNE set.
    for i in 0..4u64 {
        bus.write_u8(0x0800_0020 + i, 0x55).unwrap();
        assert_eq!(bus.flash.read_u8(0x0800_0020 + i), Some(0xFF), "not yet");
    }
    assert_ne!(read_nssr(&bus) & h5::NSSR_WBNE, 0, "WBNE set");
    assert_eq!(read_nssr(&bus) & h5::NSSR_EOP, 0, "no EOP");
}

#[test]
fn h5_gate_on_reprogram_committed_quadword_ands_no_pgserr() {
    use crate::peripherals::flash::h5;
    let mut bus = h5_flash_bus(true);
    h5_set_pg(&mut bus);
    // First program: 0xFF & 0xF0 = 0xF0.
    for i in 0..16u64 {
        bus.write_u8(0x0800_0040 + i, 0xF0).unwrap();
    }
    assert_eq!(bus.flash.read_u8(0x0800_0040), Some(0xF0));
    // Clear EOP via NSCCR, then re-program the SAME (now-not-erased) word.
    bus.write_u32(0x4002_2000 + h5::NSCCR_OFF, h5::NSSR_EOP)
        .unwrap();
    for i in 0..16u64 {
        bus.write_u8(0x0800_0040 + i, 0x0F).unwrap();
    }
    // Re-program ALLOWED, result is the AND: 0xF0 & 0x0F = 0x00. No PGSERR.
    assert_eq!(bus.flash.read_u8(0x0800_0040), Some(0x00), "AND of old&new");
    assert_eq!(read_nssr(&bus) & h5::NSSR_PGSERR, 0, "no PGSERR over-write");
    assert_ne!(read_nssr(&bus) & h5::NSSR_EOP, 0, "EOP set (success)");
}

#[test]
fn h5_gate_on_misaligned_run_sets_incerr_alone_no_commit() {
    use crate::peripherals::flash::h5;
    let mut bus = h5_flash_bus(true);
    h5_set_pg(&mut bus);
    // Start at base+4 (quad-word 0x20), then jump into the next quad-word
    // (0x30) before completing — an inconsistent program run.
    bus.write_u8(0x0800_0024, 0x11).unwrap();
    assert_ne!(read_nssr(&bus) & h5::NSSR_WBNE, 0, "WBNE while partial");
    bus.write_u8(0x0800_0030, 0x22).unwrap();
    // INCERR alone, nothing committed (both targets stay erased).
    assert_eq!(bus.flash.read_u8(0x0800_0024), Some(0xFF), "no commit");
    assert_eq!(bus.flash.read_u8(0x0800_0030), Some(0xFF), "no commit");
    let nssr = read_nssr(&bus);
    assert_ne!(nssr & h5::NSSR_INCERR, 0, "INCERR set");
    assert_eq!(nssr & h5::NSSR_PGSERR, 0, "INCERR alone (no PGSERR)");
}

#[test]
fn h5_gate_off_commits_every_program_with_no_flag() {
    use crate::peripherals::flash::h5;
    let mut bus = h5_flash_bus(false);
    assert!(bus.flash_error_flags_idx.is_none(), "gate off ⇒ no index");
    // No buffering, no flags: every byte commits straight through, even
    // misaligned and over-not-erased (old byte-identical behaviour).
    bus.write_u8(0x0800_0003, 0x42).unwrap();
    assert_eq!(bus.flash.read_u8(0x0800_0003), Some(0x42));
    bus.write_u8(0x0800_0003, 0x99).unwrap();
    assert_eq!(bus.flash.read_u8(0x0800_0003), Some(0x99));
    assert_eq!(read_nssr(&bus) & h5::NSSR_W1C_MASK, 0, "no flag ever");
    assert_eq!(read_nssr(&bus) & h5::NSSR_WBNE, 0, "no WBNE ever");
}

// ── H5 read-while-write fidelity gate (opt-in, default off) ─────────────

use crate::Cpu as _RwwCpuTrait;

/// Minimal CPU stub with a settable PC for the RWW Machine-level tests.
/// `step` is a no-op (the tests drive `apply_pending_flash_op` directly via
/// a manually recorded erase, so the CPU never needs to execute).
#[derive(Default)]
struct PcCpu {
    pc: u32,
}

impl crate::Cpu for PcCpu {
    fn reset(&mut self, _bus: &mut dyn crate::Bus) -> crate::SimResult<()> {
        Ok(())
    }
    fn step(
        &mut self,
        _bus: &mut dyn crate::Bus,
        _observers: &[std::sync::Arc<dyn crate::SimulationObserver>],
        _config: &crate::SimulationConfig,
    ) -> crate::SimResult<()> {
        Ok(())
    }
    fn set_pc(&mut self, val: u32) {
        self.pc = val;
    }
    fn get_pc(&self) -> u32 {
        self.pc
    }
    fn set_sp(&mut self, _val: u32) {}
    fn set_exception_pending(&mut self, _n: u32) {}
    fn get_register(&self, _id: u8) -> u32 {
        0
    }
    fn set_register(&mut self, _id: u8, _val: u32) {}
    fn snapshot(&self) -> crate::snapshot::CpuSnapshot {
        crate::snapshot::CpuSnapshot::Arm(crate::snapshot::ArmCpuSnapshot {
            registers: vec![0; 16],
            pc: self.pc,
            xpsr: 0,
            primask: false,
            pending_exceptions: 0,
            pending_exceptions_hi: Vec::new(),
            vtor: 0,
            waiting_for_event: false,
            event_register: false,
        })
    }
    fn apply_snapshot(&mut self, _snapshot: &crate::snapshot::CpuSnapshot) {}
    fn get_register_names(&self) -> Vec<String> {
        vec![]
    }
    fn index_of_register(&self, _name: &str) -> Option<u8> {
        None
    }
}

/// Build a bus with a 2 MiB flash region (two 1 MiB banks, as on the H563)
/// and an H5 FLASH register peripheral, with the opt-in read-while-write gate
/// set to `gate`. The flash is unlocked so a NSCR.SER|STRT write records an
/// erase op straight away.
fn h5_rww_bus(gate: bool) -> SystemBus {
    use crate::peripherals::flash::h5;
    let mut flash = LinearMemory::new_erased((2 * h5::BANK_SIZE) as usize, h5::FLASH_BASE);
    flash.data.iter_mut().for_each(|b| *b = 0xFF);
    let mut bus = SystemBus {
        lab_nrf_air: None,
        flash,
        memory_policy: crate::bus::memory_policy::MemoryPolicyState::default(),
        memory_policy_bypass: false,
        debug_watches: Vec::new(),
        debug_watch_hit: Cell::new(None),
        debug_watch_host_bypass: std::cell::Cell::new(false),
        ram: LinearMemory::new(0x1000, 0x2000_0000),
        extra_mem: Vec::new(),
        peripherals: vec![PeripheralEntry {
            name: "flash".to_string(),
            base: 0x4002_2000,
            size: 0x400,
            irq: None,
            dev: Box::new(
                crate::peripherals::flash::Flash::new_with_layout(
                    crate::peripherals::flash::FlashRegisterLayout::Stm32H5,
                )
                .with_read_while_write(gate),
            ),
            ticks_remaining: 0,
            clock_gate: None,
        }],
        debug_schemas: std::collections::BTreeMap::new(),
        external_device_decls: Vec::new(),
        semihost: SemihostState::new(),
        nvic: None,
        observers: Vec::new(),
        config: crate::SimulationConfig::default(),
        cpu_hz: 0,
        riscv_profile: crate::cpu::RiscVCoreProfile::Esp32C3,
        riscv_clint: None,
        riscv_plic: None,
        riscv_pfic: false,
        c6_flash_size: None,
        native_code_identity: crate::bus::construct::next_native_code_identity(),
        bit_band_enabled: false,
        armv6m: false,
        armv8m_baseline: false,
        pending_cpu_irqs: [0; 2],
        esp32s3_irq_audit: None,
        dport_idx: None,
        esp32c3_io_mux_idx: None,
        esp32c3_gpio_idx: None,
        rp2040_io_bank0_idx: None,
        rp2040_sio_idx: None,
        pad_control_links: Vec::new(),
        rtc_io_link: None,
        pad_claim_links: Default::default(),
        pin_port_ids: Vec::new(),
        shared_pads: Default::default(),
        rcc_idx: None,
        clock_gating_bypass: false,
        fault_unclocked: std::collections::HashMap::new(),
        flash_thunks: std::collections::HashMap::new(),
        peripheral_ranges: Vec::new(),
        legacy_tick_indices: Vec::new(),
        bus_tick_indices: Vec::new(),
        scheduler_driver_indices: Vec::new(),
        irq_input_receiver_indices: Vec::new(),
        exti_line_driver_indices: Vec::new(),
        matrix_source_scratch: Vec::new(),
        peripheral_hint: Cell::new(None),
        last_route: Cell::new(None),
        prev_route: Cell::new(None),
        last_gap: Cell::new(None),
        extra_mem_gap: Cell::new(None),
        last_gpio_in: None,
        gpio_port_idx: None,
        current_cycle: 0,
        cycle_clock: crate::CycleClock::default(),
        pending_schedule: Vec::new(),
        parked_level_events: Vec::new(),
        freerunning_timer_poll_mmio: std::cell::Cell::new(0),
        timer_poll_carry: std::cell::Cell::new(0),
        timer_poll_sites: std::cell::Cell::new([None; 8]),
        side_effecting_mmio: std::cell::Cell::new(0),
        batch_stop: Default::default(),
        memory_reads: std::cell::Cell::new(0),
        memory_writes: std::cell::Cell::new(0),
        peripheral_accesses: std::cell::Cell::new(0),
        poll_streak: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
        legacy_walk_disabled: false,
        legacy_walk_pinned_on: false,
        max_peripheral_tick_interval: None,
        legacy_tick_candidate_mask: Vec::new(),
        legacy_tick_peer_write_indices: Vec::new(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        rp2350_dcp: None,
        rp2350_gpioc: false,
        ns_alias_offset: None,
        mem_aliases: Vec::new(),
        resident_tick_interval_override: None,
        gpio_devices: Vec::new(),
        gpio_devices_borrowed: false,
        physical_pad_watchers_dirty: false,
        device_pin_pads: Vec::new(),
        device_output_observers: Vec::new(),
        device_open_drain_nets: Default::default(),
        observed: Vec::new(),
        motors: Vec::new(),
        live_numeric: None,
        ina219_senses: Vec::new(),
        motor_cycle_anchor: 0,
        servo_sample_due: u64::MAX,
        external_mechanical_frontier: None,
        external_mechanical_inputs: Vec::new(),
        analog_inputs: Vec::new(),
        analog_muxes: Vec::new(),
        spi_cs_watches: Vec::new(),
        can_diagnostic_testers: Vec::new(),
        can_uds_testers: Vec::new(),
        can_log_players: Vec::new(),
        can_bridges: Vec::new(),
        irq_fabric: InterruptFabric::default(),
        esp32c3_sensitive_idx: None,
        esp32c3_pms: None,
        pms_write_bypass: false,
        esp32c3_pms_armed: false,
        flash_models_ops: false,
        gpio_edge_observers: false,
        timer_capture_wired: false,
        wire_inputs_live: false,
        pad_watch_live: false,
        resident_scheduling_disabled: false,
        flash_error_flags_idx: None,
        u5_program_gate_idx: None,
        nrf52_nvmc_idx: None,
        flash_store_owner_idx: None,
        samd51_nvmctrl_idx: None,
        bus_trace: bus_trace::new_log(),
        logic_tap: crate::logic_capture::LogicTap::new(),
        pin_map: std::collections::HashMap::new(),
        analog_pin_map: std::collections::HashMap::new(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: crate::reset_input::ResetInputState::default(),
        supply: crate::power::SupplySupervisor::default(),
        supply_domains: Default::default(),
    };
    bus.rebuild_peripheral_ranges();
    bus
}

/// Unlock NSKEYR then record a sector erase of `bank` (BKSEL logical) on the
/// bus, so a subsequent `apply_pending_flash_op` drains it.
fn h5_record_erase(bus: &mut SystemBus, bank: u8, sector: u32) {
    use crate::peripherals::flash::h5;
    bus.write_u32(0x4002_2000 + h5::NSKEYR_OFF, 0x4567_0123)
        .unwrap();
    bus.write_u32(0x4002_2000 + h5::NSKEYR_OFF, 0xCDEF_89AB)
        .unwrap();
    let mut nscr = h5::NSCR_SER | (sector << h5::NSCR_SNB_SHIFT) | h5::NSCR_STRT;
    if bank == 1 {
        nscr |= h5::NSCR_BKSEL;
    }
    bus.write_u32(0x4002_2000 + h5::NSCR_OFF, nscr).unwrap();
}

#[test]
fn rww_gate_on_same_bank_erase_faults() {
    use crate::peripherals::flash::h5;
    let mut cpu = PcCpu::default();
    // PC executing from bank 1 (boot view at 0x08000000), sector 11.
    cpu.set_pc(0x0801_6000);
    let mut bus = h5_rww_bus(true);
    h5_record_erase(&mut bus, 0, 11); // erase bank 1 (BKSEL=0), sector 11
    let mut machine = crate::Machine::new(cpu, bus);
    let err = machine
        .apply_pending_flash_op()
        .expect_err("same-bank erase under the RWW gate must fault");
    match err {
        crate::SimulationError::Other(msg) => {
            assert!(msg.contains("RWW"), "reason names the RWW violation: {msg}");
            assert!(
                msg.contains("SRAM"),
                "reason tells firmware to use SRAM: {msg}"
            );
        }
        other => panic!("expected SimulationError::Other, got {other:?}"),
    }
    // Faulted before the fill: the erased sector is NOT cleared to 0xFF by us
    // (it was already 0xFF), but more importantly the op did not silently
    // "succeed" — the error propagated.
    let _ = h5::BANK_SIZE;
}

#[test]
fn rww_gate_on_other_bank_erase_proceeds() {
    use crate::peripherals::flash::h5;
    let mut cpu = PcCpu::default();
    // PC in bank 1; erase targets bank 2 — the normal cross-bank OTA case.
    cpu.set_pc(0x0801_6000);
    let mut bus = h5_rww_bus(true);
    // Dirty the bank-2 boot-state sector so we can see the erase land.
    let off = h5::BANK_SIZE + 11 * h5::SECTOR_SIZE;
    bus.flash.write_u8(h5::FLASH_BASE + off, 0x00);
    h5_record_erase(&mut bus, 1, 11); // erase bank 2 (BKSEL=1)
    let mut machine = crate::Machine::new(cpu, bus);
    machine
        .apply_pending_flash_op()
        .expect("cross-bank erase must proceed");
    assert_eq!(
        machine.bus.flash.read_u8(h5::FLASH_BASE + off),
        Some(0xFF),
        "bank-2 sector erased to 0xFF"
    );
}

#[test]
fn rww_gate_on_pc_in_sram_never_faults() {
    // The intended production layout: the flash routine runs from SRAM, so
    // PC is not in any flash bank — even a same-(logical-)bank erase is fine.
    use crate::peripherals::flash::h5;
    let mut cpu = PcCpu::default();
    cpu.set_pc(0x2000_0100); // SRAM
    let mut bus = h5_rww_bus(true);
    h5_record_erase(&mut bus, 0, 11);
    let mut machine = crate::Machine::new(cpu, bus);
    machine
        .apply_pending_flash_op()
        .expect("erase from a SRAM-resident routine must proceed");
    let _ = h5::FLASH_BASE;
}

#[test]
fn rww_gate_on_respects_swap_bank_mapping() {
    // After a SWAP_BANK, the physical second bank answers at 0x08000000.
    // PC at 0x08000000 is then in physical bank 2; an erase that lands in
    // that physical bank (BKSEL=0, which now maps to physical bank 2) must
    // fault, while BKSEL=1 (physical bank 1, the inactive one) proceeds.
    use crate::peripherals::flash::h5;

    // Same-physical-bank under swap → fault.
    {
        let mut cpu = PcCpu::default();
        cpu.set_pc(0x0800_4000); // bank presented at 0x08000000
        let mut bus = h5_rww_bus(true);
        // Toggle the FLASH's swap state directly to model an applied swap.
        let idx = bus.find_peripheral_index_by_name("flash").unwrap();
        bus.peripherals[idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::peripherals::flash::Flash>())
            .unwrap()
            .mark_swapped();
        h5_record_erase(&mut bus, 0, 2); // BKSEL=0 → physical bank 2 under swap
        let mut machine = crate::Machine::new(cpu, bus);
        let err = machine
            .apply_pending_flash_op()
            .expect_err("swapped: BKSEL=0 erase hits PC's physical bank");
        assert!(matches!(err, crate::SimulationError::Other(_)));
    }

    // Cross-physical-bank under swap → proceeds.
    {
        let mut cpu = PcCpu::default();
        cpu.set_pc(0x0800_4000);
        let mut bus = h5_rww_bus(true);
        let idx = bus.find_peripheral_index_by_name("flash").unwrap();
        bus.peripherals[idx]
            .dev
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<crate::peripherals::flash::Flash>())
            .unwrap()
            .mark_swapped();
        // BKSEL=1 → physical bank 1, which sits at buffer offset 0..1 MiB?
        // No: under swap, logical bank 1 maps to physical bank 0, the bank
        // NOT presented at 0x08000000 — the cross-bank case.
        let off = h5::BANK_SIZE + 2 * h5::SECTOR_SIZE;
        bus.flash.write_u8(h5::FLASH_BASE + off, 0x00);
        h5_record_erase(&mut bus, 1, 2);
        let mut machine = crate::Machine::new(cpu, bus);
        machine
            .apply_pending_flash_op()
            .expect("swapped: cross-physical-bank erase proceeds");
    }
}

#[test]
fn rww_gate_off_same_bank_erase_succeeds_silently() {
    // Default behaviour (gate off): a same-bank erase succeeds, byte-
    // identical to before this gate existed.
    use crate::peripherals::flash::h5;
    let mut cpu = PcCpu::default();
    cpu.set_pc(0x0801_6000);
    let mut bus = h5_rww_bus(false);
    let off = 11 * h5::SECTOR_SIZE;
    bus.flash.write_u8(h5::FLASH_BASE + off, 0x00);
    h5_record_erase(&mut bus, 0, 11);
    let mut machine = crate::Machine::new(cpu, bus);
    machine
        .apply_pending_flash_op()
        .expect("gate off: same-bank erase succeeds");
    assert_eq!(
        machine.bus.flash.read_u8(h5::FLASH_BASE + off),
        Some(0xFF),
        "gate off: sector erased to 0xFF as before"
    );
}

#[test]
fn test_peripheral_range_index_lookup() {
    let mut bus = SystemBus {
        lab_nrf_air: None,
        flash: LinearMemory::new_erased(256, 0x0800_0000),
        memory_policy: crate::bus::memory_policy::MemoryPolicyState::default(),
        memory_policy_bypass: false,
        debug_watches: Vec::new(),
        debug_watch_hit: Cell::new(None),
        debug_watch_host_bypass: std::cell::Cell::new(false),
        ram: LinearMemory::new(256, 0x2000_0000),
        extra_mem: Vec::new(),
        peripherals: vec![
            PeripheralEntry {
                name: "high".to_string(),
                base: 0x5000_0000,
                size: 0x1000,
                irq: None,
                dev: Box::new(crate::peripherals::uart::Uart::new()),
                ticks_remaining: 0,
                clock_gate: None,
            },
            PeripheralEntry {
                name: "low".to_string(),
                base: 0x4000_0000,
                size: 0x1000,
                irq: None,
                dev: Box::new(crate::peripherals::uart::Uart::new()),
                ticks_remaining: 0,
                clock_gate: None,
            },
        ],
        debug_schemas: std::collections::BTreeMap::new(),
        external_device_decls: Vec::new(),
        semihost: SemihostState::new(),
        nvic: None,
        observers: Vec::new(),
        config: crate::SimulationConfig::default(),
        cpu_hz: 0,
        riscv_profile: crate::cpu::RiscVCoreProfile::Esp32C3,
        riscv_clint: None,
        riscv_plic: None,
        riscv_pfic: false,
        c6_flash_size: None,
        native_code_identity: crate::bus::construct::next_native_code_identity(),
        bit_band_enabled: true,
        armv6m: false,
        armv8m_baseline: false,
        pending_cpu_irqs: [0; 2],
        esp32s3_irq_audit: None,
        dport_idx: None,
        esp32c3_io_mux_idx: None,
        esp32c3_gpio_idx: None,
        rp2040_io_bank0_idx: None,
        rp2040_sio_idx: None,
        pad_control_links: Vec::new(),
        rtc_io_link: None,
        pad_claim_links: Default::default(),
        pin_port_ids: Vec::new(),
        shared_pads: Default::default(),
        rcc_idx: None,
        clock_gating_bypass: false,
        fault_unclocked: std::collections::HashMap::new(),
        flash_thunks: std::collections::HashMap::new(),
        peripheral_ranges: Vec::new(),
        legacy_tick_indices: Vec::new(),
        bus_tick_indices: Vec::new(),
        scheduler_driver_indices: Vec::new(),
        irq_input_receiver_indices: Vec::new(),
        exti_line_driver_indices: Vec::new(),
        matrix_source_scratch: Vec::new(),
        peripheral_hint: Cell::new(None),
        last_route: Cell::new(None),
        prev_route: Cell::new(None),
        last_gap: Cell::new(None),
        extra_mem_gap: Cell::new(None),
        last_gpio_in: None,
        gpio_port_idx: None,
        current_cycle: 0,
        cycle_clock: crate::CycleClock::default(),
        pending_schedule: Vec::new(),
        parked_level_events: Vec::new(),
        freerunning_timer_poll_mmio: std::cell::Cell::new(0),
        timer_poll_carry: std::cell::Cell::new(0),
        timer_poll_sites: std::cell::Cell::new([None; 8]),
        side_effecting_mmio: std::cell::Cell::new(0),
        batch_stop: Default::default(),
        memory_reads: std::cell::Cell::new(0),
        memory_writes: std::cell::Cell::new(0),
        peripheral_accesses: std::cell::Cell::new(0),
        poll_streak: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
        legacy_walk_disabled: false,
        legacy_walk_pinned_on: false,
        max_peripheral_tick_interval: None,
        legacy_tick_candidate_mask: Vec::new(),
        legacy_tick_peer_write_indices: Vec::new(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        rp2350_dcp: None,
        rp2350_gpioc: false,
        ns_alias_offset: None,
        mem_aliases: Vec::new(),
        resident_tick_interval_override: None,
        gpio_devices: Vec::new(),
        gpio_devices_borrowed: false,
        physical_pad_watchers_dirty: false,
        device_pin_pads: Vec::new(),
        device_output_observers: Vec::new(),
        device_open_drain_nets: Default::default(),
        observed: Vec::new(),
        motors: Vec::new(),
        live_numeric: None,
        ina219_senses: Vec::new(),
        motor_cycle_anchor: 0,
        servo_sample_due: u64::MAX,
        external_mechanical_frontier: None,
        external_mechanical_inputs: Vec::new(),
        analog_inputs: Vec::new(),
        analog_muxes: Vec::new(),
        spi_cs_watches: Vec::new(),
        can_diagnostic_testers: Vec::new(),
        can_uds_testers: Vec::new(),
        can_log_players: Vec::new(),
        can_bridges: Vec::new(),
        irq_fabric: InterruptFabric::default(),
        esp32c3_sensitive_idx: None,
        esp32c3_pms: None,
        pms_write_bypass: false,
        esp32c3_pms_armed: false,
        flash_models_ops: false,
        gpio_edge_observers: false,
        timer_capture_wired: false,
        wire_inputs_live: false,
        pad_watch_live: false,
        resident_scheduling_disabled: false,
        flash_error_flags_idx: None,
        u5_program_gate_idx: None,
        nrf52_nvmc_idx: None,
        flash_store_owner_idx: None,
        samd51_nvmctrl_idx: None,
        bus_trace: bus_trace::new_log(),
        logic_tap: crate::logic_capture::LogicTap::new(),
        pin_map: std::collections::HashMap::new(),
        analog_pin_map: std::collections::HashMap::new(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: crate::reset_input::ResetInputState::default(),
        supply: crate::power::SupplySupervisor::default(),
        supply_domains: Default::default(),
    };

    bus.rebuild_peripheral_ranges();
    let low_idx = bus.find_peripheral_index(0x4000_0004);
    let high_idx = bus.find_peripheral_index(0x5000_0004);

    assert_eq!(low_idx, Some(1));
    assert_eq!(high_idx, Some(0));
}

#[test]
fn test_execute_dma_copy_request() {
    let mut bus = SystemBus::new();
    bus.write_u8(0x2000_0010, 0xAB).unwrap();
    bus.write_u8(0x2000_0020, 0x00).unwrap();

    let req = crate::DmaRequest {
        src_addr: 0x2000_0010,
        addr: 0x2000_0020,
        val: 0,
        direction: crate::DmaDirection::Copy,
        transform: None,
        remaining: None,
    };
    bus.execute_dma(&[req]).unwrap();

    assert_eq!(bus.read_u8(0x2000_0020).unwrap(), 0xAB);
}

#[test]
fn test_dma_tick_executes_copy_and_raises_irq() {
    let mut bus = SystemBus {
        lab_nrf_air: None,
        flash: LinearMemory::new_erased(256, 0x0800_0000),
        memory_policy: crate::bus::memory_policy::MemoryPolicyState::default(),
        memory_policy_bypass: false,
        debug_watches: Vec::new(),
        debug_watch_hit: Cell::new(None),
        debug_watch_host_bypass: std::cell::Cell::new(false),
        ram: LinearMemory::new(256, 0x2000_0000),
        extra_mem: Vec::new(),
        peripherals: vec![PeripheralEntry {
            name: "dma1".to_string(),
            base: 0x4002_0000,
            size: 0x400,
            irq: Some(16),
            dev: Box::new(crate::peripherals::dma::Dma1::new()),
            ticks_remaining: 0,
            clock_gate: None,
        }],
        debug_schemas: std::collections::BTreeMap::new(),
        external_device_decls: Vec::new(),
        semihost: SemihostState::new(),
        nvic: None,
        observers: Vec::new(),
        config: crate::SimulationConfig::default(),
        cpu_hz: 0,
        riscv_profile: crate::cpu::RiscVCoreProfile::Esp32C3,
        riscv_clint: None,
        riscv_plic: None,
        riscv_pfic: false,
        c6_flash_size: None,
        native_code_identity: crate::bus::construct::next_native_code_identity(),
        bit_band_enabled: true,
        armv6m: false,
        armv8m_baseline: false,
        pending_cpu_irqs: [0; 2],
        esp32s3_irq_audit: None,
        dport_idx: None,
        esp32c3_io_mux_idx: None,
        esp32c3_gpio_idx: None,
        rp2040_io_bank0_idx: None,
        rp2040_sio_idx: None,
        pad_control_links: Vec::new(),
        rtc_io_link: None,
        pad_claim_links: Default::default(),
        pin_port_ids: Vec::new(),
        shared_pads: Default::default(),
        rcc_idx: None,
        clock_gating_bypass: false,
        fault_unclocked: std::collections::HashMap::new(),
        flash_thunks: std::collections::HashMap::new(),
        peripheral_ranges: Vec::new(),
        legacy_tick_indices: Vec::new(),
        bus_tick_indices: Vec::new(),
        scheduler_driver_indices: Vec::new(),
        irq_input_receiver_indices: Vec::new(),
        exti_line_driver_indices: Vec::new(),
        matrix_source_scratch: Vec::new(),
        peripheral_hint: Cell::new(None),
        last_route: Cell::new(None),
        prev_route: Cell::new(None),
        last_gap: Cell::new(None),
        extra_mem_gap: Cell::new(None),
        last_gpio_in: None,
        gpio_port_idx: None,
        current_cycle: 0,
        cycle_clock: crate::CycleClock::default(),
        pending_schedule: Vec::new(),
        parked_level_events: Vec::new(),
        freerunning_timer_poll_mmio: std::cell::Cell::new(0),
        timer_poll_carry: std::cell::Cell::new(0),
        timer_poll_sites: std::cell::Cell::new([None; 8]),
        side_effecting_mmio: std::cell::Cell::new(0),
        batch_stop: Default::default(),
        memory_reads: std::cell::Cell::new(0),
        memory_writes: std::cell::Cell::new(0),
        peripheral_accesses: std::cell::Cell::new(0),
        poll_streak: std::cell::Cell::new((u32::MAX, 0, 0, 0)),
        legacy_walk_disabled: false,
        legacy_walk_pinned_on: false,
        max_peripheral_tick_interval: None,
        legacy_tick_candidate_mask: Vec::new(),
        legacy_tick_peer_write_indices: Vec::new(),
        reset_vector_offset: 0,
        flash_boot_alias: true,
        atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
        rp2350_dcp: None,
        rp2350_gpioc: false,
        ns_alias_offset: None,
        mem_aliases: Vec::new(),
        resident_tick_interval_override: None,
        gpio_devices: Vec::new(),
        gpio_devices_borrowed: false,
        physical_pad_watchers_dirty: false,
        device_pin_pads: Vec::new(),
        device_output_observers: Vec::new(),
        device_open_drain_nets: Default::default(),
        observed: Vec::new(),
        motors: Vec::new(),
        live_numeric: None,
        ina219_senses: Vec::new(),
        motor_cycle_anchor: 0,
        servo_sample_due: u64::MAX,
        external_mechanical_frontier: None,
        external_mechanical_inputs: Vec::new(),
        analog_inputs: Vec::new(),
        analog_muxes: Vec::new(),
        spi_cs_watches: Vec::new(),
        can_diagnostic_testers: Vec::new(),
        can_uds_testers: Vec::new(),
        can_log_players: Vec::new(),
        can_bridges: Vec::new(),
        irq_fabric: InterruptFabric::default(),
        esp32c3_sensitive_idx: None,
        esp32c3_pms: None,
        pms_write_bypass: false,
        esp32c3_pms_armed: false,
        flash_models_ops: false,
        gpio_edge_observers: false,
        timer_capture_wired: false,
        wire_inputs_live: false,
        pad_watch_live: false,
        resident_scheduling_disabled: false,
        flash_error_flags_idx: None,
        u5_program_gate_idx: None,
        nrf52_nvmc_idx: None,
        flash_store_owner_idx: None,
        samd51_nvmctrl_idx: None,
        bus_trace: bus_trace::new_log(),
        logic_tap: crate::logic_capture::LogicTap::new(),
        pin_map: std::collections::HashMap::new(),
        analog_pin_map: std::collections::HashMap::new(),
        io_voltage_v: None,
        gpio_input_thresholds: None,
        reset_input: crate::reset_input::ResetInputState::default(),
        supply: crate::power::SupplySupervisor::default(),
        supply_domains: Default::default(),
    };
    bus.rebuild_peripheral_ranges();

    // Per STM32 RM mem-to-mem semantics: data flows CMAR -> CPAR
    // (CMAR is the source, CPAR is the destination). Set up source
    // at SRC_ADDR via CMAR; expect destination at DST_ADDR (CPAR).
    const SRC_ADDR: u64 = 0x2000_0010;
    const DST_ADDR: u64 = 0x2000_0020;
    bus.write_u8(SRC_ADDR, 0x5A).unwrap();
    bus.write_u8(DST_ADDR, 0x00).unwrap();

    // Program DMA1 Channel1:
    //   CMAR (source) = SRC_ADDR
    //   CPAR (destination) = DST_ADDR
    //   CNDTR = 1, CCR = EN | TCIE | PINC | MINC | DIR | MEM2MEM
    bus.write_u32(0x4002_0014, SRC_ADDR as u32).unwrap(); // CMAR1
    bus.write_u32(0x4002_0010, DST_ADDR as u32).unwrap(); // CPAR1
    bus.write_u32(0x4002_000C, 1).unwrap(); // CNDTR1
    bus.write_u32(
        0x4002_0008,
        (1 << 0) | (1 << 1) | (1 << 4) | (1 << 6) | (1 << 7) | (1 << 14),
    )
    .unwrap(); // CCR1 (EN | TCIE | DIR | PINC | MINC | MEM2MEM)

    let (interrupts, _costs) = bus.tick_peripherals_fully();
    assert_eq!(
        bus.read_u8(DST_ADDR).unwrap(),
        0x5A,
        "DST should hold the SRC byte after mem-to-mem copy"
    );
    assert!(interrupts.contains(&16), "TCIE should pend NVIC IRQ 16");
}

/// RCC clock-gating (silicon fidelity): a peripheral with a declared
/// `clock:` gate is inert until its RCC enable bit is set — writes are
/// dropped and reads return 0 — and behaves normally once clocked. The
/// reg-name → offset mapping is family-aware (F1 apb2enr @ 0x18).
#[test]
fn gated_peripheral_is_inert_until_rcc_bit_set() {
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: "f1-clockgate-test"
arch: "arm"
core: "cortex-m3"
flash:
  base: 0x08000000
  size: "64KB"
ram:
  base: 0x20000000
  size: "20KB"
peripherals:
  - id: "rcc"
    type: "rcc"
    base_address: 0x40021000
    size: "1KB"
  - id: "uart1"
    type: "uart"
    base_address: 0x40013800
    size: "1KB"
    clock: { reg: "apb2enr", bit: 14 }
  - id: "uart2"
    type: "uart"
    base_address: 0x40004400
    size: "1KB"
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "clockgate"
chip: "unused"
external_devices: []
board_io: []
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();

    // USART1_CR1 @ 0x4001_380C. Clock is OFF out of reset → the write is
    // dropped and the register reads back 0 (an unclocked peripheral).
    const CR1: u64 = 0x4001_380C;
    const CR1_UE_TE: u32 = (1 << 13) | (1 << 3);
    bus.write_u32(CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(CR1).unwrap(),
        0,
        "unclocked USART1 must drop writes and read 0"
    );

    // The ungated uart2 (no clock declared) is unaffected — accessible now.
    const UART2_CR1: u64 = 0x4000_440C;
    bus.write_u32(UART2_CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(UART2_CR1).unwrap() & CR1_UE_TE,
        CR1_UE_TE,
        "ungated uart2 must work regardless of RCC"
    );

    // Enable RCC_APB2ENR.USART1EN (bit 14). RCC itself is never gated.
    const RCC_APB2ENR: u64 = 0x4002_1018;
    bus.write_u32(RCC_APB2ENR, 1 << 14).unwrap();
    assert_eq!(bus.read_u32(RCC_APB2ENR).unwrap() & (1 << 14), 1 << 14);

    // Now USART1 is clocked: the same write takes effect and reads back.
    bus.write_u32(CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(CR1).unwrap() & CR1_UE_TE,
        CR1_UE_TE,
        "clocked USART1 must accept writes"
    );

    // Drop the clock again → the peripheral goes inert (reads 0).
    bus.write_u32(RCC_APB2ENR, 0).unwrap();
    assert_eq!(
        bus.read_u32(CR1).unwrap(),
        0,
        "USART1 must go inert again when its clock is removed"
    );
}

/// SAMD21 PM + GCLK gating: SERCOM UART stays inert until both APBCMASK and
/// the GCLK channel (CLKCTRL.CLKEN for the configured `gclk_id`) are enabled.
#[test]
fn gated_peripheral_sam_pm_and_gclk() {
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: "samd21-clockgate-test"
arch: "arm"
core: "cortex-m0+"
flash:
  base: 0x00000000
  size: "256KB"
ram:
  base: 0x20000000
  size: "32KB"
peripherals:
  - id: "pm"
    type: "sam_pm"
    base_address: 0x40000400
    size: "1KB"
  - id: "gclk"
    type: "sam_gclk"
    base_address: 0x40000C00
    size: "1KB"
  - id: "sercom2"
    type: "uart"
    base_address: 0x42001800
    size: "1KB"
    clock: { controller: pm, reg: APBCMASK, bit: 4 }
    config:
      profile: sercom
      gclk_id: 22
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "sam-clockgate"
chip: "unused"
external_devices: []
board_io: []
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();

    let sink = Arc::new(Mutex::new(Vec::new()));
    assert!(
        bus.attach_uart_tx_sink_named("sercom2", sink.clone(), false),
        "sercom2 uart sink"
    );

    // SERCOM DATA @ 0x28. Both PM and GCLK are off → TX must not reach the sink.
    const SERCOM2_DATA: u64 = 0x4200_1828;
    const PM_APBCMASK: u64 = 0x4000_0420;
    const GCLK_CLKCTRL: u64 = 0x4000_0C02;

    bus.write_u8(SERCOM2_DATA, b'A').unwrap();
    assert!(
        sink.lock().unwrap().is_empty(),
        "unclocked SERCOM2 must drop TX"
    );

    // PM alone is not enough when gclk_id is configured.
    bus.write_u32(PM_APBCMASK, 1 << 4).unwrap();
    bus.write_u8(SERCOM2_DATA, b'B').unwrap();
    assert!(
        sink.lock().unwrap().is_empty(),
        "SERCOM2 still gated without GCLK CLKEN"
    );

    // CLKCTRL: ID=22, GEN=0, CLKEN=1 → 0x4016. Prefer write_u16 (16-bit reg).
    bus.write_u16(GCLK_CLKCTRL, 0x4016).unwrap();
    bus.write_u8(SERCOM2_DATA, b'C').unwrap();
    assert_eq!(
        sink.lock().unwrap().as_slice(),
        b"C",
        "SERCOM2 TX must reach sink once PM bit 4 and GCLK ID 22 are enabled"
    );
}

#[test]
fn gated_peripheral_resolves_l4_rcc_offsets() {
    // The SAME symbolic reg names that map to F1 offsets above must resolve
    // to the L4 family's offsets via Rcc::rcc_reg_offset: apb1enr1 @ 0x58
    // (not F1's 0x1C) and ahb2enr @ 0x4C. Mirrors the iolink-dido (USART2 on
    // apb1enr1) and nokia5110 (GPIOA on ahb2enr) gates on the L476.
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: "l4-clockgate-test"
arch: "arm"
core: "cortex-m4"
flash:
  base: 0x08000000
  size: "1MB"
ram:
  base: 0x20000000
  size: "96KB"
peripherals:
  - id: "rcc"
    type: "rcc"
    base_address: 0x40021000
    size: "1KB"
    config:
      profile: "stm32l4"
  - id: "gpioa"
    type: "gpio"
    base_address: 0x48000000
    size: "1KB"
    config:
      profile: "stm32v2"
    clock: { reg: "ahb2enr", bit: 0 }
  - id: "uart2"
    type: "uart"
    base_address: 0x40004400
    size: "1KB"
    config:
      profile: "stm32v2"
    clock: { reg: "apb1enr1", bit: 17 }
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "clockgate-l4"
chip: "unused"
external_devices: []
board_io: []
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();

    // USART2_CR1 @ 0x4000_4400 (stm32v2 layout: CR1 at offset 0x00).
    // Clock OFF out of reset.
    const U2_CR1: u64 = 0x4000_4400;
    const CR1_UE_TE: u32 = (1 << 0) | (1 << 3);
    bus.write_u32(U2_CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(U2_CR1).unwrap(),
        0,
        "unclocked USART2 must drop writes and read 0"
    );

    // RCC_APB1ENR1 @ 0x58 (L4 offset, NOT the F1 0x1C). USART2EN = bit 17.
    const RCC_APB1ENR1: u64 = 0x4002_1058;
    bus.write_u32(RCC_APB1ENR1, 1 << 17).unwrap();
    bus.write_u32(U2_CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(U2_CR1).unwrap() & CR1_UE_TE,
        CR1_UE_TE,
        "clocked USART2 must accept writes once apb1enr1.17 is set"
    );

    // GPIOA_MODER @ 0x4800_0000, gated on RCC_AHB2ENR @ 0x4C bit 0.
    const GPIOA_MODER: u64 = 0x4800_0000;
    bus.write_u32(GPIOA_MODER, 0x55).unwrap();
    assert_eq!(
        bus.read_u32(GPIOA_MODER).unwrap(),
        0,
        "unclocked GPIOA must drop writes and read 0"
    );
    const RCC_AHB2ENR: u64 = 0x4002_104C;
    bus.write_u32(RCC_AHB2ENR, 1 << 0).unwrap();
    bus.write_u32(GPIOA_MODER, 0x55).unwrap();
    assert_eq!(
        bus.read_u32(GPIOA_MODER).unwrap() & 0x55,
        0x55,
        "clocked GPIOA must accept writes once ahb2enr.0 is set"
    );
}

/// U5 (`stm32v2`) gates must resolve to the U5-only block, not the H5/WBA or
/// WB slots: AHB2ENR1@0x8C (GPIOA), APB2ENR@0xA4 (USART1), APB1ENR1@0x9C
/// (USART2), APB3ENR@0xA8 (LPUART1) and AHB1ENR@0x88 (GPDMA1). Offsets read
/// off the vendored `configs/peripherals/stm32u575/rcc.yaml`.
#[test]
fn gated_peripheral_resolves_u5_rcc_offsets() {
    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: "u5-clockgate-test"
arch: "arm"
core: "cortex-m33"
flash:
  base: 0x08000000
  size: "2MiB"
ram:
  base: 0x20000000
  size: "768KiB"
peripherals:
  - id: "rcc"
    type: "rcc"
    base_address: 0x46020C00
    size: "1KB"
    config:
      profile: "stm32v2"
  - id: "gpioa"
    type: "gpio"
    base_address: 0x42020000
    size: "1KB"
    config:
      profile: "stm32v2"
    clock: { reg: "ahb2enr", bit: 0 }
  - id: "usart1"
    type: "uart"
    base_address: 0x40013800
    size: "1KB"
    config:
      profile: "stm32v2"
    clock: { reg: "apb2enr", bit: 14 }
  - id: "usart2"
    type: "uart"
    base_address: 0x40004400
    size: "1KB"
    config:
      profile: "stm32v2"
    clock: { reg: "apb1enr1", bit: 17 }
  - id: "lpuart1"
    type: "uart"
    base_address: 0x46002400
    size: "1KB"
    config:
      profile: "stm32v2"
    clock: { reg: "apb3enr", bit: 6 }
  - id: "gpdma1"
    type: "gpdma"
    base_address: 0x40020000
    size: "2KB"
    clock: { reg: "ahb1enr", bit: 0 }
"#,
    )
    .unwrap();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: "clockgate-u5"
chip: "unused"
external_devices: []
board_io: []
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();

    const GPIOA_MODER: u64 = 0x4202_0000;
    const U1_CR1: u64 = 0x4001_3800;
    const U2_CR1: u64 = 0x4000_4400;
    const LPU1_CR1: u64 = 0x4600_2400;
    const GPDMA_C0_CSAR: u64 = 0x4002_009C;
    const CR1_UE_TE: u32 = (1 << 13) | (1 << 3);

    // All five are unclocked out of reset: writes dropped, reads 0.
    for (name, addr, val) in [
        ("GPIOA", GPIOA_MODER, 0x55u32),
        ("USART1", U1_CR1, CR1_UE_TE),
        ("USART2", U2_CR1, CR1_UE_TE),
        ("LPUART1", LPU1_CR1, CR1_UE_TE),
        ("GPDMA1", GPDMA_C0_CSAR, 0x2000_0000),
    ] {
        bus.write_u32(addr, val).unwrap();
        assert_eq!(
            bus.read_u32(addr).unwrap(),
            0,
            "unclocked {name} must drop writes and read 0"
        );
    }

    // RCC_AHB2ENR1 @ 0x8C (not WB's 0x4C): GPIOA only.
    bus.write_u32(0x4602_0C8C, 1 << 0).unwrap();
    bus.write_u32(GPIOA_MODER, 0x55).unwrap();
    assert_eq!(bus.read_u32(GPIOA_MODER).unwrap() & 0x55, 0x55, "GPIOA");

    // RCC_APB2ENR @ 0xA4: USART1.
    bus.write_u32(0x4602_0CA4, 1 << 14).unwrap();
    bus.write_u32(U1_CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(U1_CR1).unwrap() & CR1_UE_TE,
        CR1_UE_TE,
        "USART1"
    );

    // RCC_APB1ENR1 @ 0x9C: USART2.
    bus.write_u32(0x4602_0C9C, 1 << 17).unwrap();
    bus.write_u32(U2_CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(U2_CR1).unwrap() & CR1_UE_TE,
        CR1_UE_TE,
        "USART2"
    );

    // RCC_APB3ENR @ 0xA8: LPUART1.
    bus.write_u32(0x4602_0CA8, 1 << 6).unwrap();
    bus.write_u32(LPU1_CR1, CR1_UE_TE).unwrap();
    assert_eq!(
        bus.read_u32(LPU1_CR1).unwrap() & CR1_UE_TE,
        CR1_UE_TE,
        "LPUART1"
    );

    // RCC_AHB1ENR @ 0x88: GPDMA1.
    bus.write_u32(0x4602_0C88, 1 << 0).unwrap();
    bus.write_u32(GPDMA_C0_CSAR, 0x2000_0000).unwrap();
    assert_eq!(bus.read_u32(GPDMA_C0_CSAR).unwrap(), 0x2000_0000, "GPDMA1");
}

// -----------------------------------------------------------------------
// Script-driven FSM tests
// -----------------------------------------------------------------------

/// Core helper: build a bus with a bxCAN in normal mode (filter accepts
/// 0x111) and attach a UDS tester loaded with the given steps. Returns
/// the bus after the first service tick so the tester has already sent its
/// initial SF/FF and is in `AwaitResp` (or `AwaitFc` for a multi-frame
/// request).
fn bus_with_steps(script: Vec<UdsStep>) -> SystemBus {
    use crate::peripherals::bxcan::BxCan;
    const MCR: u64 = 0x000;
    const BTR: u64 = 0x01C;
    const FMR: u64 = 0x200;
    const FM1R: u64 = 0x204;
    const FS1R: u64 = 0x20C;
    const FFA1R: u64 = 0x214;
    const FA1R: u64 = 0x21C;
    const FBANK: u64 = 0x240;
    const VALID_BTR: u32 = 0x00DC_0009;
    const BASE: u64 = 0x4000_6400;

    let mut bus = SystemBus::empty();
    bus.add_peripheral("bxcan1", BASE, 0x400, None, Box::new(BxCan::new()));

    bus.write_u32(BASE + MCR, 1).unwrap();
    bus.write_u32(BASE + BTR, VALID_BTR).unwrap();
    bus.write_u32(BASE + FMR, 1).unwrap();
    bus.write_u32(BASE + FS1R, 0x1).unwrap();
    bus.write_u32(BASE + FM1R, 0x0).unwrap();
    bus.write_u32(BASE + FFA1R, 0x0).unwrap();
    bus.write_u32(BASE + FBANK, (0x111u32) << 21).unwrap();
    bus.write_u32(BASE + FBANK + 4, (0x111u32) << 21).unwrap();
    bus.write_u32(BASE + FA1R, 0x1).unwrap();
    bus.write_u32(BASE + FMR, 0x0).unwrap();
    bus.write_u32(BASE + MCR, 0).unwrap();

    let mut tester = CanUdsTester::new("uds".into(), "bxcan1".into());
    tester.script = script;
    bus.can_uds_testers.push(tester);
    bus.service_can_uds_testers();
    bus
}

/// Convenience wrapper: build a bus from `(send_hex, expect_hex)` tuples.
/// Each step is parsed the same way as the YAML config.
fn bus_with_script(steps: &[(&str, &str)]) -> SystemBus {
    let script: Vec<UdsStep> = steps
        .iter()
        .map(|(send_str, expect_str)| UdsStep {
            send: SystemBus::yaml_bytes(
                Some(&serde_yaml::Value::String(send_str.to_string())),
                &[],
            ),
            expect: SystemBus::parse_expect(expect_str),
            expect_nrc: None,
            delay_us: 0,
        })
        .collect();
    bus_with_steps(script)
}

/// Push a simulated ECU frame into the connected bxCAN's `tx_frames` so
/// the next `service_can_uds_testers` call drains and processes it.
fn inject_ecu_reply(bus: &mut SystemBus, id: u32, data: &[u8]) {
    use crate::peripherals::bxcan::BxCan;
    let idx = bus
        .find_peripheral_index_by_name("bxcan1")
        .expect("bxcan1 must be registered");
    let bx = bus.peripherals[idx]
        .dev
        .as_any_mut()
        .unwrap()
        .downcast_mut::<BxCan>()
        .expect("bxcan1 must be BxCan");
    bx.tx_frames
        .push_back(crate::network::CanFrame::classic(id, data.to_vec()));
}

/// Same construction idiom as `bus_with_steps`: a bare `SystemBus` with a
/// single `bxcan1` `BxCan`, taken out of INIT with a filter configured —
/// here a wide (32-bit) mask filter with id=0/mask=0, which accepts every
/// frame (standard or extended), so `CanLogPlayer` replay isn't gated by
/// filter setup unrelated to this test.
fn bus_with_open_bxcan() -> SystemBus {
    use crate::peripherals::bxcan::BxCan;
    const MCR: u64 = 0x000;
    const BTR: u64 = 0x01C;
    const FMR: u64 = 0x200;
    const FM1R: u64 = 0x204;
    const FS1R: u64 = 0x20C;
    const FFA1R: u64 = 0x214;
    const FA1R: u64 = 0x21C;
    const FBANK: u64 = 0x240;
    const VALID_BTR: u32 = 0x00DC_0009;
    const BASE: u64 = 0x4000_6400;

    let mut bus = SystemBus::empty();
    bus.add_peripheral("bxcan1", BASE, 0x400, None, Box::new(BxCan::new()));

    bus.write_u32(BASE + MCR, 1).unwrap();
    bus.write_u32(BASE + BTR, VALID_BTR).unwrap();
    bus.write_u32(BASE + FMR, 1).unwrap();
    bus.write_u32(BASE + FS1R, 0x1).unwrap(); // wide (32-bit) filter
    bus.write_u32(BASE + FM1R, 0x0).unwrap(); // mask mode (not list)
    bus.write_u32(BASE + FFA1R, 0x0).unwrap();
    bus.write_u32(BASE + FBANK, 0).unwrap(); // id = 0
    bus.write_u32(BASE + FBANK + 4, 0).unwrap(); // mask = 0 -> accept all
    bus.write_u32(BASE + FA1R, 0x1).unwrap();
    bus.write_u32(BASE + FMR, 0x0).unwrap();
    bus.write_u32(BASE + MCR, 0).unwrap();
    bus
}

#[test]
fn can_log_player_delivers_frames_at_scheduled_ticks() {
    // Two frames 100µs apart at 1M ticks/sec => ticks 0 and 100.
    let log = "(10.000000) can0 0CF00300#DD0000FFFFFF5CFF\n\
               (10.000100) can0 18FEF100#0102030405060708\n";
    let mut bus = bus_with_open_bxcan();
    let player = CanLogPlayer::from_candump("p".into(), "bxcan1".into(), log, 1_000_000).unwrap();
    bus.can_log_players.push(player);

    // Tick 1: first frame (tick 0 is due immediately).
    bus.service_can_log_players();
    assert_eq!(bus.can_log_players[0].delivered, 1);
    // Ticks 2..=99: nothing new.
    for _ in 0..98 {
        bus.service_can_log_players();
    }
    assert_eq!(bus.can_log_players[0].delivered, 1);
    assert!(!bus.can_log_players[0].is_done());
    // Tick 100+: second frame.
    for _ in 0..3 {
        bus.service_can_log_players();
    }
    assert_eq!(bus.can_log_players[0].delivered, 2);
    assert!(bus.can_log_players[0].is_done());

    // And the bxCAN RX FIFO actually holds data: read via the same register
    // asserts the uds-tester tests use (RF0R pending count != 0).
    const RF0R: u64 = 0x00C;
    const BASE: u64 = 0x4000_6400;
    let rf0r = bus.read_u32(BASE + RF0R).unwrap();
    assert_ne!(rf0r & 0x3, 0, "RF0R FMP0 must show pending frames");
}

#[test]
fn can_log_player_counts_dropped_when_filters_never_opened() {
    // Same construction idiom as `bus_with_open_bxcan`, minus the filter
    // banks — the bxCAN is taken out of INIT (so it's "running") but no
    // filter bank is ever activated (FA1R stays 0), so every delivered
    // frame is refused by acceptance filtering and must count as
    // `dropped`, never `delivered`.
    use crate::peripherals::bxcan::BxCan;
    const MCR: u64 = 0x000;
    const BTR: u64 = 0x01C;
    const VALID_BTR: u32 = 0x00DC_0009;
    const BASE: u64 = 0x4000_6400;

    let mut bus = SystemBus::empty();
    bus.add_peripheral("bxcan1", BASE, 0x400, None, Box::new(BxCan::new()));
    bus.write_u32(BASE + MCR, 1).unwrap();
    bus.write_u32(BASE + BTR, VALID_BTR).unwrap();
    bus.write_u32(BASE + MCR, 0).unwrap(); // leave INIT; filters left unconfigured

    let log = "(10.000000) can0 0CF00300#DD0000FFFFFF5CFF\n\
               (10.000100) can0 18FEF100#0102030405060708\n";
    let player = CanLogPlayer::from_candump("p".into(), "bxcan1".into(), log, 1_000_000).unwrap();
    bus.can_log_players.push(player);

    for _ in 0..101 {
        bus.service_can_log_players();
    }
    assert!(bus.can_log_players[0].is_done());
    assert_eq!(bus.can_log_players[0].delivered, 0);
    assert!(bus.can_log_players[0].dropped > 0);
}

#[test]
fn can_log_player_rebases_first_frame_to_tick_zero() {
    let log = "(1578925462.000450) can0 123#11\n";
    let p = CanLogPlayer::from_candump("p".into(), "bxcan1".into(), log, 1_000_000).unwrap();
    assert_eq!(p.frames[0].0, 0);
}

#[test]
fn uds_tester_single_step_sf_request_matches_reply() {
    let mut bus = bus_with_script(&[("11 01", "51 01")]);
    inject_ecu_reply(&mut bus, 0x222, &[0x02, 0x51, 0x01]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

#[test]
fn uds_tester_wildcard_and_multistep() {
    let mut bus = bus_with_script(&[("10 03", "50 03"), ("27 01", "67 01 ..")]);
    // bus_with_script already sent step 0 request; inject step 0 reply.
    inject_ecu_reply(&mut bus, 0x222, &[0x02, 0x50, 0x03]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].step_idx, 1);
    // After step 0 completes, state returns to Start. The next service call
    // sends step 1 request.
    bus.service_can_uds_testers();
    inject_ecu_reply(&mut bus, 0x222, &[0x03, 0x67, 0x01, 0xAB]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

#[test]
fn uds_tester_nrc_mismatch_fails_with_reason() {
    let mut bus = bus_with_script(&[("11 01", "51 01")]);
    // NRC response (0x7F 0x11 0x22) — does not match expected "51 01".
    inject_ecu_reply(&mut bus, 0x222, &[0x03, 0x7F, 0x11, 0x22]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Failed);
    assert!(bus.can_uds_testers[0]
        .failure
        .as_ref()
        .unwrap()
        .contains("step 0"));
}

/// Script-path FF+1CF request: send.len() == 8 (one CF required).
/// Verifies that the ConsecutiveFrame is injected onto the bus after the
/// ECU's FlowControl arrives, and that the step reaches Done.
///
/// This test exercises the bug fixed in this commit: before the fix,
/// observe_ecu_frame_script set state=AwaitResp before service_can_uds_testers
/// evaluated to_send, so the CF payload was silently discarded.
#[test]
fn uds_tester_script_ff_plus_one_cf_request_completes() {
    use crate::peripherals::bxcan::BxCan;

    // 8-byte payload: FF carries bytes 0..5, CF carries bytes 6..7.
    // Expected response for 0x27 service: 0x67 0x02 (single-frame).
    let mut bus = bus_with_script(&[("27 01 02 03 04 05 06 07", "67 02")]);

    // bus_with_script already ran tick 1: FF sent, state=AwaitFc.
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::AwaitFc);
    assert_eq!(
        bus.can_uds_testers[0].pending_cfs.len(),
        1,
        "one CF must be queued after FF"
    );

    // ECU responds with FlowControl (ContinueToSend).
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x30, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    );

    // Tick 2: tester drains the FC and injects the CF.
    bus.service_can_uds_testers();
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitResp,
        "CF must be injected and state must advance to AwaitResp"
    );
    assert!(
        bus.can_uds_testers[0].pending_cfs.is_empty(),
        "pending_cfs must be drained after the only CF is sent"
    );

    // Confirm the CF actually landed in the bxCAN RX buffer (direction=rx
    // means the tester delivered it into the ECU-side FIFO).
    {
        let idx = bus.find_peripheral_index_by_name("bxcan1").unwrap();
        let bx = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<BxCan>()
            .unwrap();
        let trace = bx.trace_snapshot("bxcan1");
        // trace contains all rx frames: FF (tick 1) + CF (tick 2).
        assert!(
            trace
                .iter()
                .any(|f| f.direction == "rx" && f.id == 0x111 && f.data.first() == Some(&0x21)),
            "CF (SN=0x21) must appear as an rx frame in the bxCAN trace"
        );
    }

    // ECU sends the positive response (single-frame: len=3, 0x67 0x02 0xAB).
    inject_ecu_reply(&mut bus, 0x222, &[0x03, 0x67, 0x02, 0xAB]);

    // Tick 3: tester matches the response → Done.
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// Script-path FF+2CF request: send.len() == 14 (two CFs required).
/// Verifies that both ConsecutiveFrames are injected on successive ticks
/// and the step reaches Done.
#[test]
fn uds_tester_script_ff_plus_two_cf_request_completes() {
    use crate::peripherals::bxcan::BxCan;

    // 14-byte payload: FF carries bytes 0..5, CF1 carries 6..12, CF2 carries 13.
    // Expected response: 0x76 0x01.
    let mut bus = bus_with_script(&[("36 01 02 03 04 05 06 07 08 09 0A 0B 0C 0D", "76 01")]);

    // Tick 1 already ran: FF sent, two CFs queued.
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::AwaitFc);
    assert_eq!(
        bus.can_uds_testers[0].pending_cfs.len(),
        2,
        "two CFs must be queued after FF"
    );

    // ECU replies with FlowControl.
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x30, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    );

    // Tick 2: CF1 injected; one CF still pending, state stays AwaitFc.
    bus.service_can_uds_testers();
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitFc,
        "state must stay AwaitFc while CFs remain"
    );
    assert_eq!(
        bus.can_uds_testers[0].pending_cfs.len(),
        1,
        "one CF must remain after CF1 is sent"
    );

    // Tick 3: no new ECU frame; CF2 taken from pending_cfs → AwaitResp.
    bus.service_can_uds_testers();
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitResp,
        "state must advance to AwaitResp after last CF is sent"
    );
    assert!(bus.can_uds_testers[0].pending_cfs.is_empty());

    // Verify both CFs appear in the trace (SN 0x21 and 0x22).
    {
        let idx = bus.find_peripheral_index_by_name("bxcan1").unwrap();
        let bx = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<BxCan>()
            .unwrap();
        let trace = bx.trace_snapshot("bxcan1");
        assert!(
            trace
                .iter()
                .any(|f| f.direction == "rx" && f.id == 0x111 && f.data.first() == Some(&0x21)),
            "CF1 (SN=0x21) must appear as an rx frame"
        );
        assert!(
            trace
                .iter()
                .any(|f| f.direction == "rx" && f.id == 0x111 && f.data.first() == Some(&0x22)),
            "CF2 (SN=0x22) must appear as an rx frame"
        );
    }

    // ECU single-frame positive response.
    inject_ecu_reply(&mut bus, 0x222, &[0x02, 0x76, 0x01]);

    // Tick 4: match → Done.
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// 0x2E WriteDataByIdentifier: single-frame multi-byte request (7 bytes) →
/// positive 6E echo. Covers DID-write framing the existing tests lack.
#[test]
fn uds_tester_did_write_sf_completes() {
    let mut bus = bus_with_script(&[("2E 01 23 DE AD BE EF", "6E 01 23")]);
    // SF header 0x03 = three payload bytes (6E 01 23); the prior 0x04 was a
    // malformed fixture (declared 4, carried 3) the lenient decoder masked.
    inject_ecu_reply(&mut bus, 0x222, &[0x03, 0x6E, 0x01, 0x23]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// 0x31 RoutineControl: reply carries an output byte after the echo; the
/// prefix match must accept the longer response.
#[test]
fn uds_tester_routine_reply_with_output_byte() {
    let mut bus = bus_with_script(&[("31 01 02 03", "71 01 02 03")]);
    inject_ecu_reply(&mut bus, 0x222, &[0x05, 0x71, 0x01, 0x02, 0x03, 0x00]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// 0x2F IOControl: shortTermAdjustment request, reply echoes DID + state.
#[test]
fn uds_tester_io_control_reply_completes() {
    let mut bus = bus_with_script(&[("2F A0 01 03 01", "6F A0 01")]);
    inject_ecu_reply(&mut bus, 0x222, &[0x05, 0x6F, 0xA0, 0x01, 0x03, 0x01]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// 0x19 ReadDTCInformation: a multi-frame ECU reply (FF + 1 CF) must be
/// reassembled (AwaitResp → AwaitMultiResp → Done) and prefix-matched.
#[test]
fn uds_tester_dtc_read_multiframe_reply_completes() {
    let mut bus = bus_with_script(&[("19 02 09", "59 02")]);
    // FF declares 10-byte response, carries first 6 bytes (59 02 09 01 23 45).
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x10, 0x0A, 0x59, 0x02, 0x09, 0x01, 0x23, 0x45],
    );
    bus.service_can_uds_testers(); // tester replies FlowControl, enters AwaitMultiResp
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitMultiResp
    );
    // CF carries the remaining bytes; total >= 10 → complete.
    inject_ecu_reply(&mut bus, 0x222, &[0x21, 0x67, 0xAA, 0xBB, 0xCC, 0xDD]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// Multi-frame ECU response: the tester must inject a FlowControl frame onto
/// the bxCAN bus so the ECU can send its ConsecutiveFrames.
///
/// Guards the bug where the `AwaitMultiResp` arm was missing from the
/// `to_send` match in `service_can_uds_testers`, causing the FlowControl
/// returned by `observe_ecu_frame_script` to be silently dropped (the
/// `_ => None` arm swallowed it).  Without the fix the ECU never receives
/// CTS and the exchange deadlocks.
///
/// The discriminating assertion is NOT the final `Done` state (the
/// `inject_ecu_reply` shortcut bypasses that gate) but the presence of a
/// FlowControl frame (`first_byte & 0xF0 == 0x30`) in the bxCAN RX trace
/// after the tick that processes the ECU FirstFrame.
#[test]
fn uds_tester_multiframe_ecu_response_injects_flowcontrol() {
    use crate::peripherals::bxcan::BxCan;

    // Step 0: ReadDataByIdentifier 0xF190 (VIN), expect prefix 62 F1 90.
    let mut bus = bus_with_script(&[("22 F1 90", "62 F1 90")]);

    // Tick 1 already ran: the SF request (first byte 0x03) was delivered to
    // the bxCAN via deliver_rx.  Record the trace length now so we can
    // distinguish that pre-existing frame from the FlowControl we expect next.
    let trace_len_before = {
        let idx = bus.find_peripheral_index_by_name("bxcan1").unwrap();
        let bx = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<BxCan>()
            .unwrap();
        bx.trace_snapshot("bxcan1").len()
    };

    // ECU replies with a FirstFrame declaring a 13-byte (0x0D) response
    // and carrying the first 6 payload bytes (62 F1 90 + 3 VIN chars).
    // 13 bytes = 6 in FF + 7 in one CF.
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x10, 0x0D, 0x62, 0xF1, 0x90, 0x31, 0x32, 0x33],
    );

    // Tick 2: tester sees the FF, sets state=AwaitMultiResp, and MUST
    // inject a FlowControl ([0x30, 0x00, 0x00]) onto the bxCAN bus.
    bus.service_can_uds_testers();

    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitMultiResp,
        "state must be AwaitMultiResp after receiving ECU FirstFrame"
    );

    // Verify the FlowControl was actually delivered to the bus.
    // Only frames appended AFTER tick 1 (index >= trace_len_before) are
    // candidates; the earlier SF request frame starts with 0x03, not 0x3x.
    {
        let idx = bus.find_peripheral_index_by_name("bxcan1").unwrap();
        let bx = bus.peripherals[idx]
            .dev
            .as_any_mut()
            .unwrap()
            .downcast_mut::<BxCan>()
            .unwrap();
        let trace = bx.trace_snapshot("bxcan1");
        let new_frames = &trace[trace_len_before..];
        assert!(
            new_frames.iter().any(|f| {
                f.direction == "rx"
                    && f.id == 0x111
                    && f.data.first().map(|b| b & 0xF0 == 0x30).unwrap_or(false)
            }),
            "FlowControl (0x30 nibble) must appear in bxCAN rx trace after ECU FirstFrame; \
             new frames after tick 1: {:?}",
            new_frames
                .iter()
                .map(|f| (f.direction.as_str(), f.id, f.data.clone()))
                .collect::<Vec<_>>()
        );
    }

    // Complete the exchange: one CF carries the remaining 7 bytes to reach
    // the declared 13.  After this the tester must reach Done.
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x21, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x30],
    );
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// Session-gated write rejected in the default session: the tester must
/// accept a negative response when the step declares `expect_nrc`.
#[test]
fn uds_tester_expect_nrc_negative_response_completes() {
    let steps = vec![UdsStep {
        send: SystemBus::yaml_bytes(
            Some(&serde_yaml::Value::String(
                "2E 01 23 DE AD BE EF".to_string(),
            )),
            &[],
        ),
        expect: Vec::new(),
        expect_nrc: Some(0x31),
        delay_us: 0,
    }];
    let mut bus = bus_with_steps(steps);
    inject_ecu_reply(&mut bus, 0x222, &[0x03, 0x7F, 0x2E, 0x31]);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Done);
}

/// The fast-path predicate must account for bus-resident GPIO devices.
///
/// `service_gpio_devices` lives inside the phase-1 body that
/// `per_cycle_tick_is_trivial` skips, so a device needing that pass makes the
/// tick non-trivial by definition. Before this, a rotary encoder / DHT22 on a
/// walk-deleted bus was silently inert: attach succeeded, `list_inputs`
/// advertised its channel, `set_input` returned Ok, and the pin never moved.
///
/// Buttons and pure edge-serviced displays (TM1637) are deliberate exceptions —
/// their levels are applied at the stimulus point
/// (`flush_gpio_device_inputs`) and on MMIO edges, not per cycle — so adding
/// one must NOT cost the bus its fast path. An open-drain matrix keypad and a
/// timer-owning part (HX711) still must. All halves are asserted here so none
/// can drift.
#[cfg(feature = "event-scheduler")]
#[test]
fn gpio_devices_decide_whether_the_per_cycle_tick_is_trivial() {
    use crate::bus::resident_device::BusResidentDevice;
    use crate::peripherals::components::declarative_gpio::DeclarativeGpioDevice;
    use crate::peripherals::gpio::GpioPort;

    let mut bus = SystemBus::empty();
    bus.legacy_walk_disabled = true;
    assert!(
        bus.per_cycle_tick_is_trivial(),
        "a bare walk-deleted bus has no per-cycle work"
    );

    // A button is level-driven on stimulus: the fast path survives.
    let manifest = SystemManifest::from_yaml(
        "name: fast-path\nchip: stm32f103\nboard_io:\n  - {id: btn, kind: button, signal: input, peripheral: gpio, pin: 13, active_high: false}",
    )
    .unwrap();
    bus.add_peripheral("gpio", 0x4800_0000, 0x400, None, Box::new(GpioPort::new()));
    bus.attach_board_io_buttons(&manifest).unwrap();
    assert_eq!(bus.gpio_devices_of::<DeclarativeGpioDevice>().count(), 1);
    assert!(!bus.gpio_devices[0].needs_per_cycle_service());
    assert!(bus.device_pin_pads.is_empty());
    assert!(
        bus.per_cycle_tick_is_trivial(),
        "a button must not cost the bus its walk-free fast path"
    );

    // A TM1637 is pure edge-serviced (no open-drain sampling): attaching one
    // must KEEP the fast path.
    let tm_desc = labwired_config::DeviceDescriptor::embedded("tm1637-7seg")
        .unwrap()
        .unwrap();
    let tm = DeclarativeGpioDevice::new(
        "tm".into(),
        &tm_desc,
        vec![
            crate::peripherals::components::declarative_gpio::BoundPin {
                role: "CLK".into(),
                addr: 0x4800_0014,
                bit: 8,
            },
            crate::peripherals::components::declarative_gpio::BoundPin {
                role: "DIO".into(),
                addr: 0x4800_0414,
                bit: 9,
            },
        ],
        vec![],
        1_000_000,
        crate::peripherals::components::declarative_i2c::owned_channels(&tm_desc),
    )
    .unwrap();
    assert!(
        !BusResidentDevice::needs_per_cycle_service(&tm),
        "tm1637 stays edge-serviced"
    );
    bus.gpio_devices.push(Box::new(tm));
    assert!(
        bus.per_cycle_tick_is_trivial(),
        "a TM1637 must not cost the bus its walk-free fast path"
    );

    // A keypad samples open-drain row/col nets: it keeps the per-cycle pass.
    let row_odr: [(u64, u8); 4] = std::array::from_fn(|r| (0x4800_0014, r as u8));
    let col_idr: [(u64, u8); 4] = std::array::from_fn(|c| (0x4800_0410, c as u8));
    let kp_desc = labwired_config::DeviceDescriptor::embedded("keypad")
        .unwrap()
        .unwrap();
    let bind = |role: &str, pads: [(u64, u8); 4]| {
        pads.into_iter()
            .enumerate()
            .map(
                |(i, (addr, bit))| crate::peripherals::components::declarative_gpio::BoundPin {
                    role: format!("{role}[{i}]"),
                    addr,
                    bit,
                },
            )
            .collect()
    };
    let pad = DeclarativeGpioDevice::new(
        "kp".into(),
        &kp_desc,
        bind("rows", row_odr),
        bind("cols", col_idr),
        1_000_000,
        crate::peripherals::components::declarative_i2c::owned_channels(&kp_desc),
    )
    .unwrap();
    assert!(
        BusResidentDevice::needs_per_cycle_service(&pad),
        "open-drain matrix sampling needs the tick"
    );
    bus.gpio_devices.push(Box::new(pad));
    assert!(
        !bus.per_cycle_tick_is_trivial(),
        "a keypad must cost the bus its walk-free fast path"
    );

    // Clear keypad so the HX711 half is not confounded; re-seed button.
    bus.gpio_devices.clear();
    bus.attach_board_io_buttons(&manifest).unwrap();

    // HX711 owns a timer: the fast path must yield.
    let hx_desc = labwired_config::DeviceDescriptor::embedded("hx711")
        .unwrap()
        .unwrap();
    let hx = DeclarativeGpioDevice::new(
        "hx".into(),
        &hx_desc,
        vec![crate::peripherals::components::declarative_gpio::BoundPin {
            role: "SCK".into(),
            addr: 0x4800_0014,
            bit: 8,
        }],
        vec![crate::peripherals::components::declarative_gpio::BoundPin {
            role: "DOUT".into(),
            addr: 0x4800_0410,
            bit: 0,
        }],
        1_000_000,
        crate::peripherals::components::declarative_i2c::owned_channels(&hx_desc),
    )
    .unwrap();
    bus.gpio_devices.push(Box::new(hx));
    assert!(
        !bus.per_cycle_tick_is_trivial(),
        "a device needing the per-tick service pass makes the tick non-trivial"
    );
}

/// A rotary encoder's only clock is its own timers, so it is serviced at its
/// next deadline rather than on every tick: it must NOT cost the bus its
/// walk-free fast path, yet it must put every contact edge on exactly the
/// cycle the every-cycle service put it. Dense (boundary every cycle) and
/// sparse (boundary only at `next_resident_edge_deadline_cycle`) runs are
/// compared edge for edge; a part that missed a deadline would lose edges.
#[test]
fn a_timer_only_encoder_keeps_the_fast_path_and_its_exact_edge_cycles() {
    use crate::peripherals::components::declarative_gpio::{BoundPin, DeclarativeGpioDevice};
    use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
    use crate::sim_input::SimInput;

    const DIN: u64 = 0x4003_C090 + 0x14;
    const HZ: u64 = 78_000_000;
    let build = || {
        let mut bus = SystemBus::empty();
        bus.legacy_walk_disabled = true;
        bus.add_peripheral(
            "gpioc",
            0x4003_C090,
            0x30,
            None,
            Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Efr32s2)),
        );
        let desc = labwired_config::DeviceDescriptor::embedded("rotary_encoder")
            .unwrap()
            .unwrap();
        let pin = |role: &str, bit: u8| BoundPin {
            role: role.into(),
            addr: DIN,
            bit,
        };
        let enc = DeclarativeGpioDevice::new(
            "enc".into(),
            &desc,
            vec![],
            vec![pin("a", 5), pin("b", 7)],
            HZ,
            crate::peripherals::components::declarative_i2c::owned_channels(&desc),
        )
        .unwrap();
        bus.gpio_devices.push(Box::new(enc));
        bus
    };
    let level = |bus: &SystemBus| {
        let w = bus.read_u32(DIN).unwrap();
        ((w >> 5) & 1, (w >> 7) & 1)
    };

    // Without the scheduler every model is on the walk, so no bus is trivial.
    assert_eq!(
        build().per_cycle_tick_is_trivial(),
        crate::cycle_clock::event_scheduler_enabled(),
        "a timer-only encoder is deadline-serviced and must keep the walk-free fast path"
    );

    // Boundaries 0..END; the stimulus lands at TURN_AT, as the CLI applies it
    // between boundaries.
    const END: u64 = 1_800_000;
    const TURN_AT: u64 = 100_000;
    let edges = |dense: bool| {
        let mut bus = build();
        let mut edges = vec![(0u64, (0u32, 0u32))];
        let mut last = level(&bus);
        let mut cycle = 0u64;
        let mut turned = false;
        while cycle < END {
            if !turned && cycle >= TURN_AT {
                turned = true;
                bus.gpio_devices_of_mut::<DeclarativeGpioDevice>()
                    .next()
                    .unwrap()
                    .set_input("position", 3.0)
                    .unwrap();
            }
            bus.set_current_cycle(cycle);
            let _ = bus.tick_peripherals_fully();
            bus.service_resident_scheduled_edges();
            let now = level(&bus);
            if now != last {
                edges.push((cycle, now));
                last = now;
            }
            cycle = if dense {
                cycle + 1
            } else {
                let mut next = bus
                    .next_resident_edge_deadline_cycle()
                    .map_or(END, |d| d.max(cycle + 1));
                if !turned {
                    next = next.min(TURN_AT);
                }
                next.min(END)
            };
        }
        edges
    };
    let dense = edges(true);
    assert!(
        dense.len() > 4,
        "the turn must produce contact edges, got {dense:?}"
    );
    assert_eq!(
        edges(false),
        dense,
        "deadline service must reproduce the every-cycle edges exactly"
    );
}

#[test]
fn gpio_device_startup_reads_native_open_drain_level() {
    use crate::peripherals::components::declarative_gpio::DeclarativeGpioDevice;

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f103.yaml")).unwrap();
    let manifest = SystemManifest::from_yaml("name: startup-test\nchip: stm32f103").unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    bus.write_u32(0x4002_1018, 1 << 2).unwrap(); // Enable GPIOA.
    bus.write_u32(0x4001_0800, 0x4444_4442).unwrap(); // PA0 is an output.
    bus.write_u32(0x4001_080c, 1).unwrap(); // PA0 is high before attachment.

    let desc = labwired_config::DeviceDescriptor::from_yaml(
        r#"
type: startup-test
behavior:
  primitive: gpio_device
  pins: { DIO: host_pin }
  outputs: [DIO]
  pin_sampling: { DIO: open_drain_release }
  vars: { boot: -1 }
  rules:
    - on: start
      do:
        - { var: { name: boot, value: "pin(DIO)" } }
        - { pin: DIO, level: "1" }
"#,
    )
    .unwrap();
    let ext = serde_yaml::from_str(
        "id: startup-test\ntype: startup-test\nconnection: gpio\nconfig: { host_pin: PA0, DIO: PA1 }",
    )
    .unwrap();
    bus.attach_declarative_device(&ext, &desc).unwrap();
    let device = bus
        .gpio_devices_of::<DeclarativeGpioDevice>()
        .next()
        .unwrap();
    assert_eq!(device.rule_machine().var("boot"), 1);
    assert_ne!(bus.read_u32(0x4001_0808).unwrap() & (1 << 1), 0);
}

#[test]
fn gpio_list_roles_bind_arbitrary_counts_and_preserve_scalar_bidirectional_roles() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let chip = ChipDescriptor::from_file(root.join("../../configs/chips/stm32f103.yaml")).unwrap();
    let manifest: SystemManifest =
        serde_yaml::from_str("name: list-test\nchip: unused\nboard_io: []").unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let desc = labwired_config::DeviceDescriptor::from_yaml(
        r#"
type: list-test
behavior:
  primitive: gpio_device
  pins:
    rows: [r0_pin, r1_pin, r2_pin]
    cols: { config: col_pins, count: 2 }
    DIO: host_data
  outputs: ["cols[0]", "cols[1]", DIO]
  rules:
    - on: { pins: ["rows[0]", "rows[1]", "rows[2]", DIO] }
      do:
        - { pin: "cols[0]", level: "pin(rows[2])" }
        - { pin: "cols[1]", level: "pin(rows[0])" }
        - { pin: DIO, level: "pin(DIO)" }
"#,
    )
    .unwrap();
    let ext: labwired_config::ExternalDevice = serde_yaml::from_str(
        r#"
id: list-test
type: list-test
connection: gpio
config:
  r0_pin: PA0
  r1_pin: PA1
  r2_pin: PA2
  col_pins: [PA4, PA5]
  host_data: PA3
  DIO: PA6
"#,
    )
    .unwrap();
    bus.attach_declarative_device(&ext, &desc).unwrap();
    bus.write_u32(0x4002_1018, 1 << 2).unwrap();
    for (rows, expected) in [(0b1100, 0b101), (0b0001, 0b010)] {
        bus.write_u32(0x4001_080c, rows).unwrap();
        bus.service_gpio_devices();
        assert_eq!((bus.read_u32(0x4001_0808).unwrap() >> 4) & 7, expected);
    }
    for list in ["[PA4]", "[PA4, PA5, PA6]", "[PA4, {}]"] {
        let mut invalid = ext.clone();
        invalid
            .config
            .insert("col_pins".into(), serde_yaml::from_str(list).unwrap());
        assert!(
            bus.attach_declarative_device(&invalid, &desc).is_err(),
            "must reject {list}"
        );
    }
}

#[test]
fn stm32v2_released_output_ignores_stale_low_odr_only_in_input_mode() {
    use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};

    const MODER: u64 = 0x4800_0000;
    const PUPDR: u64 = MODER + 0x0c;
    const IDR: u64 = MODER + 0x10;
    const ODR: u64 = MODER + 0x14;
    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "gpioa",
        MODER,
        0x400,
        None,
        Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)),
    );

    // Both rows drive low, then PA4 becomes an input with a pull-up.
    bus.write_u32(MODER, (1 << 8) | (1 << 10)).unwrap();
    bus.write_u32(ODR, 0).unwrap();
    bus.write_u32(PUPDR, 1 << 8).unwrap();
    bus.write_u32(MODER, 1 << 10).unwrap();
    assert_eq!(bus.read_u32(IDR).unwrap() & 0x30, 1 << 4);
    assert_eq!(DevicePins::output_bit(&bus, ODR, 4), Some(false));
    assert_eq!(DevicePins::released_output_bit(&bus, ODR, 5), Some(false));
    assert_eq!(DevicePins::released_output_bit(&bus, ODR, 4), Some(true));

    // Output, alternate function and analog retain latch sampling.
    for mode in [1, 2, 3] {
        bus.write_u32(MODER, mode << 8).unwrap();
        for high in [false, true] {
            bus.write_u32(ODR, u32::from(high) << 4).unwrap();
            assert_eq!(DevicePins::released_output_bit(&bus, ODR, 4), Some(high));
        }
    }
}

#[test]
fn released_output_sampling_is_electrical_not_a_register_offset_guess() {
    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "gpio",
        0x6000_4000,
        0x1000,
        None,
        Box::new(crate::peripherals::esp32c3::gpio::Esp32c3Gpio::new()),
    );
    assert_eq!(
        DevicePins::released_output_bit(&bus, 0x6000_4004, 4),
        Some(true)
    );
    bus.write_u32(0x6000_4020, 1 << 4).unwrap();
    assert_eq!(
        DevicePins::released_output_bit(&bus, 0x6000_4004, 4),
        Some(false)
    );
    bus.write_u32(0x6000_4004, 1 << 4).unwrap();
    assert_eq!(
        DevicePins::released_output_bit(&bus, 0x6000_4004, 4),
        Some(true)
    );
    bus.add_peripheral(
        "gpioa",
        0x4800_0000,
        0x400,
        None,
        Box::new(crate::peripherals::gpio::GpioPort::new_with_layout(
            crate::peripherals::gpio::GpioRegisterLayout::Stm32V2,
        )),
    );
    // PA4 is an output even though the word at ODR + 0x1C is zero.
    bus.write_u32(0x4800_0000, 1 << 8).unwrap();
    assert_eq!(
        DevicePins::released_output_bit(&bus, 0x4800_0014, 4),
        Some(false)
    );
}

/// The pad brackets at the MMIO write choke resolve their peripherals from
/// indices cached in `rebuild_peripheral_ranges` rather than by downcasting the
/// written peripheral on every write.
///
/// That trades a type check for a cache, and a cache has a failure mode the
/// downcast did not: staying `None`. A bracket that never fires is silent —
/// the write still succeeds, only the pad-level push to the logic tap goes
/// missing — so this pins the resolution itself rather than waiting for a
/// waveform assertion somewhere downstream to notice.
#[test]
fn the_pad_bracket_indices_resolve_on_a_bus_that_has_them() {
    use crate::peripherals::rp2040::io_bank0::Rp2040IoBank0;
    use crate::peripherals::rp2040::sio::Rp2040Sio;

    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "io_bank0",
        0x4001_4000,
        0x1000,
        None,
        Box::new(Rp2040IoBank0::new()),
    );
    bus.add_peripheral("sio", 0xD000_0000, 0x1000, None, Box::new(Rp2040Sio::new()));
    bus.refresh_peripheral_index();

    let io_bank0 = bus.find_peripheral_index_by_name("io_bank0").unwrap();
    let sio = bus.find_peripheral_index_by_name("sio").unwrap();
    assert_eq!(
        bus.rp2040_io_bank0_idx,
        Some(io_bank0),
        "IO_BANK0 index not cached; every FUNCSEL write would skip its bracket"
    );
    assert_eq!(bus.rp2040_sio_idx, Some(sio), "SIO index not cached");

    // And the bracket actually arms for that index, and only that index.
    assert_eq!(
        bus.begin_rp2040_io_bank0_write(io_bank0),
        Some(sio),
        "a write to IO_BANK0 must snapshot the SIO tap"
    );
    assert_eq!(
        bus.begin_rp2040_io_bank0_write(sio),
        None,
        "a write to anything else must not"
    );

    // A cached index can go stale in a way a live `position()` never could.
    // The hook must then find nothing, not panic: this is reachable from any
    // MMIO write, so an index-out-of-bounds here would take down a running
    // simulation rather than quietly skipping a pad-level push.
    bus.rp2040_sio_idx = Some(usize::MAX);
    assert_eq!(
        bus.begin_rp2040_io_bank0_write(io_bank0),
        None,
        "a stale partner index degrades to no bracket"
    );

    // A slot that used to be IO_BANK0 and was replaced without a rebuild must
    // not still take the bracket. The old downcast returned None here.
    bus.rp2040_sio_idx = Some(sio);
    bus.peripherals[io_bank0].dev = Box::new(crate::peripherals::timer::Timer::new());
    assert_eq!(
        bus.begin_rp2040_io_bank0_write(io_bank0),
        None,
        "a swapped slot is no longer an IO_BANK0"
    );
}

/// The write choke now asks `pad_brackets_present()` once instead of making four
/// bracket calls that answer "not mine". That predicate decides whether the
/// brackets run at all, so a wrong answer is silent in both directions: false on
/// a bus that needs them drops pad-level pushes, true on one that does not puts
/// the four calls back.
#[test]
fn pad_brackets_present_follows_the_peripherals() {
    use crate::peripherals::rp2040::io_bank0::Rp2040IoBank0;
    use crate::peripherals::timer::Timer;

    let mut bare = SystemBus::new();
    bare.add_peripheral("timer", 0x4000_0000, 0x1000, None, Box::new(Timer::new()));
    bare.refresh_peripheral_index();
    assert!(
        !bare.pad_brackets_present(),
        "a bus with neither a C3 IO_MUX nor an RP2040 IO_BANK0 must skip the brackets"
    );

    let mut with_rp = SystemBus::new();
    with_rp.add_peripheral(
        "io_bank0",
        0x4001_4000,
        0x1000,
        None,
        Box::new(Rp2040IoBank0::new()),
    );
    with_rp.refresh_peripheral_index();
    assert!(
        with_rp.pad_brackets_present(),
        "an RP2040 IO_BANK0 alone must keep the brackets live"
    );
}

/// The other half of the pair: a bus with neither peripheral must leave both
/// indices `None`, which is what makes the hook free on every other board.
#[test]
fn the_pad_bracket_indices_stay_none_on_a_bus_without_them() {
    use crate::peripherals::timer::Timer;

    let mut bus = SystemBus::new();
    bus.add_peripheral("timer", 0x4000_0000, 0x1000, None, Box::new(Timer::new()));
    bus.refresh_peripheral_index();

    assert_eq!(bus.rp2040_io_bank0_idx, None);
    assert_eq!(bus.rp2040_sio_idx, None);
    assert_eq!(bus.esp32c3_io_mux_idx, None);
    assert_eq!(bus.esp32c3_gpio_idx, None);
    assert_eq!(
        bus.begin_rp2040_io_bank0_write(0),
        None,
        "index 0 is the timer, not an IO_BANK0"
    );
    assert_eq!(bus.begin_esp32c3_io_mux_write(0), None);
}

/// A word store into Xtensa RAM skips the MMIO hooks, and must still tell an
/// observer. The fast path returns before the shared notify that every other
/// peripheral store uses, so this is the line that would go quiet.
#[test]
fn plain_memory_word_store_still_notifies_observers() {
    use std::sync::{Arc, Mutex};

    #[derive(Debug)]
    struct Rec(Arc<Mutex<Vec<u64>>>);
    impl crate::SimulationObserver for Rec {
        fn on_memory_write(&self, addr: u64, _old: u8, _new: u8) {
            self.0.lock().unwrap().push(addr);
        }
    }

    let writes = Arc::new(Mutex::new(Vec::new()));
    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "dram",
        0x3FFB_0000,
        0x1000,
        None,
        Box::new(crate::system::xtensa::RamPeripheral::new(0x1000)),
    );
    bus.refresh_peripheral_index();
    bus.add_observer(Arc::new(Rec(writes.clone())));

    bus.write_u32(0x3FFB_0010, 0xA1B2_C3D4).unwrap();
    let got = writes.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![0x3FFB_0010, 0x3FFB_0011, 0x3FFB_0012, 0x3FFB_0013],
        "a plain-memory word store must still report each byte"
    );
    assert_eq!(bus.read_u32(0x3FFB_0010).unwrap(), 0xA1B2_C3D4);
}

// ─── uds-tester evidence: ISO-TP sequence, FlowControl, transcript, delay ───

/// The CAN frames the tester put on the bus (the ECU's `rx` side).
fn tester_sent_frames(bus: &SystemBus) -> Vec<Vec<u8>> {
    bus.bus_trace_snapshot()
        .into_iter()
        .filter_map(|e| match e.payload {
            BusPayload::Can {
                direction: bus_trace::BusDir::Rx,
                data,
                ..
            } => Some(data),
            _ => None,
        })
        .collect()
}

#[test]
fn uds_tester_accepts_in_sequence_consecutive_frames() {
    let mut bus = bus_with_script(&[("22 F1 A0", "62 F1 A0 01 02 03 04 05 06 07")]);
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x10, 0x0A, 0x62, 0xF1, 0xA0, 0x01, 0x02, 0x03],
    );
    bus.service_can_uds_testers();
    assert_eq!(
        bus.can_uds_testers[0].state,
        CanUdsTesterState::AwaitMultiResp
    );
    inject_ecu_reply(&mut bus, 0x222, &[0x21, 0x04, 0x05, 0x06, 0x07]);
    bus.service_can_uds_testers();
    let t = &bus.can_uds_testers[0];
    assert_eq!(t.state, CanUdsTesterState::Done, "failure: {:?}", t.failure);
    assert_eq!(t.transcript.len(), 1);
    assert!(t.transcript[0].passed);
    assert_eq!(t.transcript[0].response_frames, 2, "FF + one CF");
}

/// Negative twin of the test above: the same exchange with the CF's sequence
/// number skipped must fail, not silently reassemble a corrupt PDU.
#[test]
fn uds_tester_rejects_out_of_sequence_consecutive_frame() {
    let mut bus = bus_with_script(&[("22 F1 A0", "62 F1 A0 01 02 03 04 05 06 07")]);
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x10, 0x0A, 0x62, 0xF1, 0xA0, 0x01, 0x02, 0x03],
    );
    bus.service_can_uds_testers();
    inject_ecu_reply(&mut bus, 0x222, &[0x22, 0x04, 0x05, 0x06, 0x07]);
    bus.service_can_uds_testers();
    let t = &bus.can_uds_testers[0];
    assert_eq!(t.state, CanUdsTesterState::Failed);
    let failure = t.failure.as_deref().unwrap_or("");
    assert!(
        failure.contains("out of sequence (expected SN 1, got 2)"),
        "failure: {failure}"
    );
    assert!(!t.transcript[0].passed);
    assert_eq!(t.transcript[0].failure.as_deref(), Some(failure));
}

#[test]
fn uds_tester_answers_first_frame_with_the_configured_flow_control() {
    for (fc, expect_sent) in [
        (CanUdsTester::DEFAULT_FLOW_CONTROL.to_vec(), true),
        (vec![0x32, 0x00, 0x00], true),
        (Vec::new(), false),
    ] {
        let mut bus = bus_with_script(&[("22 F1 A0", "62 F1 A0")]);
        bus.can_uds_testers[0].flow_control = fc.clone();
        inject_ecu_reply(
            &mut bus,
            0x222,
            &[0x10, 0x0A, 0x62, 0xF1, 0xA0, 0x01, 0x02, 0x03],
        );
        bus.service_can_uds_testers();
        let sent = tester_sent_frames(&bus);
        assert_eq!(
            sent.iter()
                .any(|f| f.first().map(|b| b & 0xF0) == Some(0x30)),
            expect_sent,
            "flow_control {fc:02X?}: tester sent {sent:02X?}"
        );
        if expect_sent {
            assert_eq!(
                sent.last(),
                Some(&fc),
                "the FC on the bus is the configured one"
            );
        }
    }
}

#[test]
fn uds_tester_timeout_names_the_missing_frame() {
    let mut bus = bus_with_script(&[("22 F1 A0", "62 F1 A0")]);
    bus.can_uds_testers[0].max_ticks = 5;
    inject_ecu_reply(
        &mut bus,
        0x222,
        &[0x10, 0x0A, 0x62, 0xF1, 0xA0, 0x01, 0x02, 0x03],
    );
    for _ in 0..10 {
        bus.service_can_uds_testers();
    }
    let t = &bus.can_uds_testers[0];
    assert_eq!(t.state, CanUdsTesterState::Failed);
    assert!(
        t.failure
            .as_deref()
            .unwrap_or("")
            .contains("waiting for the ECU's ConsecutiveFrames"),
        "failure: {:?}",
        t.failure
    );
}

#[test]
fn uds_tester_transcript_stamps_request_and_response_cycles() {
    // bus_with_steps services once at cycle 0: step 0's request goes out then.
    let mut bus = bus_with_steps(vec![
        UdsStep {
            send: vec![0x10, 0x03],
            expect: SystemBus::parse_expect("50 03"),
            expect_nrc: None,
            delay_us: 0,
        },
        UdsStep {
            send: vec![0x2E, 0x01, 0x23],
            expect: Vec::new(),
            expect_nrc: Some(0x31),
            delay_us: 0,
        },
    ]);
    bus.set_current_cycle(150);
    inject_ecu_reply(&mut bus, 0x222, &[0x02, 0x50, 0x03]);
    bus.service_can_uds_testers();
    bus.set_current_cycle(260);
    inject_ecu_reply(&mut bus, 0x222, &[0x03, 0x7F, 0x2E, 0x31]);
    bus.service_can_uds_testers();

    let t = &bus.can_uds_testers[0];
    assert_eq!(t.state, CanUdsTesterState::Done, "failure: {:?}", t.failure);
    let ex = &t.transcript;
    assert_eq!(ex.len(), 2);
    assert_eq!((ex[0].request_cycle, ex[0].response_cycle), (0, Some(150)));
    assert_eq!(ex[0].response.as_deref(), Some(&[0x50, 0x03][..]));
    assert_eq!(ex[1].expected, "NRC 7F 2E 31");
    // With no delay_us the next request goes out on the tick the response
    // completed.
    assert_eq!(
        (ex[1].request_cycle, ex[1].response_cycle),
        (150, Some(260))
    );
    assert!(ex.iter().all(|e| e.passed));

    let ev = bus.uds_evidence().expect("a tester is attached");
    assert_eq!(ev.testers[0].steps_passed, 2);
    assert_eq!(ev.testers[0].result, "done");
    let requests: Vec<&str> = ev
        .frames
        .iter()
        .filter(|f| f.direction == "tester->ecu")
        .map(|f| f.uds.as_str())
        .collect();
    assert_eq!(
        requests,
        ["DiagnosticSessionControl", "WriteDataByIdentifier"]
    );
}

#[test]
fn uds_tester_waits_the_step_delay_before_sending() {
    // Step 0's request goes out inside bus_with_steps, at cycle 0.
    let mut bus = bus_with_steps(vec![
        UdsStep {
            send: vec![0x11, 0x01],
            expect: SystemBus::parse_expect("51 01"),
            expect_nrc: None,
            delay_us: 0,
        },
        UdsStep {
            send: vec![0x3E, 0x00],
            expect: SystemBus::parse_expect("7E 00"),
            expect_nrc: None,
            delay_us: 100,
        },
    ]);
    bus.cpu_hz = 1_000_000; // 1 cycle = 1 µs
    bus.can_uds_testers[0].max_ticks = 3;
    inject_ecu_reply(&mut bus, 0x222, &[0x02, 0x51, 0x01]);
    bus.set_current_cycle(20);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Start);
    // Many ticks inside the pause: no request, and no timeout either.
    for c in 21..110 {
        bus.set_current_cycle(c);
        bus.service_can_uds_testers();
    }
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::Start);
    assert_eq!(bus.can_uds_testers[0].transcript.len(), 1);
    bus.set_current_cycle(120);
    bus.service_can_uds_testers();
    assert_eq!(bus.can_uds_testers[0].state, CanUdsTesterState::AwaitResp);
    assert_eq!(bus.can_uds_testers[0].transcript[1].request_cycle, 120);
}

#[test]
fn cpu_store_to_fault_flash_faults_and_records() {
    let mut bus = SystemBus::new();
    bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
    bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
    bus.memory_policy.flash = crate::bus::CpuWritePolicy::Fault;
    bus.memory_policy.cycle = 42;
    bus.memory_policy.note_pc(0x0800_006C);
    let err = bus.write_u8(0x0800_1000, 0xAB).unwrap_err();
    assert!(matches!(
        err,
        crate::SimulationError::MemoryViolation(0x0800_1000)
    ));
    let first = bus
        .memory_policy
        .first_flash
        .as_ref()
        .expect("first violation recorded");
    assert_eq!(first.cycle, 42);
    assert_eq!(first.pc, Some(0x0800_006C));
    assert_eq!(bus.memory_policy.violations_flash, 1);
    // The byte was NOT committed (flash is erased-filled 0xFF).
    assert_eq!(bus.flash.read_u8(0x0800_1000), Some(0xFF));
    // Both wider widths gate too.
    assert!(bus.write_u16(0x0800_1002, 0x1234).is_err());
    assert!(bus.write_u32(0x0800_1004, 0x1234_5678).is_err());
}

#[test]
fn set_current_cycle_mirrors_into_memory_policy() {
    let mut bus = SystemBus::new();
    bus.set_current_cycle(1234);
    assert_eq!(bus.memory_policy.cycle, 1234);
}

#[test]
fn cpu_store_to_warn_flash_commits_and_records() {
    let mut bus = SystemBus::new();
    bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
    bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
    bus.memory_policy.flash = crate::bus::CpuWritePolicy::Warn;
    bus.write_u8(0x0800_1000, 0xAB).unwrap();
    assert_eq!(bus.flash.read_u8(0x0800_1000), Some(0xAB));
    assert_eq!(bus.memory_policy.violations_flash, 1);
}

#[test]
fn default_policy_remains_byte_identical() {
    let mut bus = SystemBus::new();
    bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
    bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
    bus.write_u8(0x0800_1000, 0xAB).unwrap();
    assert!(bus.memory_policy.report().is_none());
    assert_eq!(
        bus.flash.read_u8(0x0800_1000),
        Some(0xAB),
        "default policy must commit the byte"
    );
    assert_eq!(bus.memory_policy.violations_flash, 0);
}

#[test]
fn dma_writes_bypass_the_cpu_policy() {
    let mut bus = SystemBus::new();
    bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
    bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
    bus.memory_policy.ram = crate::bus::CpuWritePolicy::Fault;

    let write = crate::DmaRequest {
        src_addr: 0,
        addr: 0x2000_0020,
        val: 0xAB,
        direction: crate::DmaDirection::Write,
        transform: None,
        remaining: None,
    };
    bus.execute_dma_request(&write).unwrap();
    assert_eq!(bus.ram.read_u8(0x2000_0020), Some(0xAB));

    bus.ram.write_u8(0x2000_0010, 0x5A);
    let copy = crate::DmaRequest {
        src_addr: 0x2000_0010,
        addr: 0x2000_0030,
        val: 0,
        direction: crate::DmaDirection::Copy,
        transform: Some(crate::DmaUnitTransform {
            src_width: 4,
            dst_width: 4,
            pam: 0,
            sbx: false,
            dbx: false,
            dhx: false,
        }),
        remaining: None,
    };
    bus.execute_dma_request(&copy).unwrap();
    assert_eq!(bus.ram.read_u8(0x2000_0030), Some(0x5A));

    assert_eq!(bus.memory_policy.violations_ram, 0);
}

#[test]
fn cpu_store_u64_obeys_ram_policy() {
    let mut bus = SystemBus::new();
    bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
    bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
    bus.memory_policy.ram = crate::bus::CpuWritePolicy::Fault;
    let err = crate::Bus::write_u64(&mut bus, 0x2000_0100, 0xDEAD_BEEF_DEAD_BEEF).unwrap_err();
    assert!(matches!(
        err,
        crate::SimulationError::MemoryViolation(0x2000_0100)
    ));
    assert_eq!(bus.memory_policy.violations_ram, 1);
    assert_eq!(bus.ram.read_u32(0x2000_0100), Some(0));
    assert_eq!(bus.ram.read_u32(0x2000_0104), Some(0));

    bus.memory_policy.ram = crate::bus::CpuWritePolicy::Allow;
    crate::Bus::write_u64(&mut bus, 0x2000_0100, 0xDEAD_BEEF_DEAD_BEEF).unwrap();
    assert_eq!(bus.ram.read_u32(0x2000_0100), Some(0xDEAD_BEEF));
    assert_eq!(bus.ram.read_u32(0x2000_0104), Some(0xDEAD_BEEF));
}

#[test]
fn ram_cpu_writes_gated_tracks_the_policy() {
    let mut bus = SystemBus::new();
    assert!(!bus.ram_cpu_writes_gated());
    bus.memory_policy.ram = crate::bus::CpuWritePolicy::Warn;
    assert!(bus.ram_cpu_writes_gated());
    bus.memory_policy.ram = crate::bus::CpuWritePolicy::Fault;
    assert!(bus.ram_cpu_writes_gated());
}

#[test]
fn riscv_spin_commit_refused_under_ram_policy() {
    let mut bus = SystemBus::new();
    bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
    bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
    bus.memory_policy.ram = crate::bus::CpuWritePolicy::Fault;

    assert!(!bus.commit_ram_store_spin(0x2000_0100, 0xDEAD_BEEF, 4));
    assert_eq!(bus.ram.read_u32(0x2000_0100), Some(0));
    assert_eq!(bus.memory_policy.violations_ram, 0);

    let err = bus.write_u32(0x2000_0100, 0xDEAD_BEEF).unwrap_err();
    assert!(matches!(
        err,
        crate::SimulationError::MemoryViolation(0x2000_0100)
    ));
    assert_eq!(bus.memory_policy.violations_ram, 1);
}

#[test]
fn host_writes_bypass_the_policy() {
    let mut bus = SystemBus::new();
    bus.flash = LinearMemory::new_erased(64 * 1024, 0x0800_0000);
    bus.ram = LinearMemory::new(16 * 1024, 0x2000_0000);
    bus.memory_policy.flash = crate::bus::CpuWritePolicy::Fault;
    bus.flash.write_u8(0x0800_1000, 0xAB); // loader path — direct LinearMemory
    assert_eq!(bus.flash.read_u8(0x0800_1000), Some(0xAB));
}

#[test]
fn debug_watch_store_latches_and_is_taken_once() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    assert_eq!(bus.take_debug_watch_hit(), None);
    bus.write_u32(0x2000_0104, 0xAABB_CCDD).unwrap();
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "a store past the watched range must not latch"
    );
    bus.write_u8(0x2000_0100, 0xAB).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_0100));
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "take consumes the hit exactly once"
    );
}

#[test]
fn debug_watch_u64_store_latches_too() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    crate::Bus::write_u64(&mut bus, 0x2000_0100, 0xDEAD_BEEF_DEAD_BEEF).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_0100));
}

#[test]
fn debug_watch_u16_store_latches_too() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    bus.write_u16(0x2000_0102, 0xBEEF).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_0102));
}

#[test]
fn debug_watch_latch_keeps_the_first_hit() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    assert!(bus.add_debug_watch(0x2000_0200, 4, false, true));
    bus.write_u32(0x2000_0100, 1).unwrap();
    bus.write_u32(0x2000_0200, 2).unwrap();
    assert_eq!(
        bus.take_debug_watch_hit(),
        Some(0x2000_0100),
        "a second in-range store must not overwrite the pending hit"
    );
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "the latch holds exactly the first hit"
    );
}

#[test]
fn debug_watch_read_u64_latches() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 8, true, false));
    let _ = crate::Bus::read_u64(&bus, 0x2000_0100).unwrap();
    assert_eq!(
        bus.take_debug_watch_hit(),
        Some(0x2000_0100),
        "a 64-bit CPU load (Cortex-A7 w=8) is watched like any other width"
    );
}

#[test]
fn debug_watch_latches_a_policy_rejected_store() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    bus.memory_policy.ram = crate::bus::CpuWritePolicy::Fault;
    assert!(bus.write_u32(0x2000_0100, 0xDEAD_BEEF).is_err());
    assert_eq!(
        bus.take_debug_watch_hit(),
        Some(0x2000_0100),
        "an attempted store latches even when the policy rejects it"
    );
}

#[test]
fn debug_watch_read_only_fires_on_loads() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0200, 8, true, false));
    let _ = bus.read_u32(0x2000_0200).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_0200));
    let _ = bus.read_u16(0x2000_0202).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_0202));
    let _ = bus.read_u8(0x2000_0206).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_0206));
    bus.write_u32(0x2000_0204, 0x1234_5678).unwrap();
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "a read-only watch must ignore stores inside its range"
    );
}

#[test]
fn debug_watch_2kib_range_is_one_watch() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0000, 2048, false, true));
    bus.write_u32(0x2000_07FC, 0x1122_3344).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_07FC));
}

#[test]
fn debug_watch_cap_is_16_and_remove_frees_a_slot() {
    let mut bus = SystemBus::new();
    for i in 0..16u64 {
        assert!(bus.add_debug_watch(0x2000_1000 + i * 16, 4, false, true));
    }
    assert!(
        !bus.add_debug_watch(0x2000_2000, 4, false, true),
        "17th watch is rejected at the cap"
    );
    assert!(
        !bus.add_debug_watch(0x2000_2000, 0, false, true),
        "zero-length watch is rejected"
    );
    assert!(
        !bus.add_debug_watch(0x2000_2000, 4097, false, true),
        "watches wider than 4 KiB are rejected"
    );
    assert!(bus.remove_debug_watch(0x2000_1000, 4, false, true));
    assert!(
        !bus.remove_debug_watch(0x2000_1000, 8, false, true),
        "a field mismatch is not a match"
    );
    assert!(bus.add_debug_watch(0x2000_2000, 4, false, true));
    bus.clear_debug_watches();
    assert!(
        !bus.remove_debug_watch(0x2000_2000, 4, false, true),
        "clear drops every watch"
    );
}

#[test]
fn debug_watch_clear_drops_a_pending_hit() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    bus.write_u8(0x2000_0100, 0xAB).unwrap();
    bus.clear_debug_watches();
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "a cleared watch cannot leave a stale hit to report"
    );
}

#[test]
fn debug_watch_remove_drops_an_uncovered_pending_hit() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true)); // A
    assert!(bus.add_debug_watch(0x2000_0200, 4, false, true)); // B

    // Hit on A; removing A leaves no watch covering the pending hit.
    bus.write_u8(0x2000_0100, 0xAB).unwrap();
    assert!(bus.remove_debug_watch(0x2000_0100, 4, false, true));
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "removing the hit watch clears the pending hit"
    );

    // Hit on B; removing an unrelated watch (A) keeps the covered hit ...
    bus.write_u8(0x2000_0200, 0xCD).unwrap();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    assert!(bus.remove_debug_watch(0x2000_0100, 4, false, true));
    assert_eq!(
        bus.take_debug_watch_hit(),
        Some(0x2000_0200),
        "a hit a remaining watch still covers survives an unrelated removal"
    );

    // ... and the hit is cleared once its own (only) covering watch goes.
    bus.write_u8(0x2000_0200, 0xEF).unwrap();
    assert!(bus.remove_debug_watch(0x2000_0200, 4, false, true));
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "removing the covering watch clears the pending hit"
    );
}

#[test]
fn debug_watch_remove_keeps_an_overlapping_hit() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    assert!(bus.add_debug_watch(0x2000_0100, 8, false, true));
    bus.write_u8(0x2000_0100, 0xAB).unwrap();
    assert!(bus.remove_debug_watch(0x2000_0100, 4, false, true));
    assert_eq!(
        bus.take_debug_watch_hit(),
        Some(0x2000_0100),
        "ANY remaining watch covering the address keeps the hit"
    );
}

#[test]
fn debug_watch_host_bypass_suppresses_latching() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 4, false, true));
    bus.debug_watch_host_bypass.set(true);
    bus.write_u8(0x2000_0100, 0xAB).unwrap();
    let _ = bus.read_u8(0x2000_0100).unwrap();
    let _ = crate::Bus::read_u64(&bus, 0x2000_0100).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), None);
    bus.debug_watch_host_bypass.set(false);
    bus.write_u8(0x2000_0100, 0xCD).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), Some(0x2000_0100));
}

#[test]
fn dma_transfers_do_not_latch_debug_watches() {
    let mut bus = SystemBus::new();
    assert!(bus.add_debug_watch(0x2000_0100, 8, true, true));

    // A DMA store into the watched range: the controller is its own bus
    // master, not the CPU, so the DWT-style watch must ignore it.
    let write = crate::DmaRequest {
        src_addr: 0,
        addr: 0x2000_0100,
        val: 0xAB,
        direction: crate::DmaDirection::Write,
        transform: None,
        remaining: None,
    };
    bus.execute_dma_request(&write).unwrap();
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "a DMA store must not latch a store watch"
    );

    // A DMA load from the watched range: same rule for the read side.
    let read = crate::DmaRequest {
        src_addr: 0,
        addr: 0x2000_0100,
        val: 0,
        direction: crate::DmaDirection::Read,
        transform: None,
        remaining: None,
    };
    bus.execute_dma_request(&read).unwrap();
    assert_eq!(
        bus.take_debug_watch_hit(),
        None,
        "a DMA load must not latch a read watch"
    );

    // The bypass must be restored: a CPU store still latches.
    bus.write_u8(0x2000_0100, 0xCD).unwrap();
    assert_eq!(
        bus.take_debug_watch_hit(),
        Some(0x2000_0100),
        "the DMA bypass must not leak into the CPU path"
    );
}

#[test]
fn debug_watch_default_bus_has_no_hit() {
    let mut bus = SystemBus::new();
    bus.write_u8(0x2000_0100, 0xAB).unwrap();
    let _ = bus.read_u32(0x2000_0100).unwrap();
    assert_eq!(bus.take_debug_watch_hit(), None);
}

// ── Flash-store owner ─────────────────────────────────────────────────────

type StoreLog = std::sync::Arc<std::sync::Mutex<Vec<(u64, u8, u32)>>>;

/// A peripheral that owns CPU stores into the flash region and answers each
/// with a scripted outcome, recording what it was offered.
#[derive(Debug)]
struct FlashStoreProbe {
    outcome: crate::FlashStoreOutcome,
    seen: StoreLog,
}

impl crate::Peripheral for FlashStoreProbe {
    fn read(&self, _offset: u64) -> crate::SimResult<u8> {
        Ok(0)
    }
    fn write(&mut self, _offset: u64, _value: u8) -> crate::SimResult<()> {
        Ok(())
    }
    fn owns_flash_stores(&self) -> bool {
        true
    }
    fn flash_cpu_store(
        &mut self,
        offset: u64,
        width: u8,
        value: u32,
        _existing: u32,
    ) -> crate::FlashStoreOutcome {
        self.seen.lock().unwrap().push((offset, width, value));
        self.outcome
    }
}

fn flash_owner_bus(outcome: Option<crate::FlashStoreOutcome>) -> (SystemBus, StoreLog) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut bus = SystemBus::empty();
    bus.flash = crate::memory::LinearMemory::new_erased(0x1000, 0x0);
    bus.ram = crate::memory::LinearMemory::new(0x1000, 0x2000_0000);
    if let Some(outcome) = outcome {
        bus.peripherals.push(PeripheralEntry {
            name: "flashctl".to_string(),
            base: 0x4000_0000,
            size: 0x1000,
            irq: None,
            dev: Box::new(FlashStoreProbe {
                outcome,
                seen: seen.clone(),
            }),
            ticks_remaining: 0,
            clock_gate: None,
        });
    }
    bus.rebuild_peripheral_ranges();
    (bus, seen)
}

#[test]
fn flash_store_owner_commit_keeps_the_direct_write() {
    let (mut bus, seen) = flash_owner_bus(Some(crate::FlashStoreOutcome::Commit));
    bus.write_u32(0x100, 0x1234_5678).unwrap();
    assert_eq!(bus.read_u32(0x100).unwrap(), 0x1234_5678);
    assert_eq!(seen.lock().unwrap().as_slice(), &[(0x100, 4, 0x1234_5678)]);
}

#[test]
fn flash_store_owner_consumed_drops_the_store() {
    let (mut bus, seen) = flash_owner_bus(Some(crate::FlashStoreOutcome::Consumed));
    bus.write_u8(0x20, 0xBB).unwrap();
    bus.write_u16(0x30, 0xBEEF).unwrap();
    bus.write_u32(0x40, 0xDEAD_BEEF).unwrap();
    assert_eq!(bus.read_u32(0x20).unwrap(), 0xFFFF_FFFF);
    assert_eq!(bus.read_u32(0x30).unwrap(), 0xFFFF_FFFF);
    assert_eq!(bus.read_u32(0x40).unwrap(), 0xFFFF_FFFF);
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[(0x20, 1, 0xBB), (0x30, 2, 0xBEEF), (0x40, 4, 0xDEAD_BEEF)]
    );
}

#[test]
fn flash_store_owner_program_only_clears_bits() {
    let (mut bus, _) = flash_owner_bus(Some(crate::FlashStoreOutcome::Program));
    bus.write_u32(0x100, 0xF0F0_F0F0).unwrap();
    assert_eq!(bus.read_u32(0x100).unwrap(), 0xF0F0_F0F0);
    bus.write_u32(0x100, 0x0FF0_0FF0).unwrap();
    assert_eq!(bus.read_u32(0x100).unwrap(), 0x00F0_00F0, "existing & new");
    bus.write_u16(0x104, 0x1234).unwrap();
    assert_eq!(bus.read_u16(0x104).unwrap(), 0x1234);
    bus.write_u8(0x106, 0x0F).unwrap();
    assert_eq!(bus.read_u8(0x106).unwrap(), 0x0F);
}

#[test]
fn flash_store_owner_is_not_offered_ram_or_device_writes() {
    let (mut bus, seen) = flash_owner_bus(Some(crate::FlashStoreOutcome::Consumed));
    bus.write_u32(0x2000_0010, 7).unwrap();
    assert_eq!(bus.read_u32(0x2000_0010).unwrap(), 7);
    crate::with_device_write_bypass(&mut bus, |b| b.write_u32(0x80, 0).unwrap());
    assert_eq!(
        bus.read_u32(0x80).unwrap(),
        0,
        "the controller's own programming reaches the array"
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn bus_without_a_flash_store_owner_commits_as_before() {
    let (mut bus, _) = flash_owner_bus(None);
    assert!(bus.flash_store_owner_idx.is_none());
    bus.write_u32(0x100, 0x1234_5678).unwrap();
    bus.write_u32(0x100, 0xFFFF_0000).unwrap();
    assert_eq!(
        bus.read_u32(0x100).unwrap(),
        0xFFFF_0000,
        "plain overwrite, no AND"
    );
}

/// A GPIO observer on STM32 must receive *real BSRR output edges*, not just
/// an ESP32 GPIO-number parse or synthetic motor telemetry. The A1 mini's
/// four A4988 channels use STM32F411 PB0..PB12 in this exact configuration.
#[test]
fn stm32f4_step_dir_kit_counts_firmware_gpio_edges() {
    use crate::peripherals::components::declarative_stepper::DeclarativeStepper;
    use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
    use crate::peripherals::kit::AttachCtx;

    const GPIOB: u64 = 0x4002_0400;
    const BSRR: u64 = GPIOB + 0x18;
    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "gpiob",
        GPIOB,
        0x400,
        None,
        Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)),
    );
    bus.refresh_peripheral_index();

    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: stm32-step-dir-proof
chip: unused
external_devices:
  - id: x_driver
    type: a4988
    connection: gpio
    config:
      step_pin: PB0
      dir_pin: PB1
      en_pin: PB12
board_io: []
"#,
    )
    .unwrap();
    let ext = &manifest.external_devices[0];
    let mut ctx = AttachCtx::new(&mut bus, ext);
    assert_eq!(ctx.parse_gpio_pin("PB0"), Some(16));
    assert_eq!(ctx.parse_gpio_pin("PB12"), Some(28));
    assert_eq!(ctx.parse_gpio_pin("PB16"), None);
    assert_eq!(ctx.parse_gpio_pin("PC0"), None); // no fictional port
    crate::peripherals::kit::registry::lookup(ctx.device_type())
        .unwrap()
        .attach(&mut ctx)
        .expect("A4988 on STM32 GPIOB must attach");

    // MODER bits (2 per pin): PB0 STEP, PB1 DIR, PB12 EN all GPIO output.
    bus.write_u32(GPIOB, (1 << 0) | (1 << 2) | (1 << 24))
        .unwrap();
    // DIR HIGH, EN LOW: two counted rising STEP edges, low pulses do not count.
    bus.write_u32(BSRR, 1 << 1).unwrap();
    for cycle in 0..2 {
        bus.set_current_cycle(cycle * 10 + 1);
        bus.write_u32(BSRR, 1 << 0).unwrap();
        bus.write_u32(BSRR, 1 << 16).unwrap();
    }
    let motor: &DeclarativeStepper = bus.observed_of().next().expect("observed A4988");
    assert_eq!(motor.steps(), 2);
    assert!((motor.angle_degrees_f64() - 3.6).abs() < 1e-9);

    // Reverse DIR; one more pulse must decrement position.
    bus.write_u32(BSRR, 1 << (1 + 16)).unwrap();
    bus.write_u32(BSRR, 1 << 0).unwrap();
    bus.write_u32(BSRR, 1 << 16).unwrap();
    assert_eq!(
        bus.observed_of::<DeclarativeStepper>()
            .next()
            .unwrap()
            .steps(),
        1
    );

    // Disabled EN HIGH: further STEP pulses cannot move the shaft.
    bus.write_u32(BSRR, 1 << 12).unwrap();
    bus.write_u32(BSRR, 1 << 0).unwrap();
    bus.write_u32(BSRR, 1 << 16).unwrap();
    let motor: &DeclarativeStepper = bus.observed_of().next().unwrap();
    assert_eq!(motor.steps(), 1);
    assert!(!motor.is_enabled());
}

/// The same A4988 with `powered: false` on its placement (the compiler emits
/// that when VMOT is outside the datasheet's 8-35 V window, e.g. on a 3V3
/// pin): STEP pulses from the firmware move nothing, and the motor evidence
/// says why. With the key absent the identical pulses step (test above).
#[test]
fn stm32f4_step_dir_kit_without_supply_ignores_step_edges() {
    use crate::peripherals::components::declarative_stepper::DeclarativeStepper;
    use crate::peripherals::gpio::{GpioPort, GpioRegisterLayout};
    use crate::peripherals::kit::AttachCtx;

    const GPIOB: u64 = 0x4002_0400;
    const BSRR: u64 = GPIOB + 0x18;
    let mut bus = SystemBus::new();
    bus.add_peripheral(
        "gpiob",
        GPIOB,
        0x400,
        None,
        Box::new(GpioPort::new_with_layout(GpioRegisterLayout::Stm32V2)),
    );
    bus.refresh_peripheral_index();
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: stm32-step-dir-unpowered
chip: unused
external_devices:
  - id: x_driver
    type: a4988
    connection: gpio
    config:
      powered: false
      step_pin: PB0
      dir_pin: PB1
board_io: []
"#,
    )
    .unwrap();
    let ext = &manifest.external_devices[0];
    let mut ctx = AttachCtx::new(&mut bus, ext);
    crate::peripherals::kit::registry::lookup(ctx.device_type())
        .unwrap()
        .attach(&mut ctx)
        .expect("an unpowered A4988 still attaches");
    bus.write_u32(GPIOB, (1 << 0) | (1 << 2)).unwrap();
    bus.write_u32(BSRR, 1 << 1).unwrap();
    for cycle in 0..4 {
        bus.set_current_cycle(cycle * 10 + 1);
        bus.write_u32(BSRR, 1 << 0).unwrap();
        bus.write_u32(BSRR, 1 << 16).unwrap();
    }
    let motor: &DeclarativeStepper = bus.observed_of().next().expect("observed A4988");
    assert_eq!(motor.steps(), 0, "no supply, no steps");
    assert!(!motor.is_enabled());
    let snapshot = bus
        .motor_snapshots()
        .into_iter()
        .find(|m| m.id == "x_driver")
        .expect("the stepper is still in the motor evidence");
    assert_eq!(snapshot.position_rad, 0.0);
    assert_eq!(snapshot.control_state, "idle");
    assert_eq!(
        snapshot.faults,
        vec![crate::bus::motors::UNPOWERED_FAULT.to_owned()]
    );
}

/// An observer on an STM32 pad that a timer drives in alternate-function mode
/// must see the timer's own edges: no GPIO store happens, so the output-latch
/// path never fires. The edges must carry the PWM period and duty, and a pad
/// switched back to plain GPIO must stop forwarding the (still running) wire.
#[test]
fn stm32_af_pad_observer_sees_timer_pwm_edges_with_period_and_duty() {
    use crate::peripherals::kit::AttachCtx;
    use crate::system::cortex_m::configure_cortex_m;
    use crate::{DebugControl, Machine};
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Recorder(Mutex<Vec<(u8, bool, u64)>>);
    impl crate::peripherals::device::GpioObserver for Recorder {
        fn on_pin_change(&self, pin: u8, _from: bool, to: bool, cycle: u64) {
            self.0.lock().unwrap().push((pin, to, cycle));
        }
    }

    let chip: ChipDescriptor = serde_yaml::from_str(
        r#"
name: stm32f1-af-observer
arch: arm
core: cortex-m3
flash: {base: 0x08000000, size: "64KB"}
ram: {base: 0x20000000, size: "20KB"}
peripherals:
  - id: gpioa
    type: gpio
    base_address: 0x40010800
    size: "1KB"
    config: {profile: stm32f1}
  - id: tim2
    type: timer
    base_address: 0x40000000
    size: "1KB"
"#,
    )
    .unwrap();
    let mut bus = SystemBus::from_config(
        &chip,
        &SystemManifest::from_yaml("name: m\nchip: unused\n").unwrap(),
    )
    .unwrap();
    // Any declaration will do: the test drives `install_gpio_observer` itself.
    let manifest: SystemManifest = serde_yaml::from_str(
        r#"
name: probe
chip: unused
external_devices:
  - {id: probe, type: probe, connection: gpio}
"#,
    )
    .unwrap();
    let recorder = std::sync::Arc::new(Recorder::default());
    {
        let mut ctx = AttachCtx::new(&mut bus, &manifest.external_devices[0]);
        assert_eq!(ctx.parse_gpio_pin("PA0"), Some(0));
        assert!(ctx.install_gpio_observer(recorder.clone()));
    }
    let spin_pc = 0x0800_0040;
    bus.write_u16(spin_pc, 0xe7fe).unwrap(); // b .
    let (mut cpu, _) = configure_cortex_m(&mut bus);
    cpu.pc = spin_pc as u32;
    cpu.sp = 0x2000_5000;
    let mut machine = Machine::new(cpu, bus);
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;

    let gpioa = 0x4001_0800;
    machine.bus.write_u32(gpioa, 0x4444_444b).unwrap(); // PA0: AF push-pull 2 MHz
    machine.bus.write_u32(0x4000_0028, 0).unwrap(); // PSC
    machine.bus.write_u32(0x4000_002c, 99).unwrap(); // ARR: period 100 ticks
    machine.bus.write_u32(0x4000_0034, 25).unwrap(); // CCR1: 25 % duty
    machine.bus.write_u32(0x4000_0018, 0x60).unwrap(); // CH1 PWM mode 1
    machine.bus.write_u32(0x4000_0020, 0x1).unwrap(); // CC1E
    machine.bus.write_u32(0x4000_0000, 1).unwrap(); // CEN
    for _ in 0..1000 {
        machine.run(Some(1)).unwrap();
    }

    let edges: Vec<(bool, u64)> = recorder
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|&(pin, to, cycle)| {
            assert_eq!(pin, 0, "PA0 is pad id 0");
            (to, cycle)
        })
        .collect();
    let rising: Vec<u64> = edges.iter().filter(|e| e.0).map(|e| e.1).collect();
    let falling: Vec<u64> = edges.iter().filter(|e| !e.0).map(|e| e.1).collect();
    assert!(
        rising.len() >= 8 && falling.len() >= 8,
        "ten PWM periods must give at least eight of each edge: {edges:?}"
    );
    for pair in rising.windows(2) {
        assert_eq!(pair[1] - pair[0], 100, "period: {edges:?}");
    }
    let first_rise = rising
        .iter()
        .copied()
        .find(|r| falling.iter().any(|f| f > r));
    let rise = first_rise.unwrap();
    let fall = falling.iter().copied().find(|f| *f > rise).unwrap();
    assert_eq!(fall - rise, 25, "duty: {edges:?}");

    // The pad goes back to plain GPIO input: the timer wire keeps toggling but
    // is no longer on the pad, so the observer must hear nothing more.
    let before = recorder.0.lock().unwrap().len();
    machine.bus.write_u32(gpioa, 0x4444_4444).unwrap();
    let after_mode_change = recorder.0.lock().unwrap().len();
    for _ in 0..500 {
        machine.run(Some(1)).unwrap();
    }
    assert_eq!(
        recorder.0.lock().unwrap().len(),
        after_mode_change,
        "a pad released from AF must not forward the timer wire (had {before})"
    );
}

/// Under exact batch boundaries every device access ends the CPU batch so the
/// machine can tick where state changed. A read the device declares pure
/// changes nothing and must not; a write, or a read the device does not vouch
/// for, still must.
#[test]
fn an_armed_batch_stop_skips_only_pure_device_reads() {
    let rtc_base = 0x4001_1000;
    let stub_base = 0x4002_0000;
    for optimized in [false, true] {
        let mut bus = SystemBus::empty();
        bus.config.optimized_bus_access = optimized;
        bus.ram = crate::memory::LinearMemory::new(0x1000, 0x2000_0000);
        bus.add_peripheral(
            "rtc1",
            rtc_base,
            0x1000,
            None,
            Box::new(crate::peripherals::nrf52::rtc::Nrf52Rtc::new()),
        );
        bus.add_peripheral(
            "stub",
            stub_base,
            0x1000,
            None,
            Box::new(crate::peripherals::stub::StubPeripheral::new(0)),
        );
        let stops = |bus: &mut SystemBus, access: &dyn Fn(&mut SystemBus)| {
            bus.batch_stop.arm(&[]);
            access(bus);
            bus.batch_stop.disarm()
        };
        // COUNTER, at every width the CPU can load it with.
        assert!(!stops(&mut bus, &|b| {
            b.read_u32(rtc_base + 0x504).unwrap();
        }));
        assert!(!stops(&mut bus, &|b| {
            b.read_u16(rtc_base + 0x504).unwrap();
        }));
        assert!(!stops(&mut bus, &|b| {
            b.read_u8(rtc_base + 0x504).unwrap();
        }));
        assert!(!stops(&mut bus, &|b| {
            b.read_u32(0x2000_0010).unwrap();
        }));
        assert!(
            stops(&mut bus, &|b| b.write_u32(rtc_base + 0x508, 0).unwrap()),
            "a write to a pure-read device still ends the batch (optimized={optimized})"
        );
        assert!(
            stops(&mut bus, &|b| {
                b.read_u32(stub_base).unwrap();
            }),
            "a read of a device that makes no promise still ends the batch (optimized={optimized})"
        );
    }
}
