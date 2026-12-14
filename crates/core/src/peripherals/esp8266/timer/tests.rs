// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

use super::*;

fn timer() -> (Esp8266FrcTimer, EdgeIntEnable) {
    let teie = EdgeIntEnable::default();
    (Esp8266FrcTimer::new(teie.clone()), teie)
}

#[test]
fn frc2_counts_up_at_div256_and_alarms() {
    let (mut t, teie) = timer();
    teie.store(TEIE_FRC2, Ordering::Relaxed);
    t.write_u32(T2A, 10).unwrap();
    t.write_u32(T2C, TCTE | (2 << 2)).unwrap();
    t.write_u32(T2L, 0).unwrap();
    assert!(t.tick_elapsed(256 * 9).explicit_irqs.is_none());
    assert_eq!(t.read_u32(T2V).unwrap(), 9);
    let irqs = t.tick_elapsed(256).explicit_irqs;
    assert_eq!(irqs, Some(vec![FRC2_INUM]), "alarm reached at count 10");
    assert_ne!(t.read_u32(T2C).unwrap() & TCIS, 0);
    // The edge line holds until the next write to the channel.
    assert_eq!(t.tick_elapsed(1000).explicit_irqs, Some(vec![FRC2_INUM]));
    t.write_u32(T2A, 1000).unwrap();
    assert!(t.tick_elapsed(1).explicit_irqs.is_none());
}

#[test]
fn frc2_edge_needs_teie() {
    let (mut t, _teie) = timer();
    t.write_u32(T2A, 1).unwrap();
    t.write_u32(T2C, TCTE).unwrap();
    assert!(t.tick_elapsed(5).explicit_irqs.is_none(), "TEIE clear");
    assert_ne!(t.read_u32(T2I).unwrap(), 0, "status still latches");
}

#[test]
fn frc1_counts_down_and_autoreloads() {
    let (mut t, teie) = timer();
    teie.store(TEIE_FRC1, Ordering::Relaxed);
    t.write_u32(T1C, TCTE | TCAR).unwrap();
    t.write_u32(T1L, 100).unwrap();
    assert!(t.tick_elapsed(99).explicit_irqs.is_none());
    assert_eq!(t.read_u32(T1V).unwrap(), 1);
    assert_eq!(t.tick_elapsed(1).explicit_irqs, Some(vec![FRC1_INUM]));
    assert_eq!(t.read_u32(T1V).unwrap(), 100, "reloaded");
}

#[test]
fn level_mode_holds_until_int_clear() {
    let (mut t, _) = timer();
    t.write_u32(T1C, TCTE | TCIT_LEVEL).unwrap();
    t.write_u32(T1L, 4).unwrap();
    assert_eq!(t.tick_elapsed(4).explicit_irqs, Some(vec![FRC1_INUM]));
    t.write_u32(T1I, 0).unwrap();
    assert!(t.tick_elapsed(1).explicit_irqs.is_none());
}

#[test]
fn next_event_matches_the_alarm_distance() {
    let (mut t, _) = timer();
    t.write_u32(T2C, TCTE | (2 << 2)).unwrap();
    t.write_u32(T2L, 0).unwrap();
    t.write_u32(T2A, 3).unwrap();
    assert_eq!(t.next_event_cycles(), Some(3 * 256));
}
