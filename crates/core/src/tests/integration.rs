// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

#[cfg(test)]
pub mod integration_tests {
    use crate::cpu::CortexM;
    use crate::decoder::arm::{self as decoder, Instruction};
    use crate::peripherals::nvic::NvicState;
    use crate::{Bus, Cpu, DebugControl, Machine, Peripheral, SimResult, StopReason};
    use labwired_config::{Arch, ChipDescriptor, MemoryRange, PeripheralConfig, SystemManifest};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
    use std::sync::{Arc, Mutex};

    fn create_machine() -> VariableMachine {
        // Placeholder name collision? No.
        let mut bus = crate::bus::SystemBus::new();
        let (cpu, _nvic) = crate::system::cortex_m::configure_cortex_m(&mut bus);
        Machine::new(cpu, bus)
    }
    type VariableMachine = Machine<CortexM>;

    /// The five profile tests share one scaffold: a 125 KiB flash / 20 KB RAM
    /// Cortex-M chip whose single peripheral carries a one-key `config` map.
    fn chip_with_peripheral(
        chip_name: &str,
        id: &str,
        ty: &str,
        base: u64,
        config_key: &str,
        profile: &str,
    ) -> ChipDescriptor {
        let mut config = HashMap::new();
        config.insert(
            config_key.to_string(),
            serde_yaml::Value::String(profile.to_string()),
        );
        ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: chip_name.to_string(),
            cpu_hz: 0,
            arch: Arch::Arm,
            core: None,
            flash: MemoryRange {
                base: 0x0,
                size: 125 * 1024,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            ram: MemoryRange {
                base: 0x2000_0000,
                size: 20000,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![PeripheralConfig {
                id: id.to_string(),
                r#type: ty.to_string(),
                base_address: base,
                size: None,
                irq: None,
                irq_controller: None,
                clock: None,
                config,
            }],
            pins: Default::default(),
            analog_pins: Default::default(),
            io_voltage_v: None,
            gpio_input_thresholds: None,
            reset_input: None,
            supply_monitor: None,
            include: None,
        }
    }

    /// Manifest matching `chip_with_peripheral`: the system name is the chip
    /// name with `chip` → `system`; `chip` points at the descriptor name.
    fn manifest_for(chip_name: &str) -> SystemManifest {
        SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: chip_name.replacen("chip", "system", 1),
            chip: chip_name.to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        }
    }

    #[derive(Debug)]
    struct RecordingPeripheral {
        regs: [u8; 16],
        last_read: AtomicU64,
        last_write: AtomicU64,
        last_write_value: AtomicU8,
        tick_next: bool,
    }

    impl RecordingPeripheral {
        fn new() -> Self {
            Self {
                regs: [0; 16],
                last_read: AtomicU64::new(u64::MAX),
                last_write: AtomicU64::new(u64::MAX),
                last_write_value: AtomicU8::new(0),
                tick_next: false,
            }
        }

        fn with_tick(tick_next: bool) -> Self {
            Self {
                tick_next,
                ..Self::new()
            }
        }
    }

    impl Peripheral for RecordingPeripheral {
        fn read(&self, offset: u64) -> SimResult<u8> {
            self.last_read.store(offset, Ordering::SeqCst);
            Ok(self.regs.get(offset as usize).copied().unwrap_or(0))
        }

        fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
            self.last_write.store(offset, Ordering::SeqCst);
            self.last_write_value.store(value, Ordering::SeqCst);
            if let Some(byte) = self.regs.get_mut(offset as usize) {
                *byte = value;
            }
            Ok(())
        }

        fn tick(&mut self) -> crate::PeripheralTickResult {
            let tick_now = self.tick_next;
            self.tick_next = false;
            crate::PeripheralTickResult {
                irq: tick_now,
                cycles: 0,
                ..Default::default()
            }
        }
    }

    #[test]
    fn test_decoder_mov() {
        // 0x202A => MOV R0, #42
        // 0010 0000 0010 1010
        let instr = decoder::decode_thumb_16(0x202A);
        assert_eq!(instr, Instruction::MovImm { rd: 0, imm: 42 });
    }

    #[test]
    fn test_cpu_execute_mov() {
        let mut machine = create_machine();
        // Use RAM address because Flash via Bus is read-only
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        // Write opcode to memory
        // 0x202A -> Little Endian: 2A 20
        machine.bus.write_u8(base_addr, 0x2A).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x20).unwrap();

        // Step
        machine.step().unwrap();

        assert_eq!(machine.cpu.r0, 42);
        assert_eq!(machine.cpu.pc, (base_addr + 2) as u32);
    }

    #[test]
    fn test_cpu_execute_branch() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        // Unconditional Branch: B <offset>
        // We want to skip over a NOP.
        // 0x2000_0000: B +4 (Offset=2 instructions -> +4 bytes)
        // 0x2000_0002: NOP (Skipped)
        // 0x2000_0004: Target

        // Encoding for B +2 (instructions): 0xE002
        // Little Endian: 02 E0
        machine.bus.write_u8(base_addr, 0x02).unwrap();
        machine.bus.write_u8(base_addr + 1, 0xE0).unwrap();

        // Step
        machine.step().unwrap();

        // Expected PC: Base + 4 + (2<<1) = Base + 8
        // Wait, my decoder test says:
        // Encoding: i=2 -> 0xE002
        // Target = PC + 4 + (2 << 1) = PC + 8
        // So valid target is 0x2000_0008.

        assert_eq!(machine.cpu.pc, (base_addr + 8) as u32);
    }
    #[test]
    fn test_cpu_execute_ldr_str() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        // 1. STR R0, [R1, #0]
        // R0 = 0xDEADBEEF
        // R1 = 0x2000_0010 (Target RAM)
        machine.cpu.r0 = 0xDEADBEEF;
        machine.cpu.r1 = 0x2000_0010;

        // Opcode STR R0, [R1, #0] -> 0x6008
        // 0110 0 00000 001 000
        machine.bus.write_u8(base_addr, 0x08).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x60).unwrap();

        machine.step().unwrap();

        // precise verify RAM
        let val = machine.bus.read_u32(0x2000_0010).unwrap();
        assert_eq!(val, 0xDEADBEEF);

        // 2. LDR R2, [R1, #0]
        // Should load 0xDEADBEEF into R2
        // Opcode LDR R2, [R1, #0] -> 0x680A
        // 0110 1 00000 001 010
        machine.bus.write_u8(base_addr + 2, 0x0A).unwrap();
        machine.bus.write_u8(base_addr + 3, 0x68).unwrap();

        machine.step().unwrap();

        assert_eq!(machine.cpu.r2, 0xDEADBEEF);
    }

    #[test]
    fn test_uart_write() {
        let mut machine = create_machine();
        // Base PC = RAM
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        // Code:
        // MOV R0, #72 ('H')
        // STR R0, [R1] (where R1 points to UART)

        // Manual setup for simplicity
        machine.cpu.r0 = 72; // 'H'
        machine.cpu.r1 = 0x4000_C000;

        // STR R0, [R1, #0] -> 0x6008
        // 0110 0 00000 001 000
        machine.bus.write_u8(base_addr, 0x08).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x60).unwrap();

        // Capture stdout? Rust test harness captures it.
        // We mainly verify it doesn't crash.
        // Ideally we would mock stdout, but for this level of sim,
        // ensuring it runs without MemoryViolation is enough.
        machine.step().unwrap();
    }

    #[test]
    fn test_bus_routes_peripheral_reads_writes() {
        let mut bus = crate::bus::SystemBus::new();
        let base = 0x5000_0000;
        bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "recording".to_string(),
            base,
            size: 0x10,
            irq: None,
            dev: Box::new(RecordingPeripheral::new()),
            ticks_remaining: 0,
            clock_gate: None,
        });

        bus.write_u8(base + 2, 0xAB).unwrap();
        let read = bus.read_u8(base + 2).unwrap();
        assert_eq!(read, 0xAB);
    }

    #[test]
    fn test_bus_u32_roundtrip_peripheral() {
        let mut bus = crate::bus::SystemBus::new();
        let base = 0x5000_1000;
        bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "recording32".to_string(),
            base,
            size: 0x10,
            irq: None,
            dev: Box::new(RecordingPeripheral::new()),
            ticks_remaining: 0,
            clock_gate: None,
        });

        let value = 0xA1B2_C3D4;
        bus.write_u32(base, value).unwrap();
        let read_back = bus.read_u32(base).unwrap();
        assert_eq!(read_back, value);
    }

    #[test]
    fn test_write_does_not_probe_peripheral_read_path() {
        #[derive(Debug)]
        struct ReadSideEffectPeripheral {
            reg: AtomicU8,
            reads: Arc<AtomicU64>,
        }

        impl Peripheral for ReadSideEffectPeripheral {
            fn read(&self, _offset: u64) -> SimResult<u8> {
                self.reads.fetch_add(1, Ordering::SeqCst);
                Ok(self.reg.swap(0, Ordering::SeqCst))
            }

            fn write(&mut self, _offset: u64, value: u8) -> SimResult<()> {
                self.reg.store(value, Ordering::SeqCst);
                Ok(())
            }

            fn peek(&self, _offset: u64) -> Option<u8> {
                Some(self.reg.load(Ordering::SeqCst))
            }
        }

        let base = 0x5000_2000;
        let reads = Arc::new(AtomicU64::new(0));

        let mut bus = crate::bus::SystemBus::new();
        bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "read_side_effect".to_string(),
            base,
            size: 0x10,
            irq: None,
            dev: Box::new(ReadSideEffectPeripheral {
                reg: AtomicU8::new(0xF0),
                reads: reads.clone(),
            }),
            ticks_remaining: 0,
            clock_gate: None,
        });

        bus.write_u8(base, 0xAA).unwrap();

        assert_eq!(
            reads.load(Ordering::SeqCst),
            0,
            "write path should not invoke peripheral read()"
        );
        assert_eq!(bus.read_u8(base).unwrap(), 0xAA);
    }

    #[test]
    fn test_tick_peripheral_sets_nvic_pending() {
        let mut bus = crate::bus::SystemBus::new();
        let nvic_state = Arc::new(NvicState::default());
        bus.nvic = Some(nvic_state.clone());

        bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "tick_irq".to_string(),
            base: 0x5000_2000,
            size: 0x10,
            irq: Some(16),
            dev: Box::new(RecordingPeripheral::with_tick(true)),
            ticks_remaining: 0,
            clock_gate: None,
        });

        let irqs = bus.tick_peripherals();
        assert!(
            irqs.is_empty(),
            "IRQ should be pended in NVIC, not returned"
        );

        let ispr0 = nvic_state.ispr[0].load(Ordering::SeqCst);
        assert_eq!(
            ispr0 & (1 << 16),
            1 << 16,
            "NVIC ISPR0 bit 16 should be set for IRQ 16"
        );
    }

    #[test]
    fn test_tick_peripheral_without_nvic_returns_irq() {
        let mut bus = crate::bus::SystemBus::new();
        bus.nvic = None;

        bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "tick_irq_legacy".to_string(),
            base: 0x5000_3000,
            size: 0x10,
            irq: Some(16),
            dev: Box::new(RecordingPeripheral::with_tick(true)),
            ticks_remaining: 0,
            clock_gate: None,
        });

        let irqs = bus.tick_peripherals();
        assert_eq!(irqs, vec![16]);
    }

    #[test]
    fn test_machine_step_error_does_not_tick_peripherals() {
        #[derive(Debug)]
        struct TickCounterPeripheral {
            tick_count: Arc<AtomicU64>,
        }

        impl Peripheral for TickCounterPeripheral {
            fn read(&self, _offset: u64) -> SimResult<u8> {
                Ok(0)
            }

            fn write(&mut self, _offset: u64, _value: u8) -> SimResult<()> {
                Ok(())
            }

            fn tick(&mut self) -> crate::PeripheralTickResult {
                self.tick_count.fetch_add(1, Ordering::SeqCst);
                crate::PeripheralTickResult {
                    irq: true,
                    cycles: 1,
                    ..Default::default()
                }
            }
        }

        let mut machine = create_machine();
        let tick_count = Arc::new(AtomicU64::new(0));

        machine.bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "tick_counter".to_string(),
            base: 0x5000_4000,
            size: 0x10,
            irq: Some(16),
            dev: Box::new(TickCounterPeripheral {
                tick_count: tick_count.clone(),
            }),
            ticks_remaining: 0,
            clock_gate: None,
        });

        // Exercise an unhandled host error. Enabled fault delivery would
        // instead pend a guest BusFault and complete the step.
        machine.cpu.set_faults_enabled(false);
        machine.cpu.pc = 0xDEAD_BEEF;
        let step = machine.step();

        assert!(
            matches!(step, Err(crate::SimulationError::MemoryViolation(_))),
            "expected memory violation on fetch"
        );
        assert_eq!(
            tick_count.load(Ordering::SeqCst),
            0,
            "peripherals should not tick when CPU step fails"
        );
    }

    /// A peripheral type nobody implemented FAILS the load; a type the chip
    /// author explicitly declared as `stub` still builds.
    ///
    /// This test used to assert the opposite — that an unknown type "maps to
    /// Stub" — which is exactly the behaviour that made a silently unmodelled
    /// peripheral indistinguishable from a modelled one. It is inverted rather
    /// than deleted so the old contract cannot quietly come back.
    #[test]
    fn test_from_config_rejects_unknown_types_and_keeps_explicit_stubs() {
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "test-chip".to_string(),
            cpu_hz: 0,
            arch: Arch::Arm,
            core: None,
            flash: MemoryRange {
                base: 0x0,
                size: 125 * 1024,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            ram: MemoryRange {
                base: 0x2000_0000,
                size: 20000,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![
                PeripheralConfig {
                    id: "uart1".to_string(),
                    r#type: "uart".to_string(),
                    base_address: 0x4000_C000,
                    size: None,
                    irq: None,
                    irq_controller: None,
                    clock: None,
                    config: HashMap::new(),
                },
                PeripheralConfig {
                    id: "mystery".to_string(),
                    r#type: "unknown".to_string(),
                    base_address: 0x5000_0000,
                    size: None,
                    irq: None,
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
        };

        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "test-system".to_string(),
            chip: "test-chip".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let Err(err) = crate::bus::SystemBus::from_config(&chip, &manifest) else {
            panic!(
                "type 'unknown' is not implemented anywhere; building a bus for it hands \
                 the firmware a window of zeros and lets the run finish green"
            );
        };
        let msg = format!("{err:#}");
        assert!(msg.contains("unknown"), "must name the type: {msg}");
        assert!(msg.contains("mystery"), "must name the peripheral: {msg}");
        assert!(msg.contains("test-chip"), "must name the chip file: {msg}");

        // The same descriptor with the omission DECLARED loads, and both
        // peripherals land at their declared bases.
        let mut chip = chip;
        chip.peripherals[1].r#type = "stub".to_string();
        let bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        assert_eq!(bus.peripherals.len(), 2);
        assert_eq!(bus.peripherals[0].name, "uart1");
        assert_eq!(bus.peripherals[0].base, 0x4000_C000);
        assert_eq!(bus.peripherals[1].name, "mystery");
        assert_eq!(bus.peripherals[1].base, 0x5000_0000);
    }

    #[test]
    fn test_from_config_maps_common_alias_types_to_real_peripherals() {
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("litex_uart"),
            "uart"
        );
        // The Mi-V models must resolve verbatim: the fuzzy fallback would
        // otherwise coerce `miv_coregpio` onto the STM32 GPIO map and
        // `miv_coretimer` onto the STM32 timer map — silently wrong models
        // for the staged descriptors.
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("miv_coregpio"),
            "miv_coregpio"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("miv_coretimer"),
            "miv_coretimer"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("stm32f1gpioport"),
            "gpio"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("renesasra_iic"),
            "i2c"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("s32k3xx_dmamux"),
            "dma"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("efr32_cmu"),
            "rcc"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("arm_sp804_timer"),
            "arm_sp804_timer"
        );
        // RP2040 native peripherals must NOT be coerced by the fuzzy
        // contains("timer"/"spi"/"i2c") matchers to the generic STM32 models;
        // they carry RP2040-specific register layouts.
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("rp2040_timer"),
            "rp2040_timer"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("rp2040_spi"),
            "rp2040_spi"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("rp2040_i2c"),
            "rp2040_i2c"
        );

        // Registry-membership short-circuit: names that are already canonical
        // model types must be returned verbatim, never coerced by the fuzzy
        // `contains(...)` chain (e.g. `esp32c3_spi` contains "spi").
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("esp32c3_spi"),
            "esp32c3_spi"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("esp32c3_apb_saradc"),
            "esp32c3_apb_saradc"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("rp2040_timer"),
            "rp2040_timer"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("nrf52_gpiote"),
            "nrf52_gpiote"
        );

        // Alias table: raw input spellings whose canonical output differs.
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("nrf52840_i2c"),
            "nrf52840_twim"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("nrf52840_saadc"),
            "nrf52_saadc"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("nrf52840_qspi"),
            "nrf52_qspi"
        );

        // Fuzzy fallback still applies to unmodelled vendor names.
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("qspi"),
            "quadspi"
        );
        assert_eq!(
            crate::bus::SystemBus::canonical_peripheral_type("USART1"),
            "uart"
        );
    }

    #[test]
    fn test_gpio_bsrr_brr_buffered_writes() {
        let mut bus = crate::bus::SystemBus::new();
        let gpioa_base = 0x4001_0800;
        let odr = gpioa_base + 0x0C;
        let bsrr = gpioa_base + 0x10;

        bus.write_u32(bsrr, 0x0000_0005).unwrap();
        assert_eq!(bus.read_u32(odr).unwrap() & 0xFFFF, 0x0005);

        bus.write_u32(bsrr, 0x0005_0000).unwrap();
        assert_eq!(bus.read_u32(odr).unwrap() & 0xFFFF, 0x0000);

        bus.write_u16(bsrr, 0x0003).unwrap();
        assert_eq!(bus.read_u32(odr).unwrap() & 0xFFFF, 0x0003);

        bus.write_u16(bsrr + 2, 0x0003).unwrap();
        assert_eq!(bus.read_u32(odr).unwrap() & 0xFFFF, 0x0000);
    }

    #[test]
    fn test_from_config_defaults_size_irq_and_base() {
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "test-chip-2".to_string(),
            cpu_hz: 0,
            arch: Arch::Arm,
            core: None,
            flash: MemoryRange {
                base: 0x0,
                size: 125 * 1024,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            ram: MemoryRange {
                base: 0x2000_0000,
                size: 20000,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![
                PeripheralConfig {
                    id: "systick".to_string(),
                    r#type: "systick".to_string(),
                    base_address: 0xE000_E010,
                    size: None,
                    irq: None,
                    irq_controller: None,
                    clock: None,
                    config: HashMap::new(),
                },
                PeripheralConfig {
                    id: "gpioa".to_string(),
                    r#type: "gpio".to_string(),
                    base_address: 0x4001_0800,
                    size: None,
                    irq: None,
                    irq_controller: None,
                    clock: None,
                    // A bare `type: gpio` must name its layout explicitly — the
                    // factory no longer silently defaults to STM32F1 (see
                    // SystemBus::gpio_layout_for). This test only checks the
                    // size/irq/base defaults, so any valid profile works.
                    config: HashMap::from([(
                        "profile".to_string(),
                        serde_yaml::Value::from("stm32f1"),
                    )]),
                },
            ],
            pins: Default::default(),
            analog_pins: Default::default(),
            io_voltage_v: None,
            gpio_input_thresholds: None,
            reset_input: None,
            supply_monitor: None,
            include: None,
        };

        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "test-system-2".to_string(),
            chip: "test-chip-2".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        assert_eq!(bus.peripherals.len(), 2);

        let systick = bus
            .peripherals
            .iter()
            .find(|p| p.name == "systick")
            .unwrap();
        assert_eq!(systick.base, 0xE000_E010);
        assert_eq!(systick.size, 0x1000);
        // SysTick raises system exception 15 via PeripheralTickResult::
        // system_exception, not via the NVIC IRQ field — its IRQ slot
        // stays None unless a yaml explicitly sets it.
        assert_eq!(systick.irq, None);

        let gpioa = bus.peripherals.iter().find(|p| p.name == "gpioa").unwrap();
        assert_eq!(gpioa.base, 0x4001_0800);
        assert_eq!(gpioa.size, 0x1000);
        assert_eq!(gpioa.irq, None);
    }

    #[test]
    fn test_from_config_honors_size_and_irq() {
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "test-chip-3".to_string(),
            cpu_hz: 0,
            arch: Arch::Arm,
            core: None,
            flash: MemoryRange {
                base: 0x0,
                size: 125 * 1024,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            ram: MemoryRange {
                base: 0x2000_0000,
                size: 20000,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![PeripheralConfig {
                id: "uart1".to_string(),
                r#type: "uart".to_string(),
                base_address: 0x4000_C000,
                size: Some("1KB".to_string()),
                irq: Some(37),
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

        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "test-system-3".to_string(),
            chip: "test-chip-3".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        assert_eq!(bus.peripherals.len(), 1);

        let uart1 = &bus.peripherals[0];
        assert_eq!(uart1.name, "uart1");
        assert_eq!(uart1.base, 0x4000_C000);
        assert_eq!(uart1.size, 1024);
        assert_eq!(uart1.irq, Some(37));
    }

    #[test]
    fn test_from_config_gpio_profile_stm32v2() {
        let chip = chip_with_peripheral(
            "test-chip-gpio-v2",
            "gpioa",
            "gpio",
            0x4001_0800,
            "profile",
            "stm32v2",
        );
        let manifest = manifest_for("test-chip-gpio-v2");
        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        let base = 0x4001_0800;

        // MODER @ 0x00: set pin 0 to output mode.
        bus.write_u32(base, 0x0000_0001).unwrap();
        assert_eq!(bus.read_u32(base).unwrap() & 0x3, 0x1);

        // ODR @ 0x14 and BSRR @ 0x18 should use STM32v2 offsets.
        bus.write_u32(base + 0x14, 0x0000_0002).unwrap();
        assert_eq!(bus.read_u32(base + 0x14).unwrap() & 0xFFFF, 0x0002);

        bus.write_u32(base + 0x18, 0x0001_0000).unwrap(); // reset pin 0
        bus.write_u32(base + 0x18, 0x0000_0001).unwrap(); // set pin 0
        assert_eq!(bus.read_u32(base + 0x14).unwrap() & 0x0001, 0x0001);
    }

    #[test]
    fn test_from_config_uart_profile_stm32v2() {
        let chip = chip_with_peripheral(
            "test-chip-uart-v2",
            "uart3",
            "uart",
            0x4000_4800,
            "profile",
            "stm32v2",
        );
        let manifest = manifest_for("test-chip-uart-v2");
        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        let sink = Arc::new(Mutex::new(Vec::new()));
        bus.attach_uart_tx_sink(sink.clone(), false);

        let base = 0x4000_4800;
        bus.write_u32(base, 0x9).unwrap(); // CR1: UE | TE
        bus.write_u8(base + 0x04, b'X').unwrap(); // legacy DR offset should not TX in v2 mode
        bus.write_u8(base + 0x28, b'Y').unwrap(); // TDR
        assert_eq!(bus.read_u8(base + 0x1C).unwrap(), 0xC0); // ISR ready flags

        let data = sink.lock().unwrap().clone();
        assert_eq!(data, vec![b'Y']);
    }

    /// UART layout resolution must be deterministic per type — no `contains()`
    /// guessing, no silent default. A named hardware type pins exactly one
    /// layout; a UART family with no faithful model must be named explicitly or
    /// it errors rather than masquerade as an STM32.
    #[test]
    fn test_uart_layout_is_deterministic_per_type() {
        use crate::peripherals::uart::UartRegisterLayout::*;

        let cfg = |ty: &str, profile: Option<&str>| {
            let mut config = HashMap::new();
            if let Some(p) = profile {
                config.insert(
                    "profile".to_string(),
                    serde_yaml::Value::String(p.to_string()),
                );
            }
            PeripheralConfig {
                id: "u".to_string(),
                r#type: ty.to_string(),
                base_address: 0x4000_0000,
                size: None,
                irq: None,
                irq_controller: None,
                clock: None,
                config,
            }
        };

        let resolve = |ty: &str, profile: Option<&str>| {
            crate::bus::SystemBus::uart_layout_for(&cfg(ty, profile))
        };

        // Families we model pin exactly one layout, no profile required.
        use crate::peripherals::uart::UartRegisterLayout as L;
        for (ty, want) in [
            ("nxp_lpuart", Lpuart),
            ("stm32f1_uart", Stm32F1),
            ("stm32_uart", Stm32F1),
            ("stm32f7_usart", Stm32V2),
            ("stm32h5_usart", Stm32V2),
            ("uart", Stm32F1), // generic escape hatch
            ("ns16550", L::Ns16550),
            ("pl011", L::Pl011),
            ("cadence_uart", L::Cadence),
            ("efm32_uart", L::Efm32),
            ("efr32_usart", L::Efr32),
            ("leuart", L::Leuart),
            ("renesas_sci", L::Sci),
            ("renesasra6m5_sci", L::Sci),
            ("renesasrzg_scifa", L::Scifa),
            ("renesasda14_uart", L::DwApbUart),
            ("gaislerapbuart", L::Gaisler),
            ("npcx_uart", L::Npcx),
            ("max32650_uart", L::Max32650),
            ("opentitan_uart", L::OpenTitan),
            ("sam_usart", L::Sam),
            ("samd5_uart", L::Sercom),
            ("imxuart", L::Imx),
            ("sifive_uart", L::Sifive),
            ("litex_uart", L::Litex),
            ("murax_uart", L::Murax),
            ("miv_coreuart", L::CoreUart),
            ("k6xf_uart", L::KinetisUart),
            ("pulp_udma_uart", L::Pulp),
            ("ft9001_usart", L::Ft9001),
            ("cosimulateduart", L::Ns16550),
            ("mpc5567_uart", L::Esci),
            ("picosoc_simpleuart", L::PicoUart),
        ] {
            assert_eq!(resolve(ty, None).unwrap(), want, "type '{ty}' layout");
        }

        // The generic "uart" escape hatch is profile-overridable.
        assert_eq!(resolve("uart", Some("stm32v2")).unwrap(), Stm32V2);

        // A UART type we genuinely don't recognise must error — no silent
        // fallback onto an STM32 register map.
        assert!(
            resolve("definitely_not_a_real_uart", None).is_err(),
            "an unrecognised UART type must error, not default to STM32F1"
        );
        // …but an explicit profile lets any type pick a layout deterministically.
        assert_eq!(
            resolve("definitely_not_a_real_uart", Some("ns16550")).unwrap(),
            L::Ns16550
        );
    }

    #[test]
    fn test_attach_uart_tx_sink_named_captures_only_selected_uart() {
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "test-chip-two-uarts".to_string(),
            cpu_hz: 0,
            arch: Arch::Arm,
            core: None,
            flash: MemoryRange {
                base: 0x0,
                size: 125 * 1024,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            ram: MemoryRange {
                base: 0x2000_0000,
                size: 20000,
                cpu_writes: labwired_config::CpuWritePolicy::Allow,
            },
            memory_regions: Vec::new(),
            peripherals: vec![
                PeripheralConfig {
                    id: "uart1".to_string(),
                    r#type: "uart".to_string(),
                    base_address: 0x4000_C000,
                    size: Some("1KB".to_string()),
                    irq: Some(37),
                    irq_controller: None,
                    config: HashMap::new(),
                    clock: None,
                },
                PeripheralConfig {
                    id: "uart2".to_string(),
                    r#type: "uart".to_string(),
                    base_address: 0x4000_D000,
                    size: Some("1KB".to_string()),
                    irq: Some(38),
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
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
        };

        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "test-system-two-uarts".to_string(),
            chip: "test-chip-two-uarts".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            board_io: Vec::new(),
            debug_uart: Some("uart1".to_string()),
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        let sink = Arc::new(Mutex::new(Vec::new()));
        assert!(bus.attach_uart_tx_sink_named("uart1", sink.clone(), false));

        bus.write_u8(0x4000_D004, b'P').unwrap();
        bus.write_u8(0x4000_C004, b'D').unwrap();

        let data = sink.lock().unwrap().clone();
        assert_eq!(data, vec![b'D']);
    }

    #[test]
    fn test_from_config_rcc_profile_stm32v2() {
        let chip = chip_with_peripheral(
            "test-chip-rcc-v2",
            "rcc",
            "rcc",
            0x4402_0C00,
            "profile",
            "stm32v2",
        );
        let manifest = manifest_for("test-chip-rcc-v2");
        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        let base = 0x4402_0C00;

        bus.write_u32(base + 0x8C, 0x0102_0304).unwrap();
        bus.write_u32(base + 0xA4, 0xA5A5_0001).unwrap();
        bus.write_u32(base + 0x9C, 0x5A5A_0002).unwrap();

        assert_eq!(bus.read_u32(base + 0x8C).unwrap(), 0x0102_0304);
        assert_eq!(bus.read_u32(base + 0xA4).unwrap(), 0xA5A5_0001);
        assert_eq!(bus.read_u32(base + 0x9C).unwrap(), 0x5A5A_0002);
        assert_eq!(bus.read_u32(base + 0x18).unwrap(), 0);
    }

    #[test]
    fn test_from_config_rcc_profile_stm32f4() {
        let chip = chip_with_peripheral(
            "test-chip-rcc-f4",
            "rcc",
            "rcc",
            0x4002_3800,
            "profile",
            "stm32f4",
        );
        let manifest = manifest_for("test-chip-rcc-f4");
        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        let base = 0x4002_3800;

        bus.write_u32(base + 0x30, 0x1111_0001).unwrap(); // AHB1ENR
        bus.write_u32(base + 0x44, 0x2222_0002).unwrap(); // APB2ENR
        bus.write_u32(base + 0x40, 0x3333_0003).unwrap(); // APB1ENR

        assert_eq!(bus.read_u32(base + 0x30).unwrap(), 0x1111_0001);
        assert_eq!(bus.read_u32(base + 0x44).unwrap(), 0x2222_0002);
        assert_eq!(bus.read_u32(base + 0x40).unwrap(), 0x3333_0003);
        assert_eq!(bus.read_u32(base + 0x1C).unwrap(), 0);
    }

    #[test]
    fn test_from_config_profile_register_layout_alias_still_supported() {
        let chip = chip_with_peripheral(
            "test-chip-gpio-v2-alias",
            "gpioa",
            "gpio",
            0x4001_0800,
            "register_layout",
            "stm32v2",
        );
        let manifest = manifest_for("test-chip-gpio-v2-alias");
        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        let base = 0x4001_0800;
        bus.write_u32(base + 0x14, 0x0000_0002).unwrap();
        assert_eq!(bus.read_u32(base + 0x14).unwrap() & 0xFFFF, 0x0002);
    }

    #[test]
    fn test_cpu_execute_sp_rel() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        // Setup Stack Pointer
        let stack_top = 0x2000_1000;
        machine.cpu.sp = stack_top;

        // 1. STR R0, [SP, #4]
        // R0 = 0xCAFEBABE
        machine.cpu.r0 = 0xCAFEBABE;

        // Opcode: 1001 0 000 00000001 (STR R0, [SP, 4]) -> 0x9001
        machine.bus.write_u8(base_addr, 0x01).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x90).unwrap();

        machine.step().unwrap();

        // Verify Memory at SP+4
        let val = machine.bus.read_u32((stack_top + 4) as u64).unwrap();
        assert_eq!(val, 0xCAFEBABE);

        // 2. LDR R1, [SP, #4]
        // Opcode: 1001 1 001 00000001 (LDR R1, [SP, 4]) -> 0x9901
        machine.bus.write_u8(base_addr + 2, 0x01).unwrap();
        machine.bus.write_u8(base_addr + 3, 0x99).unwrap();

        machine.step().unwrap();

        assert_eq!(machine.cpu.r1, 0xCAFEBABE);
    }

    #[test]
    fn test_cpu_execute_cond_branch() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        // 1. CMP R0, #0 -> Z=1
        // MOV R0, #0
        machine.cpu.r0 = 0;
        // CMP R0, #0 -> 0x2800 (0010 1000 0000 0000)

        // Manual store of CMP R0, #0
        machine.bus.write_u8(base_addr, 0x00).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x28).unwrap();

        machine.step().unwrap();

        // Check Z flag in XPSR (Bit 30)
        assert_eq!(machine.cpu.xpsr & (1 << 30), 1 << 30);

        // 2. BEQ +4 (If Z=1, Branch)
        // Encoding: 0xD002 (Cond=0 EQ, Offset=4)
        machine.bus.write_u8(base_addr + 2, 0x02).unwrap();
        machine.bus.write_u8(base_addr + 3, 0xD0).unwrap();

        // Target should be Base + 2 + 4 + 4 = Base + 10 (Wait)
        // PC during execution is (Base+2). Pipeline PC = (Base+2) + 4.
        // Target = PC + 4 + offset?
        // Thumb Bcc: Target = PC + 4 + (imm8 << 1)
        // My decoder: offset = imm8 << 1 = 4.
        // CPU logic: target = pc + 4 + offset.
        // Wait, standard: Target = PC + 4 + (sign_extended(imm8) << 1)
        // If my decoder returns offset=4, and logic is pc+4+offset => pc+8.
        // Let's verify standard.
        // "Branch target address = PC + 4 + (SignExtended(imm8) << 1)"
        // Correct.

        machine.step().unwrap();

        // PC was 0x2000_0002.
        // PC+4 = 0x2000_0006.
        // Offset = 4.
        // Target = 0x2000_000A.

        assert_eq!(machine.cpu.pc, 0x2000_000A);
    }

    #[test]
    fn test_cpu_execute_shifts() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        // LSLS R0, R1, #4
        machine.cpu.r1 = 0x0000_0001;
        // 0x0110 -> (000 00 00100 001 000) ?
        // 00000 00100 001 000 -> 0x0108
        machine.bus.write_u8(base_addr, 0x08).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x01).unwrap();

        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, 0x10);

        // LSRS R2, R3, #2
        machine.cpu.r3 = 0x10;
        // 00001 00010 011 010 -> 0x089A
        machine.bus.write_u8(base_addr + 2, 0x9A).unwrap();
        machine.bus.write_u8(base_addr + 3, 0x08).unwrap();

        machine.step().unwrap();
        assert_eq!(machine.cpu.r2, 0x04);
    }

    #[test]
    fn test_cpu_execute_cmp_reg() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        machine.cpu.r1 = 10;
        machine.cpu.r0 = 5;
        // CMP R1, R0 -> 0x4281
        machine.bus.write_u8(base_addr, 0x81).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x42).unwrap();

        machine.step().unwrap();
        // 10 - 5 = 5. N=0, Z=0, C=1 (no borrow), V=0
        let xpsr = machine.cpu.xpsr >> 28;
        assert_eq!(xpsr & 0b1000, 0); // N
        assert_eq!(xpsr & 0b0100, 0); // Z
        assert_eq!(xpsr & 0b0010, 0b0010); // C
    }

    #[test]
    fn test_cpu_execute_mov_reg() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        machine.cpu.sp = 0x2002_0000;
        // MOV R7, SP -> 0x466F
        machine.bus.write_u8(base_addr, 0x6F).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x46).unwrap();

        machine.step().unwrap();
        assert_eq!(machine.cpu.r7, 0x2002_0000);
    }

    #[test]
    fn test_cpu_execute_strb_imm() {
        let mut machine = create_machine();
        let base_addr: u64 = 0x2000_0000;
        machine.cpu.pc = base_addr as u32;

        machine.cpu.r1 = 0xAB;
        machine.cpu.r0 = 0x2000_1000;
        // STRB R1, [R0, #0] -> 0x7001
        machine.bus.write_u8(base_addr, 0x01).unwrap();
        machine.bus.write_u8(base_addr + 1, 0x70).unwrap();

        machine.step().unwrap();
        assert_eq!(machine.bus.read_u8(0x2000_1000).unwrap(), 0xAB);
    }

    #[test]
    fn test_systick_timer() {
        let mut machine = create_machine();

        // 1. Configure SysTick
        // RVR = 10 (Reload after 10 ticks)
        machine.bus.write_u32(0xE000_E014, 10).unwrap();
        // CSR = 1 (Enable)
        machine.bus.write_u32(0xE000_E010, 1).unwrap();

        // CVR is initially 0, so first tick should reload and start counting?
        // In my impl: tick() checks ENABLE. If 0, returns false.
        // If cvr == 0, cvr = rvr, sets COUNTFLAG.

        // Step 1: PC=0 (Unknown instruction at 0 is likely, but machine.step will still tick systick)
        let _ = machine.step();
        let cvr = machine.bus.read_u32(0xE000_E018).unwrap();
        assert_eq!(cvr, 10);

        // Step 2-11: Count down to 0
        for _ in 0..10 {
            let _ = machine.step();
        }

        let cvr_final = machine.bus.read_u32(0xE000_E018).unwrap();
        assert_eq!(cvr_final, 0);

        let csr = machine.bus.read_u32(0xE000_E010).unwrap();
        assert_eq!(csr & 0x10000, 0x10000); // COUNTFLAG should be set
    }

    #[test]
    fn test_exception_stacking() {
        let mut machine = create_machine();

        // 1. Setup Vector Table for SysTick (Exception 15)
        // Address = 15 * 4 = 60 (0x3C)
        let isr_addr: u32 = 0x0000_1000;
        machine.bus.write_u32(0x3C, isr_addr | 1).unwrap(); // Thumb address

        // 2. Setup initial state
        machine.cpu.pc = 0x2000_0000;
        machine.cpu.sp = 0x2002_0000;
        machine.cpu.r0 = 0x12345678;

        // 3. Trigger SysTick (Reload=1, Enable=3 [ENABLE|TICKINT])
        machine.bus.write_u32(0xE000_E014, 1).unwrap();
        machine.bus.write_u32(0xE000_E010, 3).unwrap();

        // Reload step: writing SYST_CVR cleared the counter to 0, so the first
        // tick reloads RVR (=1) without firing — SysTick is edge-triggered on a
        // count-down to zero, not on a held zero.
        let _ = machine.step();

        // Step 1: counter 1->0, SysTick wrap pends exception 15.
        let _ = machine.step();

        // Step 2: next step detects the pending exception AND handles it —
        // stacking and jumping to 0x1000.
        let _ = machine.step();

        assert_eq!(machine.cpu.pc, 0x1000);
        assert_eq!(machine.cpu.sp, 0x2002_0000 - 32);
        assert_eq!(machine.cpu.lr, 0xFFFF_FFF9);

        // Check if R0 was stacked correctly at [SP]
        let stacked_r0 = machine.bus.read_u32(machine.cpu.sp as u64).unwrap();
        assert_eq!(stacked_r0, 0x12345678);
    }

    #[test]
    fn test_exception_lifecycle() {
        let mut machine = create_machine();

        // 1. Setup SysTick Vector
        let isr_addr: u32 = 0x0000_1000;
        machine.bus.write_u32(0x3C, isr_addr | 1).unwrap();

        // 2. Setup initial state
        machine.cpu.pc = 0x2000_0000;
        machine.cpu.sp = 0x2002_0000;
        machine.cpu.r0 = 10;
        machine.cpu.r7 = 20;

        // 3. Trigger SysTick (Reload=1 so the wrap is one count-down away).
        machine.bus.write_u32(0xE000_E014, 1).unwrap();
        machine.bus.write_u32(0xE000_E010, 3).unwrap();

        // Reload step: writing SYST_CVR cleared the counter to 0; the first tick
        // reloads RVR without firing (edge-triggered on count-down to zero).
        machine.step().unwrap();

        // Step 1: counter 1->0, SysTick wraps and pends exception 15.
        machine.step().unwrap();

        // Step 2: Handle Exception (Entry)
        machine.step().unwrap();
        assert_eq!(machine.cpu.pc, 0x1000);
        assert_eq!(machine.cpu.lr, 0xFFFF_FFF9);

        // 4. In ISR: Modify R0, then BX LR
        // MOV R0, #42 -> 0x202A
        machine.bus.write_u8(0x1000, 0x2A).unwrap();
        machine.bus.write_u8(0x1001, 0x20).unwrap();
        // BX LR -> 0x4770 (BX R14)
        machine.bus.write_u8(0x1002, 0x70).unwrap();
        machine.bus.write_u8(0x1003, 0x47).unwrap();

        // Step 3: Execute MOV R0, #42 in ISR
        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, 42);

        // With RVR=1 the counter wraps again inside this two-instruction ISR,
        // and a pending SysTick at BX LR tail-chains straight back into the
        // handler. Stop the timer and clear the pend (ICSR.PENDSTCLR) so the
        // return reaches Thread mode.
        machine.bus.write_u32(0xE000_E010, 0).unwrap();
        machine.bus.write_u32(0xE000_ED04, 1 << 25).unwrap();

        // Step 4: Execute BX LR (Exception Return)
        machine.step().unwrap();

        // 5. Verify restored state. Two instructions ran at the (zeroed) reset
        // PC before the wrap — the reload tick step and the count-down step —
        // each a 2-byte NOP, so the interrupted/restored PC is original + 4.
        assert_eq!(machine.cpu.pc, 0x2000_0004);
        assert_eq!(machine.cpu.r0, 10); // Original R0 restored!
        assert_eq!(machine.cpu.sp, 0x2002_0000); // SP restored
        assert_eq!(machine.cpu.r7, 20); // R7 was untouched
    }

    #[test]
    fn test_exception_return_via_pop_pc_uses_updated_sp() {
        let mut machine = create_machine();

        machine.bus.write_u32(0x3C, 0x0000_1001).unwrap();
        machine.cpu.pc = 0x2000_0002;
        machine.cpu.sp = 0x2002_0000;
        machine.cpu.r0 = 0x1111_2222;
        machine.cpu.r3 = 0x3333_4444;
        machine.cpu.set_exception_pending(15);

        machine
            .cpu
            .step(&mut machine.bus, &[], &machine.config)
            .unwrap();
        assert_eq!(machine.cpu.pc, 0x1000);
        assert_eq!(machine.cpu.lr, 0xFFFF_FFF9);

        // push {r3, lr}; pop {r3, pc}
        machine.bus.write_u16(0x1000, 0xB508).unwrap();
        machine.bus.write_u16(0x1002, 0xBD08).unwrap();

        machine
            .cpu
            .step(&mut machine.bus, &[], &machine.config)
            .unwrap();
        assert_eq!(machine.cpu.sp, 0x2002_0000 - 40);

        machine
            .cpu
            .step(&mut machine.bus, &[], &machine.config)
            .unwrap();

        assert_eq!(machine.cpu.pc, 0x2000_0002);
        assert_eq!(machine.cpu.sp, 0x2002_0000);
        assert_eq!(machine.cpu.r0, 0x1111_2222);
        assert_eq!(machine.cpu.r3, 0x3333_4444);
    }

    #[test]
    fn test_iteration_7_instructions() {
        let mut machine: Machine<CortexM> = create_machine();
        machine.cpu.sp = 0x2000_1000;

        // 1. ADD SP, #12 (3 * 4) -> 0xB003
        machine.bus.write_u16(0, 0xB003).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.sp, 0x2000_100C);

        // 2. SUB SP, #16 (4 * 4) -> 0xB084
        machine.cpu.pc = 2;
        machine.bus.write_u16(2, 0xB084).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.sp, 0x2000_0FFC);

        // 3. ADD R0, R8 (High Reg) -> 0x4440 (Rd=R0, Rm=R8)
        machine.cpu.r0 = 10;
        machine.cpu.r8 = 20;
        machine.cpu.pc = 4;
        machine.bus.write_u16(4, 0x4440).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, 30);

        // 4. CPSID i -> 0xB672
        machine.cpu.primask = false;
        machine.cpu.pc = 6;
        machine.bus.write_u16(6, 0xB672).unwrap();
        machine.step().unwrap();
        assert!(machine.cpu.primask);

        // 5. CPSIE i -> 0xB662
        machine.cpu.pc = 8;
        machine.bus.write_u16(8, 0xB662).unwrap();
        machine.step().unwrap();
        assert!(!machine.cpu.primask);
    }

    #[test]
    fn test_iteration_8_instructions() {
        let mut machine: Machine<CortexM> = create_machine();

        // 1. STRH R1, [R0, #4] -> 0x8081 (Rn=R0, Rt=R1, imm5=2 so imm=4)
        machine.cpu.r0 = 0x2000_1000;
        machine.cpu.r1 = 0xABCD;
        machine.bus.write_u16(0, 0x8081).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.bus.read_u16(0x2000_1004).unwrap(), 0xABCD);

        // 2. LDRH R2, [R0, #4] -> 0x8882 (Rn=R0, Rt=R2, imm5=2 so imm=4)
        machine.cpu.pc = 2;
        machine.bus.write_u16(2, 0x8882).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r2, 0xABCD);

        // 3. STM R0!, {R1, R2} -> 0xC006 (Rn=R0, Regs=0x06 (R1,R2))
        machine.cpu.r0 = 0x2000_2000;
        machine.cpu.r1 = 0x11223344;
        machine.cpu.r2 = 0x55667788;
        machine.cpu.pc = 4;
        machine.bus.write_u16(4, 0xC006).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.bus.read_u32(0x2000_2000).unwrap(), 0x11223344);
        assert_eq!(machine.bus.read_u32(0x2000_2004).unwrap(), 0x55667788);
        assert_eq!(machine.cpu.r0, 0x2000_2008); // Rn updated

        // 4. LDM R0!, {R3, R4} -> 0xC818 (Rn=R0, Regs=0x18 (R3,R4))
        // Base is 0x2000_2008 now. Let's write some data there.
        machine.bus.write_u32(0x2000_2008, 0xAAAAAAAA).unwrap();
        machine.bus.write_u32(0x2000_200C, 0xBBBBBBBB).unwrap();
        machine.cpu.pc = 6;
        machine.bus.write_u16(6, 0xC818).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r3, 0xAAAAAAAA);
        assert_eq!(machine.cpu.r4, 0xBBBBBBBB);
        assert_eq!(machine.cpu.r0, 0x2000_2010); // Rn updated

        // 5. MULS R0, R1 -> 0x4348 (Rd=R0, Rn=R1)
        machine.cpu.r0 = 10;
        machine.cpu.r1 = 20;
        machine.cpu.pc = 8;
        machine.bus.write_u16(8, 0x4348).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, 200);
    }

    #[test]
    fn test_nvic_external_interrupt() {
        let mut machine: Machine<CortexM> = create_machine();

        // Give the core a real stack. `create_machine` builds the CPU straight from
        // `CortexM::default()` without a `reset()`, so SP is 0 — and exception entry
        // stacks an 8-word frame at SP-32 = 0xFFFF_FFE0, which no region covers. On
        // silicon that is a stacking bus fault at exception entry; the sim now
        // surfaces it instead of discarding all eight stacking writes. Any machine
        // that has actually booted has SP loaded from the vector table.
        machine.cpu.sp = 0x2000_1000;
        machine.cpu.msp = 0x2000_1000;

        // IRQ 0 (Exception 16)
        let irq_num = 16;
        let isr_addr = 0x2000;
        // Vector at VTOR + (16 * 4) = 0x40
        machine.bus.write_u32(0x40, isr_addr | 1).unwrap();

        // 1. Initially disabled. Peripheral ticks but nothing should happen.
        // Mock a peripheral at 0x4000_0000 with IRQ 16
        machine.bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "mock".to_string(),
            base: 0x4000_0000,
            size: 0x10,
            irq: Some(irq_num),
            dev: Box::new(crate::peripherals::stub::StubPeripheral::new(0)),
            ticks_remaining: 0,
            clock_gate: None,
        });
        // (Note: StubPeripheral::tick returns false. I should use a more active one or just pend manually)

        // Manually pend it in NVIC ISPR
        machine.bus.write_u8(0xE000E100 + 0x100, 1).unwrap(); // ISPR0 bit 0
        machine.step().unwrap();
        assert_ne!(machine.cpu.pc, isr_addr); // Should NOT have jumped (disabled)

        // 2. Enable in NVIC ISER
        machine.bus.write_u8(0xE000E100, 1).unwrap(); // ISER0 bit 0
        machine.step().unwrap(); // Step instruction, collect interrupt
        machine.step().unwrap(); // Handle interrupt
        assert_eq!(machine.cpu.pc, isr_addr); // Should JUMP now
    }

    #[test]
    fn test_vtor_relocation() {
        let mut machine: Machine<CortexM> = create_machine();

        // Relocate VTOR to RAM at 0x2000_0000
        machine.bus.write_u32(0xE000ED08, 0x2000_0000).unwrap();

        // Exception 15 (SysTick) at new VTOR + 0x3C = 0x2000_003C
        let isr_addr = 0x5000;
        machine.bus.write_u32(0x2000_003C, isr_addr | 1).unwrap();

        // Verify reset works from new VTOR
        machine.bus.write_u32(0x2000_0000, 0x2002_0000).unwrap(); // SP
        machine.bus.write_u32(0x2000_0004, 0x1000).unwrap(); // PC
        machine.reset().unwrap();
        assert_eq!(machine.cpu.pc, 0x1000);
        assert_eq!(machine.cpu.sp, 0x2002_0000);

        // Verify exception uses new VTOR
        machine.cpu.set_exception_pending(15);
        machine.step().unwrap();
        assert_eq!(machine.cpu.pc, isr_addr);
    }

    #[test]
    fn test_mov_w_instruction() {
        let mut machine: Machine<CortexM> = create_machine();
        machine.cpu.pc = 0;
        machine.cpu.sp = 0x2000_1000;

        // Test MOV.W R0, #0x55
        // Encoding: 0xF04F 0x0055
        // imm12 = 0x055 (i=0, imm3=0, imm8=0x55)
        // Pattern 0, no rotation -> result = 0x55
        machine.bus.write_u16(0, 0xF04F).unwrap();
        machine.bus.write_u16(2, 0x0055).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, 0x55, "MOV.W R0, #0x55 failed");
        assert_eq!(machine.cpu.pc, 4, "PC should advance by 4");

        // Test MOV.W R1, #0x42
        // Encoding: 0xF04F 0x0142
        // imm12 = 0x042 (i=0, imm3=0, imm8=0x42)
        // Pattern 0, no rotation -> result = 0x42
        machine.cpu.pc = 4;
        machine.bus.write_u16(4, 0xF04F).unwrap();
        machine.bus.write_u16(6, 0x0142).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r1, 0x42, "MOV.W R1, #0x42 failed");
        assert_eq!(machine.cpu.pc, 8, "PC should advance by 4");
    }

    #[test]
    fn test_mvn_w_instruction() {
        let mut machine: Machine<CortexM> = create_machine();
        machine.cpu.pc = 0;
        machine.cpu.sp = 0x2000_1000;

        // Test MVN.W R0, #0x55
        // Encoding: 0xF06F 0x0055
        // imm12 = 0x055, expands to 0x55, then inverted to 0xFFFFFFAA
        machine.bus.write_u16(0, 0xF06F).unwrap();
        machine.bus.write_u16(2, 0x0055).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, !0x55, "MVN.W R0, #0x55 failed");
        assert_eq!(machine.cpu.pc, 4, "PC should advance by 4");
    }

    #[test]
    fn test_division_instructions() {
        let mut machine: Machine<CortexM> = create_machine();
        machine.cpu.pc = 0;
        machine.cpu.sp = 0x2000_1000;

        // Test UDIV: R0 = R1 / R2 (100 / 5 = 20)
        // Encoding: 0xFBB1 0xF0F2 (UDIV R0, R1, R2)
        machine.cpu.r1 = 100;
        machine.cpu.r2 = 5;
        machine.bus.write_u16(0, 0xFBB1).unwrap();
        machine.bus.write_u16(2, 0xF0F2).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, 20, "UDIV 100/5 failed");
        assert_eq!(machine.cpu.pc, 4);

        // Test SDIV: R3 = R4 / R5 (-100 / 5 = -20)
        // Encoding: 0xFB94 0xF3F5 (SDIV R3, R4, R5)
        machine.cpu.pc = 4;
        machine.cpu.r4 = (-100i32) as u32;
        machine.cpu.r5 = 5;
        machine.bus.write_u16(4, 0xFB94).unwrap();
        machine.bus.write_u16(6, 0xF3F5).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r3 as i32, -20, "SDIV -100/5 failed");
        assert_eq!(machine.cpu.pc, 8);

        // Test division by zero (should return 0)
        machine.cpu.pc = 8;
        machine.cpu.r6 = 100;
        machine.cpu.r7 = 0;
        machine.bus.write_u16(8, 0xFBB6).unwrap();
        machine.bus.write_u16(10, 0xF8F7).unwrap(); // UDIV R8, R6, R7
        machine.step().unwrap();
        assert_eq!(machine.cpu.r8, 0, "Division by zero should return 0");
    }

    #[test]
    fn test_gpio_basic() {
        let mut machine: Machine<CortexM> = create_machine();

        // GPIOA Base: 0x4001_0800
        // CRL: 0x00, IDR: 0x08, ODR: 0x0C, BSRR: 0x10, BRR: 0x14

        // 1. Check reset values
        let crl = machine.bus.read_u32(0x4001_0800).unwrap();
        assert_eq!(crl, 0x4444_4444, "GPIOA_CRL reset value mismatched");

        // 2. Test ODR write
        machine.bus.write_u32(0x4001_080C, 0x1234).unwrap();
        let odr = machine.bus.read_u32(0x4001_080C).unwrap();
        assert_eq!(odr, 0x1234, "GPIOA_ODR write/read mismatched");

        // 3. Test BSRR Set (Pin 5)
        machine.bus.write_u32(0x4001_0810, 1 << 5).unwrap();
        let odr = machine.bus.read_u32(0x4001_080C).unwrap();
        assert_eq!(odr, 0x1234 | (1 << 5), "GPIOA_BSRR Set failed");

        // 4. Test BSRR Reset (Pin 4)
        machine.bus.write_u32(0x4001_0810, 1 << (16 + 4)).unwrap();
        let odr = machine.bus.read_u32(0x4001_080C).unwrap();
        assert_eq!(
            odr,
            (0x1234 | (1 << 5)) & !(1 << 4),
            "GPIOA_BSRR Reset failed"
        );

        // 5. Test BRR (Pin 5)
        machine.bus.write_u32(0x4001_0814, 1 << 5).unwrap();
        let odr = machine.bus.read_u32(0x4001_080C).unwrap();
        assert_eq!(
            odr,
            (0x1234 | (1 << 5)) & !(1 << 4) & !(1 << 5),
            "GPIOA_BRR failed"
        );
    }

    #[test]
    fn test_metrics_collection() {
        use crate::metrics::PerformanceMetrics;
        let mut machine = create_machine();
        let metrics = std::sync::Arc::new(PerformanceMetrics::new());
        machine.add_observer(metrics.clone());

        // Setup: R0 = 10 (16-bit MOV)
        // Code: 200A (MOV R0, #10)
        machine.bus.write_u16(0x0, 0x200A).unwrap();
        machine.cpu.pc = 0x0;

        machine.step().unwrap();
        assert_eq!(metrics.get_instructions(), 1);
        assert_eq!(metrics.get_cycles(), 1);

        // Setup: BL #0 (32-bit instruction)
        // Code: F000 F800 (BL +0)
        machine.bus.write_u16(0x2, 0xF000).unwrap();
        machine.bus.write_u16(0x4, 0xF800).unwrap();
        machine.cpu.pc = 0x2;

        machine.step().unwrap();
        assert_eq!(metrics.get_instructions(), 2);
        assert_eq!(metrics.get_cycles(), 3); // 1 (MOV) + 2 (BL) = 3
    }

    /// Peripheral tick-cost accounting through the observer channel. The cost
    /// source is a dedicated test peripheral: SysTick used to charge one cycle
    /// per enabled tick, but that was a sim artifact (real SysTick consumes no
    /// core cycles) removed by the walk-free B1 migration — asserted below so
    /// it cannot silently come back and re-skew `total_cycles`.
    #[test]
    fn test_peripheral_cycle_accounting() {
        use crate::metrics::PerformanceMetrics;

        #[derive(Debug)]
        struct CostTicker;
        impl crate::Peripheral for CostTicker {
            fn read(&self, _offset: u64) -> crate::SimResult<u8> {
                Ok(0)
            }
            fn write(&mut self, _offset: u64, _value: u8) -> crate::SimResult<()> {
                Ok(())
            }
            fn tick(&mut self) -> crate::PeripheralTickResult {
                crate::PeripheralTickResult {
                    cycles: 1,
                    ..Default::default()
                }
            }
        }

        let mut machine = create_machine();
        let metrics = std::sync::Arc::new(PerformanceMetrics::new());
        machine.add_observer(metrics.clone());

        machine.bus.add_peripheral(
            "cost_ticker",
            0x5100_0000,
            0x100,
            None,
            Box::new(CostTicker),
        );
        // An ENABLED SysTick must NOT contribute tick cost (B1 normalization).
        machine.bus.write_u32(0xE000_E010, 1).unwrap(); // CSR = ENABLE

        // MOV R0, #10 (16-bit)
        machine.bus.write_u16(0x0, 0x200A).unwrap();
        machine.cpu.pc = 0x0;

        machine.step().unwrap();

        assert_eq!(metrics.get_instructions(), 1);
        assert_eq!(metrics.get_peripheral_cycles_total(), 1);
        assert_eq!(metrics.get_peripheral_cycles("cost_ticker"), 1);
        assert_eq!(metrics.get_peripheral_cycles("systick"), 0);
        assert_eq!(metrics.get_cycles(), 2); // 1 (MOV) + 1 (CostTicker tick)
    }

    #[test]
    fn test_bit_field_instructions() {
        let mut machine: Machine<CortexM> = create_machine();

        // Test UBFX (Unsigned Bit Field Extract)
        // Extract bits [7:4] from 0xABCD1234
        // UBFX R1, R0, #4, #4
        // Encoding: h1 = 0xF3C0 (1111 0011 1100 0000)
        // h2 = 0imm3 Rd imm2 widthm1
        // lsb = 4 = (imm3<<2)|imm2 = (1<<2)|0 = 4
        // widthm1 = 3 (width-1)
        // h2 = 0001 0001 0000 0011 = 0x1103
        machine.cpu.r0 = 0xABCD1234;
        machine.cpu.pc = 0x0;
        machine.bus.write_u16(0x0, 0xF3C0).unwrap();
        machine.bus.write_u16(0x2, 0x1103).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r1, 0x3); // Bits [7:4] = 0x3

        // Test SBFX (Signed Bit Field Extract)
        // Extract bits [7:4] from 0xFFFFFFF0 (negative)
        // SBFX R2, R0, #4, #4
        // lsb=4: imm3=1, imm2=0 -> (1<<2)|0 = 4
        // widthm1=3 (width-1)
        // h1 = 0xF340, h2 = 0x1203
        machine.cpu.r0 = 0xFFFFFFF0;
        machine.cpu.pc = 0x4;
        machine.bus.write_u16(0x4, 0xF340).unwrap();
        machine.bus.write_u16(0x6, 0x1203).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r2, 0xFFFFFFFF); // Sign-extended 0xF

        // Test BFC (Bit Field Clear)
        // Clear bits [7:4] in R3
        // BFC R3, #4, #4
        // lsb=4: imm3=1, imm2=0
        // msb=7 (lsb+width-1)
        // h1 = 0xF36F (Rn=0xF for BFC), h2 = 0x1307
        machine.cpu.r3 = 0xFFFFFFFF;
        machine.cpu.pc = 0x8;
        machine.bus.write_u16(0x8, 0xF36F).unwrap();
        machine.bus.write_u16(0xA, 0x1307).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r3, 0xFFFFFF0F); // Bits [7:4] cleared

        // Test BFI (Bit Field Insert)
        // Insert bits [3:0] of R0 into bits [7:4] of R4
        // BFI R4, R0, #4, #4
        // lsb=4: imm3=1, imm2=0
        // msb=7
        // h1 = 0xF360 (Rn=0), h2 = 0x1407
        machine.cpu.r0 = 0x0000000A;
        machine.cpu.r4 = 0xFFFFFF0F;
        machine.cpu.pc = 0xC;
        machine.bus.write_u16(0xC, 0xF360).unwrap();
        machine.bus.write_u16(0xE, 0x1407).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r4, 0xFFFFFFAF); // Inserted 0xA into bits [7:4]
    }

    #[test]
    fn test_misc_thumb2_instructions() {
        let mut machine: Machine<CortexM> = create_machine();

        // Test CLZ (Count Leading Zeros)
        // CLZ R1, R0
        // h1 = 0xFAB0, h2 = 0xF180 (for R0, R1)
        machine.cpu.r0 = 0x00000100; // 23 leading zeros
        machine.cpu.pc = 0x0;
        machine.bus.write_u16(0x0, 0xFAB0).unwrap();
        machine.bus.write_u16(0x2, 0xF180).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r1, 23);

        // Test RBIT (Reverse Bits)
        // RBIT R2, R0
        machine.cpu.r0 = 0x12345678;
        machine.cpu.pc = 0x4;
        machine.bus.write_u16(0x4, 0xFA90).unwrap();
        machine.bus.write_u16(0x6, 0xF2A0).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r2, 0x1E6A2C48); // Bit-reversed

        // Test REV (Byte-Reverse Word)
        // REV R3, R0
        machine.cpu.r0 = 0x12345678;
        machine.cpu.pc = 0x8;
        machine.bus.write_u16(0x8, 0xFA90).unwrap();
        machine.bus.write_u16(0xA, 0xF380).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r3, 0x78563412); // Byte-reversed

        // Test REV16 (Byte-Reverse Packed Halfword)
        // REV16 R4, R0
        machine.cpu.r0 = 0x12345678;
        machine.cpu.pc = 0xC;
        machine.bus.write_u16(0xC, 0xFA90).unwrap();
        machine.bus.write_u16(0xE, 0xF490).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r4, 0x34127856); // Halfwords byte-reversed

        // Test REVSH (Reverse byte order in lower halfword, sign extend)
        // REVSH R5, R0
        // h1 = 0xFA90 (Rm=0 in bits 3:0)
        // h2: 1111 dddd 1011 mmmm where dddd=Rd=5, mmmm=Rm=0
        // h2 = 0xF5B0
        machine.cpu.r0 = 0x1234ABCD;
        machine.cpu.pc = 0x10;
        machine.bus.write_u16(0x10, 0xFA90).unwrap();
        machine.bus.write_u16(0x12, 0xF5B0).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r5, 0xFFFFCDAB);
    }

    #[test]
    fn test_ittee_then_else_execution_flow() {
        let mut machine: Machine<CortexM> = create_machine();

        machine.cpu.pc = 0x0;
        machine.cpu.r0 = 0;
        machine.cpu.r3 = 0;

        // cmp r3, r0
        machine.bus.write_u16(0x0, 0x4283).unwrap();
        // ittee cs
        machine.bus.write_u16(0x2, 0xBF27).unwrap();
        // rsbcs r3, r3, #63
        machine.bus.write_u16(0x4, 0xF1C3).unwrap();
        machine.bus.write_u16(0x6, 0x033F).unwrap();
        // addcs r0, r0, r3
        machine.bus.write_u16(0x8, 0x18C0).unwrap();
        // subcc r0, r0, r3
        machine.bus.write_u16(0xA, 0x1AC0).unwrap();
        // addcc.w r0, r0, #-1
        machine.bus.write_u16(0xC, 0xF100).unwrap();
        machine.bus.write_u16(0xE, 0x30FF).unwrap();

        for _ in 0..5 {
            machine.step().unwrap();
        }

        assert_eq!(machine.cpu.r0, 63);
    }

    #[test]
    fn test_itet_ls_preserves_condition_low_bit() {
        let mut machine: Machine<CortexM> = create_machine();

        machine.cpu.pc = 0x0;
        machine.cpu.r0 = 0;

        // cmp r0, #0  => Z=1, C=1, so LS is true and HI is false.
        machine.bus.write_u16(0x0, 0x2800).unwrap();
        // itet ls
        machine.bus.write_u16(0x2, 0xBF96).unwrap();
        // movls r1, #1
        machine.bus.write_u16(0x4, 0x2101).unwrap();
        // movhi r1, #2
        machine.bus.write_u16(0x6, 0x2102).unwrap();
        // movls r2, #3
        machine.bus.write_u16(0x8, 0x2203).unwrap();

        for _ in 0..5 {
            machine.step().unwrap();
        }

        assert_eq!(machine.cpu.r1, 1);
        assert_eq!(machine.cpu.r2, 3);
    }

    /// T1 shift-immediate (LSLS/LSRS/ASRS 16-bit encodings) sets flags only
    /// OUTSIDE an IT block (`setflags = !InITBlock()`). Inside an IT block
    /// the same encoding is the flag-preserving form, so it must not
    /// re-evaluate the block's condition mid-flight.
    ///
    /// Regression for the Tier-1 H563/WBA52 gpio check epilogue:
    ///   lsls r1, r1, #26   ; N := bit5  (outside IT)
    ///   itt  mi
    ///   lslmi r0, r0, #26  ; r0=0 -> if flags leaked, N clears here...
    ///   movmi r2, #0       ; ...and this THEN op is wrongly skipped
    #[test]
    fn test_it_block_t1_shift_immediate_does_not_set_flags() {
        let mut machine: Machine<CortexM> = create_machine();

        machine.cpu.pc = 0x0;
        machine.cpu.r0 = 0; // shifted inside the IT block, result 0
        machine.cpu.r1 = 1 << 5; // bit 5 set -> lsls #26 makes N=1
        machine.cpu.r2 = 0xDEAD; // must be cleared by the last THEN op

        // lsls r1, r1, #26
        machine.bus.write_u16(0x0, 0x0689).unwrap();
        // itt mi
        machine.bus.write_u16(0x2, 0xBF44).unwrap();
        // lslmi r0, r0, #26  (T1 encoding; must NOT set flags in IT block)
        machine.bus.write_u16(0x4, 0x0680).unwrap();
        // movmi r2, #0
        machine.bus.write_u16(0x6, 0x2200).unwrap();

        for _ in 0..4 {
            machine.step().unwrap();
        }

        assert_eq!(machine.cpu.r0, 0);
        assert_eq!(
            machine.cpu.r2, 0,
            "movmi was skipped: the in-IT T1 shift leaked flags and \
             cleared N mid-block"
        );
    }

    #[test]
    fn test_thumb2_str_reg_shifted_store() {
        let mut machine: Machine<CortexM> = create_machine();

        machine.cpu.pc = 0x0;
        machine.cpu.r3 = 0x2000_0100;
        machine.cpu.r2 = 1;
        machine.cpu.r6 = 0xDEAD_BEEF;

        // str.w r6, [r3, r2, lsl #2]
        machine.bus.write_u16(0x0, 0xF843).unwrap();
        machine.bus.write_u16(0x2, 0x6022).unwrap();

        machine.step().unwrap();

        assert_eq!(machine.bus.read_u32(0x2000_0104).unwrap(), 0xDEAD_BEEF);
    }

    #[test]
    fn test_ite_eq_moveq_movne_flow() {
        let mut machine: Machine<CortexM> = create_machine();

        machine.cpu.pc = 0x0;
        machine.cpu.r0 = 0;
        machine.cpu.r1 = 0;
        machine.cpu.r3 = 0x4000_4400;

        // cmp r1, #0
        machine.bus.write_u16(0x0, 0x2900).unwrap();
        // ite eq
        machine.bus.write_u16(0x2, 0xBF0C).unwrap();
        // moveq r0, r3
        machine.bus.write_u16(0x4, 0x4618).unwrap();
        // movne r0, #0
        machine.bus.write_u16(0x6, 0x2000).unwrap();

        for _ in 0..4 {
            machine.step().unwrap();
        }

        assert_eq!(machine.cpu.r0, 0x4000_4400);
    }

    #[test]
    fn test_thumb2_rsb_immediate_execution() {
        let mut machine: Machine<CortexM> = create_machine();

        machine.cpu.pc = 0x0;
        machine.cpu.r3 = 0;

        // rsb.w r3, r3, #63
        machine.bus.write_u16(0x0, 0xF1C3).unwrap();
        machine.bus.write_u16(0x2, 0x033F).unwrap();

        machine.step().unwrap();

        assert_eq!(machine.cpu.r3, 63);
    }

    #[test]
    fn test_bitfield_instructions() {
        let mut machine: Machine<CortexM> = create_machine();

        // 1. BFI R0, R1, #4, #8
        // Rd=0, Rn=1, lsb=4, width=8. msb=11.
        // imm3=1, imm2=0, msb=11 (0x0B). h2 = 0x100B.
        machine.cpu.r0 = 0xFFFF_FFFF;
        machine.cpu.r1 = 0x0000_00AB;
        machine.cpu.pc = 0x0;
        machine.bus.write_u16(0x0, 0xF361).unwrap();
        machine.bus.write_u16(0x2, 0x100B).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r0, 0xFFFFFABF);

        // 2. BFC R2, #8, #16
        // Rd=2, lsb=8, width=16. msb=23 (0x17).
        machine.cpu.r2 = 0xFFFF_FFFF;
        machine.cpu.pc = 0x4;
        machine.bus.write_u16(0x4, 0xF36F).unwrap();
        machine.bus.write_u16(0x6, 0x2217).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r2, 0xFF0000FF);

        // 3. UBFX R3, R4, #4, #8
        machine.cpu.r4 = 0x0000_ABCD;
        machine.cpu.pc = 0x8;
        machine.bus.write_u16(0x8, 0xF3C4).unwrap();
        machine.bus.write_u16(0xA, 0x1307).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r3, 0xBC);

        // 4. SBFX R5, R6, #4, #8
        // R6 binary: ... 1010 1000 0000. Bits 11:4 = 0xA8.
        machine.cpu.r6 = 0x0000_0A80;
        machine.cpu.pc = 0xC;
        machine.bus.write_u16(0xC, 0xF346).unwrap();
        machine.bus.write_u16(0xE, 0x1507).unwrap();
        machine.step().unwrap();
        assert_eq!(machine.cpu.r5, 0xFFFFFFA8);
    }

    #[test]
    fn test_adc_conversion() {
        use crate::peripherals::adc::Adc;

        // 1. Setup Machine with ADC
        let mut bus = crate::bus::SystemBus::new();
        bus.peripherals.push(crate::bus::PeripheralEntry {
            name: "adc1".to_string(),
            base: 0x4001_2400,
            size: 0x400,
            irq: Some(18), // ADC1_2 global interrupt
            dev: Box::new(Adc::new()),
            ticks_remaining: 0,
            clock_gate: None,
        });

        let (cpu, _nvic) = crate::system::cortex_m::configure_cortex_m(&mut bus);
        let mut machine = Machine::new(cpu, bus);

        // 2. Enable ADC with software trigger selected (RM0008: ADON|EXTSEL=111)
        // Offset 0x08. Adc::new() is Stm32F1 layout — SWSTART is bit 22, not 30.
        let adc_base = 0x4001_2400;
        let cr2_addr = adc_base + 0x08;
        const ADON: u32 = 1 << 0;
        const EXTSEL_SW: u32 = 0b111 << 17; // software trigger
        const SWSTART: u32 = 1 << 22; // F1 ADC_CR2.SWSTART (ST headers 0x00400000)
        machine.bus.write_u32(cr2_addr, ADON | EXTSEL_SW).unwrap();

        // 3. Start conversion: rising edge of SWSTART with EXTSEL=111
        machine
            .bus
            .write_u32(cr2_addr, ADON | EXTSEL_SW | SWSTART)
            .unwrap();

        // 4. Step simulation to process conversion (cycles = 14)
        // We need to execute instructions or just tick.
        // Let's run NOPs.
        machine.bus.write_u16(0x0, 0xBF00).unwrap(); // NOP
        machine.cpu.pc = 0x0;

        // Run enough steps for conversion
        for _ in 0..20 {
            machine.step().unwrap();
        }

        // 5. Verify Result
        let dr_addr = adc_base + 0x4C;
        let sr_addr = adc_base;

        // RM0008 §11.12.1: reading ADC_DR clears EOC, so sample SR first.
        let sr = machine.bus.read_u32(sr_addr).unwrap();
        let dr = machine.bus.read_u32(dr_addr).unwrap();

        assert_ne!(dr, 0, "Data Register should have updated value");
        assert_eq!(
            sr & (1 << 1),
            (1 << 1),
            "EOC bit should be set in Status Register"
        );
        assert_eq!(
            machine.bus.read_u32(sr_addr).unwrap() & (1 << 1),
            0,
            "reading DR clears EOC"
        );
    }

    #[test]
    fn test_state_snapshot() {
        use crate::snapshot::MachineSnapshot;

        let mut bus = crate::bus::SystemBus::new();
        // Use default peripherals (Rest of setup matches SystemBus defaults)

        let (cpu, _nvic) = crate::system::cortex_m::configure_cortex_m(&mut bus);
        let mut machine = Machine::new(cpu, bus);

        // Modify CPU state
        machine.cpu.r0 = 42;
        machine.cpu.set_pc(0x0800_0000);

        // Modify Peripheral state (GPIOA ODR)
        machine.bus.write_u32(0x4001_080C, 0xAA).unwrap();

        let val = machine.bus.read_u32(0x4001_080C).unwrap();
        assert_eq!(val, 0xAA, "Readback failed");

        // Take snapshot
        let snap = machine.snapshot();

        // Verify CPU
        if let crate::snapshot::CpuSnapshot::Arm(s) = &snap.cpu {
            assert_eq!(s.registers[0], 42);
            assert_eq!(s.registers[15], 0x0800_0000); // PC is R15
        } else {
            panic!("Expected ARM snapshot");
        }

        // Verify Peripheral via JSON Value inspection
        // snap.peripherals is HashMap<String, serde_json::Value>
        let gpioa = snap.peripherals.get("gpioa").expect("gpioa missing");
        let odr = gpioa
            .get("odr")
            .expect("odr missing")
            .as_u64()
            .expect("odr not u64");
        assert_eq!(odr, 0xAA);

        // Check serialization
        let json_str = serde_json::to_string_pretty(&snap).unwrap();
        println!("Snapshot JSON:\n{}", json_str);

        // Check deserialization
        let _snap_restored: MachineSnapshot = serde_json::from_str(&json_str).unwrap();
    }

    #[test]
    fn test_snapshot_schema_mismatch_rejected() {
        use crate::snapshot::{MachineSnapshot, SCHEMA_VERSION};

        let mut machine = create_machine();
        let mut snap = machine.snapshot();
        snap.schema_version = SCHEMA_VERSION.wrapping_add(1);

        match machine.apply_snapshot(snap) {
            Err(crate::SimulationError::SnapshotSchemaMismatch { expected, got }) => {
                assert_eq!(expected, SCHEMA_VERSION);
                assert_eq!(got, SCHEMA_VERSION.wrapping_add(1));
            }
            other => panic!("expected SnapshotSchemaMismatch, got {:?}", other),
        }

        // Round-trip through JSON: same mismatched version must still reject.
        let bad = MachineSnapshot {
            schema_version: 999,
            cpu: machine.snapshot().cpu,
            peripherals: std::collections::HashMap::new(),
        };
        assert!(matches!(
            machine.apply_snapshot(bad),
            Err(crate::SimulationError::SnapshotSchemaMismatch { .. })
        ));
    }

    #[test]
    fn test_snapshot_missing_version_defaults_to_v0() {
        // An old snapshot file written before we added `schema_version` will
        // serde-deserialize with schema_version = 0 via the default.
        let mut machine = create_machine();
        let v1 = machine.snapshot();
        assert_eq!(v1.schema_version, crate::snapshot::SCHEMA_VERSION);

        let mut obj = serde_json::to_value(&v1).unwrap();
        obj.as_object_mut().unwrap().remove("schema_version");
        let roundtrip: crate::snapshot::MachineSnapshot =
            serde_json::from_value(obj).expect("snapshot deserializes without version");
        assert_eq!(roundtrip.schema_version, 0);
        assert!(matches!(
            machine.apply_snapshot(roundtrip),
            Err(crate::SimulationError::SnapshotSchemaMismatch { got: 0, .. })
        ));
    }

    #[test]
    fn test_declarative_peripheral_integration() {
        use crate::peripherals::declarative::GenericPeripheral;
        use labwired_config::PeripheralDescriptor;

        let yaml_path = "../../tests/fixtures/descriptors/mock_timer.yaml";
        let desc = PeripheralDescriptor::from_file(yaml_path).expect("Failed to load YAML");
        let mut p = GenericPeripheral::new(desc);

        // Verify Reset Values
        assert_eq!(p.read(0x00).unwrap(), 0x00, "CTRL reset value");
        assert_eq!(p.read(0x08).unwrap(), 0xFF, "ARR reset value byte 0");

        // Verify Write/Read
        p.write(0x00, 0x01).unwrap();
        assert_eq!(p.read(0x00).unwrap(), 0x01, "CTRL write value");

        // Verify Access Control (COUNT is RO)
        p.write(0x04, 0x55).unwrap();
        assert_eq!(p.read(0x04).unwrap(), 0x00, "COUNT should be RO");
    }

    // ── esp32c3 timg0 counter test ─────────────────────────────────────────────
    //
    // Builds the ESP32-C3 system from its chip config (which registers timg0 at
    // 0x6001_F000), enables T0 with EN|INCREASE, advances the bus clock via
    // tick_peripherals_with_costs, latches via T0UPDATE, and asserts T0LO > 0.
    //
    // With the old "declarative" type this fails: the GenericPeripheral has no
    // live counter; T0LO stays 0 after the strobe.  With "esp32_timg" wired to
    // esp32::timg::Timg the counter advances on every tick() and the test passes.
    #[test]
    fn test_esp32c3_timg0_counter_advances() {
        use labwired_config::{
            Arch, ChipDescriptor, MemoryRange, PeripheralConfig, SystemManifest,
        };
        use std::collections::HashMap;

        // Minimal C3-like chip descriptor: only timg0 at 0x6001_F000.
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "esp32c3-timg-test".to_string(),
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
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![PeripheralConfig {
                id: "timg0".to_string(),
                r#type: "esp32_timg".to_string(),
                base_address: 0x6001_F000,
                size: None,
                irq: None,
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

        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "test-system".to_string(),
            chip: "esp32c3-timg-test".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let mut bus =
            crate::bus::SystemBus::from_config(&chip, &manifest).expect("bus build failed");

        const TIMG0_BASE: u64 = 0x6001_F000;
        const T0CONFIG_OFF: u64 = 0x00;
        const T0LO_OFF: u64 = 0x04;
        const T0HI_OFF: u64 = 0x08;
        const T0UPDATE_OFF: u64 = 0x0C;
        const EN: u32 = 1 << 31;
        const INCREASE: u32 = 1 << 30;

        // Enable T0 counter.
        bus.write_u32(TIMG0_BASE + T0CONFIG_OFF, EN | INCREASE)
            .unwrap();

        // Verify the config write round-trips (register is stored).
        let cfg = bus.read_u32(TIMG0_BASE + T0CONFIG_OFF).unwrap();
        assert!(cfg & EN != 0, "T0CONFIG.EN did not round-trip");

        // Advance the simulated clock — tick_peripherals_with_costs calls tick()
        // on all peripherals once per call.  Each tick() increments counter_t0
        // by 1 when EN is set.  Under the event-scheduler feature tick() is a
        // no-op and the counter advances lazily via sync_to(current_cycle /
        // interval) on the T0UPDATE MMIO write — so advance the bus cycle
        // clock too, exactly as a stepping Machine would. This makes the test
        // meaningful in BOTH feature modes.
        let interval = (bus.config.peripheral_tick_interval as u64).max(1);
        for _ in 0..500 {
            let next = bus.current_cycle + interval;
            bus.set_current_cycle(next);
            bus.tick_peripherals_with_costs();
        }

        // Latch the live counter into T0LO/T0HI via a write to T0UPDATE.
        bus.write_u32(TIMG0_BASE + T0UPDATE_OFF, 1).unwrap();

        let lo = bus.read_u32(TIMG0_BASE + T0LO_OFF).unwrap();
        let hi = bus.read_u32(TIMG0_BASE + T0HI_OFF).unwrap();
        let count = ((hi as u64) << 32) | lo as u64;

        assert!(
            count > 0,
            "TIMG0 T0 counter must have advanced after 500 ticks with EN set, got {count}"
        );
    }

    #[test]
    fn test_esp32c3_gpio_w1ts_w1tc_drive_output_readback() {
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "esp32c3-gpio-test".to_string(),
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
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![PeripheralConfig {
                id: "gpio".to_string(),
                r#type: "esp32c3_gpio".to_string(),
                base_address: 0x6000_4000,
                size: Some("4KB".to_string()),
                irq: None,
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

        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "esp32c3-gpio-test".to_string(),
            chip: "esp32c3-gpio-test".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        const GPIO_BASE: u64 = 0x6000_4000;
        const GPIO_OUT: u64 = 0x04;
        const GPIO_OUT_W1TS: u64 = 0x08;
        const GPIO_OUT_W1TC: u64 = 0x0C;

        bus.write_u32(GPIO_BASE + GPIO_OUT_W1TS, (1 << 4) | (1 << 5))
            .unwrap();
        assert_eq!(
            bus.read_u32(GPIO_BASE + GPIO_OUT).unwrap() & ((1 << 4) | (1 << 5)),
            (1 << 4) | (1 << 5)
        );

        bus.write_u32(GPIO_BASE + GPIO_OUT_W1TC, 1 << 4).unwrap();
        let out = bus.read_u32(GPIO_BASE + GPIO_OUT).unwrap();
        assert_eq!(out & (1 << 4), 0, "target pin should clear");
        assert_eq!(out & (1 << 5), 1 << 5, "other output pins must survive");
    }

    #[test]
    fn test_esp32c3_spi_latches_pcd8544_dc_from_gpio_output() {
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "esp32c3-spi-dc-test".to_string(),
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
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![
                PeripheralConfig {
                    id: "gpio".to_string(),
                    r#type: "esp32c3_gpio".to_string(),
                    base_address: 0x6000_4000,
                    size: Some("4KB".to_string()),
                    irq: None,
                    irq_controller: None,
                    clock: None,
                    config: HashMap::new(),
                },
                PeripheralConfig {
                    id: "spi2".to_string(),
                    r#type: "esp32c3_spi".to_string(),
                    base_address: 0x6002_4000,
                    size: Some("4KB".to_string()),
                    irq: None,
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
        };

        let manifest = SystemManifest {
            max_peripheral_tick_interval: None,
            parts: Vec::new(),
            cosim_models: Vec::new(),
            motor_models: Vec::new(),
            walk_deleted: Some(false),
            schema_version: "1.0".to_string(),
            name: "esp32c3-spi-dc-test".to_string(),
            chip: "esp32c3-spi-dc-test".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: Vec::new(),
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        let (odr_addr, bit) =
            crate::bus::SystemBus::resolve_pin_odr_pub(&bus, "GPIO2").expect("GPIO2 ODR");
        let mut lcd = crate::peripherals::components::pcd8544("GPIO10", "GPIO2");
        crate::peripherals::spi::SpiDevice::set_dc_source(&mut lcd, odr_addr, bit);

        bus.attach_spi_device("spi2", Box::new(lcd))
            .expect("spi2 is an esp32c3 SPI controller");

        const GPIO_BASE: u64 = 0x6000_4000;
        const GPIO_OUT_W1TS: u64 = 0x08;
        const SPI2_BASE: u64 = 0x6002_4000;
        const SPI_CMD: u64 = 0x00;
        const SPI_MS_DLEN: u64 = 0x1C;
        const SPI_W0: u64 = 0x98;
        const SPI_USR: u32 = 1 << 24;

        // D/C high means the following SPI byte is display RAM data.
        bus.write_u32(GPIO_BASE + GPIO_OUT_W1TS, 1 << 2).unwrap();
        bus.write_u32(SPI2_BASE + SPI_W0, 0xFF).unwrap();
        bus.write_u32(SPI2_BASE + SPI_MS_DLEN, 8 - 1).unwrap();
        bus.write_u32(SPI2_BASE + SPI_CMD, SPI_USR).unwrap();

        let spi_idx = bus
            .find_peripheral_index_by_name("spi2")
            .expect("spi2 peripheral");
        let spi = bus.peripherals[spi_idx]
            .dev
            .as_any()
            .and_then(|any| any.downcast_ref::<crate::peripherals::esp32c3::spi::Esp32c3Spi>())
            .expect("esp32c3 spi2");
        let lcd = spi
            .attached_devices()
            .iter()
            .find_map(|device| {
                device.as_any().and_then(|any| {
                    any.downcast_ref::<crate::peripherals::components::GenericDisplay>()
                })
            })
            .expect("attached pcd8544");
        assert_eq!(
            lcd.framebuffer()[0],
            0xFF,
            "C3 SPI must latch PCD8544 D/C from GPIO2 before transfer"
        );
    }

    #[test]
    fn test_breakpoint_sticky_step_over() {
        let mut machine = create_machine();
        let pc = 0x2000_0000;
        machine.cpu.set_pc(pc);

        // Write some NOPs (or MOV R0, R0)
        // 0x4600 is MOV R0, R0 (Thumb)
        machine.bus.write_u16(pc as u64, 0x4600).unwrap();
        machine.bus.write_u16(pc as u64 + 2, 0x4600).unwrap();

        // Add breakpoint at current PC
        machine.add_breakpoint(pc);

        // 1. Run should immediately stop at breakpoint
        let res = machine.run(Some(10)).unwrap();
        assert!(matches!(res, StopReason::Breakpoint(addr) if addr == pc));
        assert_eq!(
            machine.last_breakpoint,
            Some(pc),
            "Should record last hit breakpoint"
        );

        // 2. Run AGAIN should step OVER it and stop at MaxStepsReached (or next instruction)
        let res = machine.run(Some(1)).unwrap();
        assert!(
            matches!(res, StopReason::MaxStepsReached),
            "Should have stepped over and reached limit"
        );
        assert_eq!(
            machine.cpu.get_pc(),
            pc + 2,
            "Should have executed one instruction (thumb)"
        );
    }

    #[test]
    fn test_breakpoint_stops_inside_batch() {
        // A breakpoint whose PC lies INSIDE a multi-instruction batch must stop
        // at exactly that PC. Breakpoints are only checked at batch boundaries,
        // so with a tick interval > 1 the batch would otherwise execute straight
        // past the breakpoint — the classic GDB "set breakpoint, continue, never
        // stops" symptom.
        let mut machine = create_machine();
        // Force batches larger than one instruction so the breakpoint is not at
        // a batch boundary.
        machine.config.peripheral_tick_interval = 16;

        let pc = 0x2000_0000u32;
        machine.cpu.set_pc(pc);

        // 64 Thumb NOPs (MOV R0, R0 = 0x4600) so every stepped address is valid.
        for i in 0..64u64 {
            machine.bus.write_u16(pc as u64 + i * 2, 0x4600).unwrap();
        }

        // Breakpoint three instructions in — inside the first batch, not at the
        // starting PC (which the boundary check already catches).
        let bp = pc + 6;
        machine.add_breakpoint(bp);

        let res = machine.run(Some(64)).unwrap();
        assert!(
            matches!(res, StopReason::Breakpoint(addr) if addr == bp),
            "continue must stop AT the breakpoint inside a batch, got {res:?}"
        );
        assert_eq!(
            machine.cpu.get_pc(),
            bp,
            "PC must be exactly at the breakpoint, not past it"
        );
    }

    /// A store watch stops the run immediately after the store retires: the
    /// store commits (GDB semantics: the new value is reported), then the run
    /// stops instead of retiring anything else.
    ///
    /// CONTRACT (pinned): the stop is reported AFTER the store retires, so
    /// `get_pc()` is the instruction after the store, not the store itself.
    /// Watches pin the CPU window to one instruction (`plan_cpu_window`), so
    /// nothing retires between the store and the stop. GDB's "PC at the store"
    /// rendering would need a pre-decode/pushback the machine does not have;
    /// Task 4 asserts this contract.
    #[test]
    fn store_watch_stops_after_retiring_the_store() {
        let mut machine = create_machine();
        // Force batches larger than one instruction so the watch's one-window
        // clamp is genuinely exercised (mirrors `test_breakpoint_stops_inside_batch`).
        machine.config.peripheral_tick_interval = 16;
        let code = 0x2000_0800u32;
        let watched = 0x2000_0200u32;
        machine.cpu.set_pc(code);
        // str r0, [r1] (Thumb-16 0x6008 = bytes 08 60), then NOPs (MOV R0, R0)
        // so the same program is valid for a full 16-step budget.
        machine.bus.write_u16(code as u64, 0x6008).unwrap();
        for i in 1..16u64 {
            machine.bus.write_u16(code as u64 + i * 2, 0x4600).unwrap();
        }
        machine.cpu.set_register(0, 0xAB);
        machine.cpu.set_register(1, watched);
        assert!(machine.add_watchpoint(watched as u64, 4, false, true));

        let stop = machine.run(Some(16)).unwrap();
        assert_eq!(
            stop,
            StopReason::Watchpoint(watched as u64),
            "a store inside the watched range must stop the run"
        );
        assert_eq!(
            machine.bus.ram.read_u32(watched as u64),
            Some(0xAB),
            "the watched store must have committed before the stop"
        );
        assert_eq!(
            machine.cpu.get_pc(),
            code + 2,
            "PC is PAST the store (pinned contract: stop after the store retires)"
        );
    }

    #[test]
    fn load_watch_stops_on_the_load() {
        let mut machine = create_machine();
        // Force batches larger than one instruction so the watch's one-window
        // clamp is genuinely exercised (mirrors `test_breakpoint_stops_inside_batch`).
        machine.config.peripheral_tick_interval = 16;
        let code = 0x2000_0800u32;
        let watched = 0x2000_0200u32;
        machine.bus.write_u32(watched as u64, 0x1234_5678).unwrap();
        machine.cpu.set_pc(code);
        // ldr r0, [r1] (Thumb-16 0x6808 = bytes 08 68), then NOPs.
        machine.bus.write_u16(code as u64, 0x6808).unwrap();
        for i in 1..16u64 {
            machine.bus.write_u16(code as u64 + i * 2, 0x4600).unwrap();
        }
        machine.cpu.set_register(1, watched);
        assert!(machine.add_watchpoint(watched as u64, 4, true, false));

        let stop = machine.run(Some(16)).unwrap();
        assert_eq!(
            stop,
            StopReason::Watchpoint(watched as u64),
            "a load from the watched range must stop the run"
        );
        assert_eq!(
            machine.cpu.get_register(0),
            0x1234_5678,
            "the watched load must have committed before the stop"
        );
        assert_eq!(
            machine.cpu.get_pc(),
            code + 2,
            "PC is PAST the load (pinned contract: stop after the load retires)"
        );
    }

    #[test]
    fn no_watch_default_run_is_unchanged() {
        let mut machine = create_machine();
        // A tick interval that permits multi-instruction batches, so the
        // watch clamp's effect on batching is observable (see below).
        machine.config.peripheral_tick_interval = 16;
        let code = 0x2000_0800u32;
        machine.cpu.set_pc(code);
        machine.bus.write_u16(code as u64, 0x6008).unwrap();
        for i in 1..16u64 {
            machine.bus.write_u16(code as u64 + i * 2, 0x4600).unwrap();
        }
        machine.cpu.set_register(0, 0xAB);
        machine.cpu.set_register(1, 0x2000_0200);

        let stop = machine.run(Some(16)).unwrap();
        assert_eq!(
            stop,
            StopReason::MaxStepsReached,
            "with no watch armed the run must spend its budget exactly as before"
        );
        assert_eq!(
            machine.cpu.get_pc(),
            code + 32,
            "all 16 budgeted instructions retired"
        );

        // Batching pin: with no watch armed the 16 instructions retire in one
        // CPU batch, so the default fast path is untouched …
        machine.cpu.set_pc(code);
        let unarmed = machine
            .advance(crate::AdvanceRequest::run(Some(16)))
            .unwrap();
        assert_eq!(
            unarmed.cpu_batches, 1,
            "no watch: the whole window is one CPU batch"
        );
        assert_eq!(unarmed.primary_steps, 16);

        // … while ANY armed watch clamps every window to one instruction, so
        // the same budget runs as one batch per instruction. The watch is on
        // an address the program never touches, so the run completes.
        assert!(machine.add_watchpoint(0x2000_0300, 4, false, true));
        machine.cpu.set_pc(code);
        let armed = machine
            .advance(crate::AdvanceRequest::run(Some(16)))
            .unwrap();
        assert_eq!(
            armed.cpu_batches, 16,
            "a watch armed clamps the window to one instruction per batch"
        );
    }

    /// A debugger-context memory read must not latch a read watch: GDB's `x`
    /// is not a CPU load. With a latch left behind, the next `run` would stop
    /// before retiring anything.
    #[test]
    fn debugger_read_memory_does_not_latch_a_read_watch() {
        let mut machine = create_machine();
        let code = 0x2000_0800u32;
        let watched = 0x2000_0200u32;
        machine.cpu.set_pc(code);
        for i in 0..4u64 {
            machine.bus.write_u16(code as u64 + i * 2, 0x4600).unwrap();
        }
        assert!(machine.add_watchpoint(watched as u64, 4, true, false));

        assert_eq!(machine.read_memory(watched, 4).unwrap(), vec![0, 0, 0, 0]);
        let stop = machine.run(Some(4)).unwrap();
        assert_eq!(
            stop,
            StopReason::MaxStepsReached,
            "the debugger read must not have latched a watch on the CPU's behalf"
        );
        assert_eq!(machine.cpu.get_pc(), code + 8);
    }

    /// A debugger-context write that faults must still restore the host
    /// bypass: a later CPU store into the watched range latches and stops the
    /// run. The PC pins that the stop came from the CPU's store, not from a
    /// stale latch the failed host write left behind.
    #[test]
    fn faulting_debugger_write_restores_the_bypass() {
        let mut machine = create_machine();
        let code = 0x2000_0800u32;
        let watched = 0x2000_0200u32;
        machine.cpu.set_pc(code);
        // str r0, [r1] (Thumb-16 0x6008), then NOPs.
        machine.bus.write_u16(code as u64, 0x6008).unwrap();
        for i in 1..4u64 {
            machine.bus.write_u16(code as u64 + i * 2, 0x4600).unwrap();
        }
        machine.cpu.set_register(0, 0xAB);
        machine.cpu.set_register(1, watched);
        assert!(machine.add_watchpoint(watched as u64, 4, false, true));

        // The debugger's own write into the watched range is rejected by the
        // CPU-write policy; the `Err` must not leak the bypass flag.
        machine.bus.memory_policy.ram = crate::bus::CpuWritePolicy::Fault;
        assert!(machine.write_memory(watched, &[0xAB]).is_err());
        machine.bus.memory_policy.ram = crate::bus::CpuWritePolicy::Allow;

        let stop = machine.run(Some(4)).unwrap();
        assert_eq!(
            stop,
            StopReason::Watchpoint(watched as u64),
            "after the faulted host write the CPU's own store must still latch"
        );
        assert_eq!(
            machine.cpu.get_pc(),
            code + 2,
            "the stop is the CPU store's, not a stale latch from the host write"
        );
        assert_eq!(machine.bus.ram.read_u32(watched as u64), Some(0xAB));
    }

    #[test]
    fn pc_coverage_observer_records_executed_addresses() {
        use crate::pc_coverage::PcCoverageObserver;

        let mut machine = create_machine();
        let cov = Arc::new(PcCoverageObserver::new());
        machine.add_observer(cov.clone());

        let pc = 0x2000_0000u32;
        machine.cpu.set_pc(pc);
        // Eight Thumb NOPs (MOV R0, R0).
        for i in 0..8u64 {
            machine.bus.write_u16(pc as u64 + i * 2, 0x4600).unwrap();
        }

        let _ = machine.run(Some(8)).unwrap();

        assert_eq!(
            cov.covered_count(),
            8,
            "all eight straight-line instruction addresses must be covered"
        );
        assert!(cov.was_executed(pc));
        assert!(cov.was_executed(pc + 14));
        assert!(
            cov.edges().is_empty(),
            "straight-line code takes no branch edges"
        );
    }

    /// The browser C3 labs build through `from_config` and attach the OLED via
    /// the kit pass — the whole chain must land in the shared bus trace or the
    /// logic analyzer's I²C decoder is blind on ESP32-C3.
    #[test]
    fn test_esp32c3_i2c_from_config_kit_attach_records_bus_trace() {
        let chip = ChipDescriptor {
            schema_version: "1.0".to_string(),
            name: "esp32c3-i2c-trace-test".to_string(),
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
            reset_vector_offset: 0,
            flash_boot_alias: true,
            coprocessors: Vec::new(),
            atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
            ns_alias_offset: None,
            memory_regions: Vec::new(),
            peripherals: vec![
                PeripheralConfig {
                    id: "i2c0".to_string(),
                    r#type: "esp32c3_i2c".to_string(),
                    base_address: 0x6001_3000,
                    size: Some("4KB".to_string()),
                    irq: None,
                    irq_controller: None,
                    clock: None,
                    config: HashMap::new(),
                },
                PeripheralConfig {
                    id: "gpio".to_string(),
                    r#type: "esp32c3_gpio".to_string(),
                    base_address: 0x6000_4000,
                    size: Some("4KB".to_string()),
                    irq: None,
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
        };

        let mut oled_config = HashMap::new();
        oled_config.insert(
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
            name: "esp32c3-i2c-trace-test".to_string(),
            chip: "esp32c3-i2c-trace-test".to_string(),
            cpu_hz: None,
            memory_overrides: HashMap::new(),
            external_devices: vec![labwired_config::ExternalDevice {
                id: "oled".to_string(),
                r#type: "oled-ssd1306-128x32".to_string(),
                connection: "i2c0".to_string(),
                channel: None,
                route: BTreeMap::from([
                    ("sda".to_string(), "GPIO4".to_string()),
                    ("scl".to_string(), "GPIO5".to_string()),
                ]),
                config: oled_config,
            }],
            board_io: Vec::new(),
            debug_uart: None,
            wifi_ap: None,
            peripherals: Vec::new(),
        };

        let mut bus = crate::bus::SystemBus::from_config(&chip, &manifest).unwrap();
        bus.write_u32(0x6000_4000 + 0x24, (1 << 4) | (1 << 5))
            .unwrap();
        bus.write_u32(0x6000_4000 + 0x554 + 4 * 4, 54).unwrap();
        bus.write_u32(0x6000_4000 + 0x554 + 5 * 4, 53).unwrap();
        bus.write_u32(0x6000_4000 + 0x154 + 54 * 4, (1 << 6) | 4)
            .unwrap();
        bus.write_u32(0x6000_4000 + 0x154 + 53 * 4, (1 << 6) | 5)
            .unwrap();
        // This test drives the engine through the raw per-cycle bus walk
        // (`tick_peripherals_fully`) with no Machine `drain_scheduler_events`
        // loop; the walk skips scheduler-driven peripherals, so pin i2c0 to the
        // legacy walk path (byte-identical) for the direct drive to advance it.
        {
            let idx = bus.find_peripheral_index_by_name("i2c0").unwrap();
            bus.peripherals[idx]
                .dev
                .as_any_mut()
                .unwrap()
                .downcast_mut::<crate::peripherals::esp32c3::i2c::Esp32c3I2c>()
                .unwrap()
                .force_legacy_walk();
        }

        // Drive one command-list transaction: RSTART; WRITE 2 (addr+W 0x78,
        // control byte 0x00); STOP — the canonical SSD1306 command prologue.
        const I2C_BASE: u64 = 0x6001_3000;
        const REG_CTR: u64 = 0x04;
        const REG_DATA: u64 = 0x1C;
        const REG_CMD0: u64 = 0x58;
        const CTR_TRANS_START: u32 = 1 << 5;
        let cmd = |opcode: u32, byte_num: u32| (opcode << 11) | byte_num;
        bus.write_u32(I2C_BASE + REG_CMD0, cmd(6, 0)).unwrap(); // RSTART
        bus.write_u32(I2C_BASE + REG_CMD0 + 4, cmd(1, 2)).unwrap(); // WRITE 2
        bus.write_u32(I2C_BASE + REG_CMD0 + 8, cmd(2, 0)).unwrap(); // STOP
        bus.write_u32(I2C_BASE + REG_DATA, 0x78).unwrap(); // 0x3C << 1
        bus.write_u32(I2C_BASE + REG_DATA, 0x00).unwrap(); // control byte
        bus.write_u32(I2C_BASE + REG_CTR, CTR_TRANS_START).unwrap();
        // The C3 controller clocks the list bit-by-bit over simulated cycles;
        // tick the bus until TRANS_COMPLETE (INT_RAW bit 7) lands.
        for _ in 0..1_000_000 {
            if bus.read_u32(I2C_BASE + 0x20).unwrap() & (1 << 7) != 0 {
                break;
            }
            bus.tick_peripherals_fully();
        }

        let events = bus.bus_trace_snapshot();
        assert!(
            !events.is_empty(),
            "kit-attached OLED traffic on the C3 controller must reach the bus trace"
        );
        assert!(events.iter().all(|event| event.bus == "i2c0"));
    }

    /// The C6 reuses the C3 I²C command-list engine, but its interrupt-matrix
    /// source is I2C_EXT0 = 50, not the C3's 29. The config loader must honor
    /// the descriptor's `irq:` and fall back to the C3 default only when the
    /// key is absent, or the C6 controller would assert a source that belongs
    /// to a different peripheral.
    #[test]
    fn test_esp32c3_i2c_honors_declared_irq_source() {
        fn build(irq: Option<u32>) -> crate::bus::SystemBus {
            let chip = ChipDescriptor {
                schema_version: "1.0".to_string(),
                name: "esp32c3-i2c-irq-test".to_string(),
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
                reset_vector_offset: 0,
                flash_boot_alias: true,
                coprocessors: Vec::new(),
                atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
                ns_alias_offset: None,
                memory_regions: Vec::new(),
                peripherals: vec![PeripheralConfig {
                    id: "i2c0".to_string(),
                    r#type: "esp32c3_i2c".to_string(),
                    base_address: 0x6001_3000,
                    size: Some("4KB".to_string()),
                    irq,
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
            let manifest = SystemManifest {
                max_peripheral_tick_interval: None,
                parts: Vec::new(),
                cosim_models: Vec::new(),
                motor_models: Vec::new(),
                walk_deleted: Some(false),
                schema_version: "1.0".to_string(),
                name: "esp32c3-i2c-irq-test".to_string(),
                chip: "esp32c3-i2c-irq-test".to_string(),
                cpu_hz: None,
                memory_overrides: HashMap::new(),
                external_devices: Vec::new(),
                board_io: Vec::new(),
                debug_uart: None,
                wifi_ap: None,
                peripherals: Vec::new(),
            };
            crate::bus::SystemBus::from_config(&chip, &manifest).unwrap()
        }

        // Read the source through the `Peripheral` capability, not a downcast
        // to the concrete engine: the wiring under test is descriptor -> trait
        // surface (`matrix_irq_source_id`).
        let source_of = |bus: &crate::bus::SystemBus| -> u32 {
            let idx = bus.find_peripheral_index_by_name("i2c0").unwrap();
            bus.peripherals[idx]
                .dev
                .matrix_irq_source_id()
                .expect("i2c0 must declare a fixed matrix source")
        };

        assert_eq!(source_of(&build(None)), 29, "C3 default I2C_EXT0 source");
        assert_eq!(source_of(&build(Some(50))), 50, "C6 I2C_EXT0 source");
    }

    /// The C6 UART reuses the chip-neutral Espressif UART twin, whose
    /// interrupt-matrix source is a constructor argument. The C6's UART0 is
    /// source 43 (43/44), NOT the C3's 21/22, so the descriptor's `irq:` must
    /// win when present and the base-address default must be the C6's own when
    /// it is absent — a copy-paste of the C3 default would assert a source
    /// that belongs to a different peripheral on the C6 matrix.
    #[test]
    fn test_esp32c6_uart_honors_declared_irq_source() {
        fn build(base: u64, irq: Option<u32>) -> crate::bus::SystemBus {
            let chip = ChipDescriptor {
                schema_version: "1.0".to_string(),
                name: "esp32c6-uart-irq-test".to_string(),
                cpu_hz: 0,
                arch: Arch::RiscV,
                core: None,
                flash: MemoryRange {
                    base: 0x4200_0000,
                    size: 4000000,
                    cpu_writes: labwired_config::CpuWritePolicy::Allow,
                },
                ram: MemoryRange {
                    base: 0x4080_0000,
                    size: 400000,
                    cpu_writes: labwired_config::CpuWritePolicy::Allow,
                },
                reset_vector_offset: 0,
                flash_boot_alias: true,
                coprocessors: Vec::new(),
                atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
                ns_alias_offset: None,
                memory_regions: Vec::new(),
                peripherals: vec![PeripheralConfig {
                    id: "uart0".to_string(),
                    r#type: "esp32c6_uart".to_string(),
                    base_address: base,
                    size: Some("4KB".to_string()),
                    irq,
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
            let manifest = SystemManifest {
                max_peripheral_tick_interval: None,
                parts: Vec::new(),
                cosim_models: Vec::new(),
                motor_models: Vec::new(),
                walk_deleted: Some(false),
                schema_version: "1.0".to_string(),
                name: "esp32c6-uart-irq-test".to_string(),
                chip: "esp32c6-uart-irq-test".to_string(),
                cpu_hz: None,
                memory_overrides: HashMap::new(),
                external_devices: Vec::new(),
                board_io: Vec::new(),
                debug_uart: None,
                wifi_ap: None,
                peripherals: Vec::new(),
            };
            crate::bus::SystemBus::from_config(&chip, &manifest).unwrap()
        }

        // Read the source through the `Peripheral` capability, not a downcast
        // to the concrete twin: the wiring under test is descriptor -> trait
        // surface (`matrix_irq_source_id`).
        let source_of = |bus: &crate::bus::SystemBus| -> u32 {
            let idx = bus.find_peripheral_index_by_name("uart0").unwrap();
            bus.peripherals[idx]
                .dev
                .matrix_irq_source_id()
                .expect("uart0 must declare a fixed matrix source")
        };

        assert_eq!(
            source_of(&build(0x6000_0000, None)),
            43,
            "C6 UART0 default source (NOT the C3's 21)"
        );
        assert_eq!(
            source_of(&build(0x6000_1000, None)),
            44,
            "C6 UART1 base selects 44"
        );
        assert_eq!(
            source_of(&build(0x6000_0000, Some(43))),
            43,
            "an explicit `irq:` is honored"
        );
    }

    /// The choke point, not the callsites: a config-built system records bus
    /// traffic for TWO different controller families (the generic STM32 `I2c`
    /// and the ESP32-C3 command-list `Esp32c3I2c`) with no per-family
    /// `set_bus_trace` anywhere. Both attach their OLED through the single
    /// `attach_i2c_slave` funnel; if either family's dispatch arm were missing,
    /// `attach_i2c_slave` would have returned `Err` at build time — never a
    /// silently untraced bus.
    #[test]
    fn test_bus_trace_choke_point_covers_two_families() {
        fn build_with_oled(i2c_type: &str, profile: Option<&str>) -> crate::bus::SystemBus {
            let mut i2c_cfg = HashMap::new();
            if let Some(p) = profile {
                i2c_cfg.insert(
                    "profile".to_string(),
                    serde_yaml::Value::String(p.to_string()),
                );
            }
            let mut peripherals = vec![PeripheralConfig {
                id: "i2c0".to_string(),
                r#type: i2c_type.to_string(),
                base_address: 0x4000_5400,
                size: Some("4KB".to_string()),
                irq: None,
                irq_controller: None,
                clock: None,
                config: i2c_cfg,
            }];
            if i2c_type == "esp32c3_i2c" {
                peripherals.push(PeripheralConfig {
                    id: "gpio".to_string(),
                    r#type: "esp32c3_gpio".to_string(),
                    base_address: 0x6000_4000,
                    size: Some("4KB".to_string()),
                    irq: None,
                    irq_controller: None,
                    clock: None,
                    config: HashMap::new(),
                });
            }
            let chip = ChipDescriptor {
                schema_version: "1.0".to_string(),
                name: "two-family-trace".to_string(),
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
                reset_vector_offset: 0,
                flash_boot_alias: true,
                coprocessors: Vec::new(),
                atomic_register_aliases: labwired_config::AtomicAliasFlavour::None,
                ns_alias_offset: None,
                memory_regions: Vec::new(),
                peripherals,
                pins: Default::default(),
                analog_pins: Default::default(),
                io_voltage_v: None,
                gpio_input_thresholds: None,
                reset_input: None,
                supply_monitor: None,
                include: None,
            };
            let mut oled_config = HashMap::new();
            oled_config.insert(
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
                name: "two-family-trace".to_string(),
                chip: "two-family-trace".to_string(),
                cpu_hz: None,
                memory_overrides: HashMap::new(),
                external_devices: vec![labwired_config::ExternalDevice {
                    id: "oled".to_string(),
                    r#type: "oled-ssd1306-128x32".to_string(),
                    connection: "i2c0".to_string(),
                    channel: None,
                    route: BTreeMap::from([
                        ("sda".to_string(), "GPIO4".to_string()),
                        ("scl".to_string(), "GPIO5".to_string()),
                    ]),
                    config: oled_config,
                }],
                board_io: Vec::new(),
                debug_uart: None,
                wifi_ap: None,
                peripherals: Vec::new(),
            };
            crate::bus::SystemBus::from_config(&chip, &manifest).unwrap()
        }

        // Family A: ESP32-C3 command-list controller — drive the canonical
        // SSD1306 command prologue (RSTART; WRITE 2; STOP).
        let mut c3 = build_with_oled("esp32c3_i2c", None);
        c3.write_u32(0x6000_4000 + 0x24, (1 << 4) | (1 << 5))
            .unwrap();
        c3.write_u32(0x6000_4000 + 0x554 + 4 * 4, 54).unwrap();
        c3.write_u32(0x6000_4000 + 0x554 + 5 * 4, 53).unwrap();
        c3.write_u32(0x6000_4000 + 0x154 + 54 * 4, (1 << 6) | 4)
            .unwrap();
        c3.write_u32(0x6000_4000 + 0x154 + 53 * 4, (1 << 6) | 5)
            .unwrap();
        const BASE: u64 = 0x4000_5400;
        // Direct raw-bus-walk drive (no Machine scheduler drain): pin i2c0 to the
        // legacy walk path so `tick_peripherals_fully` advances the engine.
        {
            let idx = c3.find_peripheral_index_by_name("i2c0").unwrap();
            c3.peripherals[idx]
                .dev
                .as_any_mut()
                .unwrap()
                .downcast_mut::<crate::peripherals::esp32c3::i2c::Esp32c3I2c>()
                .unwrap()
                .force_legacy_walk();
        }
        let cmd = |opcode: u32, byte_num: u32| (opcode << 11) | byte_num;
        c3.write_u32(BASE + 0x58, cmd(6, 0)).unwrap(); // RSTART
        c3.write_u32(BASE + 0x58 + 4, cmd(1, 2)).unwrap(); // WRITE 2
        c3.write_u32(BASE + 0x58 + 8, cmd(2, 0)).unwrap(); // STOP
        c3.write_u32(BASE + 0x1C, 0x78).unwrap(); // addr 0x3C<<1
        c3.write_u32(BASE + 0x1C, 0x00).unwrap(); // control byte
        c3.write_u32(BASE + 0x04, 1 << 5).unwrap(); // CTR.TRANS_START
                                                    // The C3 controller clocks the list bit-by-bit over simulated cycles;
                                                    // tick the bus until TRANS_COMPLETE (INT_RAW bit 7) lands.
        for _ in 0..1_000_000 {
            if c3.read_u32(BASE + 0x20).unwrap() & (1 << 7) != 0 {
                break;
            }
            c3.tick_peripherals_fully();
        }
        let c3_events = c3.bus_trace_snapshot();

        // Family B: generic STM32 `I2c` (Kinetis byte-oriented layout) — drive
        // START, address, one data byte through the MMIO register path.
        let mut km = build_with_oled("i2c", Some("kinetis"));
        km.write_u8(BASE + 0x02, 0x30).unwrap(); // C1 = MST|TX (START)
        km.write_u8(BASE + 0x04, 0x78).unwrap(); // D = addr 0x3C<<1 (select+start)
        km.write_u8(BASE + 0x04, 0x00).unwrap(); // D = data → device.write → trace
        let km_events = km.bus_trace_snapshot();

        assert!(
            !c3_events.is_empty(),
            "ESP32-C3 family must record bus trace through the choke point"
        );
        assert!(
            !km_events.is_empty(),
            "generic STM32 I2c family must record bus trace through the choke point"
        );
        assert!(c3_events.iter().all(|e| e.bus == "i2c0"));
        assert!(km_events.iter().all(|e| e.bus == "i2c0"));
        // Every event carries the additive cycle stamp (0 here — no machine step).
        assert!(c3_events.iter().all(|e| e.cycle == 0));
    }
}
