// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! LR/SC reservations shared by the harts of one RISC-V SMP cluster.
//!
//! Each hart keeps its own `RiscV::reservation` for the single-hart rules
//! (any own store or AMO drops it). The cluster's harts also share one
//! [`SharedReservations`]: `LR.W` records the reserved word here, and every
//! store, `SC.W` or AMO by any hart invalidates the reservation of every
//! *other* hart that holds an overlapping word (RISC-V ISA §8.3, reservation
//! set = the naturally aligned word). `SC.W` succeeds only while both the
//! hart's own reservation and its shared slot still name the address, so a
//! competing store between `LR.W` and `SC.W` makes the `SC.W` fail.
//!
//! The harts step one at a time on the machine thread, so relaxed atomics are
//! enough; they only let the set be shared (`Arc`) between `Send` cores.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

const VALID: u64 = 1 << 32;

#[derive(Debug)]
pub struct SharedReservations {
    slots: Vec<AtomicU64>,
}

impl SharedReservations {
    pub fn new(harts: usize) -> Arc<Self> {
        Arc::new(Self {
            slots: (0..harts).map(|_| AtomicU64::new(0)).collect(),
        })
    }

    fn slot(&self, hart: u32) -> &AtomicU64 {
        &self.slots[hart as usize]
    }

    /// `LR.W` by `hart` reserves the word holding `addr`.
    pub fn reserve(&self, hart: u32, addr: u32) {
        self.slot(hart)
            .store(VALID | u64::from(addr & !3), Ordering::Relaxed);
    }

    /// True while `hart` still holds a reservation on the word at `addr`.
    pub fn holds(&self, hart: u32, addr: u32) -> bool {
        self.slot(hart).load(Ordering::Relaxed) == VALID | u64::from(addr & !3)
    }

    /// Drop `hart`'s reservation (after its `SC.W`).
    pub fn clear(&self, hart: u32) {
        self.slot(hart).store(0, Ordering::Relaxed);
    }

    /// A store of `size` bytes at `addr` by `hart`: invalidate every other
    /// hart's reservation on an overlapping word.
    pub fn store(&self, hart: u32, addr: u32, size: u32) {
        let first = u64::from(addr & !3);
        let last = u64::from(addr.wrapping_add(size.max(1) - 1) & !3);
        for (h, slot) in self.slots.iter().enumerate() {
            if h == hart as usize {
                continue;
            }
            let v = slot.load(Ordering::Relaxed);
            if v & VALID != 0 && (first..=last).contains(&(v & !VALID)) {
                slot.store(0, Ordering::Relaxed);
            }
        }
    }
}
