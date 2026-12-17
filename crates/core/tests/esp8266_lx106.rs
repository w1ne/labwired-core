// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266EX at the same system/boot boundary the CLI and browser use.
//! No toolchain or binary fixture required.

use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::boot::esp8266_arduino::boot_elf;
use labwired_core::bus::SystemBus;
use labwired_core::cpu::{xtensa_regs::Ps, xtensa_sr::*, XtensaLx7};
use labwired_core::peripherals::device::GpioObserver;
use labwired_core::peripherals::esp8266::rom;
use labwired_core::peripherals::spi::SpiDevice;
use labwired_core::pins::External;
use labwired_core::system::xtensa::{
    configure_xtensa_esp8266, ESP8266_FLASH_XIP_BASE as FLASH_XIP_BASE,
};
use labwired_core::{AdvanceRequest, Bus, Cpu, Machine};
use std::sync::{Arc, Mutex};

const GPIO: u64 = 0x6000_0300;
const TIMER: u64 = 0x6000_0600;
const IRAM: u32 = 0x4010_0000;
const DRAM: u32 = 0x3ffe_8000;
const RESTART: u32 = IRAM + 0x100;
const DATA: u32 = DRAM + 256;
const SECTOR: u32 = 0x3fb;

fn chip() -> ChipDescriptor {
    serde_yaml::from_str(include_str!("../../../configs/chips/esp8266.yaml")).unwrap()
}

fn hardware() -> Machine<XtensaLx7> {
    let mut bus = SystemBus::new();
    let mut cpu = configure_xtensa_esp8266(&mut bus);
    cpu.ps = Ps::from_raw(0x20);
    cpu.set_pc(IRAM);
    bus.write_u32(IRAM.into(), 0xffff06).unwrap(); // j .
    Machine::new(cpu, bus)
}

fn advance(m: &mut Machine<XtensaLx7>, steps: u64) {
    m.advance(AdvanceRequest::run(Some(steps))).unwrap();
}

#[test]
fn lx106_isa_and_core_timer() {
    let mut m = hardware();
    // xtensa-lx106-elf-as, .begin no-transform
    let instructions = [
        0x3d, 0x02, // mov.n a3,a2
        0x30, 0x42, 0x82, // mull a4,a2,a3
        0x30, 0x52, 0xd1, // mul16s a5,a2,a3
        0x30, 0x62, 0xc1, // mul16u a6,a2,a3
        0x70, 0x63, 0x00, // rsil a7,3
        0x70, 0xe6, 0x13, // wsr.ps a7
        0x20, 0x68, 0x13, // wsr.ddr a2
        0x80, 0x68, 0x03, // rsr.ddr a8
        0x80, 0x03, 0x61, // xsr.sar a8
        0x90, 0x03, 0x03, // rsr.sar a9
        0, 0x70, 0, // waiti 0
    ];
    for (i, b) in instructions.into_iter().enumerate() {
        m.bus.write_u8(u64::from(IRAM) + i as u64, b).unwrap();
    }
    m.cpu.regs.write_logical(2, 0xffff_fffe);
    m.cpu.sr.write(INTENABLE, 1 << 6);
    m.cpu.sr.write(CCOMPARE0, 14);
    advance(&mut m, 13);
    assert_eq!(m.cpu.regs.read_logical(4), 4);
    assert_eq!(m.cpu.regs.read_logical(5), 4);
    assert_eq!(m.cpu.regs.read_logical(6), 65534u32.pow(2));
    assert_eq!(m.cpu.sr.read(DDR), 0xffff_fffe);
    assert_eq!(m.cpu.regs.read_logical(9), 62);
    assert!(!m.cpu.ps.woe());
    assert_eq!(m.cpu.ps.callinc(), 0);
    assert_eq!(m.cpu.regs.windowbase(), 0);
    assert_eq!(m.cpu.get_pc(), IRAM + instructions.len() as u32);
    m.step().unwrap();
    assert_eq!(m.cpu.get_pc(), IRAM + 0x50);
    assert_eq!(m.cpu.sr.read(EXCCAUSE), 4);
    assert_eq!(m.cpu.sr.read(EPC1), IRAM + instructions.len() as u32);
    m.cpu.sr.write(CCOMPARE0, 24);
    assert_eq!(m.cpu.sr.read(INTERRUPT), 0);
}

#[test]
fn literal_load_normalization_and_call0_only_ps() {
    let mut m = hardware();
    m.bus.write_u32(IRAM.into(), 16).unwrap();
    let code = [
        0x21, 0xfe, 0xff, // l32r a2, pc - 8
        0x30, 0xe2, 0x40, // nsa a3,a2
        0x40, 0xf2, 0x40, // nsau a4,a2
        0x50, 0xe6, 0x13, // wsr.ps a5
        0x50, 0x48, 0x13, // wsr.windowbase a5
    ];
    for (i, b) in code.into_iter().enumerate() {
        m.bus.write_u8(u64::from(IRAM + 8) + i as u64, b).unwrap();
    }
    m.cpu.set_pc(IRAM + 8);
    m.cpu.regs.write_logical(5, 0x70021);
    advance(&mut m, 5);
    assert_eq!(m.cpu.regs.read_logical(2), 16);
    assert_eq!(m.cpu.regs.read_logical(3), 26);
    assert_eq!(m.cpu.regs.read_logical(4), 27);
    assert_eq!(m.cpu.regs.windowbase(), 0);
    assert_eq!(m.cpu.ps.as_raw(), 0x21);
}

#[derive(Default, Debug)]
struct Edges(Mutex<Vec<(u8, bool)>>);
impl GpioObserver for Edges {
    fn on_pin_change(&self, pin: u8, _: bool, to: bool, _: u64) {
        self.0.lock().unwrap().push((pin, to));
    }
}

#[test]
fn pads_pull_up_open_drain_and_rtc16_share_the_same_probe() {
    let mut m = hardware();
    let idx = m.bus.find_peripheral_index_by_name("gpio").unwrap();
    let edges = Arc::new(Edges::default());
    assert!(SystemBus::install_gpio_observer(&mut m.bus, edges.clone()));
    let b = &mut m.bus;
    b.write_u32(0x6000_0834, 0x80).unwrap();
    assert_eq!(b.read_u32(GPIO + 24).unwrap(), 1);
    b.set_pad_external(idx, 0, External::Level(false)).unwrap();
    assert_eq!(b.read_u32(GPIO + 24).unwrap(), 0);
    b.set_pad_external(idx, 0, External::Released).unwrap();
    assert_eq!(b.read_u32(GPIO + 24).unwrap(), 1);
    for pin in [4, 5] {
        let mask = 1 << pin;
        b.write_u32(0x6000_083c + 4 * u64::from(pin - 4), 0x80)
            .unwrap();
        b.write_u32(GPIO + 0x28 + 4 * u64::from(pin), 4).unwrap();
        b.write_u32(GPIO + 16, mask).unwrap();
        assert_eq!(b.read_u32(GPIO + 24).unwrap() & mask, 0);
        b.write_u32(GPIO + 4, mask).unwrap();
        assert_eq!(b.read_u32(GPIO + 24).unwrap() & mask, mask);
        b.set_pad_external(idx, pin, External::Level(false))
            .unwrap();
        assert_eq!(b.read_u32(GPIO + 24).unwrap() & mask, 0);
    }
    b.write_u32(0x6000_0774, 1).unwrap();
    b.write_u32(0x6000_0768, 1).unwrap();
    assert_eq!(b.read_u32(0x6000_078c).unwrap(), 1);
    assert_eq!(b.peripherals[idx].dev.pins().unwrap().input(16), Some(true));
    assert!(edges.0.lock().unwrap().contains(&(16, true)));
}

#[test]
fn half_steps_and_wrong_pin_control() {
    for pins in [[14, 12, 13, 15], [14, 12, 13, 5]] {
        let mut m = hardware();
        let edges = Arc::new(Edges::default());
        assert!(SystemBus::install_gpio_observer(&mut m.bus, edges.clone()));
        m.bus.write_u32(GPIO + 12, 0xffff).unwrap();
        for step in [1, 3, 2, 6, 4, 12, 8, 9, 0] {
            let word = pins
                .iter()
                .enumerate()
                .fold(0u32, |v, (i, p)| v | (((step >> i) & 1u32) << p));
            m.bus.write_u32(GPIO, word).unwrap();
            assert_eq!(m.bus.read_u32(GPIO + 24).unwrap(), word);
        }
        let transitions = edges.0.lock().unwrap();
        let counts =
            [14, 12, 13, 15].map(|p| transitions.iter().filter(|(pin, _)| *pin == p).count());
        assert_eq!(counts, [4, 2, 2, if pins[3] == 15 { 2 } else { 0 }]);
    }
}

#[test]
fn both_apb_uarts_drain_and_share_line_five() {
    for (name, base) in [("uart0", 0x6000_0000), ("uart1", 0x6000_0f00)] {
        let mut m = hardware();
        let sink = Arc::new(Mutex::new(Vec::new()));
        assert!(m.bus.attach_uart_tx_sink_named(name, sink.clone(), false));
        m.bus.write_u32(base + 0x14, 8).unwrap();
        m.bus.write_u32(base + 12, 2).unwrap();
        m.bus.write_u32(base, 65).unwrap();
        advance(&mut m, 64);
        assert!(sink.lock().unwrap().is_empty());
        advance(&mut m, 32);
        assert_eq!(&*sink.lock().unwrap(), b"A");
        assert_eq!(m.bus.pending_cpu_irqs(0), 1 << 5);
        assert_eq!(m.bus.pending_cpu_irqs(1), 0);
    }
}

#[test]
fn advance_clocks_frc1_and_frc2_and_latches_edges_once() {
    let mut m = hardware();
    m.bus.write_u32(0x3ff0_0004, 6).unwrap();
    m.bus.write_u32(TIMER, 80).unwrap();
    m.bus.write_u32(TIMER + 8, 0x80).unwrap();
    m.bus.write_u32(TIMER + 0x30, 8).unwrap();
    m.bus.write_u32(TIMER + 0x28, 0x84).unwrap();
    advance(&mut m, 64);
    assert_eq!(m.bus.read_u32(TIMER + 4).unwrap(), 16);
    assert_eq!(m.bus.read_u32(TIMER + 0x24).unwrap(), 4);
    assert_eq!(m.cpu.sr.read(INTERRUPT), 0);
    advance(&mut m, 80);
    assert_eq!(m.cpu.sr.read(INTERRUPT), (1 << 9) | (1 << 10));
    m.cpu.sr.write(INTCLEAR, 0xffff);
    advance(&mut m, 16);
    assert_eq!(m.cpu.sr.read(INTERRUPT), 0);
    m.bus.write_u32(TIMER + 0x30, 12).unwrap();
    advance(&mut m, 48);
    assert_eq!(m.cpu.sr.read(INTERRUPT), 1 << 10);
}

struct Invert;
impl SpiDevice for Invert {
    fn transfer(&mut self, byte: u8) -> u8 {
        !byte
    }
    fn cs_pin(&self) -> &str {
        ""
    }
}

#[test]
fn hspi_transfers_to_an_attached_device() {
    let mut b = hardware().bus;
    b.attach_spi_device("spi1", Box::new(Invert)).unwrap();
    b.write_u32(0x6000_011c, 1 << 27).unwrap();
    b.write_u32(0x6000_0120, 7 << 17).unwrap();
    b.write_u32(0x6000_0140, 0x5a).unwrap();
    b.write_u32(0x6000_0100, 1 << 18).unwrap();
    assert_eq!(b.read_u32(0x6000_0100).unwrap(), 0);
    assert_eq!(b.read_u32(0x6000_0140).unwrap(), 0xa5);
}

// ELF32 with an initialised word, a BSS tail, a flash word and a
// system_restart symbol. This exercises the real symbol resolver and reset
// hook without distributing an Arduino binary or depending on PlatformIO.
fn load_image() -> Vec<u8> {
    fn words(buf: &mut [u8], offset: usize, words: &[u32]) {
        for (dst, word) in buf[offset..].chunks_exact_mut(4).zip(words) {
            dst.copy_from_slice(&word.to_le_bytes());
        }
    }
    let mut elf = vec![0u8; 0x300];
    elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    words(
        &mut elf,
        16,
        &[
            94 << 16 | 2,
            1,
            IRAM,
            52,
            0x200,
            0,
            32 << 16 | 52,
            40 << 16 | 3,
            3,
        ],
    );
    for (i, (addr, value)) in [
        (IRAM, 0xffff06),
        (DRAM, 0x1234),
        (FLASH_XIP_BASE as u32 + 0x1010, 0x89abcdef),
    ]
    .into_iter()
    .enumerate()
    {
        let off = 0x100 + i * 4;
        words(
            &mut elf,
            52 + i * 32,
            &[1, off as u32, addr, addr, 4, 0x200, 7, 4],
        );
        words(&mut elf, off, &[value]);
    }
    words(&mut elf, 0x200 + 40, &[0, 2, 0, 0, 0x180, 32, 2, 1, 4, 16]);
    words(&mut elf, 0x200 + 80, &[0, 3, 0, 0, 0x1a0, 16, 0, 0, 1, 0]);
    words(&mut elf, 0x190, &[1, RESTART, 3, 0x10012]);
    elf[0x1a1..0x1af].copy_from_slice(b"system_restart");
    elf
}

fn boot() -> Machine<XtensaLx7> {
    let (bus, cpu) = boot_elf(&chip(), &SystemManifest::default(), &load_image()).unwrap();
    Machine::new(cpu, bus)
}

fn rom_call(m: &mut Machine<XtensaLx7>, pc: u32, args: [u32; 3]) {
    m.cpu.set_pc(pc);
    m.cpu.regs.write_logical(0, IRAM);
    for (i, val) in args.into_iter().enumerate() {
        m.cpu.regs.write_logical(2 + i as u8, val);
    }
    m.step().unwrap();
    assert_eq!(m.cpu.get_pc(), IRAM);
    assert_eq!(m.cpu.regs.read_logical(2), 0);
}

#[test]
fn all_boards_boot_the_lx106_at_the_elf_entry() {
    let c = chip();
    assert!(c.is_esp8266() && !c.is_espressif_xtensa());
    assert_eq!(c.cpu_hz, 80_000_000);
    for yaml in [
        include_str!("../../../configs/systems/esp8266-nodemcu-v2.yaml"),
        include_str!("../../../configs/systems/esp8266-nodemcu-v3.yaml"),
        include_str!("../../../configs/systems/esp8266-wemos-d1-mini.yaml"),
        include_str!("../../../configs/systems/esp8266-esp01.yaml"),
    ] {
        let board: SystemManifest = serde_yaml::from_str(yaml).unwrap();
        let (bus, cpu) = boot_elf(&c, &board, &load_image()).unwrap();
        assert_eq!(bus.cpu_hz, 80_000_000);
        assert_eq!(cpu.get_pc(), IRAM);
        assert_eq!(cpu.sr.read(VECBASE), IRAM);
        assert_eq!(cpu.regs.windowbase(), 0);
        assert!(!cpu.ps.woe());
        assert_eq!(cpu.ps.callinc(), 0);
        if board.name.contains("nodemcu") {
            assert_eq!(bus.read_u32(GPIO + 24).unwrap() & 1, 1);
        }
    }
}

#[test]
fn flash_and_xip_share_elf_bytes_and_nor_programming() {
    let mut m = boot();
    let xip = FLASH_XIP_BASE + 0x1010;
    assert_eq!(m.bus.read_u32(xip).unwrap(), 0x89abcdef);
    m.bus.write_u32(xip, 0).unwrap();
    rom_call(&mut m, 0x4000_4b1c, [0x1010, DATA, 4]);
    assert_eq!(m.bus.read_u32(DATA.into()).unwrap(), 0x89abcdef);
    m.bus.write_u32(DATA.into(), 0xff00ff00).unwrap();
    rom_call(&mut m, 0x4000_4a4c, [0x1010, DATA, 4]);
    assert_eq!(m.bus.read_u32(xip).unwrap(), 0x8900cd00);
    rom_call(&mut m, 0x4000_4a00, [1, 0, 0]);
    assert_eq!(m.bus.read_u32(xip).unwrap(), u32::MAX);
}

#[test]
fn software_restart_restores_ram_and_timers_but_only_committed_data_survives() {
    for commit in [true, false] {
        let mut m = boot();
        let sp = m.cpu.regs.read_logical(1);
        m.bus.write_u32(DATA.into(), 8).unwrap();
        if commit {
            rom_call(&mut m, 0x4000_4a00, [SECTOR, 0, 0]);
            rom_call(&mut m, 0x4000_4a4c, [SECTOR * 4096, DATA, 4]);
        }
        m.bus.write_u32(DRAM.into(), 99).unwrap();
        m.bus.write_u32((sp - 4).into(), 99).unwrap();
        m.bus.write_u32(TIMER + 0x28, 0x80).unwrap();
        advance(&mut m, 10);
        assert_ne!(m.bus.read_u32(TIMER + 0x24).unwrap(), 0);
        m.cpu.set_sp(sp - 32);
        m.cpu.regs.write_logical(12, 99);
        m.cpu.set_pc(RESTART);
        m.step().unwrap();
        assert_eq!(m.cpu.get_pc(), IRAM);
        assert_eq!(m.cpu.regs.read_logical(1), sp);
        assert_eq!(m.cpu.regs.read_logical(12), 0);
        assert_eq!(m.cpu.sr.read(CCOUNT), 0);
        assert_eq!(m.bus.read_u32(DRAM.into()).unwrap(), 0x1234);
        assert_eq!(m.bus.read_u32(DATA.into()).unwrap(), 0);
        assert_eq!(m.bus.read_u32((sp - 4).into()).unwrap(), 0);
        assert_eq!(m.bus.read_u32(TIMER + 0x24).unwrap(), 0);
        rom_call(&mut m, 0x4000_4b1c, [SECTOR * 4096, DATA, 4]);
        assert_eq!(
            m.bus.read_u8(DATA.into()).unwrap(),
            if commit { 8 } else { 255 }
        );
    }
}

#[test]
fn rom_delay_consumes_cycles() {
    let mut m = hardware();
    m.cpu.regs.write_logical(0, IRAM);
    m.cpu.regs.write_logical(2, 10);
    m.cpu.set_pc(rom::ETS_DELAY_US);
    for _ in 0..850 {
        m.step().unwrap();
        if m.cpu.get_pc() == IRAM {
            break;
        }
    }
    assert_eq!(m.cpu.get_pc(), IRAM);
    assert!((800..830).contains(&m.total_cycles));
}

#[test]
fn arduino_wire_uses_gpio_enables_for_sda_scl_and_repeated_start() {
    // Match core_esp8266_si2c.cpp: latch low, toggle enable to drive or release.
    const SDA: u32 = 1 << 4;
    const SCL: u32 = 1 << 5;
    fn set(bus: &mut SystemBus, mask: u32, release: bool) {
        bus.write_u32(GPIO + if release { 20 } else { 16 }, mask)
            .unwrap();
    }
    fn bit(bus: &mut SystemBus, out: bool) -> bool {
        set(bus, SDA, out);
        set(bus, SCL, true);
        let sample = bus.read_u32(GPIO + 24).unwrap() & SDA != 0;
        set(bus, SCL, false);
        sample
    }
    fn start(bus: &mut SystemBus) {
        set(bus, SDA, true);
        set(bus, SCL, true);
        set(bus, SDA, false);
        set(bus, SCL, false);
    }
    fn write(bus: &mut SystemBus, data: u8) -> bool {
        for n in (0..8).rev() {
            bit(bus, data & (1 << n) != 0);
        }
        !bit(bus, true)
    }
    let board: SystemManifest = serde_yaml::from_str(
        "name: wire\nchip: esp8266.yaml\nexternal_devices:\n  - { id: temp, type: tmp102, connection: gpio }",
    ).unwrap();
    let (mut bus, _) = boot_elf(&chip(), &board, &load_image()).unwrap();
    bus.write_u32(0x6000_083c, 0x80).unwrap();
    bus.write_u32(0x6000_0840, 0x80).unwrap();
    start(&mut bus);
    assert!(!write(&mut bus, 0x92), "no device at 0x49");
    start(&mut bus);
    assert!(write(&mut bus, 0x90));
    assert!(write(&mut bus, 0));
    start(&mut bus);
    assert!(write(&mut bus, 0x91));
    let mut value = 0u16;
    for last in [false, true] {
        for _ in 0..8 {
            value = (value << 1) | u16::from(bit(&mut bus, true));
        }
        bit(&mut bus, last);
    }
    set(&mut bus, SDA, false);
    set(&mut bus, SCL, true);
    set(&mut bus, SDA, true);
    assert_eq!(value, 0x1900); // 25 degrees C
}

#[test]
fn replacing_a_distant_frc2_alarm_does_not_accumulate_wakes() {
    let mut m = hardware();
    m.bus.write_u32(0x3ff0_0004, 4).unwrap();
    m.bus.write_u32(TIMER + 0x28, 0x80).unwrap();
    for tick in 1..=16 {
        m.bus.write_u32(TIMER + 0x30, u32::MAX).unwrap();
        advance(&mut m, 8);
        m.bus.write_u32(TIMER + 0x30, tick * 64).unwrap();
        advance(&mut m, 56);
        assert_ne!(m.bus.read_u32(TIMER + 0x2c).unwrap(), 0);
        m.bus.write_u32(TIMER + 0x2c, 0).unwrap();
    }
}

#[test]
fn world_nodes_and_portable_builder_load_the_same_lx106_image() {
    use labwired_core::system::builder::{build_machine, BootMode, BuildRequest, FirmwareSource};
    use labwired_core::system::node::{build_node, NodeFirmware};
    let c = chip();
    let system = serde_yaml::from_str(include_str!(
        "../../../configs/systems/esp8266-nodemcu-v2.yaml"
    ))
    .unwrap();
    let image = load_image();
    let mut node = build_node("blinds", &c, &system, NodeFirmware::Elf(image.clone())).unwrap();
    node.step().unwrap();
    assert_eq!(node.read_u8(FLASH_XIP_BASE + 0x1010).unwrap(), 0xef);
    assert_eq!(node.read_u8(GPIO + 24).unwrap() & 1, 1);
    let mut built = build_machine(BuildRequest {
        chip: &c,
        system: &system,
        firmware: FirmwareSource::Elf(&image),
        boot: BootMode::FastBoot,
        options: Default::default(),
        blobs: &Default::default(),
    })
    .unwrap();
    built.machine.advance(AdvanceRequest::run(Some(4))).unwrap();
    assert_eq!(built.machine.bus_read_u32(DRAM.into()).unwrap(), 0x1234);
    assert_eq!(built.machine.bus_read_u32(GPIO + 24).unwrap() & 1, 1);
}
