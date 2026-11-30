// CH32V307VCT6 (QingKe V4F): compiled RV32IMAFC firmware on the RV32F model.
//
// `examples/ch32v307vct6/ch32fun/fpu_math.elf` is fpu_math.c on the ch32fun
// startup (build-ch32fun-examples.sh). It prints IEEE 754 bit patterns on
// USART1. `fpu_math.expected` is the output of the same C file built for the
// host, so the reference values come from the host compiler and FPU, not
// from this simulator.
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::{bus::SystemBus, system::riscv::configure_riscv, Machine};

fn root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn descriptor_text() -> String {
    std::fs::read_to_string(root().join("configs/chips/ch32v307vct6.yaml"))
        .expect("read CH32V307VCT6 descriptor")
}

fn expected_uart() -> String {
    std::fs::read_to_string(root().join("examples/ch32v307vct6/fpu_math.expected"))
        .expect("read fpu_math.expected")
        .replace('\n', "\r\n")
}

/// Runs fpu_math.elf until it prints its last line, an instruction fails, or
/// the step budget ends. Returns the USART1 TX stream, the last trap cause
/// and the failing step's error text.
fn run_fpu_math(chip: &ChipDescriptor) -> (String, u32, Option<String>) {
    let mut bus = SystemBus::from_config(chip, &SystemManifest::default())
        .expect("CH32V307 peripherals and clock gates");
    let sink = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    bus.attach_uart_tx_sink(sink.clone(), false);
    let image =
        labwired_loader::load_elf(&root().join("examples/ch32v307vct6/ch32fun/fpu_math.elf"))
            .expect("CH32V307 fpu_math ELF");
    let cpu = configure_riscv(&mut bus);
    let mut machine = Machine::new(cpu, bus);
    machine.load_firmware(&image).expect("load fpu_math ELF");

    let mut error = None;
    for step in 0..20_000_000u32 {
        if let Err(e) = machine.step() {
            error = Some(e.to_string());
            break;
        }
        if step % 4096 == 0 && sink.lock().unwrap().ends_with(b"FPU_DONE\r\n") {
            break;
        }
    }
    let out = String::from_utf8_lossy(&sink.lock().unwrap()).into_owned();
    (out, machine.cpu.mcause, error)
}

#[test]
fn ch32v307_descriptor_matches_the_datasheet_table() {
    // CH32V307DS0 V3.9 Table 2-1-1, 100-pin CH32V307 column: 256K flash,
    // 64K SRAM, 80 GPIO ports (PA0..PE15), QingKe V4F, 144 MHz.
    let chip = ChipDescriptor::from_file(root().join("configs/chips/ch32v307vct6.yaml"))
        .expect("CH32V307VCT6 descriptor");
    assert_eq!(chip.core.as_deref(), Some("qingke-v4f"));
    assert_eq!(chip.cpu_hz, 144_000_000);
    assert_eq!(
        (chip.flash.base, chip.flash.size),
        (0x0800_0000, 256 * 1024)
    );
    assert_eq!((chip.ram.base, chip.ram.size), (0x2000_0000, 64 * 1024));
    let mut pins: Vec<String> = chip.pins.keys().cloned().collect();
    pins.sort_unstable();
    let mut expected: Vec<String> = "ABCDE"
        .chars()
        .flat_map(|port| (0..16).map(move |bit| format!("P{port}{bit}")))
        .collect();
    expected.sort_unstable();
    assert_eq!(pins, expected, "DS0: 80 GPIOs on the LQFP100");
}

#[test]
fn ch32v307_fpu_firmware_matches_the_host_reference_on_usart1() {
    let chip: ChipDescriptor = serde_yaml::from_str(&descriptor_text()).expect("descriptor");
    let (out, mcause, error) = run_fpu_math(&chip);
    assert_eq!(error, None, "no instruction failed; USART1 so far: {out}");
    assert_eq!(out, expected_uart());
    assert_eq!(
        mcause, 0x8000_000C,
        "the last trap was SysTick_IRQn 12, whose handler runs RV32F code"
    );
}

#[test]
fn ch32v307_fpu_firmware_stops_at_its_first_f_instruction_without_the_fpu() {
    // Negative control: the same descriptor on the QingKe V4B core (no F
    // extension) must not run the firmware's first FLW, so nothing the
    // positive test checks can come from a path that ignores the FPU.
    let text = descriptor_text();
    assert!(text.contains("core: \"qingke-v4f\""));
    let chip: ChipDescriptor =
        serde_yaml::from_str(&text.replace("core: \"qingke-v4f\"", "core: \"qingke-v4b\""))
            .expect("descriptor on a V4B core");
    let (out, _, error) = run_fpu_math(&chip);
    assert!(
        error.is_some(),
        "an RV32F opcode must fail to decode on V4B; USART1: {out}"
    );
    assert!(!out.contains("pi="), "no float result was printed: {out}");
}
