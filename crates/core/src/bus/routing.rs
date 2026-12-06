// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Address routing (peripheral-window lookup, bit-band) + GPIO pin resolution.
//! Split out of `bus/mod.rs`.

use super::*;

/// Peripheral ids that name a chip's clock controller, in resolution order.
/// A `clock:` gate in a chip yaml gives a register offset and a bit but not
/// the block they belong to, so this list is how the bus finds that block.
///
/// Vendor names, not synonyms invented here: `rcc` is ST/GD's Reset and Clock
/// Control, `cmu` is Silicon Labs' Clock Management Unit, `rcu` is GD32's
/// Reset and Clock Unit. Extending it is how a new family gets clock gating —
/// renaming that family's block to "rcc" is not.
pub(crate) const CLOCK_CONTROLLER_IDS: &[&str] = &["rcc", "cmu", "rcu"];

impl SystemBus {
    /// Look up a pin in the chip's authoritative map, accepting the common
    /// `GPIO<n>` alias for descriptors that publish the same pads as `GP<n>`
    /// (and vice versa). Board-level routes use GPIO names while the RP2040
    /// pinout names these pads GP0..GP29; keep that spelling bridge here so
    /// every pin-addressed feature resolves through the descriptor.
    fn pin_map_entry<'a>(bus: &'a SystemBus, pin: &str) -> Option<&'a (String, u8)> {
        let label = pin.to_ascii_uppercase();
        if let Some(entry) = bus.pin_map.get(&label) {
            return Some(entry);
        }

        let (alias, number) = label
            .strip_prefix("GPIO")
            .map(|number| ("GP", number))
            .or_else(|| label.strip_prefix("GP").map(|number| ("GPIO", number)))?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        bus.pin_map.get(&format!("{alias}{number}"))
    }

    /// Resolve a descriptor label directly to a pin port and absolute pad.
    /// Fixed-function I/O can own pads without publishing a GPIO data register.
    pub(crate) fn resolve_named_pad(&self, label: &str) -> Option<(usize, u8)> {
        let (peripheral, pad) = Self::pin_map_entry(self, label)?;
        let index = self.find_peripheral_index_by_name(peripheral)?;
        let port = self.peripherals[index].dev.pins()?;
        (*pad < port.pin_count()).then_some((index, *pad))
    }

    /// Resolve a label to the owning peripheral and its physical pad number.
    /// Register-local bits may differ from pad numbers (packed output words
    /// and banked GPIO blocks), so use the input mapping when no named pad is
    /// available.
    pub(crate) fn resolve_physical_pad(&self, label: &str) -> Option<(usize, u8)> {
        if let Some(pad) = self.resolve_named_pad(label) {
            return Some(pad);
        }
        let (addr, bit) = Self::resolve_pin_idr(self, label)?;
        let (index, pad) = self.resolve_input_pad(addr, bit)?;
        let port = self.peripherals[index].dev.pins()?;
        (pad < port.pin_count()).then_some((index, pad))
    }

    /// Parse a pin label into `(gpio peripheral id, bit)`. Accepts the STM32
    /// form "PC7" -> `("gpioc", 7)` and the Nordic form "P0.04" / "P1.15" ->
    /// `("gpio0", 4)` / `("gpio1", 15)`.
    pub(crate) fn parse_stm32_pin(pin: &str) -> Option<(String, u8)> {
        let s = pin.trim();
        let bytes = s.as_bytes();
        if bytes.len() < 3 || !bytes[0].eq_ignore_ascii_case(&b'P') {
            return None;
        }
        // Nordic ports are numbered and dot-separated; nRF52840 P0 has 32 pins.
        if let Some((port, num)) = s[1..].split_once('.') {
            let port: u8 = port.parse().ok()?;
            let num: u8 = num.parse().ok()?;
            if num > 31 {
                return None;
            }
            return Some((format!("gpio{port}"), num));
        }
        let port = (bytes[1] as char).to_ascii_lowercase();
        if !port.is_ascii_alphabetic() {
            return None;
        }
        let num: u8 = s[2..].parse().ok()?;
        if num > 15 {
            return None;
        }
        Some((format!("gpio{port}"), num))
    }

    /// RA PCNTR1 packs PODR in bits [31:16]; shift the sample bit accordingly.
    fn ra_port_odr_bit(gpio: &crate::peripherals::gpio::GpioPort, bit: u8) -> Option<u8> {
        use crate::peripherals::gpio::GpioRegisterLayout;
        if gpio.register_layout() == GpioRegisterLayout::RaPort {
            if bit >= 16 {
                return None;
            }
            Some(bit + 16)
        } else {
            Some(bit)
        }
    }

    /// Resolve an STM32 pin label to its `(ODR address, bit)` so a display's
    /// D/C line can be sampled directly from the driving GPIO's output register.
    /// Public wrapper exposed via [`AttachCtx::resolve_pin_odr`] so kits can
    /// hook MCU GPIO outputs into a SPI device's D/C line.
    pub fn resolve_pin_odr_pub(bus: &SystemBus, pin: &str) -> Option<(u64, u8)> {
        Self::resolve_pin_odr(bus, pin)
    }

    pub(crate) fn resolve_pin_odr(bus: &SystemBus, pin: &str) -> Option<(u64, u8)> {
        // 1. Chip-declared pin map is authoritative silicon truth. When a chip
        //    declares any pins, resolution goes THROUGH the map — an undeclared pin
        //    returns None rather than silently letter-parsing onto a wrong port.
        if !bus.pin_map.is_empty() {
            let (gpio_name, bit) = Self::pin_map_entry(bus, pin)?;
            let idx = bus.find_peripheral_index_by_name(gpio_name)?;
            let base = bus.peripherals[idx].base;
            let dev = bus.peripherals[idx].dev.as_ref();
            if let Some(gpio) = dev
                .as_any()
                .and_then(|a| a.downcast_ref::<crate::peripherals::gpio::GpioPort>())
            {
                let odr_off = gpio.odr_offset();
                let bit = Self::ra_port_odr_bit(gpio, *bit)?;
                let (odr_off, bit) = gpio.data_word_of(odr_off, bit);
                return Some((base + odr_off, bit));
            }
            // Generic GPIO blocks publish their latch offsets through the
            // trait (Mi-V CoreGPIO, ATmega ports, …): pin bit N is register
            // bit N.
            let offsets = dev.gpio_port_offsets()?;
            return Some((base + offsets.output, *bit));
        }
        // 2. No chip pin map → standard STM32/Nordic label parse.
        // STM32/Nordic: "PA5" / "P0.13" → per-port GpioPort with an ODR offset.
        if let Some((port_name, bit)) = Self::parse_stm32_pin(pin) {
            if let Some(idx) = bus.find_peripheral_index_by_name(&port_name) {
                let base = bus.peripherals[idx].base;
                if let Some(gpio) = bus.peripherals[idx]
                    .dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<crate::peripherals::gpio::GpioPort>())
                {
                    let odr_off = gpio.odr_offset();
                    if let Some(bit) = Self::ra_port_odr_bit(gpio, bit) {
                        let (odr_off, bit) = gpio.data_word_of(odr_off, bit);
                        return Some((base + odr_off, bit));
                    }
                }
            }
        }
        // AVR: "PD4" → the `portd` window's PORTD latch.
        if let Some((idx, bit, offsets)) = Self::resolve_avr_port_pin(bus, pin) {
            return Some((bus.peripherals[idx].base + offsets.output, bit));
        }
        // ESP32-family GPIO labels resolve against the single `gpio` block.
        if let Some(idx) = bus.find_peripheral_index_by_name("gpio") {
            let any = bus.peripherals[idx].dev.as_any();
            let is_classic_or_c3 = any
                .map(|a| {
                    a.downcast_ref::<crate::peripherals::esp32::gpio::Esp32Gpio>()
                        .is_some()
                        || a.downcast_ref::<crate::peripherals::esp32c3::gpio::Esp32c3Gpio>()
                            .is_some()
                })
                .unwrap_or(false);
            let is_s3 = any
                .map(|a| {
                    a.downcast_ref::<crate::peripherals::esp32s3::gpio::Esp32s3Gpio>()
                        .is_some()
                })
                .unwrap_or(false);
            let bit = if is_s3 {
                Self::parse_esp32s3_gpio_pin(pin)
            } else if is_classic_or_c3 {
                Self::parse_esp32_gpio_pin(pin)
            } else {
                None
            };
            if let Some(bit) = bit {
                let (offset, bit) = if bit >= 32 {
                    (0x10, bit - 32)
                } else {
                    (0x04, bit)
                };
                return Some((bus.peripherals[idx].base + offset, bit));
            }
        }
        None
    }

    /// Resolve an ATmega pad label ("PD4", "pd4") to `(port peripheral index,
    /// bit, register offsets)`: the chip descriptor's `port<letter>` window,
    /// when that window is a GPIO port
    /// ([`Peripheral::gpio_port_offsets`](crate::Peripheral::gpio_port_offsets)).
    ///
    /// ATmega ports are named `portb`/`portc`/`portd` after the datasheet's
    /// PORTx registers, and the pad label is port letter plus bit, so this is
    /// the datasheet naming, not a guess. AVR ports are eight bits wide, so
    /// `PD8` does not resolve — reading it as some other register bit would
    /// hand a model the wrong pin.
    pub(crate) fn resolve_avr_port_pin(
        bus: &SystemBus,
        pin: &str,
    ) -> Option<(usize, u8, crate::peripherals::gpio::GpioPortOffsets)> {
        let (gpio_name, bit) = Self::parse_stm32_pin(pin)?;
        let letter = gpio_name.strip_prefix("gpio")?;
        if bit >= 8 || letter.len() != 1 || !letter.as_bytes()[0].is_ascii_alphabetic() {
            return None;
        }
        let idx = bus.find_peripheral_index_by_name(&format!("port{letter}"))?;
        let offsets = bus.peripherals[idx].dev.gpio_port_offsets()?;
        Some((idx, bit, offsets))
    }

    /// Parse an ESP32 GPIO label ("GPIO17", "gpio17", "IO17", or a bare "17")
    /// into its bit number in GPIO_OUT_REG. Only the low bank (0..31) is
    /// modeled, matching [`Esp32Gpio`](crate::peripherals::esp32::gpio::Esp32Gpio).
    pub(crate) fn parse_esp32_gpio_pin(pin: &str) -> Option<u8> {
        let s = pin.trim();
        let digits = s
            .trim_start_matches(|c: char| c.is_ascii_alphabetic())
            .trim();
        let num: u8 = digits.parse().ok()?;
        // Classic ESP32 pads run 0..=39. The high bank (32..39) lives in
        // OUT1/ENABLE1 and is modelled, so it must resolve too — capping at 31
        // here made every high-bank pad unresolvable, and a device wired to one
        // (an Adafruit TFT FeatherWing puts D/C on GPIO33) silently lost its
        // control line: `set_dc_source` was never called, so the bus never
        // latched D/C and the panel framed every byte as a command.
        (num <= 39).then_some(num)
    }

    /// Parse an ESP32-S3 GPIO label ("GPIO48", "gpio8", "IO17", or a bare "48")
    /// into its pin number, accepting both banks (0..=48 — GPIO48 is the onboard
    /// NeoPixel on most S3 boards). Unlike [`parse_esp32_gpio_pin`] (classic
    /// ESP32, low bank only) this reaches bank 1, matching
    /// [`Esp32s3Gpio`](crate::peripherals::esp32s3::gpio::Esp32s3Gpio)'s
    /// `drive_pad_output` range.
    pub(crate) fn parse_esp32s3_gpio_pin(pin: &str) -> Option<u8> {
        let digits = pin
            .trim()
            .trim_start_matches(|c: char| c.is_ascii_alphabetic())
            .trim();
        let num: u8 = digits.parse().ok()?;
        (num <= 48).then_some(num)
    }

    /// Public wrapper for kits that drive MCU inputs (HX711 DT, etc.).
    pub fn resolve_pin_idr_pub(bus: &SystemBus, pin: &str) -> Option<(u64, u8)> {
        Self::resolve_pin_idr(bus, pin)
    }

    /// Hold an MCU input pin at `level`, for device status lines the firmware
    /// polls but nothing else drives (e-paper BUSY, sensor DRDY). Returns false
    /// if the pin does not resolve or the owning GPIO block rejects it.
    ///
    /// Goes through `set_gpio_input` rather than an MMIO store because input
    /// registers ignore writes — that is what makes them inputs. Shared by the
    /// kit `AttachCtx` and the ESP32 external-device factory so both wire a
    /// status line the same way on every chip.
    pub fn drive_pin_input(bus: &mut SystemBus, pin: &str, level: bool) -> bool {
        let Some((addr, bit)) = Self::resolve_pin_idr(bus, pin) else {
            return false;
        };
        bus.drive_input_bit(addr, bit, level)
    }

    /// Address-keyed twin of [`drive_pin_input`](Self::drive_pin_input), for
    /// callers that already hold a resolved `(GPIO address, bit)`, including
    /// declarative board_io contacts anchored to the owning peripheral's base.
    /// Same external-world seam
    /// (`set_gpio_input`), so both routes agree on every chip.
    pub fn drive_input_bit(&mut self, addr: u64, bit: u8, level: bool) -> bool {
        let Some((idx, pad)) = self.resolve_input_pad(addr, bit) else {
            return false;
        };
        self.set_peripheral_gpio_input(idx, pad, level)
    }

    /// The `(peripheral index, pad)` an `(input-register address, bit)` names,
    /// or `None` when no peripheral owns the address.
    ///
    /// Resolved through the SAME routing an MMIO access uses
    /// ([`find_peripheral_index`](Self::find_peripheral_index): among the
    /// windows containing `addr`, the greatest start wins) rather than a
    /// first-match scan over `self.peripherals`. Windows nest on the Xtensa
    /// parts — the ESP32-S3 registers a `low_mmio` catch-all over
    /// [0x6000_0000, 0x6000_7000) BEFORE the real `gpio` twin at 0x6000_4000 —
    /// so a first-match scan handed the pin to the stub, whose `set_gpio_input`
    /// is the trait default `false`. The caller reads that as "this chip cannot
    /// reflect an external level" and drops the declarative contact even though
    /// the GPIO model implements the seam.
    ///
    /// Resolvers return a register-local bit; the S3 pin port takes an absolute
    /// pad number. Without the bank translation, IN1 bit 8 would drive GPIO8
    /// instead of GPIO40. Absolute-pad callers are left unchanged.
    pub(crate) fn resolve_input_pad(&self, addr: u64, bit: u8) -> Option<(usize, u8)> {
        let idx = self.find_peripheral_index(addr)?;
        let owner = &self.peripherals[idx];
        let pad = owner
            .dev
            .gpio_register_banks()
            .iter()
            .find(|bank| addr == owner.base + bank.input && bit < bank.pad_count)
            .map_or(bit, |bank| bank.first_pad + bit);
        Some((idx, pad))
    }

    /// Present `level` on the pad at `addr`/`bit` as one claim among every
    /// externally-driven part on that pad, and apply the arbitrated result.
    ///
    /// [`drive_input_bit`](Self::drive_input_bit) is last-writer-wins, which is
    /// the right model for a pad with one external driver and nonsense for a
    /// pad with two: a released contact re-presenting its relaxed level (on
    /// startup, or on the `redrive_on_first_input` pass) would overwrite a
    /// closed one. Here the claims are merged
    /// ([`SharedPads`](crate::pins::SharedPads)) and the pad follows the
    /// hardest tier, so the answer does not depend on service order.
    pub(crate) fn present_pad_bit(
        &mut self,
        addr: u64,
        bit: u8,
        driver: &str,
        level: bool,
        strength: crate::pins::DriveStrength,
    ) -> bool {
        let Some((idx, pad)) = self.resolve_input_pad(addr, bit) else {
            return false;
        };
        let previous = self.shared_pads.claim((idx, pad), driver);
        let resolution = self
            .shared_pads
            .present((idx, pad), driver, level, strength);
        if self.apply_pad_resolution(idx, pad, resolution) {
            return true;
        }
        self.restore_pad_claim((idx, pad), driver, previous);
        false
    }

    /// Withdraw `driver`'s claim on the pad at `addr`/`bit` and apply the
    /// arbitrated result — what a part does when it stops presenting a level
    /// at all, rather than presenting its relaxed one. Returns whether a
    /// peripheral claimed the address.
    pub fn release_pad_bit(&mut self, addr: u64, bit: u8, driver: &str) -> bool {
        let Some((idx, pad)) = self.resolve_input_pad(addr, bit) else {
            return false;
        };
        let previous = self.shared_pads.claim((idx, pad), driver);
        let resolution = self.shared_pads.release((idx, pad), driver);
        if self.apply_pad_resolution(idx, pad, resolution) {
            return true;
        }
        self.restore_pad_claim((idx, pad), driver, previous);
        false
    }

    /// A rejected physical pad operation must not leave a phantom driver.
    fn restore_pad_claim(
        &mut self,
        pad: (usize, u8),
        driver: &str,
        previous: Option<crate::pins::shared_pad::Contribution>,
    ) {
        match previous {
            Some(claim) => {
                self.shared_pads
                    .present(pad, driver, claim.level, claim.strength);
            }
            None => {
                self.shared_pads.release(pad, driver);
            }
        }
    }

    /// Hand the arbitrated answer to the pad's own external seam.
    fn apply_pad_resolution(
        &mut self,
        idx: usize,
        pad: u8,
        resolution: crate::pins::Resolution,
    ) -> bool {
        match resolution {
            crate::pins::Resolution::Drive(level) => {
                self.set_peripheral_gpio_input(idx, pad, level)
            }
            crate::pins::Resolution::Released => self
                .set_pad_external(idx, pad, crate::pins::External::Released)
                .is_some(),
            // Existing accepted claims disagree. Preserve the contention for
            // reporting; no physical level is asserted by this operation.
            crate::pins::Resolution::Contended => true,
        }
    }

    /// Every pad whose externally-driven parts disagree at the same strength.
    pub fn shared_pad_contentions(&self) -> Vec<crate::pins::PadContention> {
        self.shared_pads.contentions()
    }

    /// Resolve a pin label to its `(IDR address, bit)` so a sensor can
    /// drive an MCU input line (e.g. the HC-SR04 ECHO pin).
    ///
    /// Mirrors [`resolve_pin_odr`]: chip pin-map first, then STM32/Nordic pad
    /// labels, then ESP32 `GPIO`n / bare numbers into the single `gpio` block's
    /// input register. Without the ESP path, HC-SR04 on ESP32-C3 falls through
    /// to the STM32 default `PA9` and fails config.
    pub(crate) fn resolve_pin_idr(bus: &SystemBus, pin: &str) -> Option<(u64, u8)> {
        if !bus.pin_map.is_empty() {
            if let Some((gpio_name, bit)) = Self::pin_map_entry(bus, pin) {
                let idx = bus.find_peripheral_index_by_name(gpio_name)?;
                let base = bus.peripherals[idx].base;
                let dev = bus.peripherals[idx].dev.as_ref();
                if let Some((idr_off, bit)) = dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<crate::peripherals::gpio::GpioPort>())
                    .map(|g| g.data_word_of(g.idr_offset(), *bit))
                {
                    return Some((base + idr_off, bit));
                }
                let offsets = dev.gpio_port_offsets()?;
                return Some((base + offsets.input, *bit));
            }
            // Label not in map — fall through (ESP bare/GPIO labels, etc.).
        }
        if let Some((port_name, bit)) = Self::parse_stm32_pin(pin) {
            if let Some(idx) = bus.find_peripheral_index_by_name(&port_name) {
                let base = bus.peripherals[idx].base;
                if let Some((idr_off, bit)) = bus.peripherals[idx]
                    .dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<crate::peripherals::gpio::GpioPort>())
                    .map(|g| g.data_word_of(g.idr_offset(), bit))
                {
                    return Some((base + idr_off, bit));
                }
            }
        }
        // AVR: "PD2" → the `portd` window's PIND input register.
        if let Some((idx, bit, offsets)) = Self::resolve_avr_port_pin(bus, pin) {
            return Some((bus.peripherals[idx].base + offsets.input, bit));
        }
        // Banked GPIO blocks publish the input register and pad range.
        // Preserve the register-local bit for MMIO clients; pin-port
        // clients recover the absolute pad.
        if let Some(idx) = bus.find_peripheral_index_by_name("gpio") {
            let owner = &bus.peripherals[idx];
            let banks = owner.dev.gpio_register_banks();
            if !banks.is_empty() {
                let pad = Self::parse_esp32s3_gpio_pin(pin)?;
                let bank = banks
                    .iter()
                    .find(|bank| pad >= bank.first_pad && pad - bank.first_pad < bank.pad_count)?;
                return Some((owner.base + bank.input, pad - bank.first_pad));
            }
        }
        // ESP32 / ESP32-C3: "GPIO5", "gpio5", "IO5", or bare "5" → gpio peripheral IN reg.
        if let Some(bit) = Self::parse_esp32_gpio_pin(pin) {
            let idx = bus.find_peripheral_index_by_name("gpio")?;
            let is_esp32 = bus.peripherals[idx]
                .dev
                .as_any()
                .map(|a| {
                    a.downcast_ref::<crate::peripherals::esp32::gpio::Esp32Gpio>()
                        .is_some()
                        || a.downcast_ref::<crate::peripherals::esp32c3::gpio::Esp32c3Gpio>()
                            .is_some()
                })
                .unwrap_or(false);
            if is_esp32 {
                // TRM: GPIO_IN_REG at base+0x3C on classic ESP32; C3 uses the same
                // Esp32c3Gpio path — prefer the peripheral's idr_offset when present.
                if let Some(idr_off) = bus.peripherals[idx]
                    .dev
                    .as_any()
                    .and_then(|a| a.downcast_ref::<crate::peripherals::gpio::GpioPort>())
                    .map(|g| g.idr_offset())
                {
                    return Some((bus.peripherals[idx].base + idr_off, bit));
                }
                // Esp32c3Gpio is not GpioPort — use known IN register offset (0x3C / matches ODR+delta style).
                // Esp32c3 GPIO_IN_REG is at 0x3C from GPIO base (TRM); OUT is 0x04.
                const GPIO_IN_REG_OFFSET: u64 = 0x3C;
                return Some((bus.peripherals[idx].base + GPIO_IN_REG_OFFSET, bit));
            }
        }
        None
    }

    pub(crate) fn is_peripheral_addr(p: &PeripheralEntry, addr: u64) -> bool {
        addr >= p.base && addr < p.base + p.size
    }

    pub(crate) fn rebuild_peripheral_ranges(&mut self) {
        self.peripheral_ranges = self
            .peripherals
            .iter()
            .enumerate()
            .map(|(index, p)| PeripheralRange {
                start: p.base,
                end: p.base.saturating_add(p.size),
                index,
            })
            .collect();
        self.peripheral_ranges.sort_by_key(|r| r.start);
        self.rebuild_legacy_tick_indices();
        self.legacy_tick_candidate_mask = self
            .peripherals
            .iter()
            .map(Self::legacy_tick_index_eligible)
            .collect();
        self.legacy_tick_peer_write_indices = self
            .peripherals
            .iter()
            .enumerate()
            .filter_map(|(index, p)| p.dev.legacy_tick_observes_peer_mmio().then_some(index))
            .collect();
        self.bus_tick_indices = self
            .peripherals
            .iter()
            .enumerate()
            .filter_map(|(index, p)| p.dev.needs_bus_tick().then_some(index))
            .collect();
        self.scheduler_driver_indices = self
            .peripherals
            .iter()
            .enumerate()
            .filter_map(|(index, p)| p.dev.uses_scheduler().then_some(index))
            .collect();
        self.irq_input_receiver_indices = self
            .peripherals
            .iter()
            .enumerate()
            .filter_map(|(index, p)| p.dev.accepts_irq_inputs().then_some(index))
            .collect();
        self.exti_line_driver_indices = self
            .peripherals
            .iter()
            .enumerate()
            .filter_map(|(index, p)| p.dev.drives_exti_lines().then_some(index))
            .collect();
        self.peripheral_hint.set(None);
        self.last_route.set(None);
        self.prev_route.set(None);
        self.last_gap.set(None);
        // Cache the DPORT index (classic-ESP32 only) so the per-step
        // cross-core IPI read is O(1) instead of scanning every peripheral.
        self.dport_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .and_then(|a| a.downcast_ref::<crate::peripherals::esp32::dport::Dport>())
                .is_some()
        });
        // Cache the two pad-bracket pairs in ONE scan, for the same reason the
        // FLASH gates below share theirs: a second `.position()` closure would
        // grow the downcast ratchet for no new information. `as_any()` is
        // reached once per peripheral and asked four questions.
        self.esp32c3_io_mux_idx = None;
        self.esp32c3_gpio_idx = None;
        self.rp2040_io_bank0_idx = None;
        self.rp2040_sio_idx = None;
        for (index, p) in self.peripherals.iter().enumerate() {
            let Some(any) = p.dev.as_any() else { continue };
            if any.is::<crate::peripherals::esp32c3::io_mux::Esp32c3IoMux>() {
                self.esp32c3_io_mux_idx.get_or_insert(index);
            } else if any.is::<crate::peripherals::esp32c3::gpio::Esp32c3Gpio>() {
                self.esp32c3_gpio_idx.get_or_insert(index);
            } else if any.is::<crate::peripherals::rp2040::io_bank0::Rp2040IoBank0>() {
                self.rp2040_io_bank0_idx.get_or_insert(index);
            } else if any.is::<crate::peripherals::rp2040::sio::Rp2040Sio>() {
                self.rp2040_sio_idx.get_or_insert(index);
            }
        }
        // Give every pin port its `PortId`, once, here at attach: edge sinks
        // are addressed by it, so the fan-out never looks at a name.
        self.pin_port_ids = self
            .peripherals
            .iter()
            .map(|p| p.dev.pins().and_then(|pins| pins.port_id(&p.name)))
            .collect();
        // Pin ports whose pulls another block keeps: link them, and hand each
        // the pulls its block holds now.
        self.rebuild_pad_control_links();
        // The ESP32 / ESP32-S3 RTC IO MUX and the GPIO port it shares pads
        // with.
        self.rebuild_rtc_io_link();
        // Cache the clock-controller peripheral index so the clock-gate check
        // on the hot read/write path is O(1).
        //
        // Matched by id, because a `clock:` gate names a register offset and a
        // bit but not the peripheral they live in. `rcc` is the conventional
        // id and stays first; `cmu` is the same role on Silicon Labs parts and
        // `rcu` on GD32. Renaming an EFR32's CMU to "rcc" to satisfy a string
        // compare would put a name on the chip yaml that appears in no Silicon
        // Labs document — the id is what a user reads in an inspector.
        //
        // First match wins in that order, and a chip that somehow declared two
        // would gate against the first: no in-tree chip does, and the
        // `clock_controller_ids_are_unique_per_chip` gate keeps it that way.
        self.rcc_idx = CLOCK_CONTROLLER_IDS
            .iter()
            .find_map(|id| self.peripherals.iter().position(|p| p.name == *id));
        // Cache whether any FLASH peripheral models hardware ops (H5 erase /
        // bank swap). The Cortex-M batch loop uses this cached bool to install
        // its post-instruction pending-op watch only on affected buses.
        self.flash_models_ops = self.peripherals.iter().any(|p| {
            p.dev
                .as_any()
                .and_then(|a| a.downcast_ref::<crate::peripherals::flash::Flash>())
                .is_some_and(|f| f.models_ops())
        });
        // Cache the FLASH program-gate indices. The H5 byte write-buffer gate
        // and the U5 word-granular quad-word gate live on different layouts
        // (mutually exclusive in practice), but both are resolved in a SINGLE
        // scan so the downcast ratchet does not grow for a second `.position()`
        // closure. `None` on every bus without the corresponding gate — the
        // common case — so the flash-region store paths stay byte-identical.
        let mut h5_gate_idx = None;
        let mut u5_gate_idx = None;
        for (index, p) in self.peripherals.iter().enumerate() {
            let Some(flash) = p
                .dev
                .as_any()
                .and_then(|a| a.downcast_ref::<crate::peripherals::flash::Flash>())
            else {
                continue;
            };
            if h5_gate_idx.is_none() && flash.h5_error_flags_enabled() {
                h5_gate_idx = Some(index);
            }
            if u5_gate_idx.is_none() && flash.program_gate_enabled() {
                u5_gate_idx = Some(index);
            }
        }
        self.flash_error_flags_idx = h5_gate_idx;
        self.u5_program_gate_idx = u5_gate_idx;
        // Cache the nRF52 NVMC (if this chip has one): the flash-region write
        // path consults it for Wen gating + 1→0 AND semantics.
        self.nrf52_nvmc_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .and_then(|a| a.downcast_ref::<crate::peripherals::nrf52::nvmc::Nrf52Nvmc>())
                .is_some()
        });
        // The peripheral that owns CPU stores into the flash region, if any.
        self.flash_store_owner_idx = self
            .peripherals
            .iter()
            .position(|p| p.dev.owns_flash_stores());
        // Opt-in manual storage (SAMD51 NVMCTRL) needs the same per-instruction
        // pending-op watch as the H5/U5 FLASH models, plus a boundary commit.
        self.samd51_nvmctrl_idx = self
            .peripherals
            .iter()
            .position(|p| p.dev.manual_flash_storage().is_some());
        self.flash_models_ops = self.samd51_nvmctrl_idx.is_some() || self.flash_models_ops;
        // The GPIO edge-detection pass caches its four port indices on first
        // use. Every other index on this bus is rebuilt here when the
        // peripheral list changes; that one must be dropped for the same
        // reason, or it keeps pointing at the old layout — including a cached
        // "no ports found", which would never be re-resolved.
        self.gpio_port_idx = None;

        self.irq_fabric.esp32c3.system_idx = self
            .peripherals
            .iter()
            .position(|p| p.name == "system" && p.base == 0x600C_0000);
        // The matrix MAP bank: C3 `INTERRUPT_CORE0` @0x600C_2000, C6 @0x6001_0000.
        // Matching either base keeps a same-named stub on some other chip from
        // being mistaken for the matrix.
        self.irq_fabric.esp32c3.interrupt_core0_idx = self.peripherals.iter().position(|p| {
            p.name == "interrupt_core0" && matches!(p.base, 0x600C_2000 | 0x6001_0000)
        });
        // The C6-only INTPRI control block. Its presence selects the C6
        // register layout for the INTC cache AND arms matrix routing: unlike
        // the C3 (whose routing is asserted by the ROM-boot path because a
        // declarative `interrupt_core0` alone is not enough), a bus carrying
        // INTPRI is a C6 by construction — only esp32c6.yaml declares it —
        // and the block exists solely to gate the matrix. The C3 flag is left
        // exactly as it was: this arm never clears it (the two are separate
        // chips; no descriptor carries both blocks).
        self.irq_fabric.esp32c3.intpri_idx = self
            .peripherals
            .iter()
            .position(|p| p.name == "intpri" && p.base == 0x600C_5000);
        self.irq_fabric.esp32c3.plic_mx_idx = self
            .peripherals
            .iter()
            .position(|p| p.name == "plic_mx" && p.base == 0x2000_1000);
        if self.irq_fabric.esp32c3.intpri_idx.is_some() {
            self.irq_fabric.esp32c3.routing = true;
        }
        self.rebuild_esp32c3_irq_cache();
        // The C3 permission-control unit lives in the SENSITIVE block; its
        // model is a derived cache of that block's registers, so it is rebuilt
        // whenever the peripheral list changes.
        self.rebuild_esp32c3_pms();
        self.irq_fabric.esp32s3.intmatrix_idx = self.peripherals.iter().position(|p| {
            p.dev
                .as_any()
                .and_then(|a| {
                    a.downcast_ref::<crate::peripherals::esp32s3::intmatrix::Esp32s3IntMatrix>()
                })
                .is_some()
        });
        self.irq_fabric.esp32s3.routing = self.irq_fabric.esp32s3.intmatrix_idx.is_some();
        // Cache whether any peripheral consumes GPIO edges (GPIOTE, EFR32 EXTI,
        // SAM EIC). The edge pass is event-driven: it runs where a port's
        // input word can move (MMIO write into a port, external pad drive) and
        // at peripheral ticks, never as a per-cycle poll, so this flag no
        // longer disables the walk-free fast path. It is asked of the
        // peripherals (`Peripheral::observes_gpio_edges`), not inferred from
        // port names: Silicon Labs letters its ports and an STM32 bus has four
        // ports and no consumer at all.
        self.gpio_edge_observers = self.peripherals.iter().any(|p| p.dev.observes_gpio_edges());
    }

    /// C6 merged interrupt threshold, read fresh from the stored register
    /// banks: `max(PLIC_MXINT_THRESH @0x90, INTPRI_CORE0_CPU_INT_THRESH @0x8C)`.
    /// The single source of truth for both the full rebuild and the per-write
    /// sync, so a write can LOWER the threshold (IDF critical-section exit
    /// restores it) instead of ratcheting against the cached value.
    ///
    /// The C6 reuses the C3 IRQ-fabric slot, so these helpers read the
    /// `irq_fabric.esp32c3.*` peripheral indices.
    fn esp32c6_merged_int_thresh(&self) -> u8 {
        let read = |idx: Option<usize>, off: u64| {
            idx.and_then(|i| self.read_cached_declarative_u32(i, off))
                .unwrap_or(0)
        };
        let intpri = (read(self.irq_fabric.esp32c3.intpri_idx, 0x8C) & 0xFF) as u8;
        let plic = (read(self.irq_fabric.esp32c3.plic_mx_idx, 0x90) & 0xFF) as u8;
        plic.max(intpri)
    }

    /// C6 merged priority of CPU line `line`, read fresh from the stored
    /// banks: `max(PLIC_MXINT_n_PRI @0x10+4n, INTPRI_CORE0_CPU_INT_PRI_n
    /// @0x0C+4n)`. See [`Self::esp32c6_merged_int_thresh`].
    fn esp32c6_merged_line_pri(&self, line: usize) -> u8 {
        let read = |idx: Option<usize>, off: u64| {
            idx.and_then(|i| self.read_cached_declarative_u32(i, off))
                .unwrap_or(0)
        };
        let off = (line as u64) * 4;
        let intpri = (read(self.irq_fabric.esp32c3.intpri_idx, 0x0C + off) & 0xF) as u8;
        let plic = (read(self.irq_fabric.esp32c3.plic_mx_idx, 0x10 + off) & 0xF) as u8;
        plic.max(intpri)
    }

    pub(crate) fn rebuild_esp32c3_irq_cache(&mut self) {
        let Some(int_idx) = self.irq_fabric.esp32c3.interrupt_core0_idx else {
            self.irq_fabric.esp32c3.intc = None;
            return;
        };
        let intpri_idx = self.irq_fabric.esp32c3.intpri_idx;

        let mut cache = crate::bus::Esp32c3IntcCache::default();

        // MAP registers are per-source on BOTH parts, and stay in the
        // `interrupt_core0` bank: C3 offset src*4 (bank 0x600C_2000), C6 offset
        // src*4 (bank 0x6001_0000). Low 5 bits = destination CPU line 1..31.
        for src in 0..cache.source_line.len() {
            cache.source_line[src] = (self
                .read_cached_declarative_u32(int_idx, (src as u64) * 4)
                .unwrap_or(0)
                & 0x1F) as u8;
        }

        if let Some(p_idx) = intpri_idx {
            // C6 layout: INTPRI @0x600C_5000 carries the `CPU_INTR_FROM_CPU_n`
            // doorbells (0x90 + n*4, bit0; sources 22..25). IDF/ROM
            // `esprv_intc_*` programs enable/priority/threshold at PLIC
            // @0x2000_1000; bare-metal examples (gpio-net) still write the
            // INTPRI SVD copies. Merge both so either path can arm a line:
            // enable is OR'd; per-line priority and threshold take the max of
            // the two programmed banks. For the threshold the max is the MORE
            // RESTRICTIVE floor (a line passes only if pri >= thresh); a bank
            // left at reset (0) therefore never relaxes the other one.
            let intpri_en = self.read_cached_declarative_u32(p_idx, 0x00).unwrap_or(0);
            let plic_en = self
                .irq_fabric
                .esp32c3
                .plic_mx_idx
                .and_then(|i| self.read_cached_declarative_u32(i, 0x00))
                .unwrap_or(0);
            cache.int_enable = plic_en | intpri_en;
            cache.int_thresh = self.esp32c6_merged_int_thresh();
            for line in 0..cache.line_pri.len() {
                cache.line_pri[line] = self.esp32c6_merged_line_pri(line);
            }
            cache.from_cpu_source_base = 22;
            for n in 0..4 {
                if self
                    .read_cached_declarative_u32(p_idx, 0x90 + (n as u64) * 4)
                    .unwrap_or(0)
                    & 1
                    != 0
                {
                    cache.from_cpu_pending |= 1 << n;
                }
            }
        } else {
            // Single-bank layout (C3, C2): the one `interrupt_core0` bank holds
            // the controls after the MAPs (C3: enable 0x104, pri 0x114+n*4,
            // thresh 0x194; C2: 0xB8, 0xC8, 0x148), read from the chip's
            // register descriptor. The four `FROM_CPU_INTR_n` doorbells live
            // in the SYSTEM bank (0x28+n*4) on both.
            let ctrl = self.peripherals[int_idx]
                .dev
                .peripheral_descriptor()
                .map(|d| crate::bus::MatrixCtrlOffsets::from_descriptor(&d))
                .unwrap_or_default();
            cache.ctrl = ctrl;
            cache.int_enable = self
                .read_cached_declarative_u32(int_idx, ctrl.enable)
                .unwrap_or(0);
            cache.int_thresh = (self
                .read_cached_declarative_u32(int_idx, ctrl.thresh)
                .unwrap_or(0)
                & 0xF) as u8;
            for line in 0..cache.line_pri.len() {
                cache.line_pri[line] = (self
                    .read_cached_declarative_u32(int_idx, ctrl.pri0 + (line as u64) * 4)
                    .unwrap_or(0)
                    & 0xF) as u8;
            }
            cache.from_cpu_source_base = ctrl.from_cpu_source;
            if let Some(system_idx) = self.irq_fabric.esp32c3.system_idx {
                for n in 0..4 {
                    let offset = 0x28 + (n as u64) * 4;
                    if self
                        .read_cached_declarative_u32(system_idx, offset)
                        .unwrap_or(0)
                        & 1
                        != 0
                    {
                        cache.from_cpu_pending |= 1 << n;
                    }
                }
            }
        }

        self.irq_fabric.esp32c3.intc = Some(cache);
        // Keep the routed line mask coherent with the rebuilt cache (no-op
        // unless C3 routing is active — `recompute` early-outs without it).
        if self.irq_fabric.esp32c3.routing {
            self.recompute_esp32c3_irq_lines();
        }
    }

    pub(crate) fn sync_esp32c3_irq_cache_write(&mut self, idx: usize, offset: u64) {
        // Walk-free de-assert glue (the last-walker bus addition): once the C3
        // bus is walk-DELETED (every peripheral migrated → `legacy_walk_disabled`)
        // the per-cycle walk no longer re-derives scheduler-driven peripheral
        // LEVELS each tick (`aggregate_esp32c3_irqs` stops running on the trivial
        // tick path). A write-armed level — an INT_RAW set by a transaction, or
        // the MAC event, and above all the acknowledge that CLEARS it
        // (INT_CLR / EVENT_CLR) — must therefore re-derive the routed line mask
        // AT THE WRITE, or a level would latch forever and re-enter its ISR. Do
        // it here, at the shared MMIO write choke, but ONLY for a
        // scheduler-driven peripheral (an ordinary register write pays nothing).
        //
        // Gated on `legacy_walk_disabled`: on a walk-ON bus the per-tick
        // aggregation already owns level derivation and `irq_fabric.esp32c3.walk_sources`
        // carries the walk-emitted sources — recomputing mid-instruction from
        // that (stale until the next tick rebuilds it) would perturb routing, so
        // the choke stays off there. On a walk-DELETED bus the walk never runs,
        // so `irq_fabric.esp32c3.walk_sources` is inert and the recompute is the clean,
        // authoritative level derivation. `recompute_esp32c3_irq_lines` also
        // no-ops without the INTC cache, keeping this inert on hand-built buses.
        #[cfg(feature = "event-scheduler")]
        if self.legacy_walk_disabled
            && self.irq_fabric.esp32c3.routing
            && self
                .peripherals
                .get(idx)
                .is_some_and(|p| p.dev.uses_scheduler())
        {
            self.refresh_esp32c3_sched_sources();
            self.recompute_esp32c3_irq_lines();
        }

        if self.irq_fabric.esp32c3.intc.is_none() {
            return;
        }

        let aligned = offset & !3;
        let Some(value) = self.read_cached_declarative_u32(idx, aligned) else {
            return;
        };

        let mut inputs_changed = false;
        if Some(idx) == self.irq_fabric.esp32c3.interrupt_core0_idx {
            if let Some(cache) = &mut self.irq_fabric.esp32c3.intc {
                if self.irq_fabric.esp32c3.intpri_idx.is_none() {
                    // Single-bank layout (C3, C2): MAPs and controls share the
                    // one bank. The MAP span ends at the first non-MAP
                    // register, so a control write is never taken as a MAP.
                    inputs_changed = true;
                    let ctrl = cache.ctrl;
                    let map_end = ctrl.status0.min(ctrl.enable);
                    if aligned == ctrl.enable {
                        cache.int_enable = value;
                    } else if aligned == ctrl.thresh {
                        cache.int_thresh = (value & 0xF) as u8;
                    } else if let Some(line) = ctrl.pri_line(aligned) {
                        if let Some(pri) = cache.line_pri.get_mut(line) {
                            *pri = (value & 0xF) as u8;
                        }
                    } else if aligned % 4 == 0 && aligned < map_end {
                        let src = (aligned / 4) as usize;
                        if let Some(line) = cache.source_line.get_mut(src) {
                            *line = (value & 0x1F) as u8;
                        }
                    }
                } else {
                    // C6 layout: this bank is the MAP table (plus INTR_STATUS /
                    // CLOCK_GATE / DATE, which the matrix does not route from).
                    // Decode only the 128-source MAP span so a write to those
                    // tail registers is not mistaken for a MAP of a source that
                    // does not exist.
                    if aligned % 4 == 0 && aligned < 128 * 4 {
                        let src = (aligned / 4) as usize;
                        if let Some(line) = cache.source_line.get_mut(src) {
                            *line = (value & 0x1F) as u8;
                            inputs_changed = true;
                        }
                    }
                }
            }
        } else if Some(idx) == self.irq_fabric.esp32c3.plic_mx_idx {
            // C6 PLIC @0x2000_1000: enable / priority / threshold (IDF ROM path).
            // Merge with INTPRI so a bare-metal enable is not wiped by a later
            // PLIC write of a disjoint mask (and vice versa on the INTPRI path).
            let intpri_en = self
                .irq_fabric
                .esp32c3
                .intpri_idx
                .and_then(|i| self.read_cached_declarative_u32(i, 0x00))
                .unwrap_or(0);
            // Threshold / priority are recomputed from BOTH stored banks (never
            // max'd against the cached value) so a write can lower them.
            let merged_thresh = self.esp32c6_merged_int_thresh();
            let merged_pri = (0x10..=0x8C)
                .contains(&aligned)
                .then(|| self.esp32c6_merged_line_pri(((aligned - 0x10) / 4) as usize));
            if let Some(cache) = &mut self.irq_fabric.esp32c3.intc {
                match aligned {
                    0x00 => {
                        cache.int_enable = value | intpri_en;
                        inputs_changed = true;
                    }
                    0x90 => {
                        cache.int_thresh = merged_thresh;
                        inputs_changed = true;
                    }
                    0x10..=0x8C if (aligned - 0x10) % 4 == 0 => {
                        let line = ((aligned - 0x10) / 4) as usize;
                        if let (Some(pri), Some(new)) = (cache.line_pri.get_mut(line), merged_pri) {
                            *pri = new;
                            inputs_changed = true;
                        }
                    }
                    _ => {}
                }
            }
        } else if Some(idx) == self.irq_fabric.esp32c3.intpri_idx {
            // C6 INTPRI @0x600C_5000: FROM_CPU doorbells always; enable/pri/thresh
            // also arm the cache (bare-metal / gpio-net). When PLIC is present
            // IDF writes go there; merge so INTPRI programming is not ignored.
            let plic_en = self
                .irq_fabric
                .esp32c3
                .plic_mx_idx
                .and_then(|i| self.read_cached_declarative_u32(i, 0x00))
                .unwrap_or(0);
            // Recompute from both stored banks so a write can lower them.
            let merged_thresh = self.esp32c6_merged_int_thresh();
            let merged_pri = (0x0C..=0x88)
                .contains(&aligned)
                .then(|| self.esp32c6_merged_line_pri(((aligned - 0x0C) / 4) as usize));
            if let Some(cache) = &mut self.irq_fabric.esp32c3.intc {
                match aligned {
                    0x00 => {
                        // `value` is the new INTPRI enable; OR with live PLIC.
                        cache.int_enable = plic_en | value;
                        inputs_changed = true;
                    }
                    0x8C => {
                        cache.int_thresh = merged_thresh;
                        inputs_changed = true;
                    }
                    0x0C..=0x88 if (aligned - 0x0C) % 4 == 0 => {
                        let line = ((aligned - 0x0C) / 4) as usize;
                        if let (Some(pri), Some(new)) = (cache.line_pri.get_mut(line), merged_pri) {
                            *pri = new;
                            inputs_changed = true;
                        }
                    }
                    0x90..=0x9C => {
                        let slot = ((aligned - 0x90) / 4) as u8;
                        if slot < 4 {
                            inputs_changed = true;
                            if value & 1 != 0 {
                                cache.from_cpu_pending |= 1 << slot;
                            } else {
                                cache.from_cpu_pending &= !(1 << slot);
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else if Some(idx) == self.irq_fabric.esp32c3.system_idx
            && (0x28..=0x34).contains(&aligned)
        {
            let slot = ((aligned - 0x28) / 4) as u8;
            if slot < 4 {
                if let Some(cache) = &mut self.irq_fabric.esp32c3.intc {
                    inputs_changed = true;
                    if value & 1 != 0 {
                        cache.from_cpu_pending |= 1 << slot;
                    } else {
                        cache.from_cpu_pending &= !(1 << slot);
                    }
                }
            }
        }

        // Write-choke re-aggregation: a routing-input change (INTC config or
        // FROM_CPU IPI) updates `irq_fabric.esp32c3.irq_lines` at the write instruction
        // instead of waiting for the next peripheral tick. At interval 1 the
        // tick-end rebuild recomputes the same mask before the CPU's next
        // interrupt check (byte-identical); at interval > 1 this removes the
        // up-to-one-interval delivery latency for yield/critical-section
        // transitions and lets a walk-free C3 bus keep IPI routing correct
        // with no per-cycle aggregation at all.
        if inputs_changed && self.irq_fabric.esp32c3.routing {
            self.recompute_esp32c3_irq_lines();
        }
    }

    /// ESP32-S3 twin of [`Self::sync_esp32c3_irq_cache_write`]: re-derive the
    /// routed per-core IRQ bitmap AT THE MMIO WRITE that changed an interrupt
    /// level, instead of waiting for the next peripheral tick.
    ///
    /// **Why this has to exist.** The routed mask (`pending_cpu_irqs`, what the
    /// Xtensa cores poll every instruction) used to be rebuilt in exactly one
    /// place: the per-tick aggregation. That is invisible while the engine ticks
    /// peripherals every cycle, and fatal the moment it does not. Two live paths
    /// do not:
    ///   * `peripheral_tick_interval > 1` — the browser's default on this bus
    ///     (`max_safe_tick_interval` → `RECOMMENDED_TICK_INTERVAL`);
    ///   * the dual-core coalesced idle batch (`plan.rs`, `SECONDARY_PARKED`),
    ///     which runs the PRO core up to 1024 instructions between ticks *even
    ///     at interval 1* while the APP core is WAITI-parked.
    ///
    /// ESP-IDF's `portYIELD_WITHIN_API()` is
    /// `esp_crosscore_int_send_yield(xPortGetCoreID())`: it rings its OWN core's
    /// `SYSTEM_CPU_INTR_FROM_CPU_n` doorbell from inside a critical section and
    /// relies on the interrupt landing the instant `portEXIT_CRITICAL` re-enables
    /// interrupts. Deferring that to the end of a 1024-instruction window lets
    /// `xQueueReceive`'s `for(;;)` come round again and call
    /// `vTaskPlaceOnEventList` a SECOND time for a task that is already on the
    /// list — `vListInsert` then links the item to itself, and the next insert
    /// walks that self-loop forever with the queue spinlock held while the other
    /// core spins in `spinlock_acquire`. A hard SMP deadlock, from nothing but
    /// interrupt-delivery latency.
    ///
    /// Same gating and the same cost profile as the C3 choke: only on a
    /// walk-DELETED bus (where the per-cycle walk no longer derives levels at
    /// all, so this recompute is the authoritative derivation rather than a
    /// mid-tick perturbation of walk-emitted state), only when S3 matrix routing
    /// is active, and only for a write that can actually move a level — a
    /// scheduler-driven peripheral, or the interrupt matrix itself (a MAP/ENABLE
    /// write re-routes every source). An ordinary register write pays nothing.
    pub(crate) fn sync_esp32s3_irq_write(&mut self, idx: usize) {
        #[cfg(feature = "event-scheduler")]
        {
            if !self.legacy_walk_disabled || !self.irq_fabric.esp32s3.routing {
                return;
            }
            let relevant = Some(idx) == self.irq_fabric.esp32s3.intmatrix_idx
                || self
                    .peripherals
                    .get(idx)
                    .is_some_and(|p| p.dev.uses_scheduler());
            if !relevant {
                return;
            }
            self.refresh_esp32s3_sched_sources();
            self.recompute_esp32s3_irq_lines();
        }
        #[cfg(not(feature = "event-scheduler"))]
        let _ = idx;
    }

    pub fn refresh_peripheral_index(&mut self) {
        self.rebuild_peripheral_ranges();
    }

    fn rebuild_legacy_tick_indices(&mut self) {
        self.legacy_tick_indices = self
            .peripherals
            .iter()
            .enumerate()
            .filter_map(|(index, p)| Self::legacy_tick_index_active(p).then_some(index))
            .collect();
    }

    pub(crate) fn refresh_legacy_tick_index(&mut self, idx: usize) -> bool {
        if self.legacy_walk_disabled {
            // Most MMIO stores on a walk-deleted bus cannot wake a legacy
            // peripheral. Reject them by cached index before calling trait
            // predicates; the common case stays cheap even on large buses.
            if !self
                .legacy_tick_candidate_mask
                .get(idx)
                .copied()
                .unwrap_or(false)
            {
                return false;
            }
            let active = self
                .peripherals
                .get(idx)
                .is_some_and(Self::legacy_tick_index_active);
            // If this write enables an indexed legacy tick, restore the walk
            // and its active set. Scheduler-capable fallbacks can be active
            // here when the event-scheduler feature is off. In that build the
            // full walker ignores deletion, but profiling still uses the cache.
            if active {
                self.rebuild_legacy_tick_indices();
                self.legacy_walk_disabled = false;
            }
            return active;
        }
        let active = self
            .peripherals
            .get(idx)
            .is_some_and(Self::legacy_tick_index_active);
        let pos = self.legacy_tick_indices.iter().position(|&i| i == idx);
        let was_active = pos.is_some();
        match (active, pos) {
            (true, None) => {
                self.legacy_tick_indices.push(idx);
                self.legacy_tick_indices.sort_unstable();
            }
            (false, Some(pos)) => {
                self.legacy_tick_indices.swap_remove(pos);
            }
            _ => {}
        }
        if active != was_active
            && self
                .legacy_tick_candidate_mask
                .get(idx)
                .copied()
                .unwrap_or(false)
        {
            self.recompute_walk_deletable();
        }
        active
    }

    /// Refresh the small set of dynamic models whose activity can depend on
    /// shared state changed by a different peripheral's MMIO write.
    pub(crate) fn refresh_legacy_tick_peer_write_observers(&mut self, changed_idx: usize) {
        for pos in 0..self.legacy_tick_peer_write_indices.len() {
            let idx = self.legacy_tick_peer_write_indices[pos];
            if idx != changed_idx && self.peripherals[idx].dev.legacy_tick_dynamic() {
                self.refresh_legacy_tick_index(idx);
            }
        }
    }

    pub(crate) fn refresh_bus_tick_index(&mut self, idx: usize) -> bool {
        // Fast reject: most C3 models never arm the bus-tick path. Avoid the
        // linear membership scan when the peripheral still reports inactive
        // and is not already tracked (the common steady-state write).
        let Some(p) = self.peripherals.get(idx) else {
            return false;
        };
        let active = p.dev.needs_bus_tick();
        let pos = self.bus_tick_indices.iter().position(|&i| i == idx);
        match (active, pos) {
            (true, None) => {
                self.bus_tick_indices.push(idx);
                self.bus_tick_indices.sort_unstable();
            }
            (false, Some(pos)) => {
                self.bus_tick_indices.remove(pos);
            }
            (false, None) => return false,
            _ => {}
        }
        active
    }

    /// Map a non-secure (TrustZone) peripheral alias address onto the secure
    /// window this bus actually maps, or return `addr` unchanged.
    ///
    /// A chip opts in by declaring `ns_alias_offset:` in its descriptor
    /// (nRF54L15: `0x1000_0000`). A firmware image built for the NS view then
    /// addresses `secure - offset` — `0x400D_8200` for P1, mapped at
    /// `0x500D_8200`. The translation is a FALLBACK, never an override: it fires
    /// only when `addr` maps to no peripheral and `addr + offset` does, so a
    /// real mapping — declared or not — is never shadowed, and an address that
    /// maps nowhere even after translation stays unmapped (which is what keeps
    /// the offset from leaking into a chip's unrelated address space).
    ///
    /// `None` on every chip without the field, so their hot path is one
    /// `Option` test.
    #[inline]
    pub(crate) fn resolve_ns_alias(&self, addr: u64) -> u64 {
        let Some(offset) = self.ns_alias_offset else {
            return addr;
        };
        if self.find_peripheral_index(addr).is_some() {
            return addr;
        }
        let translated = addr.wrapping_add(offset);
        if self.find_peripheral_index(translated).is_some() {
            translated
        } else {
            addr
        }
    }

    /// Rewrite an address inside a same-backing mirror
    /// (`NamedMemoryRange::alias_of`) onto its target, or return it unchanged.
    /// One `is_empty` test on every chip that declares no mirror.
    #[inline]
    pub fn resolve_mem_alias(&self, addr: u64) -> u64 {
        if self.mem_aliases.is_empty() {
            return addr;
        }
        for a in &self.mem_aliases {
            if addr >= a.start && addr < a.end {
                return a.target + (addr - a.start);
            }
        }
        addr
    }

    pub(crate) fn find_peripheral_index(&self, addr: u64) -> Option<usize> {
        // Canonical routing: among the windows CONTAINING `addr`, the one
        // with the GREATEST start wins (last-start-wins; equal starts resolve
        // to the last-registered entry). This makes routing a pure function
        // of the address.
        //
        // Hot path: reuse the last winning window when `addr` still falls
        // inside it AND no narrower (greater-start) window steals `addr`.
        // When the next sorted range starts after `addr`, that check is O(1).
        if self.peripheral_ranges.len() == self.peripherals.len() {
            // Negative cache: a known peripheral-free gap answers misses O(1).
            if let Some((gs, ge)) = self.last_gap.get() {
                if addr >= gs && addr < ge {
                    self.peripheral_hint.set(None);
                    return None;
                }
            }
            if let Some(route) = self.last_route.get() {
                if self.route_still_wins(route, addr) {
                    self.peripheral_hint.set(Some(route.3));
                    return Some(route.3);
                }
            }
        }
        self.find_peripheral_index_slow(addr)
    }

    /// Everything after a `last_route` hit, out of line (handover rule 2): a
    /// board that only ever touches one peripheral must not pay for the
    /// second-chance entry on every access. Inline, it cost the
    /// single-peripheral perf fixture +3 Ir/step on Xtensa batch.
    #[inline(never)]
    fn find_peripheral_index_slow(&self, addr: u64) -> Option<usize> {
        if self.peripheral_ranges.len() == self.peripherals.len() {
            let last = self.last_route.get();
            // Second chance: the window routed before the last one. Firmware
            // commonly alternates between two peripherals -- a literal load
            // from the flash window, then a UART status poll -- and with one
            // entry every access evicts the other and pays the full walk
            // (~100 Ir against ~44 on a hit, tier1/esp32.elf). Validated by
            // the same test as `last_route`, so routing stays a pure function
            // of the address; a hit swaps the two so both stay cached.
            if let Some(route) = self.prev_route.get() {
                if self.route_still_wins(route, addr) {
                    self.prev_route.set(last);
                    self.last_route.set(Some(route));
                    self.peripheral_hint.set(Some(route.3));
                    return Some(route.3);
                }
            }
        }

        let mut idx = None;
        let mut won: Option<(usize, u64, u64)> = None; // (range_ord, start, end)
        if self.peripheral_ranges.len() == self.peripherals.len() {
            let pos = self
                .peripheral_ranges
                .partition_point(|range| range.start <= addr);
            // Walk backwards through the candidate starts: the nearest
            // (greatest-start) window may have already ENDED below `addr`
            // while a broader, earlier-started window still covers it.
            for (ord, range) in self.peripheral_ranges[..pos].iter().enumerate().rev() {
                if addr < range.end {
                    idx = Some(range.index);
                    won = Some((ord, range.start, range.end));
                    break;
                }
            }
        } else {
            // Ranges index stale (mid-mutation, defensive only): validated
            // hint first, then a scan matching the canonical tie-break
            // (greatest base; max_by_key keeps the LAST of equal maxima,
            // i.e. the last-registered entry).
            idx = self.peripheral_hint.get().filter(|&i| {
                self.peripherals
                    .get(i)
                    .is_some_and(|p| Self::is_peripheral_addr(p, addr))
            });
            if idx.is_none() {
                idx = self
                    .peripherals
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| Self::is_peripheral_addr(p, addr))
                    .max_by_key(|&(_, p)| p.base)
                    .map(|(i, _)| i);
            }
        }

        self.peripheral_hint.set(idx);
        // The displaced winner becomes the second-chance entry.
        if let Some(old) = self.last_route.get() {
            self.prev_route.set(Some(old));
        }
        if let (Some(i), Some((ord, s, e))) = (idx, won) {
            self.last_route.set(Some((ord, s, e, i)));
        } else {
            self.last_route.set(None);
            // Miss: cache the surrounding peripheral-free gap. `pos` ranges
            // start <= addr and (since none covered `addr`) all end <= addr,
            // so the gap floor is their greatest end; the ceiling is the next
            // range's start. No window can cover any address in between.
            if self.peripheral_ranges.len() == self.peripherals.len() {
                let pos = self
                    .peripheral_ranges
                    .partition_point(|range| range.start <= addr);
                let floor = self.peripheral_ranges[..pos]
                    .iter()
                    .map(|r| r.end)
                    .max()
                    .unwrap_or(0);
                let ceil = self
                    .peripheral_ranges
                    .get(pos)
                    .map(|r| r.start)
                    .unwrap_or(u64::MAX);
                if floor <= addr && addr < ceil {
                    self.last_gap.set(Some((floor, ceil)));
                }
            }
        }
        idx
    }

    /// True when a cached `(range_ord, start, end, index)` route still wins
    /// `addr` under greatest-start-wins: `addr` is inside it, and no later
    /// range covers `addr` (O(1) when the next sorted range starts past
    /// `addr`, otherwise a scan of the possible nesting). The one validity
    /// test for both `last_route` and `prev_route`.
    #[inline]
    fn route_still_wins(&self, route: (usize, u64, u64, usize), addr: u64) -> bool {
        let (ord, start, end, _) = route;
        if addr < start || addr >= end {
            return false;
        }
        let next_start = self
            .peripheral_ranges
            .get(ord + 1)
            .map(|r| r.start)
            .unwrap_or(u64::MAX);
        next_start > addr || !self.narrower_after(ord, addr)
    }

    /// True if some range after `outer_ord` with `start > outer_start` covers
    /// `addr` (would beat the cached window under greatest-start-wins).
    fn narrower_after(&self, outer_ord: usize, addr: u64) -> bool {
        for range in self.peripheral_ranges.iter().skip(outer_ord + 1) {
            if range.start > addr {
                break;
            }
            // Containment is the whole test. Every range after `outer_ord` has
            // `start >= outer_start` (the sort is stable), and the loop above
            // already established `range.start <= addr` — so any such range
            // covering `addr` beats the cached one, by a greater start OR by
            // being the later-registered entry at an EQUAL start.
            //
            // This used to require `range.start > outer_start`, which silently
            // excluded the equal-start case and made the cached path disagree
            // with the cold path's backwards walk: `find_peripheral_index`
            // returned the later-registered narrow twin on a cold bus and the
            // broad window once anything else had been routed first. Same
            // address, same bus, answer depending on query history — while this
            // function's own contract is that routing is a pure function of the
            // address. Equal starts are exactly the SYSCON/apb_ctrl case.
            if addr < range.end {
                return true;
            }
        }
        false
    }

    pub fn find_peripheral_index_by_name(&self, name: &str) -> Option<usize> {
        self.peripherals.iter().position(|p| p.name == name)
    }

    /// **The** lab-air bind path (browser multi-chip + CLI private air).
    ///
    /// - nRF / BLE hear each other on the virtual airs
    /// - BG770A shares the nRF [`RfMedium`] for path-loss CSQ and the
    ///   [`SimMqttFabric`](crate::network::SimMqttFabric) for topic fan-out
    ///
    /// `node_id` labels radios / UE pose. Calling again rebinds to a new air
    /// (playground shared air replaces CLI private air deliberately).
    /// Move every BLE controller on this bus onto `air` — and nothing else
    /// (the nRF air and the cellular fabric stay where they are). A world's
    /// `ble_air` / `ble_central` interconnect uses this to give its nodes a
    /// private medium instead of the process-global one.
    pub fn attach_ble_air(&mut self, air: crate::peripherals::ble_air::BleAirBus) {
        for entry in &mut self.peripherals {
            entry.dev.attach_ble_air(air.clone());
        }
    }

    /// Put every IEEE 802.15.4 radio on this bus onto `air`.
    pub fn attach_ieee802154_air(
        &mut self,
        air: crate::peripherals::ieee802154_air::Ieee802154AirBus,
    ) {
        for entry in &mut self.peripherals {
            entry.dev.attach_ieee802154_air(air.clone());
        }
    }

    pub fn attach_lab_air(
        &mut self,
        node_id: &str,
        nrf_air: crate::peripherals::nrf52::radio::VirtualAirBus,
        ble_air: crate::peripherals::ble_air::BleAirBus,
        cellular: crate::network::SimMqttFabric,
    ) -> bool {
        use crate::peripherals::components::QuectelBg770a;
        use crate::peripherals::nrf52::radio::Nrf52Radio;
        use crate::peripherals::uart::Uart;
        self.lab_nrf_air = Some(nrf_air.clone());
        let medium = nrf_air.medium_slot();
        let mut joined = false;
        for entry in &mut self.peripherals {
            if let Some(radio) = entry
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Nrf52Radio>())
            {
                radio.set_air(nrf_air.clone());
                radio.set_node_id(node_id);
                joined = true;
            }
            // Every BLE controller, asked through the trait: an ESP32-C3
            // RW-BLE core, a LabWired `VirtualBle`, or whatever comes next.
            // This used to downcast to `Esp32c3Bt`, which silently left any
            // other controller on the process-global air — two labs in one
            // process would then hear each other.
            joined |= entry.dev.attach_ble_air(ble_air.clone());
            if let Some(uart) = entry
                .dev
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<Uart>())
            {
                for stream in uart.attached_streams.iter_mut() {
                    if let Some(modem) = stream
                        .as_any_mut()
                        .and_then(|a| a.downcast_mut::<QuectelBg770a>())
                    {
                        // One AirBus story: path-loss medium + cellular MQTT fabric.
                        modem.share_medium_slot(medium.clone());
                        modem.set_mqtt_net(cellular.clone());
                        // Always label the UE with the lab node id so multi-node
                        // fabric endpoints differ (device id is often both "modem").
                        modem.set_rf_node_id(node_id);
                        joined = true;
                    }
                }
            }
        }
        joined
    }

    /// Read the air actually bound to the radio, not the process-global trace.
    /// A lab member without a radio can still inspect its shared lab air.
    pub fn nrf_air(&self) -> Option<&crate::peripherals::nrf52::radio::VirtualAirBus> {
        self.peripherals
            .iter()
            .find_map(|entry| entry.dev.nrf_air())
            .or(self.lab_nrf_air.as_ref())
    }

    /// True if any Quectel BG770A modem stream is attached (needs lab AirBus).
    pub fn has_cellular_modem(&self) -> bool {
        use crate::peripherals::components::QuectelBg770a;
        use crate::peripherals::uart::Uart;
        for entry in &self.peripherals {
            let Some(any) = entry.dev.as_any() else {
                continue;
            };
            let Some(uart) = any.downcast_ref::<Uart>() else {
                continue;
            };
            for stream in &uart.attached_streams {
                if stream
                    .as_any()
                    .and_then(|a| a.downcast_ref::<QuectelBg770a>())
                    .is_some()
                {
                    return true;
                }
            }
        }
        false
    }

    /// True if any modem's SimMqttFabric has a publish on `topic`, optionally
    /// requiring `payload_contains` as a UTF-8 substring of the latest payload.
    pub fn mqtt_fabric_matches(&self, topic: &str, payload_contains: Option<&str>) -> bool {
        use crate::peripherals::components::QuectelBg770a;
        use crate::peripherals::uart::Uart;
        for entry in &self.peripherals {
            let Some(any) = entry.dev.as_any() else {
                continue;
            };
            let Some(uart) = any.downcast_ref::<Uart>() else {
                continue;
            };
            for stream in &uart.attached_streams {
                let Some(modem) = stream
                    .as_any()
                    .and_then(|a| a.downcast_ref::<QuectelBg770a>())
                else {
                    continue;
                };
                let fabric = modem.mqtt_net();
                if !fabric.has_publish_on(topic) {
                    continue;
                }
                match payload_contains {
                    None => return true,
                    Some(needle) => {
                        if let Some(payload) = fabric.last_payload_on(topic) {
                            if String::from_utf8_lossy(&payload).contains(needle) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }

    /// Mint a private lab AirBus trio and bind via [`Self::attach_lab_air`].
    /// Used by `from_config` (CLI) and multi-node `World` so there is exactly
    /// one bind API: `attach_lab_air`.
    pub fn attach_private_lab_air(&mut self, node_id: &str) {
        use crate::network::SimMqttFabric;
        use crate::peripherals::ble_air::BleAirBus;
        use crate::peripherals::nrf52::radio::VirtualAirBus;
        use crate::peripherals::rf_medium::{PathLossParams, RfMedium};
        let nrf = VirtualAirBus::new();
        nrf.attach_medium(RfMedium::new(1).with_params(PathLossParams::default()));
        let ble = BleAirBus::new();
        let cellular = SimMqttFabric::new();
        self.attach_lab_air(node_id, nrf, ble, cellular);
    }

    /// Attach a UART stream device (e.g. an inter-chip wire endpoint) to the
    /// UART peripheral registered under `uart_id`. This is the post-build
    /// counterpart to `AttachCtx::uart().attach_stream(..)`, used by
    /// `World::from_manifest` to wire cross-link endpoints between nodes.
    /// Errors if no such peripheral exists, it is not a UART, its host is
    /// exclusive, or the peer requires explicit exclusive attachment.
    pub fn attach_uart_stream_by_id(
        &mut self,
        uart_id: &str,
        dev: Box<dyn crate::peripherals::uart::UartStreamDevice>,
    ) -> anyhow::Result<()> {
        let idx = self
            .find_peripheral_index_by_name(uart_id)
            .ok_or_else(|| anyhow::anyhow!("no peripheral '{uart_id}'"))?;
        // Bind to the CAPABILITY, not a concrete struct. Downcasting to `Uart`
        // used to reject every family with its own UART model — an ESP32-C3's
        // `uart1` reported "is not a UART", so two C3s could not be linked at
        // all. Any model that implements `UartStreamHost` is wireable here.
        let uart = self.peripherals[idx]
            .dev
            .as_uart_stream_host()
            .ok_or_else(|| anyhow::anyhow!("peripheral '{uart_id}' is not a UART"))?;
        uart.try_attach_stream_device(dev)
            .map_err(|e| anyhow::anyhow!("peripheral '{uart_id}': {e}"))?;
        uart.detach_console_sink();
        // Stream attach can flip models that force walk when a peer is wired
        // (CanBus-style). Rebuild tick indices and recompute walk-deletion —
        // same seam as `attach_can_bus_by_id`. EspUart under event-scheduler
        // stays walk-free and polls peers from `on_event` / take_scheduled.
        self.rebuild_peripheral_ranges();
        self.recompute_walk_deletable();
        Ok(())
    }

    /// Put the named USART on a timed network link (see
    /// [`crate::network::timed_uart`]). Only the generic STM32 USART model has
    /// a timed mode; anything else is refused rather than silently left
    /// untimed.
    pub fn attach_timed_uart_by_id(
        &mut self,
        uart_id: &str,
        port: crate::network::timed_uart::TimedUartPort,
    ) -> anyhow::Result<()> {
        let idx = self
            .find_peripheral_index_by_name(uart_id)
            .ok_or_else(|| anyhow::anyhow!("no peripheral '{uart_id}'"))?;
        self.peripherals[idx]
            .dev
            .attach_timed_uart_port(port)
            .map_err(|e| anyhow::anyhow!("peripheral '{uart_id}': {e}"))?;
        self.rebuild_peripheral_ranges();
        self.recompute_walk_deletable();
        Ok(())
    }

    /// Attach one endpoint of a shared `CanBus` to an on-chip CAN controller or
    /// a CAN-capable device nested below an SPI controller.
    ///
    /// This is deliberately a post-build seam: system manifests build each
    /// node in isolation, while an environment manifest supplies the topology
    /// only after all of those buses exist. It rejects a missing identifier and
    /// any non-FDCAN device rather than silently routing a topology edge to a
    /// wrong peripheral.
    pub fn attach_can_endpoint_by_id(
        &mut self,
        can_id: &str,
        tx: std::sync::mpsc::Sender<crate::network::CanFrame>,
        rx: std::sync::mpsc::Receiver<crate::network::CanFrame>,
    ) -> anyhow::Result<()> {
        if can_id.trim().is_empty() {
            anyhow::bail!("CAN endpoint id must not be blank");
        }
        let mut channels = Some((tx, rx));
        let mut nested_owner = None;
        let named_peripheral = self.find_peripheral_index_by_name(can_id);
        if let Some(idx) = named_peripheral {
            let any = self.peripherals[idx]
                .dev
                .as_any_mut()
                .ok_or_else(|| anyhow::anyhow!("peripheral '{can_id}' is not a CAN controller"))?;
            if let Some(fdcan) = any.downcast_mut::<crate::peripherals::fdcan::Fdcan>() {
                let (tx, rx) = channels.take().expect("CAN channels are available");
                fdcan.attach_bus(tx, rx)?;
            } else if let Some(bxcan) = any.downcast_mut::<crate::peripherals::bxcan::BxCan>() {
                let (tx, rx) = channels.take().expect("CAN channels are available");
                bxcan.attach_bus(tx, rx)?;
            }
        }
        if channels.is_some() {
            let mut matched = false;
            for (peripheral_index, peripheral) in self.peripherals.iter_mut().enumerate() {
                let Some(any) = peripheral.dev.as_any_mut() else {
                    continue;
                };
                let devices: Option<&mut [Box<dyn crate::peripherals::spi::SpiDevice>]> =
                    if let Some(spi) = any.downcast_mut::<crate::peripherals::spi::Spi>() {
                        Some(&mut spi.attached_devices)
                    } else if let Some(spi) = any.downcast_mut::<crate::peripherals::esp32::spi::Esp32Spi>() {
                        Some(&mut spi.attached_devices)
                    } else if let Some(spi) = any.downcast_mut::<crate::peripherals::esp32c3::spi::Esp32c3Spi>() {
                        Some(spi.attached_devices_mut())
                    } else if let Some(spi) = any.downcast_mut::<crate::peripherals::esp32s3::gpspi::Esp32s3Spi>() {
                        Some(spi.attached_devices_mut())
                    } else if let Some(serial) = any.downcast_mut::<crate::peripherals::nrf52::serial_instance::Nrf52SerialInstance>() {
                        Some(serial.attached_spi_devices_mut())
                    } else {
                        None
                    };
                let Some(devices) = devices else { continue };
                if let Some(device) = devices
                    .iter_mut()
                    .find(|device| device.component_id() == Some(can_id))
                {
                    matched = true;
                    let (tx, rx) = channels
                        .take()
                        .expect("CAN endpoint ids are unique per system");
                    device.attach_can_bus(tx, rx).map_err(|error| {
                        anyhow::anyhow!(
                            "SPI device '{can_id}' cannot attach as CAN endpoint: {error}"
                        )
                    })?;
                    nested_owner = Some(peripheral_index);
                    break;
                }
            }
            if !matched {
                if named_peripheral.is_some() {
                    anyhow::bail!("peripheral '{can_id}' is not a CAN controller");
                }
                anyhow::bail!("no CAN endpoint '{can_id}'");
            }
        }
        // FDCAN is walk-free under `event-scheduler` until a CanBus endpoint is
        // attached (`scheduler_mode` is `event-scheduler && bus_rx.is_none()`).
        // from_config latches `legacy_walk_disabled` over the pre-attach set, so
        // without a recompute the multi-node bus stays walk-deleted and mpsc RX
        // never drains — world_can_bus / CanBus paths under cargo test --workspace
        // (feature-unified event-scheduler) receive zero frames.
        self.rebuild_peripheral_ranges();
        self.recompute_walk_deletable();
        if let Some(owner) = nested_owner {
            self.refresh_legacy_tick_index(owner);
            #[cfg(feature = "event-scheduler")]
            self.collect_scheduled_events(owner);
        }
        Ok(())
    }

    pub fn attach_can_bus_by_id(
        &mut self,
        can_id: &str,
        tx: std::sync::mpsc::Sender<crate::network::CanFrame>,
        rx: std::sync::mpsc::Receiver<crate::network::CanFrame>,
    ) -> anyhow::Result<()> {
        let idx = self
            .find_peripheral_index_by_name(can_id)
            .ok_or_else(|| anyhow::anyhow!("no peripheral '{can_id}'"))?;
        let any = self.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| anyhow::anyhow!("peripheral '{can_id}' is not an FDCAN"))?;
        let fdcan = any
            .downcast_mut::<crate::peripherals::fdcan::Fdcan>()
            .ok_or_else(|| anyhow::anyhow!("peripheral '{can_id}' is not an FDCAN"))?;
        fdcan.attach_bus(tx, rx)?;
        self.rebuild_peripheral_ranges();
        self.recompute_walk_deletable();
        Ok(())
    }

    /// Detach a single UART (by peripheral id) from the shared console TX sink.
    ///
    /// `attach_uart_tx_sink` wires the human-readable serial monitor to *every*
    /// UART on the bus. A UART used as an inter-chip cross-link (see
    /// `attach_uart_stream_by_id` + `VirtualWireEndpoint`) carries raw protocol
    /// octets (e.g. IO-Link M-sequences), not console text — letting those bytes
    /// into the serial monitor floods it with binary garbage that looks
    /// identical on both peers. Calling this after wiring a cross-link keeps the
    /// protocol bytes out of the console while leaving them in the UART trace
    /// (the protocol analyzers read `trace_snapshot`, not the sink).
    pub fn detach_uart_sink_by_id(&mut self, uart_id: &str) -> anyhow::Result<()> {
        let idx = self
            .find_peripheral_index_by_name(uart_id)
            .ok_or_else(|| anyhow::anyhow!("no peripheral '{uart_id}'"))?;
        let any = self.peripherals[idx]
            .dev
            .as_any_mut()
            .ok_or_else(|| anyhow::anyhow!("peripheral '{uart_id}' is not introspectable"))?;
        let uart = any
            .downcast_mut::<crate::peripherals::uart::Uart>()
            .ok_or_else(|| anyhow::anyhow!("peripheral '{uart_id}' is not a UART"))?;
        uart.set_sink(None, false);
        Ok(())
    }

    /// Return the `(base, size)` of the peripheral the bus router would dispatch
    /// `addr` to, using the same last-start-wins binary-search logic as
    /// [`read_u32`] / [`write_u32`]. Unlike `iter().find()`, this correctly
    /// resolves overlapping entries where a narrower, later-registered twin
    /// (e.g. `uart0_s3`) shadows a broader catch-all stub (e.g. `low_mmio`)
    /// that has an equal or lower base address.
    pub fn resolve_window(&self, addr: u64) -> Option<(u64, u64)> {
        let idx = self.find_peripheral_index(addr)?;
        let p = &self.peripherals[idx];
        Some((p.base, p.size))
    }

    /// Smallest registered window start STRICTLY greater than `addr`, if any.
    ///
    /// Together with [`resolve_window`] this bounds the contiguous span from
    /// `addr` that is guaranteed to dispatch to the same peripheral entry:
    /// past the next window start, a narrower layered twin may take over even
    /// though `addr`'s own window continues underneath (last-start-wins).
    /// The SVD coverage probe uses this to keep its baseline samples inside
    /// the service region of the peripheral under probe.
    pub fn next_window_start(&self, addr: u64) -> Option<u64> {
        if self.peripheral_ranges.len() == self.peripherals.len() {
            let pos = self
                .peripheral_ranges
                .partition_point(|range| range.start <= addr);
            return self.peripheral_ranges.get(pos).map(|r| r.start);
        }
        self.peripherals
            .iter()
            .map(|p| p.base)
            .filter(|&b| b > addr)
            .min()
    }

    /// Translate a Cortex-M bit-band alias address to (physical_byte_addr, bit_index).
    ///
    /// Peripheral bit-band: alias 0x42000000–0x43FFFFFF → physical 0x40000000–0x400FFFFF
    /// SRAM bit-band:       alias 0x22000000–0x23FFFFFF → physical 0x20000000–0x200FFFFF
    ///
    /// Each alias *word* (4 bytes, naturally aligned) represents one physical bit.
    ///
    /// The caller must check [`Self::bit_band_target_is_mapped`] before honouring
    /// the translation: the alias window is architectural, but the vendor memory
    /// map wins inside it (see that function).
    pub(crate) fn bit_band_translate(addr: u64) -> Option<(u64, u8)> {
        let (phys_base, alias_base) = if (0x42000000..0x44000000).contains(&addr) {
            (0x40000000u64, 0x42000000u64)
        } else if (0x22000000..0x24000000).contains(&addr) {
            (0x20000000u64, 0x22000000u64)
        } else {
            return None;
        };
        let offset = addr - alias_base;
        let bit_word = offset / 4; // each alias word = 1 physical bit
        let phys_byte = phys_base + bit_word / 8;
        let bit = (bit_word % 8) as u8;
        Some((phys_byte, bit))
    }

    /// Whether a bit-band alias target is actually backed by memory or a
    /// peripheral, so the alias decode is meaningful for THIS chip.
    ///
    /// ARMv7-M reserves 0x4200_0000–0x43FF_FFFF as the peripheral bit-band
    /// alias of 0x4000_0000–0x400F_FFFF, but the alias is implementation
    /// defined and a vendor is free to decode real peripherals inside it. The
    /// ATSAMD51 does exactly that — SERCOM3 sits at 0x4200_1000 and QSPI at
    /// 0x4200_3400 (DS60001507 §7.2). Decoding those as aliases rewrote them
    /// into unmapped physical bytes (QSPI's base became 0x4000_01A0) and the
    /// whole window answered `MemoryViolation`, which is how the SAMD51
    /// register-compliance and conformance gates went red.
    ///
    /// So translate only when the target byte exists here: a genuine alias of
    /// SRAM, flash, an `extra_mem` window or a peripheral register. Otherwise
    /// the address is ordinary and normal routing answers it.
    pub(crate) fn bit_band_target_is_mapped(&self, phys: u64) -> bool {
        self.ram.read_u8(phys).is_some()
            || self.flash.read_u8(phys).is_some()
            || self.extra_mem.iter().any(|m| m.read_u8(phys).is_some())
            || (self.flash_boot_alias
                && self.flash.base_addr != 0
                && phys < self.flash.data.len() as u64)
            || self.find_peripheral_index(phys).is_some()
    }
}
