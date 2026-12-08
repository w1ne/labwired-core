// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Unit tests of the STM32L1 ADC (`stm32l1_adc.rs`).

use super::*;

const SQR4: u64 = 0x3C;

/// 32 MHz core on HSI16: one ADC clock is two CPU cycles.
fn powered() -> Stm32L1Adc {
    let mut adc = Stm32L1Adc::new(32_000_000);
    adc.write_u32(CR2, CR2_ADON).unwrap();
    adc
}

/// Run until the group stops; return DR at every DMA request.
fn run(adc: &mut Stm32L1Adc) -> Vec<u32> {
    let mut dma = Vec::new();
    for _ in 0..100_000 {
        if adc.tick_elapsed(1).dma_signals.is_some() {
            dma.push(adc.read_u32(DR).unwrap());
        }
        if adc.active.is_none() {
            break;
        }
    }
    dma
}

fn cycles_to_eoc(adc: &mut Stm32L1Adc) -> u64 {
    (1..10_000)
        .find(|_| {
            adc.tick_elapsed(1);
            adc.read_u32(SR).unwrap() & SR_EOC != 0
        })
        .expect("conversion completes")
}

#[test]
fn adon_raises_adons_and_csr_mirrors_sr() {
    let mut adc = Stm32L1Adc::new(32_000_000);
    assert_eq!(adc.read_u32(SR).unwrap() & SR_ADONS, 0);
    adc.write_u32(CR2, CR2_ADON).unwrap();
    assert_ne!(adc.read_u32(SR).unwrap() & SR_ADONS, 0);
    assert_eq!(adc.read_u32(CSR).unwrap(), adc.read_u32(SR).unwrap());
    adc.write_u32(CR2, 0).unwrap();
    assert_eq!(adc.read_u32(SR).unwrap() & SR_ADONS, 0);
}

#[test]
fn swstart_converts_sq1_from_sqr5_into_dr_at_0x58() {
    let mut adc = powered();
    adc.set_adc_channel_input(21, 1650);
    adc.write_u32(SQR5, 21).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_SWSTART).unwrap();
    assert_eq!(adc.read_u32(CR2).unwrap() & CR2_SWSTART, 0, "self-clears");
    assert_ne!(adc.read_u32(SR).unwrap() & SR_STRT, 0);
    // SMP 0 = 4 clocks + 12 = 16 ADC clocks = 32 CPU cycles.
    assert_eq!(cycles_to_eoc(&mut adc), 32);
    assert_eq!(adc.read_u32(DR).unwrap(), 2047);
    assert_eq!(adc.read_u32(SR).unwrap() & SR_EOC, 0, "DR read clears EOC");
}

#[test]
fn sample_time_comes_from_the_channel_smpr_and_adcpre() {
    let mut adc = powered();
    // IN31: SMPR0 bits 5:3; code 7 = 384 clocks; ADCPRE /4.
    adc.write_u32(SMPR0, 7 << 3).unwrap();
    adc.write_u32(CCR, 2 << 16).unwrap();
    adc.write_u32(SQR5, 31).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_SWSTART).unwrap();
    assert_eq!(cycles_to_eoc(&mut adc), (384 + 12) * 4 * 2);

    // IN5 (SMPR3 bits 17:15), code 1 = 9 clocks, 8-bit = 9 conversion clocks.
    let mut adc = powered();
    adc.write_u32(SMPR3, 1 << 15).unwrap();
    adc.write_u32(CR1, 2 << 24).unwrap();
    adc.write_u32(SQR5, 5).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_SWSTART).unwrap();
    assert_eq!(cycles_to_eoc(&mut adc), (9 + 9) * 2);
}

#[test]
fn scan_converts_ranks_across_sqr5_and_sqr4_with_dma() {
    let mut adc = powered();
    for (ch, mv) in [(0, 3300), (10, 1650), (18, 0), (31, 3300)] {
        adc.set_adc_channel_input(ch, mv);
    }
    // L = 6 → 7 ranks: SQ1..6 in SQR5, SQ7 in SQR4.
    adc.write_u32(SQR1, 6 << 20).unwrap();
    adc.write_u32(SQR5, 10 | (18 << 5) | (31 << 25)).unwrap();
    adc.write_u32(SQR4, 10).unwrap();
    adc.write_u32(CR1, CR1_SCAN).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_DMA | CR2_SWSTART)
        .unwrap();
    // SQ1 = IN10, SQ2 = IN18, SQ3..5 = IN0, SQ6 = IN31, SQ7 = IN10.
    assert_eq!(run(&mut adc), vec![2047, 0, 4095, 4095, 4095, 4095, 2047]);
}

#[test]
fn eoc_follows_eocs_and_overrun_needs_dma_or_eocs() {
    let mut adc = powered();
    adc.write_u32(SQR1, 1 << 20).unwrap();
    adc.write_u32(CR1, CR1_SCAN).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_SWSTART).unwrap();
    run(&mut adc);
    assert_eq!(adc.read_u32(SR).unwrap() & SR_OVR, 0, "EOCS=0, no DMA");

    adc.write_u32(SR, 0).unwrap();
    adc.read_u32(DR).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_EOCS | CR2_SWSTART)
        .unwrap();
    run(&mut adc);
    assert_ne!(adc.read_u32(SR).unwrap() & SR_OVR, 0, "EOCS=1 overruns");
}

#[test]
fn resolution_alignment_watchdog_and_vrefint() {
    let mut adc = powered();
    adc.set_adc_channel_input(3, 3300);
    adc.write_u32(SQR5, 3).unwrap();
    adc.write_u32(HTR, 0x800).unwrap();
    adc.write_u32(CR1, (2 << 24) | CR1_AWDEN | CR1_AWDSGL | 3)
        .unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_ALIGN | CR2_SWSTART)
        .unwrap();
    run(&mut adc);
    assert_eq!(adc.read_u32(DR).unwrap(), 0xFF00);
    assert_ne!(adc.read_u32(SR).unwrap() & SR_AWD, 0);

    let mut adc = powered();
    adc.write_u32(SQR5, 17).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_SWSTART).unwrap();
    run(&mut adc);
    assert_eq!(adc.read_u32(DR).unwrap(), 0, "V_REFINT off");
    adc.write_u32(CCR, CCR_TSVREFE).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_SWSTART).unwrap();
    run(&mut adc);
    assert_eq!(adc.read_u32(DR).unwrap(), 1518, "1224 mV * 4095 / 3300");
}

#[test]
fn bank_b_disconnects_the_bank_a_pads() {
    let mut adc = powered();
    adc.set_adc_channel_input(1, 3300);
    adc.write_u32(SQR5, 1).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_CFG | CR2_SWSTART)
        .unwrap();
    run(&mut adc);
    assert_eq!(adc.read_u32(DR).unwrap(), 0);
}

#[test]
fn continuous_and_discontinuous_groups() {
    let mut adc = powered();
    adc.write_u32(CR2, CR2_ADON | CR2_CONT | CR2_DMA | CR2_SWSTART)
        .unwrap();
    let results = (0..1_000)
        .filter(|_| adc.tick_elapsed(1).dma_signals.is_some())
        .count();
    assert!(results > 10, "CONT keeps converting ({results})");
    adc.write_u32(CR2, 0).unwrap();
    assert!(adc.active.is_none(), "ADON=0 aborts");

    // Four ranks, DISCNUM = 1 → two ranks per trigger.
    let mut adc = powered();
    adc.write_u32(SQR1, 3 << 20).unwrap();
    adc.write_u32(CR1, CR1_SCAN | CR1_DISCEN | (1 << 13))
        .unwrap();
    // Count the DMA requests without reading DR, which would clear EOC.
    let burst = |adc: &mut Stm32L1Adc| {
        adc.write_u32(CR2, CR2_ADON | CR2_DMA | CR2_SWSTART)
            .unwrap();
        (0..1_000)
            .filter(|_| adc.tick_elapsed(1).dma_signals.is_some())
            .count()
    };
    assert_eq!(burst(&mut adc), 2);
    assert_eq!(adc.read_u32(SR).unwrap() & SR_EOC, 0, "group not done");
    assert_eq!(burst(&mut adc), 2);
    assert_ne!(adc.read_u32(SR).unwrap() & SR_EOC, 0, "group done");
}

#[test]
fn sr_flags_clear_on_written_zero_and_drive_the_irq() {
    let mut adc = powered();
    adc.write_u32(CR1, CR1_EOCIE).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_SWSTART).unwrap();
    run(&mut adc);
    assert_eq!(adc.irq_line_level(), Some(true));
    adc.write(SR, !(SR_STRT as u8)).unwrap();
    assert_ne!(adc.read_u32(SR).unwrap() & SR_EOC, 0, "1 leaves EOC");
    assert_eq!(adc.read_u32(SR).unwrap() & SR_STRT, 0);
    adc.write_u32(SR, !SR_EOC).unwrap();
    assert_eq!(adc.irq_line_level(), Some(false));
    assert_ne!(
        adc.read_u32(SR).unwrap() & SR_ADONS,
        0,
        "ADONS is read-only"
    );
}

#[test]
fn an_out_of_range_l_converts_at_most_28_ranks() {
    let mut adc = powered();
    adc.write_u32(SQR1, 31 << 20).unwrap();
    adc.write_u32(CR1, CR1_SCAN).unwrap();
    adc.write_u32(CR2, CR2_ADON | CR2_DMA | CR2_SWSTART)
        .unwrap();
    assert_eq!(run(&mut adc).len(), 28);
}
