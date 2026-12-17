// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Xtensa Special Register (SR) file.
//!
//! Implements RSR/WSR/XSR semantics for all MVP SRs.
//! SR IDs are 8-bit in the Xtensa ISA `rsr`/`wsr`/`xsr` instruction encoding,
//! so storage is a flat `[u32; 256]` array.
//!
//! # SR ID numbering
//!
//! IDs are the LX7 / ESP32-S3 authoritative encoding, verified empirically via
//! `xtensa-esp-elf-as`: each `rsr.<name>` instruction emits a 3-byte word
//! `20 XX 03` where `XX` is the SR ID. All constants below reflect this ground
//! truth and supersede any earlier LX6-derived or doc-only tables.

// ── Public SR ID constants ───────────────────────────────────────────────────
// Verified against `xtensa-esp-elf-as` emitted `rsr.<name>` instruction bytes.
// The middle byte of the 0x20XX03 encoding IS the SR ID.

pub const LBEG: u16 = 0; // 0x00 (loop begin)
pub const LEND: u16 = 1; // 0x01 (loop end)
pub const LCOUNT: u16 = 2; // 0x02 (loop count)
pub const SAR: u16 = 3; // 0x03
pub const BR: u16 = 4; // 0x04 (branch register)
pub const LITBASE: u16 = 5; // 0x05
pub const SCOMPARE1: u16 = 12; // 0x0C
pub const IBREAKENABLE: u16 = 96; // 0x60
pub const ACCLO: u16 = 16; // 0x10 MAC16 accumulator low 32 bits
pub const ACCHI: u16 = 17;
pub const M0: u16 = 32; // 0x20 MAC16 — stub
pub const M1: u16 = 33;
pub const M2: u16 = 34;
pub const M3: u16 = 35;
pub const WINDOWBASE: u16 = 72; // 0x48
pub const WINDOWSTART: u16 = 73; // 0x49
pub const PTEVADDR: u16 = 83; // 0x53 (not MVP-critical, placeholder)
pub const DDR: u16 = 104; // 0x68, debug data register
pub const IBREAKA0: u16 = 128; // 0x80
pub const IBREAKA1: u16 = 129;
pub const DBREAKA0: u16 = 144; // 0x90
pub const DBREAKA1: u16 = 145;
pub const DBREAKC0: u16 = 160; // 0xA0
pub const DBREAKC1: u16 = 161;
pub const EPC1: u16 = 177; // 0xB1
pub const EPC2: u16 = 178; // 0xB2
pub const EPC3: u16 = 179;
pub const EPC4: u16 = 180;
pub const EPC5: u16 = 181;
pub const EPC6: u16 = 182;
pub const EPC7: u16 = 183;
pub const DEPC: u16 = 192; // 0xC0
pub const EPS2: u16 = 194; // 0xC2
pub const EPS3: u16 = 195;
pub const EPS4: u16 = 196;
pub const EPS5: u16 = 197;
pub const EPS6: u16 = 198;
pub const EPS7: u16 = 199;
pub const EXCSAVE1: u16 = 209; // 0xD1
pub const EXCSAVE2: u16 = 210;
pub const EXCSAVE3: u16 = 211;
pub const EXCSAVE4: u16 = 212;
pub const EXCSAVE5: u16 = 213;
pub const EXCSAVE6: u16 = 214;
pub const EXCSAVE7: u16 = 215;
pub const CPENABLE: u16 = 224; // 0xE0
pub const INTERRUPT: u16 = 226; // 0xE2 (RSR: read INTERRUPT)
pub const INTSET: u16 = 226; // 0xE2 (WSR: sets bits in INTERRUPT — same SR id as INTERRUPT, ISA-distinguished by RSR vs WSR direction)
pub const INTCLEAR: u16 = 227; // 0xE3 (write-clears INTERRUPT bits)
pub const INTENABLE: u16 = 228; // 0xE4
pub const PS: u16 = 230; // 0xE6
pub const VECBASE: u16 = 231; // 0xE7
pub const EXCCAUSE: u16 = 232; // 0xE8
pub const DEBUGCAUSE: u16 = 233; // 0xE9
pub const CCOUNT: u16 = 234; // 0xEA (SW-writable, engine also updates)
pub const PRID: u16 = 235; // 0xEB (read-only)
pub const ICOUNT: u16 = 236; // 0xEC
pub const ICOUNTLEVEL: u16 = 237; // 0xED
pub const EXCVADDR: u16 = 238; // 0xEE
pub const CCOMPARE0: u16 = 240; // 0xF0
pub const CCOMPARE1: u16 = 241;
pub const CCOMPARE2: u16 = 242;

// ── Reset values ─────────────────────────────────────────────────────────────

/// Fixed PRID for ESP32 LX6/LX7 PRO core (CPU 0). Real silicon value;
/// ESP-IDF `xPortGetCoreID()` returns `(PRID >> 13) & 1` → 0.
pub const PRID_RESET_VALUE: u32 = 0xCDCD;

/// PRID for the APP core (CPU 1) on dual-core ESP32 / ESP32-S3.
/// `(0xABAB >> 13) & 1` → 1, so `xPortGetCoreID()` returns 1 on this CPU.
pub const PRID_APP_CPU_VALUE: u32 = 0xABAB;

/// VECBASE reset value for ESP32-S3 (ROM vector table base).
pub const VECBASE_RESET_VALUE: u32 = 0x4000_0000;

// ── Core index aliases used in match arms ────────────────────────────────────

const IDX_SAR: usize = SAR as usize;
const IDX_INTERRUPT: usize = INTERRUPT as usize;
const IDX_INTCLEAR: usize = INTCLEAR as usize;
const IDX_VECBASE: usize = VECBASE as usize;
const IDX_PRID: usize = PRID as usize;
const IDX_CCOUNT: usize = CCOUNT as usize;

// ── XtensaSrFile ─────────────────────────────────────────────────────────────

/// Xtensa Special Register file.
///
/// Provides `read`, `write`, and `swap` (XSR) for all MVP SRs.
/// IDs outside `[0..255]` return 0 on read and are silently ignored on write.
#[derive(Debug, Clone)]
pub struct XtensaSrFile {
    storage: [u32; 256],
    /// `CCOMPARE0 != 0`. The per-instruction timer edge reads this instead of
    /// the register when the timer is off. Every path that stores CCOMPARE0
    /// updates it: `write`, `set_raw`, and `set_raw_storage`.
    ccompare0_armed: bool,
}

impl Default for XtensaSrFile {
    fn default() -> Self {
        Self::new()
    }
}

impl XtensaSrFile {
    /// Create a new SR file with ESP32-S3 reset values applied.
    pub fn new() -> Self {
        let mut s = Self {
            storage: [0u32; 256],
            ccompare0_armed: false,
        };
        s.storage[IDX_VECBASE] = VECBASE_RESET_VALUE;
        s.storage[IDX_PRID] = PRID_RESET_VALUE;
        s
    }

    /// Like [`Self::new`] but seeds PRID with the APP-core value
    /// ([`PRID_APP_CPU_VALUE`]). Used by dual-core configs when
    /// constructing the secondary CPU's SR file so RSR.PRID reads
    /// 0xABAB and `xPortGetCoreID` returns 1.
    pub fn new_app_cpu() -> Self {
        let mut s = Self::new();
        s.storage[IDX_PRID] = PRID_APP_CPU_VALUE;
        s
    }

    /// Read an SR by numeric ID.
    ///
    /// Returns 0 for unknown or out-of-range IDs (traces a message).
    pub fn read(&self, sr_id: u16) -> u32 {
        if sr_id > 255 {
            tracing::trace!("RSR: unknown SR id={} (out of range), returning 0", sr_id);
            return 0;
        }
        self.storage[sr_id as usize]
    }

    /// Write an SR by numeric ID.
    ///
    /// Special dispatch:
    /// - `INTCLEAR (227)`: clears bits in `INTERRUPT` — `interrupt &= !v`.
    /// - `INTSET (226)`: sets bits in `INTERRUPT` — `interrupt |= v`. INTSET
    ///   and INTERRUPT share SR id 226 in the Xtensa LX ISA; RSR reads the
    ///   pending-IRQ status, WSR (this path) is the software-trigger entry
    ///   point used by FreeRTOS `portYIELD()` (BIT(7) → SOFTWARE0).
    /// - `PRID (235)`: writes ignored (read-only).
    /// - `SAR (3)`: masked to 6 bits per Xtensa LX ISA.
    // `step` writes CCOUNT through here every instruction; inlined, the match
    // on the constant id folds away. Left to the heuristic it went out of line
    // once `execute` grew more call sites, costing 16 Ir per step on esp32s3.
    #[inline]
    pub fn write(&mut self, sr_id: u16, v: u32) {
        if sr_id > 255 {
            tracing::trace!("WSR: unknown SR id={} (out of range), ignoring", sr_id);
            return;
        }
        match sr_id as usize {
            IDX_INTCLEAR => {
                // INTCLEAR is write-only: clears bits in INTERRUPT
                self.storage[IDX_INTERRUPT] &= !v;
            }
            IDX_INTERRUPT => {
                // WSR.INTSET (shares SR id 226 with INTERRUPT): set bits in
                // INTERRUPT. This is the SW-IRQ trigger path that FreeRTOS
                // `portYIELD()` rides on — without it, scheduler yields are
                // silently dropped and tasks calling xQueueReceive on empty
                // queues spin without ever blocking, corrupting wait lists.
                self.storage[IDX_INTERRUPT] |= v;
            }
            IDX_PRID => {
                // PRID is read-only hardware register
                tracing::trace!("WSR: write to PRID (id=235) ignored");
            }
            IDX_SAR => {
                // SAR is 6 bits (shift amounts 0..=63)
                self.storage[IDX_SAR] = v & 0x3F;
            }
            idx => {
                self.storage[idx] = v;
                // Xtensa CCOMPARE0 semantics: writing CCOMPARE0 acknowledges
                // the previous timer-0 interrupt (clears bit 6 in INTERRUPT)
                // AND, if the new value is already <= CCOUNT, immediately
                // raises bit 6 again so the next tick fires on the cycle the
                // comparator is met.
                //
                // Without the acknowledge half of this, the bit stays high
                // after the ISR returns and dispatches again, causing a
                // tight ISR re-entry loop.
                //
                // Without the raise half, FreeRTOS's `_frxt_tick_timer_init`
                // sets CCOMPARE0 = CCOUNT + divisor at scheduler-start time
                // — but our CCOUNT has already overrun (bump-allocator-backed
                // boot is slower than the divisor), so the firmware never
                // gets a tick, never yields, and IPC tasks spin in
                // xQueueReceive corrupting wait lists.
                if idx == CCOMPARE0 as usize {
                    self.ccompare0_armed = v != 0;
                    self.storage[IDX_INTERRUPT] &= !(1 << 6);
                    // "Already overrun" is wrap-aware: CCOUNT is a 32-bit
                    // counter, and the FreeRTOS tick handler routinely sets
                    // CCOMPARE0 = old + divisor, which wraps past 0 while
                    // CCOUNT is still near u32::MAX. A plain `>=` read that as
                    // overrun, re-raised timer-0 at once, and the handler's
                    // catch-up loop pushed CCOMPARE0 ~130M cycles ahead: every
                    // 2^32 cycles (17.9 s at 240 MHz) the tick went dead for
                    // ~0.5 s and an Arduino loop() missed a button press.
                    if v != 0 && (self.storage[IDX_CCOUNT].wrapping_sub(v) as i32) >= 0 {
                        self.storage[IDX_INTERRUPT] |= 1 << 6;
                    }
                }
            }
        }
    }

    /// XSR: atomically read the old value and write the new one.
    ///
    /// Respects the same special-case dispatch as `write`.
    pub fn swap(&mut self, sr_id: u16, v: u32) -> u32 {
        let old = self.read(sr_id);
        self.write(sr_id, v);
        old
    }

    /// Bypass the write dispatch and store directly into the SR storage.
    ///
    /// Intended for test helpers and hardware-side updates (e.g. the engine
    /// latching INTERRUPT bits from a peripheral IRQ line).
    pub fn set_raw(&mut self, sr_id: u16, v: u32) {
        if sr_id > 255 {
            return;
        }
        self.storage[sr_id as usize] = v;
        if sr_id == CCOMPARE0 {
            self.ccompare0_armed = v != 0;
        }
    }

    /// Borrow the full SR storage. Used by runtime snapshot to capture
    /// every special register (CCOUNT, CCOMPARE*, INTENABLE, INTERRUPT,
    /// EPC*, EXCSAVE*, VECBASE, …) in one shot.
    pub fn raw_storage(&self) -> &[u32; 256] {
        &self.storage
    }

    /// Replace the full SR storage from a previously-taken snapshot.
    /// Caller guarantees the slice is exactly 256 entries long.
    pub fn set_raw_storage(&mut self, storage: [u32; 256]) {
        self.ccompare0_armed = storage[CCOMPARE0 as usize] != 0;
        self.storage = storage;
    }

    /// Whether CCOMPARE0 holds a non-zero compare value. Timer-0 is disarmed
    /// at 0, which is also the reset value.
    #[inline]
    pub fn ccompare0_armed(&self) -> bool {
        self.ccompare0_armed
    }

    /// Engine-facing: raise pending bits in the INTERRUPT SR. Bypasses
    /// the WSR-ignores-INTERRUPT rule because the engine is simulating
    /// the hardware-latched interrupt edge, not a software write.
    pub fn raise_interrupt_bits(&mut self, mask: u32) {
        self.storage[IDX_INTERRUPT] |= mask;
    }

    /// Engine-facing: advance CCOUNT by `delta` cycles (wraps on overflow).
    pub fn tick_ccount(&mut self, delta: u32) {
        self.storage[IDX_CCOUNT] = self.storage[IDX_CCOUNT].wrapping_add(delta);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ccompare0_written_just_past_a_ccount_wrap_is_not_treated_as_overrun() {
        let mut sr = XtensaSrFile::new();
        sr.write(CCOUNT, 0xFFFF_FF00);
        // Tick handler: CCOMPARE0 = old + 240_000, wrapping past 0.
        sr.write(CCOMPARE0, 0xFFFF_FF00u32.wrapping_add(240_000));
        assert_eq!(
            sr.read(INTERRUPT) & (1 << 6),
            0,
            "wrapped compare is in the future"
        );
        // A genuinely overrun compare still raises at once.
        sr.write(CCOMPARE0, 0xFFFF_FE00);
        assert_ne!(
            sr.read(INTERRUPT) & (1 << 6),
            0,
            "overrun compare must raise"
        );
    }

    #[test]
    fn ccompare0_armed_follows_every_store() {
        let mut sr = XtensaSrFile::new();
        assert!(!sr.ccompare0_armed());

        sr.write(CCOMPARE0, 0);
        assert!(!sr.ccompare0_armed());
        sr.write(CCOMPARE0, 0x1000);
        assert!(sr.ccompare0_armed());
        sr.write(CCOMPARE0, 0);
        assert!(!sr.ccompare0_armed());

        sr.set_raw(CCOMPARE0, 7);
        assert!(sr.ccompare0_armed());

        let mut bank = *sr.raw_storage();
        bank[CCOMPARE0 as usize] = 0;
        sr.set_raw_storage(bank);
        assert!(
            !sr.ccompare0_armed(),
            "a restored bank of zeros disarms the timer"
        );
        bank[CCOMPARE0 as usize] = 3;
        sr.set_raw_storage(bank);
        assert!(
            sr.ccompare0_armed(),
            "a restored compare value must arm the timer; write() was not used"
        );
    }
}
