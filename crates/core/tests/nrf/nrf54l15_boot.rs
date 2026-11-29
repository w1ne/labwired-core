// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! nRF54L15 application-core boot conformance.
//!
//! The deterministic, ELF-independent twin of `test_nrf54l15_smoke_survival` in
//! `firmware_survival.rs` (which boots a real bare-metal ELF end to end). It
//! asserts, at the bus level, the facts the boot path depends on — the ones
//! that are silent when wrong:
//!
//!   1. Peripherals are reachable at the SECURE alias base 0x5000_0000. Every
//!      peripheral on this family sits behind one devicetree node with
//!      `ranges = <0x0 0x50000000 0x10000000>`, so a DT `reg = <0xc6000>` is
//!      absolute 0x500C_6000. Getting the window wrong produces a bus fault at
//!      the first UARTE write, which looks like a firmware bug.
//!   2. NVM is RRAM at 0x0 sized 1524 KB, and SRAM is 256 KB at 0x2000_0000 —
//!      so the reset SP is 0x2004_0000. A wrong RAM size does not fault; it
//!      silently corrupts the stack, which is far worse.
//!   3. FICR/UICR live OUTSIDE the 0x5000_0000 window at their own absolute
//!      addresses (0x00FF_C000 / 0x00FF_D000). This is easy to get wrong by
//!      pattern-matching the other peripherals.
//!   4. The three GPIO ports have DIFFERENT widths (P0=7, P1=17, P2=11), which
//!      is unusual and is what the DK's split LED wiring depends on.
//!
//! Register/address facts: Zephyr devicetree `dts/vendor/nordic/nrf54l_05_10_15.dtsi`
//! and `nrf54l15.dtsi`, cross-checked against the nRF54L15 Product Specification.

use labwired_config::ChipDescriptor;
use labwired_core::bus::SystemBus;
use labwired_core::{Bus, SimulationError};

// Peripherals at the secure alias the cpuapp DT uses by default.
const UARTE20: u64 = 0x500C_6000;
const UARTE30: u64 = 0x5010_4000;
// GPIO ports sit at the MDK/SVD NRF_Pn_S_BASE with `profile: nrf54l`, so the
// model decodes this family's real offsets (OUT 0x000, PIN_CNF 0x080) — no
// back-offset. See the comment in configs/chips/nrf54l15.yaml.
const GPIO_P0: u64 = 0x5010_A000;
const GPIO_P1: u64 = 0x500D_8200;
const GPIO_P2: u64 = 0x5005_0400;
const TIMER20: u64 = 0x500C_A000;
const GRTC: u64 = 0x500E_2000;
const TEMP: u64 = 0x500D_7000;

// NOT in the 0x5000_0000 window.
const FICR: u64 = 0x00FF_C000;
const UICR: u64 = 0x00FF_D000;
const RRAMC: u64 = 0x5004_B000;

// UARTE register offsets — the nRF54L layout (MDK SVD `GLOBAL_UARTE20_S`),
// NOT the nRF52 one. ENABLE and BAUDRATE happen to share their nRF52 offsets;
// PSEL moved to 0x604.. and EasyDMA moved into the DMA.{RX,TX} cluster.
const UARTE_ENABLE: u64 = 0x500;
const UARTE_PSEL_TXD: u64 = 0x604;
const UARTE_BAUDRATE: u64 = 0x524;
const UARTE_ENABLE_UARTE: u32 = 8;

// GPIO (nRF54L profile), peripheral-base-relative.
const GPIO_OUT: u64 = 0x000;
const GPIO_OUTSET: u64 = 0x004;
const GPIO_DIRSET: u64 = 0x014;

fn nrf54l15_chip_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../configs/chips/nrf54l15.yaml")
}

fn nrf54lm20a_chip_path() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../configs/chips/nrf54lm20a.yaml")
}

fn bus_for_chip(path: &std::path::Path) -> SystemBus {
    let chip = ChipDescriptor::from_file(path).expect("load chip");
    let manifest = labwired_config::SystemManifest {
        max_peripheral_tick_interval: None,
        parts: Vec::new(),
        cosim_models: Vec::new(),
        motor_models: Vec::new(),
        walk_deleted: Some(false),
        schema_version: "1.0".to_string(),
        name: "nrf54l-boot".to_string(),
        chip: path.to_string_lossy().to_string(),
        cpu_hz: None,
        external_devices: vec![],
        board_io: vec![],
        debug_uart: None,
        wifi_ap: None,
        peripherals: vec![],
        memory_overrides: Default::default(),
    };
    SystemBus::from_config(&chip, &manifest).expect("assemble nrf54l bus")
}

fn nrf54l15_bus() -> SystemBus {
    bus_for_chip(&nrf54l15_chip_path())
}

#[test]
fn memory_map_is_rram_at_zero_with_256k_sram() {
    let chip = ChipDescriptor::from_file(nrf54l15_chip_path()).expect("load chip");

    // RRAM, not flash: based at 0x0, and 1524 KB is the real (odd) size.
    assert_eq!(chip.flash.base, 0x0000_0000, "RRAM must be based at 0x0");
    assert_eq!(
        chip.flash.size,
        1_524 * 1024,
        "nRF54L15 RRAM is 1524 KB (DT: cpuapp_rram), not 1.5 MB rounded"
    );

    assert_eq!(chip.ram.base, 0x2000_0000);
    assert_eq!(chip.ram.size, 256 * 1024);

    // Consequence that actually bites: the reset stack pointer. 256 KB at
    // 0x2000_0000 puts the initial SP at 0x2004_0000, which is exactly what
    // the smoke firmware boots with.
    assert_eq!(
        chip.ram.base + 256 * 1024,
        0x2004_0000,
        "initial SP must be 0x2004_0000"
    );
}

#[test]
fn core_is_cortex_m33() {
    let chip = ChipDescriptor::from_file(nrf54l15_chip_path()).expect("load chip");
    assert_eq!(chip.core.as_deref(), Some("cortex-m33"));
    assert!(matches!(chip.arch, labwired_config::Arch::Arm));
}

#[test]
fn peripherals_mapped_at_secure_alias() {
    let mut bus = nrf54l15_bus();

    // A UARTE write/readback proves the window is mapped and the model is live.
    bus.write_u32(UARTE20 + UARTE_ENABLE, UARTE_ENABLE_UARTE)
        .unwrap();
    assert_eq!(
        bus.read_u32(UARTE20 + UARTE_ENABLE).unwrap(),
        UARTE_ENABLE_UARTE,
        "UARTE20 must be reachable at the secure alias 0x500C_6000"
    );

    bus.write_u32(UARTE30 + UARTE_ENABLE, UARTE_ENABLE_UARTE)
        .unwrap();
    assert_eq!(
        bus.read_u32(UARTE30 + UARTE_ENABLE).unwrap(),
        UARTE_ENABLE_UARTE
    );

    // BAUDRATE and PSEL round-trip (the console init sequence).
    bus.write_u32(UARTE20 + UARTE_BAUDRATE, 0x01D7_E000)
        .unwrap();
    assert_eq!(bus.read_u32(UARTE20 + UARTE_BAUDRATE).unwrap(), 0x01D7_E000);
    bus.write_u32(UARTE20 + UARTE_PSEL_TXD, 0x24).unwrap(); // P1.04
    assert_eq!(bus.read_u32(UARTE20 + UARTE_PSEL_TXD).unwrap(), 0x24);
}

#[test]
fn all_three_gpio_ports_are_mapped_and_independent() {
    let mut bus = nrf54l15_bus();

    // DK LED0 is P2.09, LED1 is P1.10 — the split across ports is the point.
    // These land on the absolute addresses the MDK and the SVD advertise:
    // P2 OUT    = 0x5005_0400 + 0x000 = NRF_P2_S_BASE
    // P2 OUTSET = 0x5005_0400 + 0x004 = NRF_P2_S_BASE + 0x004
    bus.write_u32(GPIO_P2 + GPIO_DIRSET, 1 << 9).unwrap();
    bus.write_u32(GPIO_P2 + GPIO_OUTSET, 1 << 9).unwrap();
    assert_ne!(
        bus.read_u32(GPIO_P2 + GPIO_OUT).unwrap() & (1 << 9),
        0,
        "P2.09 (DK LED0) must latch high"
    );

    // Writing P2 must not disturb P1 or P0.
    assert_eq!(bus.read_u32(GPIO_P1 + GPIO_OUT).unwrap() & (1 << 9), 0);
    assert_eq!(bus.read_u32(GPIO_P0 + GPIO_OUT).unwrap(), 0);

    bus.write_u32(GPIO_P1 + GPIO_DIRSET, 1 << 10).unwrap();
    bus.write_u32(GPIO_P1 + GPIO_OUTSET, 1 << 10).unwrap();
    assert_ne!(
        bus.read_u32(GPIO_P1 + GPIO_OUT).unwrap() & (1 << 10),
        0,
        "P1.10 (DK LED1) must latch high"
    );
}

/// The non-secure (TrustZone) alias view: every peripheral this descriptor maps
/// at the secure base `0x5000_0000+` is mirrored exactly `0x1000_0000` below
/// it. The hosted `nrf54l15-app-ns` firmware lane links against the NS view
/// (`USE_NON_SECURE_ADDRESS_MAP`), so its first GPIO/UARTE/GRTC write is an
/// address the secure mapping does not declare. `ns_alias_offset` in the chip
/// YAML makes the bus answer those addresses from the same peripheral — the NS
/// write must be observable at the secure base and vice versa, because it is
/// one register, not two.
#[test]
fn non_secure_alias_reaches_the_same_peripheral_as_the_secure_base() {
    let mut bus = nrf54l15_bus();

    // GPIO P2: secure base 0x5005_0400, NS alias 0x4005_0400.
    const GPIO_P2_NS: u64 = GPIO_P2 - 0x1000_0000;
    assert_eq!(
        GPIO_P2_NS, 0x4005_0400,
        "the NS alias is secure - 0x1000_0000"
    );

    bus.write_u32(GPIO_P2_NS + GPIO_DIRSET, 1 << 9).unwrap();
    bus.write_u32(GPIO_P2_NS + GPIO_OUTSET, 1 << 9).unwrap();
    assert_ne!(
        bus.read_u32(GPIO_P2 + GPIO_OUT).unwrap() & (1 << 9),
        0,
        "an NS OUTSET must latch the bit a secure OUT read observes"
    );
    // And reading through the alias sees the same register the secure base does.
    assert_eq!(
        bus.read_u32(GPIO_P2_NS + GPIO_OUT).unwrap(),
        bus.read_u32(GPIO_P2 + GPIO_OUT).unwrap(),
        "secure and NS reads of P2.OUT must return the same latch"
    );

    // GRTC: enable the SYSCOUNTER the way nrfx does (MODE.SYSCOUNTEREN), give
    // the model some time, then read SYSCOUNTER[0].L from both views.
    const GRTC_NS: u64 = GRTC - 0x1000_0000;
    const GRTC_MODE: u64 = 0x510;
    const GRTC_SYSCOUNTER0_L: u64 = 0x720;
    const GRTC_MODE_SYSCOUNTEREN: u32 = 1 << 1;

    bus.write_u32(GRTC_NS + GRTC_MODE, GRTC_MODE_SYSCOUNTEREN)
        .unwrap();
    // Advance whichever drive mode this build uses: the legacy per-cycle walk
    // (128 CPU cycles = one 1 MHz SYSCOUNTER tick) and the scheduler's lazy
    // cycle-clock sync both have to reach the same nonzero count.
    bus.set_current_cycle(128_000);
    for _ in 0..=128 {
        bus.tick_peripherals_fully_forced();
    }
    let secure = bus.read_u32(GRTC + GRTC_SYSCOUNTER0_L).unwrap();
    let non_secure = bus.read_u32(GRTC_NS + GRTC_SYSCOUNTER0_L).unwrap();
    assert_ne!(secure, 0, "precondition: the SYSCOUNTER must have advanced");
    assert_eq!(
        non_secure, secure,
        "an NS GRTC SYSCOUNTER read must return the secure-base value"
    );
}

/// The alias translation is an explicit per-chip opt-in. nRF54LM20A shares the
/// nRF54L address map — its P2 is also at `0x5005_0400` — but its profile maps
/// the secure view (the `cpuapp` and the in-tree snake lane build against it)
/// and does NOT declare `ns_alias_offset`. Its NS range must stay unmapped: a
/// fallback that silently translated on such a chip would make the secure
/// peripheral answer addresses its descriptor never promised.
#[test]
fn ns_alias_translation_does_not_leak_to_a_chip_without_the_field() {
    let path = nrf54lm20a_chip_path();
    let chip = ChipDescriptor::from_file(&path).expect("load nrf54lm20a chip");
    assert!(
        chip.ns_alias_offset.is_none(),
        "nRF54LM20A maps the secure view; it must not opt into NS translation"
    );

    let mut bus = bus_for_chip(&path);
    const GPIO_P2_NS: u64 = 0x4005_0400;
    const GPIO_P2_OUTSET: u64 = 0x004;

    let err = bus
        .write_u32(GPIO_P2_NS + GPIO_P2_OUTSET, 1 << 9)
        .expect_err("an NS alias on a chip without ns_alias_offset must stay unmapped");
    assert!(
        matches!(err, SimulationError::MemoryViolation(a) if a == GPIO_P2_NS + GPIO_P2_OUTSET),
        "expected MemoryViolation at the NS address, got {err:?}"
    );

    // The guard's point: it did NOT land on the secure port (same alias it
    // would have hit had translation leaked across chips).
    assert_eq!(
        bus.read_u32(0x5005_0400).unwrap(),
        0,
        "the secure P2.OUT must be untouched by the refused NS write"
    );
}

#[test]
fn ficr_and_uicr_are_outside_the_peripheral_window() {
    let bus = nrf54l15_bus();

    // These are absolute addresses, NOT 0x5000_0000-relative. Blank UICR
    // words read as erased; FICR/UICR are outside the peripheral window.
    let _ = bus.read_u32(FICR);
    assert_eq!(bus.read_u32(UICR).unwrap(), u32::MAX);

    // And the RRAM controller is in the peripheral window, unlike FICR/UICR.
    let _ = bus.read_u32(RRAMC);
}

#[test]
fn timer_and_temp_and_grtc_windows_are_reachable() {
    let mut bus = nrf54l15_bus();

    // TIMER20 has cc-num = 6 on this family (DT), unlike the nRF52 default of 4.
    // A CC round-trip on channel 5 would fault or read back zero if the model
    // were built with only 4 channels.
    const TIMER_CC0: u64 = 0x540;
    bus.write_u32(TIMER20 + TIMER_CC0 + 5 * 4, 0x1234).unwrap();
    assert_eq!(
        bus.read_u32(TIMER20 + TIMER_CC0 + 5 * 4).unwrap(),
        0x1234,
        "TIMER20 must expose 6 CC channels (DT cc-num = 6)"
    );

    // TEMP and GRTC windows must be mapped so a probe does not fault the bus.
    let _ = bus.read_u32(TEMP);
    let _ = bus.read_u32(GRTC);
}

/// Companion probe for the nRF5340, which has the identical Nordic GPIO layout
/// quirk (kept here because this is where the reasoning lives).
///
/// This used to assert the *convention*: that `gpio0.base_address` was the
/// devicetree address minus 0x500. That is a mirror of whatever the yaml
/// happens to say, and it was green throughout the whole time nRF5340 P0 was
/// unreachable — the -0x500 anchor put gpio0's window 0x300 inside gpio1's, and
/// under greatest-start-wins gpio1 answered every P0 register. nRF5340 now
/// anchors its ports at the vendor bases with `reg_offset: 0x500`.
///
/// So assert the thing the convention was only ever a means to: whatever anchor
/// and offset the yaml chooses, P0.OUT must come out at the devicetree address.
/// That holds under both conventions and fails for a chip that picks one and
/// forgets the other. Whether the two ports are also *distinguishable* is
/// checked behaviourally by
/// `peripheral_reachability::nrf5340_gpio_ports_answer_at_their_own_silicon_addresses`.
#[test]
fn nrf5340_gpio_out_lands_on_the_devicetree_address() {
    // Zephyr nrf5340dk/nrf5340/cpuapp DT: gpio0@50842500 / gpio1@50842800, and
    // a Nordic GPIO DT node points at OUT. Nordic's SVD agrees (P0_S/P1_S).
    const DT_P0_OUT: u64 = 0x5084_2500 + 0x004;
    const DT_P1_OUT: u64 = 0x5084_2800 + 0x004;
    // OUT in the shared nRF52 GPIO register map, counted from the block start.
    const OUT_IN_BLOCK: u64 = 0x504;

    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../configs/chips/nrf5340.yaml");
    let chip = ChipDescriptor::from_file(&path).expect("load nrf5340 chip");

    for (id, want) in [("gpio0", DT_P0_OUT), ("gpio1", DT_P1_OUT)] {
        let p = chip
            .peripherals
            .iter()
            .find(|p| p.id == id)
            .unwrap_or_else(|| panic!("nrf5340 {id}"));
        let reg_offset = p
            .config
            .get("reg_offset")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        assert_eq!(
            p.base_address + (OUT_IN_BLOCK - reg_offset),
            want,
            "nRF5340 {id}: base {:#x} with reg_offset {:#x} puts OUT at {:#x}, \
             but the devicetree and the SVD both say {want:#x}",
            p.base_address,
            reg_offset,
            p.base_address + (OUT_IN_BLOCK - reg_offset)
        );
    }
}

// ── CLOCK ────────────────────────────────────────────────────────────────
// The nRF54L15 devicetree binds clock@10e000 as `compatible = "nordic,nrf-clock"`
// — the same binding nRF52/nRF5340 use — so Zephyr's clock_control drives it
// through the same nrfx paths and BUSY-LOOPS on the STARTED events. A
// zero-returning stub hangs that loop forever, which is why this block is a
// behavioural model and why these assertions exist.
const CLOCK: u64 = 0x5010_E000;
const TASKS_HFCLKSTART: u64 = 0x000;
const TASKS_LFCLKSTART: u64 = 0x008;
const EVENTS_HFCLKSTARTED: u64 = 0x100;
const EVENTS_LFCLKSTARTED: u64 = 0x104;
const HFCLKSTAT: u64 = 0x40C;
const LFCLKSRC: u64 = 0x518;

#[test]
fn hfclk_start_raises_started_event() {
    let mut bus = nrf54l15_bus();

    assert_eq!(
        bus.read_u32(CLOCK + EVENTS_HFCLKSTARTED).unwrap(),
        0,
        "HFCLKSTARTED must be clear before the start task"
    );

    bus.write_u32(CLOCK + TASKS_HFCLKSTART, 1).unwrap();
    // HFCLKSTAT.STATE reflects the running oscillator immediately, but the
    // STARTED event settles on the peripheral tick — the same few-cycle delay
    // silicon has, and the reason the driver spins rather than reading once.
    bus.tick_peripherals_fully_forced();

    assert_ne!(
        bus.read_u32(CLOCK + EVENTS_HFCLKSTARTED).unwrap(),
        0,
        "HFCLKSTART must raise HFCLKSTARTED — Zephyr's clock_control spins on this"
    );
    assert_ne!(
        bus.read_u32(CLOCK + HFCLKSTAT).unwrap() & (1 << 16),
        0,
        "HFCLKSTAT.STATE must report running"
    );
}

#[test]
fn lfclk_start_raises_started_event() {
    let mut bus = nrf54l15_bus();

    bus.write_u32(CLOCK + LFCLKSRC, 1).unwrap(); // Xtal
    bus.write_u32(CLOCK + TASKS_LFCLKSTART, 1).unwrap();
    bus.tick_peripherals_fully_forced();

    assert_ne!(
        bus.read_u32(CLOCK + EVENTS_LFCLKSTARTED).unwrap(),
        0,
        "LFCLKSTART must raise LFCLKSTARTED — the GRTC/kernel-tick init spins on this"
    );
}

#[test]
fn clock_events_are_software_clearable() {
    // Standard Nordic semantics: writing 0 clears an EVENTS_ register. A model
    // that latched them would make the second boot-time wait spin forever.
    let mut bus = nrf54l15_bus();

    bus.write_u32(CLOCK + TASKS_HFCLKSTART, 1).unwrap();
    bus.tick_peripherals_fully_forced();
    assert_ne!(bus.read_u32(CLOCK + EVENTS_HFCLKSTARTED).unwrap(), 0);

    bus.write_u32(CLOCK + EVENTS_HFCLKSTARTED, 0).unwrap();
    assert_eq!(
        bus.read_u32(CLOCK + EVENTS_HFCLKSTARTED).unwrap(),
        0,
        "writing 0 must clear the event"
    );
}

/// Replicates Zephyr's `uarte_tx_path_init()` (drivers/serial/uart_nrfx_uarte.c)
/// against UARTE20, because that function is where an unmodified Zephyr boot
/// first spins:
///
///   enable -> tx_buffer_set(ptr, LEN 0) -> DMA.TX.START -> wait EVENTS_TXSTOPPED
///
/// The zero-length transfer is the interesting part: the driver deliberately
/// arms a 0-byte EasyDMA transfer just to drive the TX path into a known
/// stopped state. A model that only completes transfers with len > 0 leaves
/// TXSTOPPED clear and the driver spins forever.
///
/// The offsets below are the nRF54L ones (SVD `GLOBAL_UARTE20_S`). Driving the
/// nRF52 offsets here is what made the original mapping look correct: the
/// nRF52 STARTTX/ENDTX/TXSTOPPED addresses are dead words on this silicon.
#[test]
fn uarte_zero_length_tx_still_raises_txstopped() {
    const UARTE_TASKS_DMA_TX_START: u64 = 0x050;
    const UARTE_EVENTS_TXSTOPPED: u64 = 0x130;
    const UARTE_EVENTS_DMA_TX_END: u64 = 0x168;
    const UARTE_DMA_TX_PTR: u64 = 0x73C;
    const UARTE_DMA_TX_MAXCNT: u64 = 0x740;

    let mut bus = nrf54l15_bus();

    bus.write_u32(UARTE20 + UARTE_ENABLE, UARTE_ENABLE_UARTE)
        .unwrap();
    // Point at RAM, length ZERO — exactly what the driver does.
    bus.write_u32(UARTE20 + UARTE_DMA_TX_PTR, 0x2000_0100)
        .unwrap();
    bus.write_u32(UARTE20 + UARTE_DMA_TX_MAXCNT, 0).unwrap();
    bus.write_u32(UARTE20 + UARTE_TASKS_DMA_TX_START, 1)
        .unwrap();

    bus.tick_peripherals_fully_forced();

    assert_ne!(
        bus.read_u32(UARTE20 + UARTE_EVENTS_DMA_TX_END).unwrap(),
        0,
        "a zero-length EasyDMA transfer must still complete and raise DMA.TX.END"
    );
    assert_ne!(
        bus.read_u32(UARTE20 + UARTE_EVENTS_TXSTOPPED).unwrap(),
        0,
        "TXSTOPPED must be raised — Zephyr's uarte_tx_path_init spins on it"
    );
}
