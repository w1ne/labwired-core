// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! Frame bytes, event tokens and deterministic checksums.
use crate::air::{airtime_ns, fcs, AirFrame, RxFilter, TURNAROUND_NS};
use crate::event_scheduler::{EventScheduler, SUBSYSTEM_PERIPHERAL_IDX};
use crate::scenario::{DATA_LEN, PAN};

pub fn radio_filter(address: u64, channel: u32, listening: bool, autoack: bool) -> RxFilter {
    RxFilter {
        listening,
        channel,
        frame_filter: true,
        max_frame_version: 1,
        accept_types: 0x0F,
        autoack,
        pan_id: PAN,
        short_addr: 0xFFFF,
        ext_addr: address.to_le_bytes(),
        ..RxFilter::default()
    }
}
pub fn mpdu(sensor: usize, router: usize, round: u32, created_ns: u64) -> Vec<u8> {
    let fcf: u16 = 1 | (1 << 5) | (1 << 6) | (3 << 10) | (1 << 12) | (3 << 14);
    let mut b = Vec::with_capacity(DATA_LEN);
    b.extend_from_slice(&fcf.to_le_bytes());
    b.push(round as u8);
    b.extend_from_slice(&PAN.to_le_bytes());
    b.extend_from_slice(&(0xFFFF_0000u64 + router as u64).to_le_bytes());
    b.extend_from_slice(&(sensor as u64 + 1).to_le_bytes());
    let sample_id = ((sensor as u64) << 32) | round as u64;
    b.extend_from_slice(&sample_id.to_le_bytes());
    b.extend_from_slice(&created_ns.to_le_bytes());
    let crc = fcs(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    assert_eq!(b.len(), DATA_LEN);
    b
}
pub fn crc_ok(bytes: &[u8]) -> bool {
    bytes.len() >= 2
        && fcs(&bytes[..bytes.len() - 2])
            == u16::from_le_bytes([bytes[bytes.len() - 2], bytes[bytes.len() - 1]])
}
pub fn matching_ack(
    f: &AirFrame,
    router: usize,
    channel: u32,
    sequence: u8,
    data_end_ns: u64,
) -> bool {
    f.source == router
        && f.channel == channel
        && f.start_ns == data_end_ns + TURNAROUND_NS
        && f.end_ns == data_end_ns + TURNAROUND_NS + airtime_ns(5)
        && f.mpdu.len() == 5
        && f.mpdu[0] & !0x10 == 2
        && f.mpdu[1] == 0
        && f.mpdu[2] == sequence
        && crc_ok(&f.mpdu)
}
pub fn schedule(s: &mut EventScheduler, at: u64, sensor: usize, round: u32, kind: u32) {
    assert!(sensor < 65_536 && round < 8_192 && kind < 8);
    s.schedule(
        at,
        SUBSYSTEM_PERIPHERAL_IDX,
        (round << 19) | ((sensor as u32) << 3) | kind,
    );
}
/// `(kind, sensor, round)` of a [`schedule`] token.
pub fn decode(token: u32) -> (u32, usize, u32) {
    (token & 7, ((token >> 3) & 0xFFFF) as usize, token >> 19)
}
pub fn mark_unique(bits: &mut [u64], index: usize) -> bool {
    let mask = 1u64 << (index % 64);
    let old = bits[index / 64] & mask != 0;
    bits[index / 64] |= mask;
    !old
}
pub fn digest(hash: &mut u64, values: &[u64]) {
    // FNV-1a is a deterministic replay checksum, not a cryptographic provenance hash.
    for value in values {
        for byte in value.to_le_bytes() {
            *hash = (*hash ^ u64::from(byte)).wrapping_mul(0x100000001B3);
        }
    }
}
/// SplitMix64 of the backoff identity: deterministic and order-independent.
pub fn mac_random(seed: u64, sensor: usize, round: u32, retry: bool, nb: u8) -> u64 {
    let mut z = seed
        ^ ((sensor as u64) << 32)
        ^ (u64::from(round) << 8)
        ^ (u64::from(retry) << 7)
        ^ u64::from(nb);
    z = z.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}
pub fn high_water_rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|line| line.starts_with("VmHWM:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
}
