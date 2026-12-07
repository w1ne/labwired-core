use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cpu::{Avr, AvrModel};
use labwired_core::{Cpu, Machine};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn atmega328pb_firmware_uses_usart1_and_drives_pb5() {
    let system_path = root().join("examples/atmega328pb-usart1/system.yaml");
    let manifest = SystemManifest::from_file(&system_path).expect("load system.yaml");
    let chip_path = system_path.parent().unwrap().join(&manifest.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load chip");
    let bus = SystemBus::from_config(&chip, &manifest).expect("build bus");
    let elf = std::fs::read(root().join("tests/fixtures/avr/atmega328pb-usart1.elf"))
        .expect("missing compiled ATmega328PB USART1 ELF");
    let image = labwired_loader::load_elf_bytes(&elf).expect("parse AVR-GCC ELF");
    let mut cpu = Avr::for_chip_name(&chip.name);
    assert_eq!(cpu.model, AvrModel::Atmega328pb);
    cpu.load_program_image(&image);
    let serial = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(Arc::clone(&serial));
    let mut machine = Machine::new(cpu, bus);
    let portb = machine
        .bus
        .find_peripheral_index_by_name("portb")
        .expect("portb");
    let expected = b"PB_USART1_OK\n";

    for _ in 0..100_000 {
        machine.step().expect("step ATmega328PB ELF");
        let printed = serial
            .lock()
            .unwrap()
            .windows(expected.len())
            .any(|window| window == expected);
        if printed && machine.bus.peripherals[portb].dev.read_gpio_output(5) == Some(true) {
            break;
        }
    }

    assert_eq!(
        String::from_utf8_lossy(&serial.lock().unwrap()).trim_end(),
        "PB_USART1_OK"
    );
    assert_eq!(
        machine.bus.peripherals[portb].dev.read_gpio_output(5),
        Some(true),
        "firmware drives PB5 high"
    );
}

/// PB-only port E (DS40001906C §17.4.11-13). The firmware makes PE0/PE1
/// outputs, sets PE0 through PORTE and PE1 through the PINE write-one toggle,
/// reads both back through PINE, prints `PE_OK` on USART1, then copies the PE3
/// input pad to PB5 with SBIS PINE,3.
#[test]
fn atmega328pb_firmware_drives_and_reads_port_e() {
    let chip = ChipDescriptor::from_file(root().join("configs/chips/atmega328pb.yaml"))
        .expect("load ATmega328PB chip descriptor");
    let bus =
        SystemBus::from_config(&chip, &SystemManifest::default()).expect("build ATmega328PB bus");
    let elf = std::fs::read(root().join("tests/fixtures/avr/atmega328pb-porte.elf"))
        .expect("missing compiled ATmega328PB PORTE ELF");
    let image = labwired_loader::load_elf_bytes(&elf).expect("parse AVR-GCC ELF");
    let mut cpu = Avr::for_chip_name(&chip.name);
    assert_eq!(cpu.model, AvrModel::Atmega328pb);
    cpu.load_program_image(&image);
    let serial = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(Arc::clone(&serial));
    let mut machine = Machine::new(cpu, bus);
    let portb = machine
        .bus
        .find_peripheral_index_by_name("portb")
        .expect("portb");
    let porte = machine
        .bus
        .find_peripheral_index_by_name("porte")
        .expect("porte");

    let expected = b"PE_OK\n";
    for _ in 0..100_000 {
        machine.step().expect("step ATmega328PB PORTE ELF");
        if serial
            .lock()
            .unwrap()
            .windows(expected.len())
            .any(|window| window == expected)
        {
            break;
        }
    }
    assert_eq!(
        String::from_utf8_lossy(&serial.lock().unwrap()).trim_end(),
        "PE_OK"
    );
    let pe = &machine.bus.peripherals[porte].dev;
    assert_eq!(pe.read_gpio_output(0), Some(true), "PE0 set through PORTE");
    assert_eq!(pe.read_gpio_output(1), Some(true), "PE1 set through PINE");

    // PB5 follows the PE3 input pad in both directions.
    for level in [true, false, true] {
        assert!(machine.bus.peripherals[porte].dev.set_gpio_input(3, level));
        for _ in 0..50 {
            machine.step().expect("step PE3 follower");
        }
        assert_eq!(
            machine.bus.peripherals[portb].dev.read_gpio_output(5),
            Some(level),
            "PB5 follows PE3 = {level}"
        );
    }
}

/// Timer3 and Timer4 (DS40001906C §19, vectors in Table 15-1). The firmware
/// runs Timer3 in CTC at clk/64 with OCR3A = 249 (a TIMER3_COMPA, vector 34,
/// every 1 ms, toggling PB5) and Timer4 in normal mode at clk/1 (a
/// TIMER4_OVF, vector 45, every 65536 clocks). After 20 compares it prints
/// `T34_OK` if Timer4 overflowed exactly 4 times. Any other vector prints `X`.
#[test]
fn atmega328pb_firmware_takes_timer3_and_timer4_vectors() {
    let chip = ChipDescriptor::from_file(root().join("configs/chips/atmega328pb.yaml"))
        .expect("load ATmega328PB chip descriptor");
    let bus =
        SystemBus::from_config(&chip, &SystemManifest::default()).expect("build ATmega328PB bus");
    let elf = std::fs::read(root().join("tests/fixtures/avr/atmega328pb-timer34.elf"))
        .expect("missing compiled ATmega328PB Timer3/Timer4 ELF");
    let image = labwired_loader::load_elf_bytes(&elf).expect("parse AVR-GCC ELF");
    let mut cpu = Avr::for_chip_name(&chip.name);
    assert_eq!(cpu.model, AvrModel::Atmega328pb);
    cpu.load_program_image(&image);
    let serial = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(Arc::clone(&serial));
    let mut machine = Machine::new(cpu, bus);
    let portb = machine
        .bus
        .find_peripheral_index_by_name("portb")
        .expect("portb");

    let mut toggles = 0;
    let mut last = machine.bus.peripherals[portb].dev.read_gpio_output(5);
    for _ in 0..1_000_000 {
        machine.step().expect("step ATmega328PB Timer3/Timer4 ELF");
        let now = machine.bus.peripherals[portb].dev.read_gpio_output(5);
        // The DDRB write turns PB5 from no output (None) into a driven low
        // level; only level changes after that are compare toggles.
        if now != last {
            toggles += usize::from(last.is_some());
            last = now;
        }
        if serial.lock().unwrap().ends_with(b"\n") {
            break;
        }
    }
    assert_eq!(
        String::from_utf8_lossy(&serial.lock().unwrap()).trim_end(),
        "T34_OK"
    );
    assert_eq!(toggles, 20, "PB5 toggles once per TIMER3_COMPA");
}

/// Run a stock Arduino AVR core ELF on the ATmega328PB model. Returns the
/// captured console text and the CPU cycle count at each PB5 rising edge.
fn run_arduino_sketch(elf: &str) -> (String, Vec<u64>) {
    let chip = ChipDescriptor::from_file(root().join("configs/chips/atmega328pb.yaml"))
        .expect("load ATmega328PB chip descriptor");
    let bus =
        SystemBus::from_config(&chip, &SystemManifest::default()).expect("build ATmega328PB bus");
    let elf_bytes = std::fs::read(root().join("tests/fixtures/avr").join(elf))
        .unwrap_or_else(|err| panic!("missing compiled Arduino ELF {elf}: {err}"));
    let image = labwired_loader::load_elf_bytes(&elf_bytes).expect("parse AVR-GCC ELF");
    let mut cpu = Avr::for_chip_name(&chip.name);
    assert_eq!(cpu.model, AvrModel::Atmega328pb);
    cpu.load_program_image(&image);
    let serial = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(Arc::clone(&serial));
    let mut machine = Machine::new(cpu, bus);
    let portb = machine
        .bus
        .find_peripheral_index_by_name("portb")
        .expect("portb");

    let mut rising_edges = Vec::new();
    let mut previous_high = false;
    let done = b"ATMEGA328PB_ARDUINO_DONE";
    // setup() plus three 100 ms loop turns is under 6 M cycles; the step budget
    // is generous, and the run stops as soon as the sketch prints DONE.
    for _ in 0..12_000_000 {
        machine.step().expect("step Arduino ATmega328PB firmware");
        let high = machine.bus.peripherals[portb].dev.read_gpio_output(5) == Some(true);
        if high && !previous_high {
            rising_edges.push(machine.cpu.clock_cycles());
        }
        previous_high = high;
        let printed = {
            let console = serial.lock().unwrap();
            console.windows(done.len()).any(|window| window == done)
        };
        if printed {
            break;
        }
    }

    let console = String::from_utf8_lossy(&serial.lock().unwrap()).to_string();
    (console, rising_edges)
}

#[test]
fn atmega328pb_runs_stock_arduino_core_blink_and_serial() {
    let (console, rising_edges) = run_arduino_sketch("atmega328pb-arduino-blink.elf");
    assert!(
        console.contains("ATMEGA328PB_ARDUINO_BOOT"),
        "console: {console}"
    );
    assert!(
        console.contains("ATMEGA328PB_ARDUINO_DONE"),
        "console: {console}"
    );
    assert!(
        rising_edges.len() >= 3,
        "stock Arduino core produced {} PB5 rising edges",
        rising_edges.len()
    );
    // loop() drives PB5 high, delay(50), low, delay(50): one rising edge per
    // 100 ms = 1_600_000 cycles at 16 MHz. The stock core's millis() baseline
    // is the Timer0 overflow interrupt, so this also measures that cadence.
    for pair in rising_edges.windows(2) {
        let interval = pair[1] - pair[0];
        assert!(
            (1_560_000..=1_640_000).contains(&interval),
            "PB5 rising-edge interval {interval} cycles is outside the 100 ms band"
        );
    }
}

#[test]
fn atmega328pb_arduino_control_without_digitalwrite_keeps_pb5_flat() {
    let (console, rising_edges) = run_arduino_sketch("atmega328pb-arduino-control.elf");
    assert!(
        console.contains("ATMEGA328PB_ARDUINO_BOOT"),
        "console: {console}"
    );
    assert!(
        console.contains("ATMEGA328PB_ARDUINO_DONE"),
        "console: {console}"
    );
    assert!(
        rising_edges.is_empty(),
        "negative control raised PB5 {} times",
        rising_edges.len()
    );
}

/// Run the TWI1 fixture with a BME280 at 0x76 on the named bus controller.
/// Returns the USART1 console text and how many slaves TWI0 and TWI1 hold.
fn run_twi1_fixture(connection: &str) -> (String, usize, usize) {
    let chip = ChipDescriptor::from_file(root().join("configs/chips/atmega328pb.yaml"))
        .expect("load ATmega328PB chip descriptor");
    let manifest = SystemManifest::from_yaml(&format!(
        r#"
name: "atmega328pb-twi1"
chip: "atmega328pb.yaml"
external_devices:
  - id: "bme280"
    type: "bme280"
    connection: "{connection}"
    config:
      i2c_address: 0x76
"#
    ))
    .expect("manifest");
    let mut bus = SystemBus::from_config(&chip, &manifest).expect("build ATmega328PB bus");
    let elf = std::fs::read(root().join("tests/fixtures/avr/atmega328pb-twi1.elf"))
        .expect("missing compiled ATmega328PB TWI1 ELF");
    let image = labwired_loader::load_elf_bytes(&elf).expect("parse AVR-GCC ELF");
    let mut cpu = Avr::for_chip_name(&chip.name);
    assert_eq!(cpu.model, AvrModel::Atmega328pb);
    cpu.load_program_image(&image);
    cpu.take_bus_i2c_slaves(&mut bus);
    let attached = (cpu.i2c_slaves.len(), cpu.i2c1_slaves.len());
    let serial = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(Arc::clone(&serial));
    let mut machine = Machine::new(cpu, bus);
    for _ in 0..200_000 {
        machine.step().expect("step ATmega328PB TWI1 ELF");
        if serial.lock().unwrap().ends_with(b"\n") {
            break;
        }
    }
    let console = serial.lock().unwrap();
    let text = String::from_utf8_lossy(&console).into_owned();
    (text, attached.0, attached.1)
}

/// TWI1 (DS40001906C §26, registers 0xD8..0xDD, vector 41). The firmware
/// reads the BME280 chip ID (0x60) through TWI1 and checks every master
/// status code, checks that 0x76 does not answer on TWI0, then takes
/// TWI1_vect once on a START with TWIE1 set. A failed step prints its number.
#[test]
fn atmega328pb_firmware_reads_bme280_through_twi1() {
    let (console, twi0, twi1) = run_twi1_fixture("i2c1");
    assert_eq!((twi0, twi1), (0, 1), "BME280 attached to TWI1 only");
    assert_eq!(console.trim_end(), "TWI1_OK");
}

/// Control: the same sensor wired to TWI0 (and attached there) is not
/// visible on TWI1, so the firmware stops at step 2 (SLA+W not acknowledged).
#[test]
fn atmega328pb_twi1_does_not_reach_twi0_slaves() {
    let (console, twi0, twi1) = run_twi1_fixture("i2c");
    assert_eq!((twi0, twi1), (1, 0), "BME280 attached to TWI0 only");
    assert_eq!(console.trim_end(), "TWI1_FAIL2");
}

/// Run the SPI1 fixture with a MAX31855 (chip select PE2) on the named bus
/// controller. Returns the USART1 console text.
fn run_spi1_fixture(connection: &str) -> String {
    let chip = ChipDescriptor::from_file(root().join("configs/chips/atmega328pb.yaml"))
        .expect("load ATmega328PB chip descriptor");
    let manifest = SystemManifest::from_yaml(&format!(
        r#"
name: "atmega328pb-spi1"
chip: "atmega328pb.yaml"
external_devices:
  - id: "max31855"
    type: "max31855"
    connection: "{connection}"
    config:
      cs_pin: "PE2"
"#
    ))
    .expect("manifest");
    let bus = SystemBus::from_config(&chip, &manifest).expect("build ATmega328PB bus");
    let elf = std::fs::read(root().join("tests/fixtures/avr/atmega328pb-spi1.elf"))
        .expect("missing compiled ATmega328PB SPI1 ELF");
    let image = labwired_loader::load_elf_bytes(&elf).expect("parse AVR-GCC ELF");
    let mut cpu = Avr::for_chip_name(&chip.name);
    assert_eq!(cpu.model, AvrModel::Atmega328pb);
    cpu.load_program_image(&image);
    let serial = Arc::new(Mutex::new(Vec::new()));
    cpu.set_serial_sink(Arc::clone(&serial));
    let mut machine = Machine::new(cpu, bus);
    for _ in 0..200_000 {
        machine.step().expect("step ATmega328PB SPI1 ELF");
        if serial.lock().unwrap().ends_with(b"\n") {
            break;
        }
    }
    let console = serial.lock().unwrap();
    String::from_utf8_lossy(&console).into_owned()
}

/// SPI1 (DS40001906C §23, registers 0xAC..0xAE, vector 40). The firmware
/// reads the MAX31855 frame 01 90 16 00 through SPI1, checks that an SPI0
/// byte does not clock the converter, takes SPI1_STC once (entry clears
/// SPIF1), and checks WCOL1 set and cleared. A failed step prints its number.
#[test]
fn atmega328pb_firmware_reads_max31855_through_spi1() {
    assert_eq!(run_spi1_fixture("spi1").trim_end(), "SPI1_OK");
}

/// Control: the same converter on the SPI0 parking controller is not clocked
/// by SPI1, so the first frame byte reads 0 and the firmware stops at step 1.
#[test]
fn atmega328pb_spi1_does_not_reach_spi0_kits() {
    assert_eq!(run_spi1_fixture("spi").trim_end(), "SPI1_FAIL1");
}
