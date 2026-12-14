// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! ATmega328P external interrupts (INT0/INT1) and pin-change interrupts
//! (PCINT0..2), plus the `SLEEP` instruction they wake the core from.
//! The ATmega328PB adds PCINT3 on port E (PE0..PE3, DS40001906C section
//! 17.4.11-13): `PCMSK3` at 0x73, `PCICR.PCIE3`, and Table 15-1 Vector No. 28
//! (byte 0x6C, this core's pending bit 28). avr-libc numbers the same vector
//! from 0 as `PCINT3_vect` 27.
//!
//! ATmega644P (DS40002071A §§9–11) and 1284P (8059D §§10–12): the four PCINT groups are A, B, C, D.
//! INT0/1 use PD2/3 and INT2 uses PB2. All three detect asynchronous
//! edges, including during power-down. ICP1 moves to PD6.
//!
//! ATmega328P/PB registers (data-space addresses, datasheet section 13):
//!
//! | Register | Addr | Bits |
//! |----------|------|------|
//! | `PCIFR`  | 0x3B | PCIF3..0, cleared by writing 1 or on vector entry |
//! | `EIFR`   | 0x3C | INTF1..0, cleared by writing 1 or on vector entry |
//! | `EIMSK`  | 0x3D | INT1..0 enables |
//! | `SMCR`   | 0x53 | SM2..0, SE |
//! | `PCICR`  | 0x68 | PCIE3..0 enables (PCIE3 is 328PB only) |
//! | `EICRA`  | 0x69 | ISC11:10 (INT1), ISC01:00 (INT0) |
//! | `PCMSK0..2` | 0x6B..0x6D | per-pin PCINT enables (port B, C, D) |
//! | `PCMSK3` | 0x73 | per-pin PCINT enables (port E, 328PB only) |
//!
//! The pads are sampled at every instruction boundary while anything is
//! configured to look at them, as `PINx` reads them: the level the bus-side
//! port model holds for an input (a `board_io` button, a `gpio_net` delivery,
//! anything that calls `set_gpio_input`) and the core's own `PORTx` latch for
//! an output, so a pad the firmware drives raises its own interrupt as on
//! silicon. An edge raised from outside between two `advance` calls is seen
//! at the first boundary after it, and its vector is entered there.
//!
//! Semantics kept from the datasheet:
//! - a flag is set on a matching edge whether or not its interrupt is enabled,
//!   and an enabled interrupt with a flag already set fires at once;
//! - writing 1 to a flag clears it; entering the vector clears it too;
//! - INT0/INT1 in low-level mode set no flag (INTFn reads 0) and request the
//!   interrupt for as long as the pad is low and the interrupt is enabled;
//! - INT0/INT1 edge detection needs the I/O clock, so while the core sleeps in
//!   power-down, power-save or (extended) standby only a low level wakes it
//!   through INT0/INT1; pin-change interrupts are asynchronous and always do.
//!
//! Port B is also watched for Timer1's input capture pin ICP1 (PB0) while
//! `timer1.rs` asks for it; the edge goes to `timer1_icp_edge`. Its edge
//! detector runs on clk_I/O, so it sees nothing in the deeper sleep modes.

use super::{Avr, AvrModel, AVR_IO_MIRROR_BASE, AVR_PINA, AVR_PINB, AVR_PINC, AVR_PIND, AVR_PINE};
use crate::Bus;

// Pending-bit numbers follow this core's convention (`VEC_TIMER0_OVF`,
// `VEC_USART_RX`): the datasheet's 1-based "Vector No." with RESET = 1, so the
// handler is at byte `(vec - 1) * 4`. avr-libc numbers the same vectors from
// 0: `INT0_vect` is `__vector_1`.

/// `INT0_vect` (`__vector_1`, byte 0x004).
pub const VEC_INT0: u32 = 2;
/// `INT1_vect` (`__vector_2`, byte 0x008).
pub const VEC_INT1: u32 = 3;
/// Same internal pending bit as the mega's INT2, separate from PCINT0.
pub(super) const VEC_INT2: u32 = super::mega_ext_int::NATIVE_BASE + 4;
/// `PCINT0_vect` (`__vector_3`, byte 0x00C): port B.
pub const VEC_PCINT0: u32 = 4;
/// `PCINT1_vect` (`__vector_4`, byte 0x010): port C.
pub const VEC_PCINT1: u32 = 5;
/// `PCINT2_vect` (`__vector_5`, byte 0x014): port D.
pub const VEC_PCINT2: u32 = 6;
/// `PCINT3_vect` (`__vector_27` in avr-libc numbering, byte 0x06C):
/// port E on the 328PB. Remapped to slot 8 (port D) on the 644P/1284P.
pub const VEC_PCINT3: u32 = 28;

pub(super) const ADDR_PCIFR: u16 = 0x3B;
pub(super) const ADDR_EIFR: u16 = 0x3C;
pub(super) const ADDR_EIMSK: u16 = 0x3D;
pub(super) const ADDR_SMCR: u16 = 0x53;
pub(super) const ADDR_PCICR: u16 = 0x68;
pub(super) const ADDR_EICRA: u16 = 0x69;
pub(super) const ADDR_PCMSK0: u16 = 0x6B;
pub(super) const ADDR_PCMSK2: u16 = 0x6D;
/// `PCMSK3`: port E on the 328PB, port D on the 644P/1284P.
pub(super) const ADDR_PCMSK3: u16 = 0x73;

/// PCINT group order, plus the (group, mask, pending bit) of each INTn.
const GROUPS_328: [u16; 4] = [AVR_PINB, AVR_PINC, AVR_PIND, AVR_PINE];
const GROUPS_X4: [u16; 4] = [AVR_PINA, AVR_PINB, AVR_PINC, AVR_PIND];
const INT_328: [(usize, u8, u32); 2] = [(2, 1 << 2, VEC_INT0), (2, 1 << 3, VEC_INT1)];
const INT_X4: [(usize, u8, u32); 3] = [
    (3, 1 << 2, VEC_INT0),
    (3, 1 << 3, VEC_INT1),
    (1, 1 << 2, VEC_INT2),
];
const GROUP3: usize = 3;
/// `pending_irq` bits this module owns on every part: `VEC_INT0..=VEC_PCINT2`.
const EXT_PENDING_BASE: u64 = 0b111_1100;
/// `SMCR.SE`.
const SMCR_SE: u8 = 1 << 0;

impl Avr {
    #[inline]
    pub(super) fn has_pcint3(&self) -> bool {
        self.model == AvrModel::Atmega328pb || self.model.has_x4_interrupts()
    }

    fn int_pads(&self) -> &'static [(usize, u8, u32)] {
        if self.model.has_x4_interrupts() {
            &INT_X4
        } else {
            &INT_328
        }
    }

    fn icp1_pad(&self) -> (usize, u8) {
        if self.model.has_x4_interrupts() {
            (3, 1 << 6)
        } else {
            (0, 1)
        }
    }

    /// Bit 28 also serves USB_COM on the 32U4. Only claim it on parts
    /// that implement PCINT3.
    #[inline]
    fn ext_pending_mask(&self) -> u64 {
        match self.model {
            AvrModel::Atmega644p | AvrModel::Atmega1284p => {
                EXT_PENDING_BASE | (1 << VEC_PCINT3) | (1 << VEC_INT2)
            }
            AvrModel::Atmega328pb => EXT_PENDING_BASE | (1 << VEC_PCINT3),
            _ => EXT_PENDING_BASE,
        }
    }

    #[inline]
    fn ext_group_count(&self) -> usize {
        if self.has_pcint3() {
            4
        } else {
            3
        }
    }

    /// The pads of a PCINT group as `PINx` reads them.
    pub(super) fn pad_levels(&self, group: usize, bus: &dyn Bus) -> u8 {
        let pin = if self.model.has_x4_interrupts() {
            GROUPS_X4[group]
        } else {
            GROUPS_328[group]
        };
        let ddr = self.io[(pin + 1 - 0x20) as usize];
        let port = self.port_pad_value(pin + 2, self.io[(pin + 2 - 0x20) as usize]);
        // No port window on the bus: no outside world to sense, the inputs
        // read low, exactly as the core's PINx read would fail to say more.
        let external = bus
            .read_u8(AVR_IO_MIRROR_BASE + u64::from(pin))
            .unwrap_or(0);
        ((port & ddr) | (external & !ddr)) & self.model.io_mask(pin)
    }

    /// INTn sense control: 0 low level, 1 any change, 2 falling, 3 rising.
    #[inline]
    fn isc(&self, n: usize) -> u8 {
        (self.eicra >> (2 * n)) & 3
    }

    /// `SMCR.SM2..0` of the current sleep.
    #[inline]
    fn sleep_mode(&self) -> u8 {
        (self.smcr >> 1) & 7
    }

    /// On the 644P and 168 only Idle leaves clk_I/O running during sleep
    /// (DS40002071A §7 and DS40002074A §10). Other models retain their
    /// existing ADC noise reduction approximation.
    #[inline]
    pub(super) fn io_clock_running(&self) -> bool {
        !self.sleeping
            || self.sleep_mode() == 0
            || (self.sleep_mode() == 1
                && !matches!(self.model, AvrModel::Atmega644p | AvrModel::Atmega168))
    }

    /// Sample masked-in PCINT pads, INTn configured for edges (flags
    /// latch even when masked) or enabled for low level, and active ICP1.
    fn compute_ext_watch(&self) -> u8 {
        let mut watch = 0u8;
        for (group, mask) in self.pcmsk.iter().take(self.ext_group_count()).enumerate() {
            if *mask != 0 {
                watch |= 1 << group;
            }
        }
        for (n, &(group, _, _)) in self.int_pads().iter().enumerate() {
            if self.isc(n) != 0 || self.eimsk & (1 << n) != 0 {
                watch |= 1 << group;
            }
        }
        if !self.is_mega() && self.t1.capture_watched() {
            watch |= 1 << self.icp1_pad().0;
        }
        watch
    }

    /// Re-arm after a write to `EICRA`, `EIMSK`, `PCICR`, `PCMSKx`, or the
    /// Timer1 registers that turn input capture on or off. A port
    /// that starts being watched takes its present level as the reference,
    /// so configuring an interrupt never invents an edge.
    pub(super) fn ext_config_changed(&mut self, bus: &dyn Bus) {
        let watch = self.compute_ext_watch();
        let fresh = watch & !self.ext_watch;
        for group in 0..self.ext_group_count() {
            if fresh & (1 << group) != 0 {
                self.ext_last[group] = self.pad_levels(group, bus);
            }
        }
        self.ext_watch = watch;
        for n in 0..self.int_pads().len() {
            if self.isc(n) == 0 {
                // "INTFn is always cleared when INTn is configured as a level
                // interrupt."
                self.eifr &= !(1 << n);
            }
        }
        self.sync_ext_pending();
    }

    /// Sample every watched port at an instruction boundary and latch flags
    /// for the edges since the last sample.
    pub(super) fn sample_ext_pins(&mut self, bus: &dyn Bus) {
        if self.is_mega() {
            return self.mega_sample_ext_pins(bus);
        }
        for group in 0..self.ext_group_count() {
            if self.ext_watch & (1 << group) == 0 {
                continue;
            }
            let now = self.pad_levels(group, bus);
            let changed = now ^ self.ext_last[group];
            self.ext_last[group] = now;
            if changed == 0 {
                continue;
            }
            if changed & self.pcmsk[group] != 0 {
                self.pcifr |= 1 << group;
            }
            let (icp_group, icp_mask) = self.icp1_pad();
            if group == icp_group && changed & icp_mask != 0 && self.io_clock_running() {
                self.timer1_icp_edge(now & icp_mask != 0);
            }
            if self.model.has_x4_interrupts() || self.io_clock_running() {
                for (n, &(port, bit, _)) in self.int_pads().iter().enumerate() {
                    if group != port || changed & bit == 0 {
                        continue;
                    }
                    let rose = now & bit != 0;
                    let hit = match self.isc(n) {
                        1 => true,
                        2 => !rose,
                        3 => rose,
                        _ => false,
                    };
                    if hit {
                        self.eifr |= 1 << n;
                    }
                }
            }
        }
        self.sync_ext_pending();
    }

    /// `true` when a watched pad moved since the last sample (an edge the core
    /// has not looked at yet).
    pub(super) fn ext_pins_moved(&self, bus: &dyn Bus) -> bool {
        if self.is_mega() {
            return self.mega_ext_pins_moved(bus);
        }
        (0..self.ext_group_count()).any(|group| {
            self.ext_watch & (1 << group) != 0
                && self.pad_levels(group, bus) != self.ext_last[group]
        })
    }

    /// Recompute pending bits from flags, enables and low-level INTn pads.
    pub(super) fn sync_ext_pending(&mut self) {
        let mut want = 0u64;
        for (n, &(group, bit, vec)) in self.int_pads().iter().enumerate() {
            if self.eimsk & (1 << n) == 0 {
                continue;
            }
            let active = if self.isc(n) == 0 {
                self.ext_last[group] & bit == 0
            } else {
                self.eifr & (1 << n) != 0
            };
            if active {
                want |= 1u64 << vec;
            }
        }
        for group in 0..3u32 {
            if self.pcicr & self.pcifr & (1 << group) != 0 {
                want |= 1u64 << (VEC_PCINT0 + group);
            }
        }
        if self.has_pcint3() && self.pcicr & self.pcifr & (1 << GROUP3) != 0 {
            want |= 1u64 << VEC_PCINT3;
        }
        self.pending_irq = (self.pending_irq & !self.ext_pending_mask()) | want;
    }

    /// Hardware clears the flag of the vector it enters.
    #[inline]
    pub(super) fn ext_vector_entered(&mut self, vec: u32) {
        match vec {
            VEC_INT0 | VEC_INT1 => self.eifr &= !(1 << (vec - VEC_INT0)),
            VEC_INT2 if self.model.has_x4_interrupts() => self.eifr &= !(1 << 2),
            VEC_PCINT0..=VEC_PCINT2 => self.pcifr &= !(1 << (vec - VEC_PCINT0)),
            VEC_PCINT3 if self.has_pcint3() => self.pcifr &= !(1 << GROUP3),
            _ => {}
        }
    }

    /// Register read for this block, `None` for any other address.
    pub(super) fn ext_read(&self, addr: u16) -> Option<u8> {
        Some(match addr {
            ADDR_PCIFR => self.pcifr,
            ADDR_EIFR => self.eifr,
            ADDR_EIMSK => self.eimsk,
            ADDR_SMCR => self.smcr,
            ADDR_PCICR => self.pcicr,
            ADDR_EICRA => self.eicra,
            ADDR_PCMSK0..=ADDR_PCMSK2 => self.pcmsk[(addr - ADDR_PCMSK0) as usize],
            ADDR_PCMSK3 if self.has_pcint3() => self.pcmsk[GROUP3],
            _ => return None,
        })
    }

    /// Register write for this block; `false` for any other address.
    pub(super) fn ext_write(&mut self, addr: u16, value: u8, bus: &dyn Bus) -> bool {
        match addr {
            ADDR_PCIFR => {
                let group_bits = 0x07 | if self.has_pcint3() { 0x08 } else { 0 };
                self.pcifr &= !(value & group_bits);
                self.sync_ext_pending();
            }
            ADDR_EIFR => {
                self.eifr &= !value;
                self.sync_ext_pending();
            }
            ADDR_EIMSK => {
                self.eimsk = value & ((1 << self.int_pads().len()) - 1);
                self.ext_config_changed(bus);
            }
            ADDR_SMCR => self.smcr = value & 0x0F,
            ADDR_PCICR => {
                let group_bits = 0x07 | if self.has_pcint3() { 0x08 } else { 0 };
                self.pcicr = value & group_bits;
                self.ext_config_changed(bus);
            }
            ADDR_EICRA => {
                self.eicra = value & ((1 << (2 * self.int_pads().len())) - 1);
                self.ext_config_changed(bus);
            }
            ADDR_PCMSK0..=ADDR_PCMSK2 => {
                self.pcmsk[(addr - ADDR_PCMSK0) as usize] = value;
                self.ext_config_changed(bus);
            }
            ADDR_PCMSK3 if self.has_pcint3() => {
                // PE0..PE3 are the only bonded pins; PCMSK3 bits 7:4 read 0.
                self.pcmsk[GROUP3] = if self.model == AvrModel::Atmega328pb {
                    value & 0x0F
                } else {
                    value
                };
                self.ext_config_changed(bus);
            }
            _ => return false,
        }
        true
    }

    /// `SLEEP`: the core stops if `SMCR.SE` is set, otherwise it is a NOP.
    pub(super) fn exec_sleep(&mut self) {
        if self.smcr & SMCR_SE != 0 {
            self.sleeping = true;
        }
    }

    /// Clear this block on reset.
    pub(super) fn ext_reset(&mut self) {
        self.eicra = 0;
        self.eimsk = 0;
        self.eifr = 0;
        self.pcicr = 0;
        self.pcifr = 0;
        self.pcmsk = [0; 4];
        self.smcr = 0;
        self.sleeping = false;
        self.ext_last = [0; 4];
        self.ext_watch = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::avr::{TIMSK_TOIE0, VEC_TIMER0_OVF};
    use crate::{Cpu, DmaRequest, SimResult, SimulationConfig};
    use std::collections::HashMap;

    /// Data memory plus the bus-side `PINx` the outside world holds.
    struct PadBus {
        mem: HashMap<u64, u8>,
        config: SimulationConfig,
    }

    impl Bus for PadBus {
        fn read_u8(&self, addr: u64) -> SimResult<u8> {
            Ok(*self.mem.get(&addr).unwrap_or(&0))
        }
        fn write_u8(&mut self, addr: u64, value: u8) -> SimResult<()> {
            self.mem.insert(addr, value);
            Ok(())
        }
        fn tick_peripherals(&mut self) -> Vec<u32> {
            Vec::new()
        }
        fn execute_dma(&mut self, _requests: &[DmaRequest]) -> SimResult<()> {
            Ok(())
        }
        fn config(&self) -> &SimulationConfig {
            &self.config
        }
    }

    const MAIN: u32 = 0x68;
    const PB: u16 = AVR_PINB;
    const PC: u16 = AVR_PINC;
    const PD: u16 = AVR_PIND;
    const PE: u16 = AVR_PINE;

    /// Each vector slot of INT0..PCINT2 is `INC r20+k; RETI`, so a register
    /// counts the handler's entries; Timer0's is `INC r25; RETI` and the
    /// 328PB's PCINT3 is `INC r26; RETI`. Main is a `RJMP .` spin,
    /// interrupts enabled.
    fn rig() -> (Avr, PadBus) {
        rig_model(Avr::new())
    }

    /// The ATmega328PB has the 328P vectors plus PCINT3 on port E.
    fn rig_328pb() -> (Avr, PadBus) {
        rig_model(Avr::for_chip_name("ATmega328PB-AU"))
    }

    fn rig_model(mut cpu: Avr) -> (Avr, PadBus) {
        for k in 0..5u16 {
            let rd = 20 + k;
            cpu.load_words(4 + 4 * u32::from(k), &[0x9403 | (rd << 4), 0x9518]);
        }
        cpu.load_words((VEC_PCINT3 - 1) * 4, &[0x9403 | (26 << 4), 0x9518]);
        cpu.load_words((VEC_TIMER0_OVF - 1) * 4, &[0x9403 | (25 << 4), 0x9518]);
        cpu.load_words(MAIN, &[0xCFFF]);
        cpu.set_pc(MAIN);
        cpu.sreg = 0x80;
        let bus = PadBus {
            mem: HashMap::new(),
            config: SimulationConfig::default(),
        };
        (cpu, bus)
    }

    /// The outside world holds `levels` on the input pads of the port.
    fn hold(bus: &mut PadBus, pin: u16, levels: u8) {
        bus.mem.insert(AVR_IO_MIRROR_BASE + u64::from(pin), levels);
    }

    fn write(cpu: &mut Avr, bus: &mut PadBus, addr: u16, value: u8) {
        cpu.data_write(addr, value, bus).unwrap();
    }

    fn read(cpu: &Avr, bus: &PadBus, addr: u16) -> u8 {
        cpu.data_read(addr, bus).unwrap()
    }

    fn run(cpu: &mut Avr, bus: &mut PadBus, steps: usize) {
        let cfg = SimulationConfig::default();
        for _ in 0..steps {
            cpu.step(bus, &[], &cfg).unwrap();
        }
    }

    /// Handler entries of INT0, INT1, PCINT0, PCINT1, PCINT2.
    fn entries(cpu: &Avr) -> [u8; 5] {
        [cpu.r[20], cpu.r[21], cpu.r[22], cpu.r[23], cpu.r[24]]
    }

    #[test]
    fn vector_numbers_land_on_the_datasheet_addresses() {
        // Program address (words) 0x0002, 0x0004, 0x0006, 0x0008, 0x000A.
        for (vec, byte) in [
            (VEC_INT0, 0x04),
            (VEC_INT1, 0x08),
            (VEC_PCINT0, 0x0C),
            (VEC_PCINT1, 0x10),
            (VEC_PCINT2, 0x14),
            (VEC_PCINT3, 0x6C),
        ] {
            assert_eq!((vec - 1) * 4, byte);
        }
    }

    #[test]
    fn int0_sense_modes_any_falling_rising() {
        // ISC01:00 = 01 any change, 10 falling, 11 rising.
        for (isc, expect) in [(1u8, 4u8), (2, 2), (3, 2)] {
            let (mut cpu, mut bus) = rig();
            write(&mut cpu, &mut bus, ADDR_EICRA, isc);
            write(&mut cpu, &mut bus, ADDR_EIMSK, 1);
            for level in [0x04, 0x00, 0x04, 0x00] {
                hold(&mut bus, PD, level);
                run(&mut cpu, &mut bus, 8);
            }
            assert_eq!(entries(&cpu), [expect, 0, 0, 0, 0], "ISC0={isc}");
            assert_eq!(cpu.eifr, 0, "vector entry cleared INTF0");
            assert_eq!(cpu.get_pc(), MAIN, "back in main after RETI");
        }
    }

    #[test]
    fn int1_rising_edge_from_outside_enters_the_vector_at_the_next_boundary() {
        let (mut cpu, mut bus) = rig();
        write(&mut cpu, &mut bus, ADDR_EICRA, 0b11 << 2);
        write(&mut cpu, &mut bus, ADDR_EIMSK, 0b10);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [0; 5]);
        hold(&mut bus, PD, 1 << 3);
        let before = cpu.cycles;
        run(&mut cpu, &mut bus, 1);
        assert_eq!(cpu.get_pc(), 0x08, "INT1_vect entered at once");
        assert_eq!(cpu.cycles - before, 4, "vector entry takes four cycles");
        assert_eq!(cpu.eifr, 0, "INTF1 cleared on entry");
    }

    #[test]
    fn a_flag_is_set_while_masked_and_fires_when_enabled() {
        let (mut cpu, mut bus) = rig();
        write(&mut cpu, &mut bus, ADDR_EICRA, 0b10); // INT0 falling
        hold(&mut bus, PD, 0x04);
        run(&mut cpu, &mut bus, 2);
        hold(&mut bus, PD, 0x00);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(read(&cpu, &bus, ADDR_EIFR), 0x01, "INTF0 set though masked");
        assert_eq!(entries(&cpu), [0; 5]);

        write(&mut cpu, &mut bus, ADDR_EIMSK, 1);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [1, 0, 0, 0, 0], "a stale flag fires at once");
        assert_eq!(read(&cpu, &bus, ADDR_EIFR), 0);

        // Writing 1 clears the flag: enabling afterwards fires nothing.
        write(&mut cpu, &mut bus, ADDR_EIMSK, 0);
        hold(&mut bus, PD, 0x04);
        run(&mut cpu, &mut bus, 2);
        hold(&mut bus, PD, 0x00);
        run(&mut cpu, &mut bus, 2);
        assert_eq!(read(&cpu, &bus, ADDR_EIFR), 0x01);
        write(&mut cpu, &mut bus, ADDR_EIFR, 0x01);
        assert_eq!(read(&cpu, &bus, ADDR_EIFR), 0);
        write(&mut cpu, &mut bus, ADDR_EIMSK, 1);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [1, 0, 0, 0, 0]);
    }

    #[test]
    fn a_global_interrupt_disable_holds_the_flag_until_sei() {
        let (mut cpu, mut bus) = rig();
        cpu.sreg = 0;
        write(&mut cpu, &mut bus, ADDR_EICRA, 0b11);
        write(&mut cpu, &mut bus, ADDR_EIMSK, 1);
        hold(&mut bus, PD, 0x04);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [0; 5]);
        assert_eq!(cpu.eifr, 1);
        cpu.sreg = 0x80;
        run(&mut cpu, &mut bus, 1);
        assert_eq!(cpu.get_pc(), 0x04);
    }

    #[test]
    fn int1_low_level_requests_while_low_and_sets_no_flag() {
        let (mut cpu, mut bus) = rig();
        hold(&mut bus, PD, 1 << 3);
        write(&mut cpu, &mut bus, ADDR_EICRA, 0); // ISC1 = 00, low level
        write(&mut cpu, &mut bus, ADDR_EIMSK, 0b10);
        run(&mut cpu, &mut bus, 10);
        assert_eq!(entries(&cpu), [0; 5], "high: no request");
        hold(&mut bus, PD, 0);
        run(&mut cpu, &mut bus, 30);
        let held = cpu.r[21];
        assert!(held >= 5, "re-enters while the pad stays low, got {held}");
        assert_eq!(
            read(&cpu, &bus, ADDR_EIFR),
            0,
            "level mode keeps INTF1 clear"
        );
        hold(&mut bus, PD, 1 << 3);
        run(&mut cpu, &mut bus, 4);
        let settled = cpu.r[21];
        run(&mut cpu, &mut bus, 30);
        assert_eq!(cpu.r[21], settled, "released: no more requests");
    }

    #[test]
    fn pin_change_groups_mask_flag_and_clear() {
        let (mut cpu, mut bus) = rig();
        // PCINT1 (PB1) enabled; PCINT8 (PC0) flagged but its group disabled.
        write(&mut cpu, &mut bus, ADDR_PCMSK0, 1 << 1);
        write(&mut cpu, &mut bus, ADDR_PCMSK0 + 1, 1 << 0);
        write(&mut cpu, &mut bus, ADDR_PCICR, 0b001);

        hold(&mut bus, PB, 1 << 2); // PB2 is not in PCMSK0
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [0; 5]);
        assert_eq!(read(&cpu, &bus, ADDR_PCIFR), 0);

        hold(&mut bus, PB, (1 << 2) | (1 << 1));
        run(&mut cpu, &mut bus, 4);
        hold(&mut bus, PB, 1 << 2);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [0, 0, 2, 0, 0], "both directions");

        hold(&mut bus, PC, 1);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [0, 0, 2, 0, 0]);
        assert_eq!(read(&cpu, &bus, ADDR_PCIFR), 0b010, "PCIF1 set, PCIE1 off");
        write(&mut cpu, &mut bus, ADDR_PCIFR, 0b010);
        assert_eq!(read(&cpu, &bus, ADDR_PCIFR), 0, "write 1 clears");
        hold(&mut bus, PC, 0);
        run(&mut cpu, &mut bus, 2);
        write(&mut cpu, &mut bus, ADDR_PCICR, 0b011);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(
            entries(&cpu),
            [0, 0, 2, 1, 0],
            "pending flag fires on enable"
        );
    }

    /// A pad the firmware drives raises its own pin-change interrupt, as on
    /// silicon; the outside level under an output does not.
    #[test]
    fn a_driven_output_raises_its_own_pin_change() {
        let (mut cpu, mut bus) = rig();
        write(&mut cpu, &mut bus, ADDR_PCMSK2, 1 << 5);
        write(&mut cpu, &mut bus, ADDR_PCICR, 0b100);
        write(&mut cpu, &mut bus, PD + 1, 1 << 5); // DDRD5
        run(&mut cpu, &mut bus, 2);
        hold(&mut bus, PD, 1 << 5); // masked by the output driver
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [0; 5]);
        write(&mut cpu, &mut bus, PD + 2, 1 << 5); // PORTD5 high
        run(&mut cpu, &mut bus, 4);
        assert_eq!(entries(&cpu), [0, 0, 0, 0, 1]);
    }

    /// Timer1 input capture: a rising edge on ICP1 (PB0) from outside copies
    /// the running TCNT1 into ICR1 and enters `TIMER1_CAPT` at the next
    /// boundary. Arming capture on a pad that is already high invents nothing.
    #[test]
    fn icp1_edge_captures_tcnt1_and_enters_the_capture_vector() {
        use crate::cpu::avr::timer1::VEC_TIMER1_CAPT;
        let (mut cpu, mut bus) = rig();
        cpu.load_words((VEC_TIMER1_CAPT - 1) * 4, &[0x9403 | (26 << 4), 0x9518]);
        hold(&mut bus, PB, 0xFE);
        write(&mut cpu, &mut bus, 0x81, 0x41); // TCCR1B: ICES1 | clk/1
        write(&mut cpu, &mut bus, 0x6F, 0x20); // TIMSK1: ICIE1
        run(&mut cpu, &mut bus, 20);
        assert_eq!(cpu.r[26], 0, "no edge yet");
        let before = cpu.t1.tcnt;
        hold(&mut bus, PB, 0xFF);
        run(&mut cpu, &mut bus, 1);
        let icr = cpu.t1.icr;
        assert!(
            icr >= before && icr <= cpu.t1.tcnt,
            "ICR1 {icr} is TCNT1 at the edge"
        );
        run(&mut cpu, &mut bus, 4);
        assert_eq!(cpu.r[26], 1, "TIMER1_CAPT entered once");
        assert_eq!(read(&cpu, &bus, 0x36) & 0x20, 0, "ICF1 cleared on entry");
        // The falling edge does not match ICES1.
        hold(&mut bus, PB, 0xFE);
        run(&mut cpu, &mut bus, 6);
        assert_eq!(cpu.r[26], 1);
    }

    /// Driving ICP1 as an output captures as on silicon, polled through ICF1
    /// with the interrupt off.
    #[test]
    fn a_driven_icp1_captures_without_the_interrupt() {
        let (mut cpu, mut bus) = rig();
        write(&mut cpu, &mut bus, PB + 1, 0x01); // DDRB0
        write(&mut cpu, &mut bus, 0x81, 0x42); // TCCR1B: ICES1 | clk/8
        run(&mut cpu, &mut bus, 40);
        assert_eq!(read(&cpu, &bus, 0x36) & 0x20, 0);
        write(&mut cpu, &mut bus, PB + 2, 0x01); // PORTB0 high
        run(&mut cpu, &mut bus, 1);
        assert_ne!(read(&cpu, &bus, 0x36) & 0x20, 0, "ICF1 set");
        assert!(cpu.t1.icr > 0);
        // Writing 1 clears it.
        write(&mut cpu, &mut bus, 0x36, 0x20);
        assert_eq!(read(&cpu, &bus, 0x36) & 0x20, 0);
    }

    #[test]
    fn configuring_an_interrupt_on_a_high_pad_invents_no_edge() {
        let (mut cpu, mut bus) = rig();
        hold(&mut bus, PD, 0xFF);
        hold(&mut bus, PB, 0xFF);
        write(&mut cpu, &mut bus, ADDR_EICRA, 0b0101);
        write(&mut cpu, &mut bus, ADDR_EIMSK, 0b11);
        write(&mut cpu, &mut bus, ADDR_PCMSK0, 0xFF);
        write(&mut cpu, &mut bus, ADDR_PCICR, 1);
        run(&mut cpu, &mut bus, 10);
        assert_eq!(entries(&cpu), [0; 5]);
    }

    #[test]
    fn sbi_on_flag_and_pin_registers_touches_only_its_bit() {
        let (mut cpu, mut bus) = rig();
        cpu.sreg = 0;
        cpu.eifr = 0b11;
        cpu.pcifr = 0b111;
        // SBI EIFR(0x1C),1 ; SBI PCIFR(0x1B),0 ; CBI EIFR,0 ; RJMP .
        cpu.load_words(0x100, &[0x9AE1, 0x9AD8, 0x98E0, 0xCFFF]);
        cpu.set_pc(0x100);
        run(&mut cpu, &mut bus, 3);
        assert_eq!(cpu.eifr, 0b01, "only INTF1 cleared");
        assert_eq!(cpu.pcifr, 0b110, "only PCIF0 cleared");

        // PB0 and PB5 outputs, both high; SBI PINB,5 toggles PB5 alone.
        write(&mut cpu, &mut bus, PB + 1, 0x21);
        write(&mut cpu, &mut bus, PB + 2, 0x21);
        cpu.load_words(0x100, &[0x9A1D, 0xCFFF]);
        cpu.set_pc(0x100);
        run(&mut cpu, &mut bus, 1);
        // The CPU owns the latch: PB5 toggles low, PB0 stays high.
        assert_eq!(
            read(&cpu, &bus, PB + 2),
            0x01,
            "PORTB: PB5 toggled, PB0 kept"
        );
        assert_eq!(
            bus.mem[&(AVR_IO_MIRROR_BASE + u64::from(PB + 2))],
            0x01,
            "the bus-side PORTB follows the toggled latch"
        );
    }

    /// `SLEEP` with SE stops the core one idle clock per step until an enabled
    /// interrupt wakes it; the wake adds four cycles before the vector entry.
    #[test]
    fn sleep_waits_for_a_pin_change_and_wakes_into_the_vector() {
        let (mut cpu, mut bus) = rig();
        write(&mut cpu, &mut bus, ADDR_PCMSK2, 1 << 4);
        write(&mut cpu, &mut bus, ADDR_PCICR, 0b100);
        write(&mut cpu, &mut bus, ADDR_SMCR, 0b0000_0001); // idle, SE
        cpu.load_words(0x100, &[0x9588, 0xCFFF]); // SLEEP ; RJMP .
        cpu.set_pc(0x100);
        run(&mut cpu, &mut bus, 1);
        assert!(cpu.sleeping);
        let c0 = cpu.cycles;
        run(&mut cpu, &mut bus, 50);
        assert_eq!(cpu.cycles - c0, 50, "one idle clock per step");
        assert_eq!(cpu.get_pc(), 0x102, "nothing retired");
        assert_eq!(cpu.idle_fast_forward_budget(&bus), Some(u64::MAX));

        hold(&mut bus, PD, 1 << 4);
        assert_eq!(
            cpu.idle_fast_forward_budget(&bus),
            None,
            "an unsampled pad change ends the skip"
        );
        let c1 = cpu.cycles;
        run(&mut cpu, &mut bus, 1);
        assert!(!cpu.sleeping);
        assert_eq!(cpu.get_pc(), 0x14, "PCINT2_vect");
        assert_eq!(cpu.cycles - c1, 8, "4 wake-up + 4 vector-entry cycles");
        run(&mut cpu, &mut bus, 2);
        assert_eq!(cpu.get_pc(), 0x102, "resumes after SLEEP");
        assert_eq!(entries(&cpu), [0, 0, 0, 0, 1]);
    }

    #[test]
    fn sleep_without_se_or_with_interrupts_off_behaves() {
        let (mut cpu, mut bus) = rig();
        cpu.load_words(0x100, &[0x9588, 0xCFFF]);
        cpu.set_pc(0x100);
        run(&mut cpu, &mut bus, 1);
        assert!(!cpu.sleeping, "SE clear: SLEEP is a NOP");

        // I clear: an INT0 request does not wake the core.
        let (mut cpu, mut bus) = rig();
        cpu.sreg = 0;
        write(&mut cpu, &mut bus, ADDR_EICRA, 0b01);
        write(&mut cpu, &mut bus, ADDR_EIMSK, 1);
        write(&mut cpu, &mut bus, ADDR_SMCR, 1);
        cpu.load_words(0x100, &[0x9588, 0xCFFF]);
        cpu.set_pc(0x100);
        run(&mut cpu, &mut bus, 1);
        hold(&mut bus, PD, 0x04);
        run(&mut cpu, &mut bus, 10);
        assert!(cpu.sleeping);
        assert_eq!(cpu.eifr, 1, "the flag is still latched");
    }

    /// In power-down only a low level wakes the core through INT0/INT1 (edge
    /// detection needs clk_I/O); a pin change still does.
    #[test]
    fn power_down_ignores_int_edges_but_not_pin_changes() {
        let (mut cpu, mut bus) = rig();
        write(&mut cpu, &mut bus, ADDR_EICRA, 0b11);
        write(&mut cpu, &mut bus, ADDR_EIMSK, 1);
        write(&mut cpu, &mut bus, ADDR_SMCR, (0b010 << 1) | 1);
        cpu.load_words(0x100, &[0x9588, 0xCFFF]);
        cpu.set_pc(0x100);
        run(&mut cpu, &mut bus, 1);
        hold(&mut bus, PD, 0x04);
        run(&mut cpu, &mut bus, 10);
        assert!(cpu.sleeping, "rising INT0 edge does not wake power-down");

        write(&mut cpu, &mut bus, ADDR_PCMSK2, 1 << 2);
        write(&mut cpu, &mut bus, ADDR_PCICR, 0b100);
        hold(&mut bus, PD, 0);
        run(&mut cpu, &mut bus, 1);
        assert!(!cpu.sleeping);
        assert_eq!(cpu.get_pc(), 0x14);
    }

    /// The idle skip lands the Timer0 overflow on the same cycle as stepping
    /// the sleeping core one idle clock at a time.
    #[test]
    fn timer0_budget_matches_the_stepped_wake() {
        let setup = || {
            let (mut cpu, mut bus) = rig();
            cpu.tccr0b = 3; // clk/64
            cpu.timsk0 = TIMSK_TOIE0;
            cpu.tcnt0 = 200;
            cpu.t0_prescale_acc = 17;
            write(&mut cpu, &mut bus, ADDR_SMCR, 1);
            cpu.load_words(0x100, &[0x9588, 0xCFFF]);
            cpu.set_pc(0x100);
            run(&mut cpu, &mut bus, 1);
            assert!(cpu.sleeping);
            (cpu, bus)
        };
        let (mut stepped, mut sbus) = setup();
        while stepped.get_pc() != (VEC_TIMER0_OVF - 1) * 4 {
            run(&mut stepped, &mut sbus, 1);
        }
        let (mut skipped, mut kbus) = setup();
        let budget = skipped.idle_fast_forward_budget(&kbus).expect("asleep");
        skipped.fast_forward_idle_cycles(budget);
        assert_eq!(
            skipped.idle_fast_forward_budget(&kbus),
            None,
            "TOV0 pending"
        );
        run(&mut skipped, &mut kbus, 1);
        assert_eq!(skipped.get_pc(), stepped.get_pc());
        assert_eq!(skipped.cycles, stepped.cycles, "same wake cycle");
        assert_eq!(skipped.tcnt0, stepped.tcnt0);
        assert_eq!(skipped.t0_prescale_acc, stepped.t0_prescale_acc);
    }

    #[test]
    fn pind_and_pcint_see_the_pwm_waveform_not_the_latch() {
        // analogWrite(6, 128) at clk/1: COM0A1 + fast PWM, PD6 an output,
        // PORTD latch low. PIND bit 6 follows OC0A; PCINT22 sees its edges.
        let (mut cpu, mut bus) = rig();
        write(&mut cpu, &mut bus, PD + 1, 1 << 6);
        write(&mut cpu, &mut bus, 0x47, 128);
        write(&mut cpu, &mut bus, 0x44, 0x83);
        write(&mut cpu, &mut bus, 0x45, 0x01);
        write(&mut cpu, &mut bus, ADDR_PCMSK2, 1 << 6);
        write(&mut cpu, &mut bus, ADDR_PCICR, 1 << 2);
        cpu.sreg = 0;
        let mut high = 0;
        let mut seen = [false; 2];
        for _ in 0..512 {
            run(&mut cpu, &mut bus, 1);
            let level = read(&cpu, &bus, PD) & (1 << 6) != 0;
            seen[usize::from(level)] = true;
            high += usize::from(level);
        }
        assert_eq!(seen, [true, true], "PIND6 toggles with the waveform");
        assert!((200..=312).contains(&high), "about half high: {high}");
        assert_eq!(
            read(&cpu, &bus, PD + 2) & (1 << 6),
            0,
            "PORTD keeps the latch"
        );
        assert_ne!(
            cpu.pcifr & (1 << 2),
            0,
            "PCIF2 latched by the waveform edge"
        );
        cpu.sreg = 0x80;
        run(&mut cpu, &mut bus, 4);
        assert!(entries(&cpu)[4] >= 1, "PCINT2_vect entered");
    }

    /// ATmega328PB PCINT3: `PCMSK3` at 0x73 selects PE0..PE3, `PCICR.PCIE3`
    /// enables the group, and pending bit 28 enters the handler at byte 0x6C.
    /// Both directions of an external edge fire, and vector entry clears
    /// PCIF3.
    #[test]
    fn pcint3_fires_on_port_e_edges_on_the_328pb() {
        let (mut cpu, mut bus) = rig_328pb();
        hold(&mut bus, PE, 0);
        write(&mut cpu, &mut bus, ADDR_PCMSK3, 0xFF);
        write(&mut cpu, &mut bus, ADDR_PCICR, 0x08);
        run(&mut cpu, &mut bus, 2);
        assert_eq!(
            read(&cpu, &bus, ADDR_PCMSK3),
            0x0F,
            "PCMSK3 bits 7:4 read 0"
        );
        assert_eq!(cpu.r[26], 0, "no edge yet");

        hold(&mut bus, PE, 1 << 3);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(cpu.r[26], 1, "rising PE3 edge entered PCINT3");
        assert_eq!(cpu.pcifr & 0x08, 0, "vector entry cleared PCIF3");
        assert_eq!(cpu.get_pc(), MAIN, "back in main after RETI");

        hold(&mut bus, PE, 0);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(cpu.r[26], 2, "falling PE3 edge entered PCINT3");
    }

    /// A masked PCINT3 still latches PCIF3, and enabling PCIE3 afterwards
    /// fires at once, as for the other groups.
    #[test]
    fn pcint3_latches_while_masked_and_fires_on_enable() {
        let (mut cpu, mut bus) = rig_328pb();
        hold(&mut bus, PE, 0);
        write(&mut cpu, &mut bus, ADDR_PCMSK3, 1 << 0);
        run(&mut cpu, &mut bus, 2);
        hold(&mut bus, PE, 1);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(cpu.r[26], 0, "PCIE3 is off");
        assert_eq!(read(&cpu, &bus, ADDR_PCIFR), 0x08, "PCIF3 latched");

        write(&mut cpu, &mut bus, ADDR_PCICR, 0x08);
        run(&mut cpu, &mut bus, 4);
        assert_eq!(cpu.r[26], 1, "pending flag fires on enable");
        assert_eq!(read(&cpu, &bus, ADDR_PCIFR), 0, "entry cleared PCIF3");
    }

    /// The ATmega328P has no port E and no PCINT3: even with the port E mask
    /// forced into the array, the group is never watched and no vector fires.
    #[test]
    fn the_328p_never_routes_pcint3() {
        let (mut cpu, mut bus) = rig();
        assert_eq!(cpu.model, AvrModel::Atmega328p);
        cpu.pcmsk[GROUP3] = 1 << 3;
        write(&mut cpu, &mut bus, ADDR_PCICR, 0x08);
        assert_eq!(cpu.pcicr, 0, "PCIE3 does not exist on the 328P");
        hold(&mut bus, PE, 0);
        run(&mut cpu, &mut bus, 2);
        hold(&mut bus, PE, 1 << 3);
        run(&mut cpu, &mut bus, 6);
        assert_eq!(cpu.r[26], 0, "no PCINT3 entry");
        assert_eq!(cpu.pcifr & 0x08, 0, "no PCIF3");
        assert_eq!(read(&cpu, &bus, ADDR_PCMSK3), 0x00, "0x73 is not PCMSK3");
    }

    /// `VEC_PCINT3` is bit 28, the same bit as `VEC_USB_COM` on the
    /// ATmega32U4. An ext sync on the 32U4 must leave a pending USB COM
    /// interrupt alone; on the 328PB the same bit is this module's and a
    /// stale one is cleared.
    #[test]
    fn bit_28_belongs_to_usb_on_the_32u4_and_to_pcint3_on_the_328pb() {
        let (mut cpu, bus) = rig_model(Avr::for_chip_name("ATmega32U4"));
        assert_eq!(cpu.model, AvrModel::Atmega32u4);
        assert!(!cpu.is_mega(), "the 32U4 runs the 328P ext path");
        cpu.pending_irq |= 1u64 << 28; // usb::VEC_USB_COM
        cpu.ext_config_changed(&bus);
        assert_ne!(
            cpu.pending_irq & (1u64 << 28),
            0,
            "VEC_USB_COM survives an ext sync on the 32U4"
        );

        let (mut pb, pb_bus) = rig_328pb();
        pb.pending_irq |= 1u64 << VEC_PCINT3;
        pb.ext_config_changed(&pb_bus);
        assert_eq!(
            pb.pending_irq & (1u64 << VEC_PCINT3),
            0,
            "the 328PB owns bit 28 and clears a stale PCINT3"
        );
    }
}
