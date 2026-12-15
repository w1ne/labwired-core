// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Flash-XIP backing peripheral for ESP32-S3.
//!
//! The S3 exposes the in-package SPI flash to the CPU through two MMIO
//! windows: 0x4200_0000 (I-cache, instruction fetch) and 0x3C00_0000
//! (D-cache, data load).  Both are read-only; writes raise a bus fault.
//!
//! Real silicon translates virt addresses through a 64-entry × 64 KiB MMU
//! page table that the firmware programs at boot via the EXTMEM peripheral.
//! For Plan 2 (fast-boot, static page table) we accept a `page_table` from
//! the boot path and consult it on every read.
//!
//! ## Sharing
//!
//! The same physical flash backing is mapped twice on the bus (once at
//! 0x4200_0000, once at 0x3C00_0000).  Both mappings share an
//! `Arc<Mutex<Vec<u8>>>` backing buffer so writes through either alias —
//! though writes are forbidden in Plan 2 — would be coherent.

use crate::{Peripheral, SimResult, SimulationError};
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const PAGE_SIZE: u32 = 64 * 1024;
const PAGE_TABLE_ENTRIES: usize = 64;
const PAGE_BYTES: usize = PAGE_SIZE as usize;

/// Mirrored physical pages held per XIP window (fully associative).
///
/// **Why more than one.** The mirror is a read-through cache of immutable
/// flash bytes; its *capacity* decides how often a fetch pays the 64 KiB fill,
/// never which bytes come back. With a single way, firmware whose hot path
/// spans two 64 KiB flash pages — any real ESP-IDF app, where the FreeRTOS
/// scheduler, the driver ISR and the application loop sit in different pages —
/// re-fills the whole page on essentially every fetch-window refill. Measured
/// on the pinned C3 Arduino-BLE image (`e2e_esp32c3_ble_arduino`), that thrash
/// was **~20 % of total process time and ~44 % of the time inside
/// `Machine::advance`**, all of it in `_platform_memmove`.
///
/// Eight ways is 512 KiB per window. That is chosen to comfortably cover the
/// hot working set (the measured win saturates well below it) rather than
/// tuned to one firmware, so a different sketch does not fall off a cliff.
const MIRROR_WAYS: usize = 8;

/// One mirrored physical flash page for lock-free instruction fetch.
///
/// # Safety / threading
/// LabWired runs one `Machine` on one thread. The mirror is filled under the
/// flash-backing mutex and then read without locks. `UnsafeCell` makes the
/// byte array interior-mutable; [`Sync`] is asserted because the only writer
/// is the same thread that reads (no concurrent fill vs fetch).
struct PageMirror {
    /// Physical page index currently held, or `u32::MAX` if empty.
    phys: AtomicU32,
    /// Boxed, NOT an inline `[u8; PAGE_BYTES]`. With [`MIRROR_WAYS`] ways an
    /// inline array makes `PageMirrorSet` a 512 KiB value, and constructing one
    /// risks that much STACK in any build where the in-place array
    /// initialisation is not elided (debug, and the wasm target, whose stack is
    /// ~1 MiB). Heap-allocating each page keeps construction O(1) stack
    /// regardless of way count; the extra pointer hop on read is invisible next
    /// to the 64 KiB fill it avoids.
    bytes: UnsafeCell<Box<[u8; PAGE_BYTES]>>,
}

// SAFETY: single-threaded Machine ownership (see struct docs).
unsafe impl Sync for PageMirror {}

impl std::fmt::Debug for PageMirror {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageMirror")
            .field("phys", &self.phys.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl PageMirror {
    fn empty() -> Self {
        // `vec![0u8; N].into_boxed_slice()` allocates zeroed pages straight from
        // the allocator; `Box::new([0u8; PAGE_BYTES])` would build the array on
        // the stack first, which is the thing this boxing exists to avoid.
        let zeroed: Box<[u8]> = vec![0u8; PAGE_BYTES].into_boxed_slice();
        let bytes: Box<[u8; PAGE_BYTES]> = zeroed
            .try_into()
            .expect("allocation is exactly PAGE_BYTES long");
        Self {
            phys: AtomicU32::new(u32::MAX),
            bytes: UnsafeCell::new(bytes),
        }
    }

    fn matches(&self, phys_page: u32) -> bool {
        self.phys.load(Ordering::Acquire) == phys_page
    }

    /// Copy `src` (exactly one physical page, zero-padded if short) into the
    /// mirror and publish `phys_page`.
    fn fill(&self, phys_page: u32, src: &[u8]) {
        // SAFETY: exclusive fill on the Machine thread; no concurrent read_bytes
        // mid-fill (read_bytes calls fill then reads, never re-enters).
        let dst = unsafe { &mut *self.bytes.get() };
        let n = src.len().min(PAGE_BYTES);
        dst[..n].copy_from_slice(&src[..n]);
        if n < PAGE_BYTES {
            dst[n..].fill(0);
        }
        self.phys.store(phys_page, Ordering::Release);
    }

    /// Read `len` bytes at `in_page` into `out`. Caller must ensure `matches`.
    fn copy_from(&self, in_page: usize, out: &mut [u8]) {
        debug_assert!(in_page + out.len() <= PAGE_BYTES);
        // SAFETY: page published with Release; caller checked matches() with
        // Acquire. Single-threaded Machine: no concurrent fill.
        let src = unsafe { &*self.bytes.get() };
        out.copy_from_slice(&src[in_page..in_page + out.len()]);
    }
}

/// A fully-associative set of [`PageMirror`] ways.
///
/// Purely a capacity change over the former single mirror: `lookup` returns a
/// way holding exactly the bytes a one-way mirror would have re-filled, so the
/// bytes handed back to the CPU are identical for every access sequence. Only
/// the number of 64 KiB fills differs.
struct PageMirrorSet {
    ways: [PageMirror; MIRROR_WAYS],
    /// Way that satisfied the previous lookup. Checked before the scan: guest
    /// execution is overwhelmingly page-local, so this hits nearly always and
    /// keeps the steady-state cost at one atomic load plus one compare — what
    /// the single-way mirror cost.
    last_way: AtomicU32,
    /// Round-robin replacement cursor. Chosen over LRU deliberately: tracking
    /// recency would need a write on every *hit*, and a hit is the hot path.
    next_victim: AtomicU32,
}

impl std::fmt::Debug for PageMirrorSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageMirrorSet")
            .field("ways", &MIRROR_WAYS)
            .finish_non_exhaustive()
    }
}

impl PageMirrorSet {
    fn empty() -> Self {
        Self {
            ways: std::array::from_fn(|_| PageMirror::empty()),
            last_way: AtomicU32::new(0),
            next_victim: AtomicU32::new(0),
        }
    }

    /// Way currently holding `phys_page`, if any.
    #[inline]
    fn lookup(&self, phys_page: u32) -> Option<usize> {
        let hint = self.last_way.load(Ordering::Relaxed) as usize;
        if hint < MIRROR_WAYS && self.ways[hint].matches(phys_page) {
            return Some(hint);
        }
        for (i, w) in self.ways.iter().enumerate() {
            if w.matches(phys_page) {
                self.last_way.store(i as u32, Ordering::Relaxed);
                return Some(i);
            }
        }
        None
    }

    /// Fill a victim way with `src` and return it.
    fn fill(&self, phys_page: u32, src: &[u8]) -> usize {
        let victim = (self.next_victim.fetch_add(1, Ordering::Relaxed) as usize) % MIRROR_WAYS;
        self.ways[victim].fill(phys_page, src);
        self.last_way.store(victim as u32, Ordering::Relaxed);
        victim
    }

    #[inline]
    fn copy_from(&self, way: usize, in_page: usize, out: &mut [u8]) {
        self.ways[way].copy_from(in_page, out);
    }

    /// Drop every mirrored page. A guest write through the XIP window mutates
    /// the shared backing, so EVERY way must be dropped, not just the one the
    /// write happened to land in — otherwise a stale way would keep serving
    /// pre-write bytes.
    fn invalidate_all(&self) {
        for w in &self.ways {
            w.phys.store(u32::MAX, Ordering::Release);
        }
    }
}

/// ESP32-S3 hardware MMU constants (soc/esp32s3 `ext_mem_defs.h`). The flash
/// cache MMU has 512 entries of 64 KiB each, covering a 32 MiB linear window
/// shared by the D-bus (0x3C00_0000) and I-bus (0x4200_0000) cache regions.
/// The per-entry valid/invalid + page-number layout now lives in [`MmuFmt`]
/// (see [`MMU_FMT_S3`]/[`MMU_FMT_C3`]); only the reset/invalid flag and the
/// table length are needed here to allocate and reset a fresh table.
const SOC_MMU_INVALID: u32 = 1 << 14; // S3 entry-invalid flag (reset state)
pub const SOC_MMU_ENTRY_NUM: usize = 512;

/// Flash-cache MMU table shared between the MMU-register peripheral (which
/// the boot ROM / bootloader program) and the XIP windows that translate
/// through it.
///
/// `generation` bumps on every entry write so XIP windows can cache the last
/// page translation without re-locking the table on every instruction fetch
/// (the dominant cost on C3 OLED — see native sample: ~60% of time in
/// `FlashXipPeripheral::translate` + `read_u32` byte-splitting).
#[derive(Debug)]
pub struct SharedMmu {
    pub entries: Mutex<Vec<u32>>,
    /// Monotonic; XIP caches compare against this before trusting a hit.
    pub generation: AtomicU64,
}

/// Shared handle for the flash-cache MMU table.
pub type SharedMmuTable = Arc<SharedMmu>;

/// Allocate a fresh MMU table with every entry marked invalid, matching the
/// silicon reset state.
pub fn new_mmu_table() -> SharedMmuTable {
    Arc::new(SharedMmu {
        entries: Mutex::new(vec![SOC_MMU_INVALID; SOC_MMU_ENTRY_NUM]),
        generation: AtomicU64::new(1),
    })
}

/// Which external chip a translated cache address lands in. The S3 maps flash
/// and PSRAM through the same MMU table, so translation has to say which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XipTarget {
    Flash,
    Psram,
}

/// Per-chip flash-cache MMU entry format. The MMU table register block is the
/// same (`0x600C_5000`) and the entries are u32, but the valid/invalid flag and
/// physical-page-number field differ by SoC (soc/<chip>/ext_mem_defs.h).
#[derive(Debug, Clone, Copy)]
pub struct MmuFmt {
    /// Bit that marks an entry invalid (S3: BIT(14); C3: BIT(8)).
    /// Ignored when [`Self::valid_bit`] is non-zero (C6 VALID polarity).
    pub invalid_bit: u32,
    /// When non-zero, an entry is valid iff this bit is set (C6: BIT(9)).
    /// When zero, validity uses the C3/S3 `invalid_bit` polarity instead.
    pub valid_bit: u32,
    /// Mask of the physical-page-number field (S3: 0x3FFF; C3: 0xFF; C6: 0x1FF).
    pub valid_val_mask: u32,
    /// Linear virtual-address span mask (entry_num*64KiB - 1).
    pub vaddr_mask: u32,
    /// Bit that routes an entry to external RAM instead of flash
    /// (`SOC_MMU_ACCESS_SPIRAM`, S3: BIT(15)). Zero on chips whose cache
    /// windows only ever map flash.
    pub spiram_bit: u32,
}

/// ESP32-S3 MMU format: 512 × 64 KiB entries, invalid = BIT(14).
pub const MMU_FMT_S3: MmuFmt = MmuFmt {
    invalid_bit: 1 << 14,
    valid_bit: 0,
    valid_val_mask: 0x3FFF,
    vaddr_mask: 0x1FF_FFFF, // 32 MiB
    // The S3 shares one MMU table between flash and PSRAM; this bit picks the
    // target (soc/esp32s3/ext_mem_defs.h: SOC_MMU_ACCESS_SPIRAM).
    spiram_bit: 1 << 15,
};

/// ESP32-C3 MMU format: 128 × 64 KiB entries, invalid = BIT(8), 8 MiB span.
pub const MMU_FMT_C3: MmuFmt = MmuFmt {
    invalid_bit: 1 << 8,
    valid_bit: 0,
    valid_val_mask: 0xFF,
    vaddr_mask: 0x7F_FFFF, // 8 MiB
    spiram_bit: 0,         // no PSRAM path on the C3
};

/// ESP32-C6 MMU format (`soc/esp32c6/ext_mem_defs.h`):
/// - 256 × 64 KiB entries over the unified IROM/DROM window @ 0x4200_0000
/// - valid = BIT(9) set; invalid = 0; page field = bits[8:0] (0x1FF)
/// - programmed through SPI_MEM MMU_ITEM_INDEX/CONTENT, not a flat table
pub const MMU_FMT_C6: MmuFmt = MmuFmt {
    invalid_bit: 0, // unused — valid_bit polarity
    valid_bit: 1 << 9,
    valid_val_mask: 0x1FF,
    vaddr_mask: 0xFF_FFFF, // 16 MiB (256 × 64 KiB)
    spiram_bit: 0,
};

/// ESP32-C6 flash-cache MMU table length.
pub const SOC_MMU_ENTRY_NUM_C6: usize = 256;

/// Allocate a C6 MMU table (256 entries, reset = 0 / invalid).
pub fn new_mmu_table_c6() -> SharedMmuTable {
    Arc::new(SharedMmu {
        entries: Mutex::new(vec![0; SOC_MMU_ENTRY_NUM_C6]),
        generation: AtomicU64::new(1),
    })
}

/// ESP32 classic (LX6) MMU format (`soc/esp32/ext_mem_defs.h`):
/// - invalid = BIT(8), page number in bits[7:0] (`DPORT_MMU_ADDRESS_MASK`)
/// - DROM0 window 0x3F40_0000..0x3F80_0000 uses entry_id `(vaddr & 0x3FFFFF) >> 16`
///   (entries 0..63). Full table has 384 entries (IROM/IRAM regions too).
pub const MMU_FMT_ESP32: MmuFmt = MmuFmt {
    invalid_bit: 1 << 8,
    valid_bit: 0,
    valid_val_mask: 0xFF,
    vaddr_mask: 0x3F_FFFF,
    spiram_bit: 0,
};

/// ESP32 classic PRO/APP flash MMU table length (DPORT 0x3FF10000 / 0x3FF12000).
pub const SOC_MMU_ENTRY_NUM_ESP32: usize = 384;

/// Allocate an ESP32-classic MMU table (384 entries, invalid = BIT(8)).
pub fn new_mmu_table_esp32() -> SharedMmuTable {
    Arc::new(SharedMmu {
        entries: Mutex::new(vec![MMU_FMT_ESP32.invalid_bit; SOC_MMU_ENTRY_NUM_ESP32]),
        generation: AtomicU64::new(1),
    })
}

/// ESP32-S2 MMU format (`soc/esp32s2/include/soc/ext_mem_defs.h`):
/// - 384 × 64 KiB entries at `DR_REG_MMU_TABLE` (0x6180_1000)
/// - invalid = BIT(14), page number = bits[13:0] (`SOC_MMU_VALID_VAL_MASK`)
/// - flash entries carry `SOC_MMU_ACCESS_FLASH` = BIT(15); PSRAM BIT(16)
/// - each bus owns its own 64-entry slice (`PRO_CACHE_IBUS0_MMU_START` …), so a
///   window's entry is `slice + ((vaddr & 0x3F_FFFF) >> 16)`: see
///   [`FlashXipPeripheral::with_entry_base`] and `mmu_ll_get_entry_id`.
pub const MMU_FMT_S2: MmuFmt = MmuFmt {
    invalid_bit: 1 << 14,
    valid_bit: 0,
    valid_val_mask: 0x3FFF,
    vaddr_mask: 0x3F_FFFF, // SOC_MMU_VADDR_MASK
    spiram_bit: 1 << 16,
};

/// ESP32-S2 flash-cache MMU table length (`SOC_MMU_ENTRY_NUM`).
pub const SOC_MMU_ENTRY_NUM_S2: usize = 384;

/// Allocate an ESP32-S2 MMU table (384 entries, all invalid).
pub fn new_mmu_table_s2() -> SharedMmuTable {
    Arc::new(SharedMmu {
        entries: Mutex::new(vec![MMU_FMT_S2.invalid_bit; SOC_MMU_ENTRY_NUM_S2]),
        generation: AtomicU64::new(1),
    })
}

#[derive(Debug)]
pub struct FlashXipPeripheral {
    backing: Arc<Mutex<Vec<u8>>>,
    /// Maps virtual page index (offset within the 4 MiB window) to physical
    /// page index (offset within the flash backing).  `None` = unmapped.
    /// Used only when `mmu_table` is `None` (fast-boot static mapping).
    page_table: [Option<u16>; PAGE_TABLE_ENTRIES],
    /// Proper-model translation: when present, reads translate through the
    /// real hardware MMU table the firmware programs, exactly as silicon does.
    mmu_table: Option<SharedMmuTable>,
    /// MMU entry format for this chip (defaults to S3).
    fmt: MmuFmt,
    base: u32,
    /// First MMU entry of this window's bus slice, on chips whose buses each
    /// own a slice of one table (ESP32-S2). `None` keeps the per-chip entry
    /// formula in [`Self::translate`].
    entry_base: Option<u32>,
    /// Last MMU page translation (generation, entry_id, phys_page). Atomic so
    /// `&self` reads stay Sync without taking the MMU mutex on the hot path.
    xlat_gen: AtomicU64,
    xlat_entry_id: AtomicU32,
    xlat_phys_page: AtomicU32,
    /// Whether the cached translation resolved to PSRAM (1) or flash (0).
    /// Part of the cached tuple: without it a PSRAM page and a flash page with
    /// the same physical index would alias on the hot path.
    xlat_is_psram: AtomicU32,
    /// Mirrored physical pages — steady-state instruction fetch never takes
    /// `backing`'s mutex (profile: ~half of post-word-read_u32 cost was
    /// `pthread_mutex_lock` on the flash Vec). Filled under the backing lock
    /// on miss; SPI flash does not mutate the Vec today (program/erase only
    /// update status regs), so the mirror stays coherent for current models.
    /// See [`MIRROR_WAYS`] for why this holds several pages rather than one.
    page_mirror: PageMirrorSet,
    /// External RAM array, when the module has PSRAM. An MMU entry tagged
    /// `spiram_bit` resolves into this instead of the flash backing — and,
    /// unlike flash, it is writable through the cache window.
    psram: Option<Arc<Mutex<Vec<u8>>>>,
}

// Manual Clone: atomics copy by load; cache is a hint so a clone starting cold
// is fine (next translate refills).
impl Clone for FlashXipPeripheral {
    fn clone(&self) -> Self {
        Self {
            backing: self.backing.clone(),
            page_table: self.page_table,
            mmu_table: self.mmu_table.clone(),
            fmt: self.fmt,
            base: self.base,
            entry_base: self.entry_base,
            xlat_gen: AtomicU64::new(0),
            xlat_entry_id: AtomicU32::new(u32::MAX),
            xlat_phys_page: AtomicU32::new(0),
            xlat_is_psram: AtomicU32::new(0),
            page_mirror: PageMirrorSet::empty(),
            psram: self.psram.clone(),
        }
    }
}

impl FlashXipPeripheral {
    /// Create a new instance with a shared backing buffer and an unpopulated
    /// page table.  `base` is `0x4200_0000` for I-cache or `0x3C00_0000`
    /// for D-cache.
    fn new_fields(
        backing: Arc<Mutex<Vec<u8>>>,
        base: u32,
        mmu_table: Option<SharedMmuTable>,
        fmt: MmuFmt,
    ) -> Self {
        Self {
            backing,
            page_table: [None; PAGE_TABLE_ENTRIES],
            mmu_table,
            fmt,
            base,
            entry_base: None,
            xlat_gen: AtomicU64::new(0),
            xlat_entry_id: AtomicU32::new(u32::MAX),
            xlat_phys_page: AtomicU32::new(0),
            xlat_is_psram: AtomicU32::new(0),
            page_mirror: PageMirrorSet::empty(),
            psram: None,
        }
    }

    /// Attach the external RAM array this window can map. Both cache windows
    /// share one PSRAM, exactly as they share one flash backing.
    pub fn attach_psram(&mut self, psram: Arc<Mutex<Vec<u8>>>) {
        self.psram = Some(psram);
    }

    pub fn new_shared(backing: Arc<Mutex<Vec<u8>>>, base: u32) -> Self {
        Self::new_fields(backing, base, None, MMU_FMT_S3)
    }

    /// Proper-model constructor with an explicit chip MMU format (e.g.
    /// [`MMU_FMT_C3`]). Use for chips whose entry layout isn't the S3 default.
    pub fn new_mmu_fmt(
        backing: Arc<Mutex<Vec<u8>>>,
        base: u32,
        mmu_table: SharedMmuTable,
        fmt: MmuFmt,
    ) -> Self {
        Self::new_fields(backing, base, Some(mmu_table), fmt)
    }

    /// Proper-model constructor: translate reads through the shared hardware
    /// MMU table the firmware programs (at `DR_REG_MMU_TABLE`), over a flash
    /// backing shared with the SPI-flash controller. This is the faithful XIP
    /// path used when booting the real ROM.
    pub fn new_mmu(backing: Arc<Mutex<Vec<u8>>>, base: u32, mmu_table: SharedMmuTable) -> Self {
        Self::new_fields(backing, base, Some(mmu_table), MMU_FMT_S3)
    }

    /// Translate through the MMU slice that starts at entry `entry_base`
    /// (ESP32-S2: DROM0 = 0x80, IRAM0 cache = 0). The entry for `vaddr` is
    /// then `entry_base + ((vaddr & fmt.vaddr_mask) >> 16)`.
    pub fn with_entry_base(mut self, entry_base: u32) -> Self {
        self.entry_base = Some(entry_base);
        self
    }

    /// Map virtual page `virt` (0..=63) to physical page `phys` in the
    /// backing buffer.
    pub fn map_page(&mut self, virt: u8, phys: u16) {
        assert!(
            (virt as usize) < PAGE_TABLE_ENTRIES,
            "virt page out of range"
        );
        self.page_table[virt as usize] = Some(phys);
    }

    /// Identity-map all pages (virt page N → phys page N).  Useful for tests
    /// and fast-boot fallback when the firmware's expected segment layout
    /// matches a 1:1 mapping.
    pub fn map_identity(&mut self) {
        for i in 0..PAGE_TABLE_ENTRIES {
            self.page_table[i] = Some(i as u16);
        }
    }

    /// Returns the number of currently-mapped pages.
    pub fn pages_mapped(&self) -> usize {
        self.page_table.iter().filter(|p| p.is_some()).count()
    }

    fn translate(&self, offset: u64) -> Option<(XipTarget, u64)> {
        // Proper-model path: translate through the real hardware MMU table.
        if let Some(mmu) = &self.mmu_table {
            let vaddr = self.base.wrapping_add(offset as u32);
            // entry_id matches silicon `mmu_ll_get_entry_id`:
            //   C3/classic: (vaddr >> 16) & 0x7F  (IROM 0x4200_xxxx and DROM
            //     0x3C00_xxxx share the same 128-entry table — NOT
            //     (vaddr & 0x7F_FFFF) >> 16, which wrongly yields entry 32 for
            //     IROM and breaks cache2phys / OTA partition lookup).
            //   S3: (vaddr & vaddr_mask) >> 16 with a 32 MiB mask.
            // entry_id:
            //   S3: (vaddr & 32MiB_mask) >> 16
            //   C6: (vaddr & 16MiB_mask) >> 16 — IROM==DROM @ 0x4200_0000
            //   C3/classic: (vaddr >> 16) & 0x7F (NOT vaddr_mask — IROM/DROM
            //     share the table; masking 0x4200_0000 would yield entry 32)
            let entry_id = if let Some(slice) = self.entry_base {
                slice + ((vaddr & self.fmt.vaddr_mask) >> 16)
            } else if self.fmt.vaddr_mask == MMU_FMT_S3.vaddr_mask
                || self.fmt.vaddr_mask == MMU_FMT_C6.vaddr_mask
            {
                (vaddr & self.fmt.vaddr_mask) >> 16
            } else {
                (vaddr >> 16) & 0x7F
            };
            let in_page = (vaddr & (PAGE_SIZE - 1)) as u64;
            let gen = mmu.generation.load(Ordering::Acquire);
            // Hot path: same MMU generation + same page → reuse phys_page with
            // no mutex. Generation bumps on every MMU register write, so a
            // remap cannot leave a stale phys_page in the cache.
            if self.xlat_gen.load(Ordering::Relaxed) == gen
                && self.xlat_entry_id.load(Ordering::Relaxed) == entry_id
            {
                let phys_page = self.xlat_phys_page.load(Ordering::Relaxed) as u64;
                let target = if self.xlat_is_psram.load(Ordering::Relaxed) == 1 {
                    XipTarget::Psram
                } else {
                    XipTarget::Flash
                };
                // Re-check generation so a concurrent MMU write cannot leave us
                // with a stale phys_page under a recycled entry_id.
                if mmu.generation.load(Ordering::Acquire) == gen {
                    return Some((target, phys_page * PAGE_SIZE as u64 + in_page));
                }
            }
            let table = mmu.entries.lock().unwrap();
            let entry = *table.get(entry_id as usize)?;
            let invalid = if self.fmt.valid_bit != 0 {
                entry & self.fmt.valid_bit == 0
            } else {
                entry & self.fmt.invalid_bit != 0
            };
            if invalid {
                return None; // unmapped MMU entry
            }
            let phys_page = entry & self.fmt.valid_val_mask;
            // Same table, two chips: the SPIRAM bit picks which one.
            let target = if self.fmt.spiram_bit != 0 && entry & self.fmt.spiram_bit != 0 {
                XipTarget::Psram
            } else {
                XipTarget::Flash
            };
            // Publish cache for subsequent fetches in this page.
            self.xlat_phys_page.store(phys_page, Ordering::Relaxed);
            self.xlat_is_psram.store(
                if target == XipTarget::Psram { 1 } else { 0 },
                Ordering::Relaxed,
            );
            self.xlat_entry_id.store(entry_id, Ordering::Relaxed);
            self.xlat_gen.store(gen, Ordering::Release);
            return Some((target, phys_page as u64 * PAGE_SIZE as u64 + in_page));
        }
        // Fast-boot static mapping.
        let virt_page = (offset / PAGE_SIZE as u64) as usize;
        let in_page = offset % PAGE_SIZE as u64;
        if virt_page >= PAGE_TABLE_ENTRIES {
            return None;
        }
        let phys_page = self.page_table[virt_page]?;
        // Fast-boot's static table only ever maps flash.
        Some((
            XipTarget::Flash,
            phys_page as u64 * PAGE_SIZE as u64 + in_page,
        ))
    }

    /// Ensure some way holds `phys_page`, filling from `backing` on miss, and
    /// return the way to read from.
    fn ensure_page_mirror(&self, phys_page: u32) -> usize {
        if let Some(way) = self.page_mirror.lookup(phys_page) {
            return way;
        }
        let backing = self.backing.lock().unwrap();
        // Re-check under the lock in case of nested fills (should not happen).
        if let Some(way) = self.page_mirror.lookup(phys_page) {
            return way;
        }
        let start = (phys_page as usize).saturating_mul(PAGE_BYTES);
        let end = (start + PAGE_BYTES).min(backing.len());
        let slice = if start < backing.len() {
            &backing[start..end]
        } else {
            &[][..]
        };
        self.page_mirror.fill(phys_page, slice)
    }

    /// Read consecutive bytes starting at window `offset` into `out`.
    /// One MMU translate (often cached) + lock-free page-mirror hit for the
    /// in-page instruction-fetch case. Mirror miss takes the backing mutex once
    /// per physical page (64 KiB of guest code).
    fn read_bytes(&self, offset: u64, out: &mut [u8]) {
        if out.is_empty() {
            return;
        }
        let in_page = (offset % PAGE_SIZE as u64) as usize;
        if out.len() <= PAGE_BYTES - in_page {
            match self.translate(offset) {
                // PSRAM is writable, so it must bypass the flash page mirror.
                Some((XipTarget::Psram, phys)) => self.read_psram(phys, out),
                Some((XipTarget::Flash, phys)) => {
                    let phys_page = (phys / PAGE_SIZE as u64) as u32;
                    let way = self.ensure_page_mirror(phys_page);
                    self.page_mirror.copy_from(way, in_page, out);
                }
                None => out.fill(0),
            }
            return;
        }
        // Rare: multi-page span — translate every byte. This also applies when
        // the first page is PSRAM or unmapped: the next page can use a different
        // physical page, a different backing array, or a different validity.
        for (i, b) in out.iter_mut().enumerate() {
            match self.translate(offset + i as u64) {
                Some((XipTarget::Psram, phys)) => {
                    let mut one = [0u8; 1];
                    self.read_psram(phys, &mut one);
                    *b = one[0];
                }
                Some((XipTarget::Flash, phys)) => {
                    let phys_page = (phys / PAGE_SIZE as u64) as u32;
                    let in_p = (phys % PAGE_SIZE as u64) as usize;
                    let way = self.ensure_page_mirror(phys_page);
                    let mut one = [0u8; 1];
                    self.page_mirror.copy_from(way, in_p, &mut one);
                    *b = one[0];
                }
                None => *b = 0,
            }
        }
    }

    /// Read straight out of the external RAM array. Out-of-range reads return
    /// zero rather than flash bytes: an unpopulated PSRAM page is not a flash
    /// page, and silently substituting one for the other is how a memory bug
    /// gets mistaken for a working boot.
    fn read_psram(&self, phys: u64, out: &mut [u8]) {
        let Some(psram) = &self.psram else {
            out.fill(0);
            return;
        };
        let array = psram.lock().unwrap();
        let start = phys as usize;
        for (i, b) in out.iter_mut().enumerate() {
            *b = array.get(start + i).copied().unwrap_or(0);
        }
    }

    /// Write consecutive bytes at `offset`, taking one translation and one
    /// lock for the whole span when it stays inside a page (the common case —
    /// a u16/u32 store never straddles a 64 KiB boundary unless it is
    /// misaligned across one, which the per-byte fallback still handles).
    fn write_span(&mut self, offset: u64, bytes: &[u8]) -> SimResult<()> {
        let in_page = (offset % PAGE_SIZE as u64) as usize;
        if in_page + bytes.len() > PAGE_BYTES {
            for (i, b) in bytes.iter().enumerate() {
                self.write(offset + i as u64, *b)?;
            }
            return Ok(());
        }

        match self.translate(offset) {
            Some((XipTarget::Psram, phys)) => {
                let Some(psram) = &self.psram else {
                    return Err(SimulationError::MemoryViolation(self.base as u64 + offset));
                };
                let mut array = psram.lock().unwrap();
                let i = phys as usize;
                if i + bytes.len() <= array.len() {
                    array[i..i + bytes.len()].copy_from_slice(bytes);
                    Ok(())
                } else {
                    Err(SimulationError::MemoryViolation(self.base as u64 + offset))
                }
            }
            other => {
                let phys = other.map(|(_, p)| p).unwrap_or(offset);
                let mut b = self.backing.lock().unwrap();
                let i = phys as usize;
                if i + bytes.len() <= b.len() {
                    b[i..i + bytes.len()].copy_from_slice(bytes);
                    drop(b);
                    // Only flash pages are mirrored; a PSRAM write above never
                    // reaches here, so the mirror is not invalidated for it.
                    self.invalidate_page_mirror();
                    Ok(())
                } else {
                    Err(SimulationError::MemoryViolation(self.base as u64 + offset))
                }
            }
        }
    }

    /// Drop every mirrored page (call if a future SPI path mutates flash bytes).
    #[allow(dead_code)]
    pub fn invalidate_page_mirror(&self) {
        self.page_mirror.invalidate_all();
    }

    /// Bulk read for the CPU instruction-fetch window. Same bytes as
    /// repeated `read_u32` / `read` over the span (translate + page mirror).
    pub(crate) fn read_span(&self, offset: u64, out: &mut [u8]) {
        self.read_bytes(offset, out);
    }
}

impl Peripheral for FlashXipPeripheral {
    fn read_xip_code_byte(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }

    // Inert walk: read-only XIP window translating through the shared MMU table on access; tick() is the trait-default no-op.
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    /// Code/rodata XIP has no side effects; ignore for host poll-coalesce.
    fn mmio_access_class(&self, _offset: u64) -> crate::MmioAccessClass {
        crate::MmioAccessClass::SideEffectFree
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let mut b = [0u8; 1];
        self.read_bytes(offset, &mut b);
        let r = b[0];
        if offset < 0x40 && std::env::var("LABWIRED_XIP_DEBUG").is_ok() {
            eprintln!(
                "xip: base=0x{:08x} off=0x{offset:x} -> phys={:?} = 0x{r:02x}",
                self.base,
                self.translate(offset)
            );
        }
        Ok(r)
    }

    fn read_u16(&self, offset: u64) -> SimResult<u16> {
        let mut b = [0u8; 2];
        self.read_bytes(offset, &mut b);
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        // Instruction fetch hot path: one translate (often cached) + one
        // backing lock for 4 bytes, instead of 4× (translate+lock) from the
        // default byte-splitting Peripheral::read_u32.
        let mut b = [0u8; 4];
        self.read_bytes(offset, &mut b);
        Ok(u32::from_le_bytes(b))
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        // XIP is read-only on silicon after load, but LabWired's ELF loader
        // writes flash/DROM segments through the bus before the guest runs.
        // Honour writes into the shared flash backing at the translated
        // physical address (identity fallback when the page is still
        // unmapped so seeds can land before MMU init).
        // A PSRAM page is genuinely writable memory on silicon — this is the
        // path every `heap_caps_malloc(MALLOC_CAP_SPIRAM)` store takes.
        if let Some((XipTarget::Psram, phys)) = self.translate(offset) {
            let Some(psram) = &self.psram else {
                return Err(SimulationError::MemoryViolation(self.base as u64 + offset));
            };
            let mut array = psram.lock().unwrap();
            let i = phys as usize;
            return if i < array.len() {
                array[i] = value;
                Ok(())
            } else {
                Err(SimulationError::MemoryViolation(self.base as u64 + offset))
            };
        }
        let phys = self.translate(offset).map(|(_, p)| p).unwrap_or(offset);
        let mut b = self.backing.lock().unwrap();
        let i = phys as usize;
        if i < b.len() {
            b[i] = value;
            self.invalidate_page_mirror();
            Ok(())
        } else {
            Err(SimulationError::MemoryViolation(self.base as u64 + offset))
        }
    }

    /// Bulk writes. Doom's renderer and zone heap live in PSRAM, so a
    /// framebuffer blit is millions of stores through this path — and the
    /// default `Peripheral::write_u32` splits every one into four calls, each
    /// paying a translate plus a mutex acquire. Translating once and locking
    /// once per access is a 4x cut on the hottest path a PSRAM firmware has.
    fn write_u16(&mut self, offset: u64, value: u16) -> SimResult<()> {
        self.write_span(offset, &value.to_le_bytes())
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.write_span(offset, &value.to_le_bytes())
    }

    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

/// The flash-cache MMU table register block at `DR_REG_MMU_TABLE`
/// (`0x600C_5000`). The boot ROM and 2nd-stage bootloader program the
/// virtual→physical flash page mappings by writing 32-bit entries here; the
/// XIP windows translate through the same shared table. 512 word entries.
#[derive(Debug)]
pub struct Esp32s3MmuTable {
    table: SharedMmuTable,
}

impl Esp32s3MmuTable {
    pub fn new(table: SharedMmuTable) -> Self {
        Self { table }
    }

    fn entry_index(&self, offset: u64) -> Option<usize> {
        let idx = (offset / 4) as usize;
        let n = self.table.entries.lock().unwrap().len();
        (idx < n).then_some(idx)
    }
}

impl Peripheral for Esp32s3MmuTable {
    // Inert walk: MMU page-table register file (entries stored at the write); tick() is the trait-default no-op.
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        let word = match self.entry_index(offset & !3) {
            Some(i) => self.table.entries.lock().unwrap()[i],
            None => 0,
        };
        Ok(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if let Some(i) = self.entry_index(offset & !3) {
            let mut t = self.table.entries.lock().unwrap();
            let byte_off = (offset & 3) * 8;
            t[i] = (t[i] & !(0xFFu32 << byte_off)) | ((value as u32) << byte_off);
            // Drop the lock before bumping gen so XIP windows never observe a
            // half-updated entry with a new generation (or vice versa).
            drop(t);
            self.table.generation.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(match self.entry_index(offset & !3) {
            Some(i) => self.table.entries.lock().unwrap()[i],
            None => 0,
        })
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        if let Some(i) = self.entry_index(offset & !3) {
            if std::env::var("LABWIRED_XIP_DEBUG").is_ok() {
                eprintln!("mmu: entry[{i}] <- 0x{value:08x}");
            }
            self.table.entries.lock().unwrap()[i] = value;
            self.table.generation.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Capture the live MMU page table. This is boot-critical state on the
    /// rom-boot resume path: the 2nd-stage bootloader programs the
    /// virtual->flash page mapping here, and the XIP windows (0x4200_0000 /
    /// 0x3C00_0000) translate through the same shared table. Without it a
    /// resume would fetch from unmapped flash and decode garbage. The
    /// registered `mmu_table` peripheral owns the `Arc`, so restoring it here
    /// also fixes every FlashXip window that shares it.
    fn runtime_snapshot(&self) -> Vec<u8> {
        let table = self.table.entries.lock().unwrap();
        let mut out = Vec::with_capacity(table.len() * 4);
        for &word in table.iter() {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out
    }

    fn restore_runtime_snapshot(&mut self, bytes: &[u8]) -> SimResult<()> {
        if bytes.len() % 4 != 0 {
            return Err(SimulationError::NotImplemented(format!(
                "Esp32s3MmuTable snapshot must be a whole number of u32 words, got {} bytes",
                bytes.len()
            )));
        }
        let mut table = self.table.entries.lock().unwrap();
        let n = bytes.len() / 4;
        if n != table.len() {
            return Err(SimulationError::NotImplemented(format!(
                "Esp32s3MmuTable snapshot has {n} entries, table has {}",
                table.len()
            )));
        }
        for (i, chunk) in bytes.chunks_exact(4).enumerate() {
            table[i] = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        drop(table);
        // Invalidate every XIP window's page-translation cache.
        self.table.generation.fetch_add(1, Ordering::Release);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// ESP32-S2: each bus owns a slice of one 384-entry table. DROM0
    /// (0x3F00_0000) starts at entry 0x80 and IRAM0's cache part
    /// (0x4008_0000) at entry 0 + page 8 (`mmu_ll_get_entry_id`); a flash
    /// entry carries SOC_MMU_ACCESS_FLASH (BIT 15).
    #[test]
    fn esp32s2_windows_translate_through_their_own_slice() {
        let backing = Arc::new(Mutex::new(vec![0u8; 0x40000]));
        backing.lock().unwrap()[0x10000] = 0xD5;
        backing.lock().unwrap()[0x20004] = 0x1A;
        let mmu = new_mmu_table_s2();
        {
            let mut e = mmu.entries.lock().unwrap();
            e[0x80] = 1 | (1 << 15); // DROM0 page 0 -> flash 0x10000
            e[8] = 2 | (1 << 15); // IRAM0 cache page 8 -> flash 0x20000
        }
        let drom =
            FlashXipPeripheral::new_mmu_fmt(backing.clone(), 0x3F00_0000, mmu.clone(), MMU_FMT_S2)
                .with_entry_base(0x80);
        let irom = FlashXipPeripheral::new_mmu_fmt(backing, 0x4008_0000, mmu.clone(), MMU_FMT_S2)
            .with_entry_base(0);
        assert_eq!(drom.read(0).unwrap(), 0xD5);
        assert_eq!(irom.read(4).unwrap(), 0x1A);
        // An invalid entry (BIT 14, the reset state) maps nothing.
        mmu.entries.lock().unwrap()[0x80] = 1 << 14;
        mmu.generation.fetch_add(1, Ordering::Release);
        assert_ne!(drom.read(0).ok(), Some(0xD5));
    }

    use super::*;

    #[test]
    fn unmapped_pages_read_as_zero() {
        let backing = Arc::new(Mutex::new(vec![0xAAu8; 64 * 1024]));
        let p = FlashXipPeripheral::new_shared(backing, 0x4200_0000);
        // No pages mapped: read returns 0 even though backing has 0xAA.
        assert_eq!(p.read(0).unwrap(), 0);
    }

    #[test]
    fn mapped_page_reads_through_to_backing() {
        let mut backing = vec![0u8; PAGE_SIZE as usize];
        backing[0] = 0xCA;
        backing[1] = 0xFE;
        let backing = Arc::new(Mutex::new(backing));
        let mut p = FlashXipPeripheral::new_shared(backing, 0x4200_0000);
        p.map_page(0, 0);
        assert_eq!(p.read(0).unwrap(), 0xCA);
        assert_eq!(p.read(1).unwrap(), 0xFE);
    }

    #[test]
    fn writes_seed_backing_for_elf_loader() {
        // Silicon XIP is read-only after boot, but LabWired's ELF loader
        // writes DROM/IROM segments through the bus before the guest runs.
        // Writes must land in the shared flash backing (identity when the
        // page is still unmapped) so firmware bytes are visible to fetch.
        let backing = Arc::new(Mutex::new(vec![0u8; 64 * 1024]));
        let mut p = FlashXipPeripheral::new_shared(backing.clone(), 0x4200_0000);
        p.map_identity();
        p.write(0, 0xAA).unwrap();
        assert_eq!(backing.lock().unwrap()[0], 0xAA);
        // Out-of-range physical offsets still fault.
        let err = p.write(64 * 1024, 0xBB).unwrap_err();
        match err {
            SimulationError::MemoryViolation(_) => {}
            other => panic!("expected MemoryViolation, got {other:?}"),
        }
    }

    #[test]
    fn cross_page_remap_works() {
        let mut backing = vec![0u8; PAGE_SIZE as usize * 2];
        backing[PAGE_SIZE as usize] = 0xAB; // first byte of physical page 1
        let backing = Arc::new(Mutex::new(backing));
        let mut p = FlashXipPeripheral::new_shared(backing, 0x4200_0000);
        // Map virtual page 0 → physical page 1.
        p.map_page(0, 1);
        assert_eq!(p.read(0).unwrap(), 0xAB);
    }

    /// Bulk reads must translate each virtual page, even when the first
    /// page is PSRAM or unmapped. Adjacent virtual pages need not be adjacent
    /// in physical memory or even use the same backing array.
    #[test]
    fn cross_page_reads_match_byte_reads_for_each_backing() {
        let page = PAGE_BYTES;
        let flash = Arc::new(Mutex::new(vec![0xF1; page * 3]));
        let psram = Arc::new(Mutex::new(vec![0xA2; page * 3]));
        psram.lock().unwrap()[page * 2..].fill(0xB3);
        let ram_bit = MMU_FMT_S3.spiram_bit;
        let invalid = MMU_FMT_S3.invalid_bit;
        for (label, first, second) in [
            ("PSRAM to nonadjacent PSRAM", ram_bit, ram_bit | 2),
            ("PSRAM to flash", ram_bit, 2),
            ("PSRAM to unmapped", ram_bit, invalid),
            ("unmapped to flash", invalid, 2),
            ("flash to PSRAM", 0, ram_bit | 2),
        ] {
            let mmu = new_mmu_table();
            {
                let mut entries = mmu.entries.lock().unwrap();
                entries[0] = first;
                entries[1] = second;
            }
            let mut p = FlashXipPeripheral::new_mmu(flash.clone(), 0x3C00_0000, mmu);
            p.attach_psram(psram.clone());
            let offset = PAGE_SIZE as u64 - 2;
            let expected: [u8; 4] = std::array::from_fn(|i| p.read(offset + i as u64).unwrap());
            let mut span = [0; 4];
            p.read_span(offset, &mut span);
            assert_eq!(span, expected, "{label}: bulk span");
            assert_eq!(
                p.read_u32(offset).unwrap(),
                u32::from_le_bytes(expected),
                "{label}: u32"
            );
            assert_eq!(
                p.read_u16(offset + 1).unwrap(),
                u16::from_le_bytes([expected[1], expected[2]]),
                "{label}: u16"
            );
        }
    }

    #[test]
    fn mmu_translation_reads_mapped_flash_page() {
        // 16 MiB flash backing; put a marker at physical page 128 (0x80_0000).
        let mut flash = vec![0u8; 16 * 1024 * 1024];
        let phys = 128usize * PAGE_SIZE as usize;
        flash[phys] = 0xDE;
        flash[phys + 1] = 0xAD;
        let backing = Arc::new(Mutex::new(flash));
        let mmu = new_mmu_table();
        // Map D-bus virtual 0x3C80_0000 (entry 128) → physical page 128 (valid).
        let entry_id = ((0x3C80_0000u32 & MMU_FMT_S3.vaddr_mask) >> 16) as usize;
        assert_eq!(entry_id, 128);
        mmu.entries.lock().unwrap()[entry_id] = 128 & MMU_FMT_S3.valid_val_mask; // VALID (bit14=0)
        mmu.generation.fetch_add(1, Ordering::Release);
        let d = FlashXipPeripheral::new_mmu(backing, 0x3C00_0000, mmu);
        // Read at the window offset for vaddr 0x3C80_0000.
        assert_eq!(d.read(0x80_0000).unwrap(), 0xDE);
        assert_eq!(d.read(0x80_0001).unwrap(), 0xAD);
        // Word fetch (instruction path) must match byte path.
        assert_eq!(d.read_u32(0x80_0000).unwrap() & 0xFFFF, 0xADDE);
    }

    /// H1 diagnosis for the ESP32-S3 Doom lab: does the IWAD mmap window
    /// itself return flash bytes?
    ///
    /// Sourced from the shipped flash image
    /// `packages/playground/public/wasm/demo-esp32s3-doom-lab-flash.bin`
    /// (8,455,860 B, FNV-1a-64 0xeb9f_1b30_4ac0_8435): its partition table at
    /// 0x8000 places a `wad` data partition (type 1, subtype 0x40) at flash
    /// 0x41_0000, and the IWAD header there reads numlumps=1264,
    /// infotableofs=0x3f_b7b4, i.e. 4,196,020 bytes. ESP-IDF maps that as
    /// `div_ceil(4_196_020, 64 KiB)` = 65 D-cache pages at vaddr 0x3C88_0000,
    /// which on the S3 format is MMU entries 0x88..=0xC8.
    ///
    /// Markers are planted at the first and the LAST word of the WAD, so the
    /// last page has to translate too — a window that is short by one page
    /// fails here rather than silently returning 0.
    #[test]
    fn doom_wad_mmap_window_returns_planted_bytes() {
        const FLASH_SIZE: usize = 16 * 1024 * 1024;
        const WAD_FLASH_OFF: usize = 0x41_0000;
        const WAD_BYTES: usize = 4_196_020;
        const WINDOW_OFF: u64 = 0x0088_0000; // vaddr 0x3C88_0000 - base 0x3C00_0000
        const ENTRY0: usize = (WINDOW_OFF >> 16) as usize; // 0x88 == 136
        const PHYS0: u32 = (WAD_FLASH_OFF >> 16) as u32; // 0x41

        let wad_pages = WAD_BYTES.div_ceil(PAGE_SIZE as usize);
        assert_eq!(
            wad_pages, 65,
            "4,196,020 B of IWAD is 65 64-KiB pages, not 64 and not 66"
        );

        let mut flash = vec![0xFFu8; FLASH_SIZE];
        flash[WAD_FLASH_OFF..WAD_FLASH_OFF + 4].copy_from_slice(b"IWAD");
        let last = WAD_FLASH_OFF + WAD_BYTES - 4;
        flash[last..last + 4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);

        let backing = Arc::new(Mutex::new(flash));
        let mmu = new_mmu_table();
        {
            let mut entries = mmu.entries.lock().unwrap();
            for i in 0..wad_pages {
                let entry_id = ENTRY0 + i;
                assert!(entry_id < SOC_MMU_ENTRY_NUM);
                // VALID on the S3 format is bit 14 CLEAR.
                entries[entry_id] = (PHYS0 + i as u32) & MMU_FMT_S3.valid_val_mask;
            }
        }
        mmu.generation.fetch_add(1, Ordering::Release);

        let d = FlashXipPeripheral::new_mmu(backing, 0x3C00_0000, mmu);

        // WAD header: byte path and word (instruction/XIP) path must agree.
        assert_eq!(d.read(WINDOW_OFF).unwrap(), b'I');
        assert_eq!(d.read(WINDOW_OFF + 1).unwrap(), b'W');
        assert_eq!(d.read(WINDOW_OFF + 2).unwrap(), b'A');
        assert_eq!(d.read(WINDOW_OFF + 3).unwrap(), b'D');
        assert_eq!(
            d.read_u32(WINDOW_OFF).unwrap(),
            u32::from_le_bytes(*b"IWAD")
        );

        // Last word of the WAD — page 64 of 65 (entry 0xC8).
        let last_off = WINDOW_OFF + WAD_BYTES as u64 - 4;
        assert_eq!(last_off >> 16, (ENTRY0 + wad_pages - 1) as u64);
        assert_eq!(d.read(last_off).unwrap(), 0xDE);
        assert_eq!(d.read(last_off + 1).unwrap(), 0xAD);
        assert_eq!(d.read(last_off + 2).unwrap(), 0xBE);
        assert_eq!(d.read(last_off + 3).unwrap(), 0xEF);
        assert_eq!(d.read_u32(last_off).unwrap(), 0xEFBE_ADDE);

        // A page one PAST the mapped window is still invalid: the window is
        // exactly 65 pages wide, it does not accidentally cover the rest of
        // the 5 MiB partition.
        let past = WINDOW_OFF + (wad_pages as u64) * u64::from(PAGE_SIZE);
        assert_eq!(d.read(past).unwrap(), 0);
    }

    #[test]
    fn mmu_invalid_entry_reads_zero() {
        let backing = Arc::new(Mutex::new(vec![0xFFu8; PAGE_SIZE as usize]));
        let mmu = new_mmu_table(); // all entries invalid
        let d = FlashXipPeripheral::new_mmu(backing, 0x3C00_0000, mmu);
        assert_eq!(d.read(0).unwrap(), 0);
    }

    #[test]
    fn mmu_table_peripheral_round_trips_entries() {
        let mmu = new_mmu_table();
        let mut p = Esp32s3MmuTable::new(mmu.clone());
        // Write entry 128 (offset 0x200) = physical page 64, valid.
        p.write_u32(128 * 4, 64).unwrap();
        assert_eq!(p.read_u32(128 * 4).unwrap(), 64);
        assert_eq!(mmu.entries.lock().unwrap()[128], 64);
    }

    /// Build a C3-shaped (128-entry) flash MMU table peripheral. The C3 table is
    /// half the S3's width, so its snapshot word count differs — the axis of the
    /// rom-boot resume regression.
    fn new_c3_mmu_table() -> SharedMmuTable {
        Arc::new(SharedMmu {
            entries: Mutex::new(vec![MMU_FMT_C3.invalid_bit; 128]),
            generation: AtomicU64::new(1),
        })
    }

    #[test]
    fn c3_mmu_table_snapshot_round_trips_128_entries() {
        // ESP32-C3's flash MMU has exactly 128 entries. A resume snapshot must
        // carry — and restore onto — that many, preserving every programmed
        // mapping. This guards the C3 rom-boot resume path, where a mismatched
        // entry count fails apply ("snapshot has N entries, table has M").
        let mmu = new_c3_mmu_table();
        let mut p = Esp32s3MmuTable::new(mmu);
        // Two live mappings the 2nd-stage bootloader would program.
        p.write_u32(0, 0x0000_0000).unwrap(); // entry 0 → phys page 0, valid
        p.write_u32(64 * 4, 0x0000_002A).unwrap(); // entry 64 → phys page 42

        let blob = p.runtime_snapshot();
        assert_eq!(blob.len(), 128 * 4, "C3 snapshot must be 128 u32 words");

        // A freshly-built C3 table (as a resume constructs) restores cleanly and
        // the entry count is preserved.
        let mmu2 = new_c3_mmu_table();
        let mut p2 = Esp32s3MmuTable::new(mmu2.clone());
        p2.restore_runtime_snapshot(&blob)
            .expect("C3 128-entry snapshot must round-trip");
        assert_eq!(mmu2.entries.lock().unwrap().len(), 128);
        assert_eq!(p2.read_u32(0).unwrap(), 0x0000_0000);
        assert_eq!(p2.read_u32(64 * 4).unwrap(), 0x0000_002A);
    }

    #[test]
    fn s3_mmu_table_snapshot_round_trips_512_entries() {
        // The S3 direction: 512 entries, preserved across snapshot/restore. Guards
        // against a fix that "corrects" C3 by breaking the S3 width.
        let mmu = new_mmu_table(); // 512-entry S3 table
        let mut p = Esp32s3MmuTable::new(mmu);
        p.write_u32(500 * 4, 0x0000_0100).unwrap();

        let blob = p.runtime_snapshot();
        assert_eq!(blob.len(), 512 * 4, "S3 snapshot must be 512 u32 words");

        let mmu2 = new_mmu_table();
        let mut p2 = Esp32s3MmuTable::new(mmu2.clone());
        p2.restore_runtime_snapshot(&blob)
            .expect("S3 512-entry snapshot must round-trip");
        assert_eq!(mmu2.entries.lock().unwrap().len(), 512);
        assert_eq!(p2.read_u32(500 * 4).unwrap(), 0x0000_0100);
    }

    #[test]
    fn mmu_table_snapshot_size_mismatch_is_rejected_clearly() {
        // A 512-entry (S3) snapshot must NOT silently apply onto a 128-entry (C3)
        // table: the size guard rejects it with a clear message so a caller can
        // treat it as snapshot-invalid and cold-boot. This is exactly the failure
        // the C3 rom-boot double-`mmu_table` regression surfaced.
        let s3_blob = Esp32s3MmuTable::new(new_mmu_table()).runtime_snapshot();
        let mut c3_table = Esp32s3MmuTable::new(new_c3_mmu_table());
        match c3_table.restore_runtime_snapshot(&s3_blob).unwrap_err() {
            SimulationError::NotImplemented(msg) => {
                assert!(
                    msg.contains("512 entries"),
                    "clear size-mismatch error: {msg}"
                );
                assert!(
                    msg.contains("table has 128"),
                    "clear size-mismatch error: {msg}"
                );
            }
            other => panic!("expected NotImplemented size-mismatch, got {other:?}"),
        }
    }

    #[test]
    fn shared_backing_visible_to_both_aliases() {
        let mut buf = vec![0u8; PAGE_SIZE as usize];
        buf[0] = 0x42;
        let backing = Arc::new(Mutex::new(buf));
        let mut p_icache = FlashXipPeripheral::new_shared(backing.clone(), 0x4200_0000);
        let mut p_dcache = FlashXipPeripheral::new_shared(backing.clone(), 0x3C00_0000);
        p_icache.map_identity();
        p_dcache.map_identity();
        assert_eq!(p_icache.read(0).unwrap(), 0x42);
        assert_eq!(p_dcache.read(0).unwrap(), 0x42);
    }
}
