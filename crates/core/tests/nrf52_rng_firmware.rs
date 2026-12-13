// SPDX-License-Identifier: MIT
//! Run the source-built RNG ELF. Set NRF52_RNG_ELF to the compiled fixture.
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, Machine};

#[test]
#[ignore = "requires source-built fixture; see tests/fixtures/nrf52_rng/README.md"]
fn rng_firmware_overwrites_latched_value() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let elf = std::env::var("NRF52_RNG_ELF").expect("set NRF52_RNG_ELF");
    let image = labwired_loader::load_elf(std::path::Path::new(&elf)).expect("load ELF");
    let chip = ChipDescriptor::from_file(root.join("configs/chips/nrf52840.yaml")).unwrap();
    let mut bus = SystemBus::from_config(&chip, &SystemManifest::default()).unwrap();
    let (cpu, _) = configure_cortex_m(&mut bus);
    let mut machine = Machine::new(cpu, bus);
    machine.load_firmware(&image).unwrap();
    for _ in 0..200_000 {
        machine.step().expect("execute firmware instruction");
        let result = machine.bus.read_u32(0x2003ff00).unwrap();
        if result != 0 {
            eprintln!("firmware result = {result:#010x}");
            assert_eq!(result, 0x600dcafe, "firmware reported failure");
            return;
        }
    }
    panic!("firmware did not finish in 200000 instructions");
}

#[test]
fn rng_latched_event_does_not_stop_generation_and_batches_match() {
    use labwired_core::peripherals::nrf52::rng::Nrf52Rng;
    use labwired_core::{CycleClock, Peripheral};

    let mut batched = Nrf52Rng::new();
    let mut stepped = Nrf52Rng::new();
    batched.attach_cycle_clock(CycleClock::default());
    for rng in [&mut batched, &mut stepped] {
        rng.write_u32(0, 1).unwrap();
    }
    batched.sync_to(64);
    let first = batched.read_u32(0x508).unwrap();
    batched.sync_to(192);
    for _ in 0..192 {
        stepped.tick();
    }
    assert_eq!(batched.read_u32(0x100).unwrap(), 1);
    assert_ne!(batched.read_u32(0x508).unwrap(), first);
    assert_eq!(
        batched.read_u32(0x508).unwrap(),
        stepped.read_u32(0x508).unwrap()
    );
}

#[test]
fn rng_stop_shortcut_preserves_the_first_value() {
    use labwired_core::peripherals::nrf52::rng::Nrf52Rng;
    use labwired_core::{CycleClock, Peripheral};
    let mut rng = Nrf52Rng::new();
    rng.attach_cycle_clock(CycleClock::default());
    rng.write_u32(0x200, 1).unwrap();
    rng.write_u32(0, 1).unwrap();
    rng.sync_to(64);
    let first = rng.read_u32(0x508).unwrap();
    rng.write_u32(0x100, 0).unwrap();
    rng.sync_to(640);
    assert_eq!(rng.read_u32(0x508).unwrap(), first);
    assert_eq!(rng.read_u32(0x100).unwrap(), 0);
}
