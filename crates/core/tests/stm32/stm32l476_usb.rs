use crate::common;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::{bus::SystemBus, system::cortex_m::configure_cortex_m, Bus, Machine};

#[test]
#[ignore = "make -C examples/l476-usb with STM32CubeL4 installed"]
fn l476_usb_composite() {
    let mut chip = ChipDescriptor::from_file(common::root("configs/chips/stm32l476.yaml")).unwrap();
    chip.cpu_hz = 4_000_000;
    let usb = chip
        .peripherals
        .iter_mut()
        .find(|p| p.id == "usb_otg_fs")
        .unwrap();
    usb.config.insert(
        "host_steps".into(),
        serde_yaml::from_str(
            r#"
- control: "81 06 2200 0002 0040"
- control: "21 20 0000 0000 0007"
  data: "00 c2 01 00 00 00 08"
- control: "21 22 0003 0000 0000"
- out: 1
  data: "41 42 43 44 45"
- in: 1
  max: 64
- in: 3
  max: 4
"#,
        )
        .unwrap(),
    );
    let system: SystemManifest =
        serde_yaml::from_str("name: usb\nchip: stm32l476.yaml\nexternal_devices: []\n").unwrap();
    let mut bus = SystemBus::from_config(&chip, &system).unwrap();
    let (cpu, _) = configure_cortex_m(&mut bus);
    let mut m = Machine::new(cpu, bus);
    m.load_firmware(
        &labwired_loader::load_elf(&common::root("examples/l476-usb/build/composite.elf")).unwrap(),
    )
    .unwrap();
    let start = std::time::Instant::now();
    for i in 1..=500_000 {
        m.step().unwrap();
        if i % 1024 == 0 {
            let status = m.bus.read_u32(0x20008000).unwrap();
            if status >= 0x600d {
                eprintln!("steps={i} {:?}", start.elapsed());
                break;
            }
        }
    }
    let status = m.bus.read_u32(0x20008000).unwrap();
    let logs = m.bus.peripheral_logs("usb_otg_fs").unwrap();
    let log = logs.iter().find(|l| l.name == "host").unwrap();
    eprintln!(
        "status={status:x} gintsts={:x} mask={:x}",
        m.bus.read_u32(0x50000014).unwrap(),
        m.bus.read_u32(0x50000018).unwrap()
    );
    for line in &log.entries {
        eprintln!("{}", line.text);
    }
    assert_eq!(status, 0x600d);
    for line in [
        "resets 2",
        "address 5",
        "control 80 06 0200 0000 0064 ok",
        "control 81 06 2200 0002 0040 ok",
        "out 1 5",
        "in 1 41 42 43 44 45",
        "in 3 01 02 03 04",
    ] {
        assert_eq!(
            log.count_matching(line),
            if line.starts_with("resets") || line.starts_with("address") {
                1
            } else {
                2
            },
            "{line}"
        );
    }
}
