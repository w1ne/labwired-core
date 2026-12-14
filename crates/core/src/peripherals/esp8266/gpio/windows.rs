// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

use super::*;

/// The `gpio` window (`0x6000_0300`): the chip's [`PinPort`].
#[derive(Debug)]
pub struct Esp8266Gpio {
    pub(super) pads: SharedPads,
    watch: IrqLevelWatch,
}

/// The `io_mux` window (`0x6000_0800`).
#[derive(Debug)]
pub struct Esp8266IoMux {
    pads: SharedPads,
}

/// The `rtc` window (`0x6000_0700`): GPIO16 plus RTC register storage.
#[derive(Debug)]
pub struct Esp8266Rtc {
    pads: SharedPads,
}

/// One pad bank and its three windows.
pub fn new_pad_windows() -> (Esp8266Gpio, Esp8266IoMux, Esp8266Rtc) {
    let pads: SharedPads = Arc::default();
    (
        Esp8266Gpio {
            pads: pads.clone(),
            watch: IrqLevelWatch::default(),
        },
        Esp8266IoMux { pads: pads.clone() },
        Esp8266Rtc { pads },
    )
}

/// `Peripheral` read/write plumbing shared by the three windows: word
/// registers, byte access merged into the word.
macro_rules! word_window {
    ($read:ident, $write:ident) => {
        fn has_zero_tick_cycle_cost(&self) -> bool {
            true
        }
        fn peek(&self, offset: u64) -> Option<u8> {
            self.read(offset).ok()
        }
        fn read(&self, offset: u64) -> SimResult<u8> {
            let v = lock(&self.pads).$read(offset & !3);
            Ok((v >> ((offset & 3) * 8)) as u8)
        }
        fn read_u32(&self, offset: u64) -> SimResult<u32> {
            Ok(lock(&self.pads).$read(offset & !3))
        }
        fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
            let word = offset & !3;
            let shift = (offset & 3) * 8;
            let mut pads = lock(&self.pads);
            let old = pads.$read(word);
            pads.$write(word, (old & !(0xFF << shift)) | (u32::from(value) << shift));
            Ok(())
        }
        fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
            lock(&self.pads).$write(offset & !3, value);
            Ok(())
        }
    };
}

impl Peripheral for Esp8266IoMux {
    word_window!(mux_read, mux_write);
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }
}

impl Peripheral for Esp8266Rtc {
    word_window!(rtc_read, rtc_write);
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn legacy_tick_active(&self) -> bool {
        false
    }
}

impl Esp8266Gpio {
    fn irq_line(&self) -> bool {
        lock(&self.pads).irq_line()
    }

    /// Subscribe an observer to firmware-driven pad changes.
    pub fn add_observer(&mut self, obs: Arc<dyn GpioObserver>) {
        lock(&self.pads).observers.push(obs);
    }
}

impl Peripheral for Esp8266Gpio {
    word_window!(gpio_read, gpio_write);

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        lock(&self.pads).clock = clock;
    }
    fn i2c_slave_host(&mut self) -> Option<&mut dyn crate::peripherals::device::I2cSlaveHost> {
        Some(self)
    }
    fn register_esp_gpio_observer(&mut self, observer: Arc<dyn GpioObserver>) -> bool {
        self.add_observer(observer);
        true
    }
    fn gpio_register_banks(&self) -> &[crate::peripherals::gpio::GpioRegisterBank] {
        use crate::peripherals::gpio::GpioRegisterBank;
        // GPIO16 lives in the RTC block, so only GPIO0..15 are a register bank.
        &[GpioRegisterBank {
            first_pad: 0,
            pad_count: 16,
            input: GPI,
            output: GPO,
        }]
    }
    fn read_gpio_input(&self, pin: u8) -> Option<bool> {
        lock(&self.pads).input(pin)
    }
    fn read_gpio_input_word(&self) -> u32 {
        lock(&self.pads).levels()
    }
    fn read_gpio_output(&self, pin: u8) -> Option<bool> {
        let pads = lock(&self.pads);
        match pin {
            16 => Some(pads.gp16o & 1 != 0),
            p if p < 16 => Some(pads.gpo & (1 << p) != 0),
            _ => None,
        }
    }
    fn read_gpio_latch(&self, pin: u8) -> Option<bool> {
        self.read_gpio_output(pin)
    }
    fn read_gpio_is_output(&self, pin: u8) -> Option<bool> {
        let pads = lock(&self.pads);
        match pin {
            16 => Some(pads.gp16e & 1 != 0),
            p if p < 16 => Some(pads.gpe & (1 << p) != 0),
            _ => None,
        }
    }
    fn gpio_routing(&self, pin: u8) -> Option<crate::peripherals::gpio::GpioRouting> {
        use crate::peripherals::gpio::{GpioMode, GpioRouting};
        let output = self.read_gpio_is_output(pin)?;
        Some(GpioRouting {
            mode: if output {
                GpioMode::Output
            } else {
                GpioMode::Input
            },
            func: (pin == 16).then(|| "RTC_GPIO16".to_string()),
        })
    }
    fn pins(&self) -> Option<&dyn PinPort> {
        Some(self)
    }
    fn pins_mut(&mut self) -> Option<&mut dyn PinPort> {
        Some(self)
    }

    // Interrupt line 4: level, on the walk and on the scheduler.
    fn tick(&mut self) -> PeripheralTickResult {
        PeripheralTickResult {
            explicit_irqs: self.irq_line().then(|| vec![GPIO_INUM]),
            ..Default::default()
        }
    }
    fn uses_scheduler(&self) -> bool {
        true
    }
    fn matrix_irq_sources_into(&self, out: &mut Vec<u32>) {
        if self.irq_line() {
            out.push(GPIO_INUM);
        }
    }
    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        let level = self.irq_line();
        self.watch
            .take(level)
            .map(|token| vec![(0, token)])
            .unwrap_or_default()
    }
}

/// The `gpio` window delegates every pad question to the shared bank.
impl PinPort for Esp8266Gpio {
    fn pin_count(&self) -> u8 {
        PAD_COUNT
    }
    fn driver(&self, pin: u8) -> Option<PadDriver> {
        lock(&self.pads).driver(pin)
    }
    fn external(&self, pin: u8) -> External {
        lock(&self.pads).external(pin)
    }
    fn set_external(&mut self, pin: u8, ext: External) -> Option<InputChange> {
        lock(&self.pads).set_external(pin, ext)
    }
    fn input(&self, pin: u8) -> Option<bool> {
        lock(&self.pads).input(pin)
    }
    fn level(&self, pin: u8) -> Option<bool> {
        lock(&self.pads).level(pin)
    }
    fn install_watch(&mut self, watch: Option<PadWatch>) -> bool {
        lock(&self.pads).install_watch(watch)
    }
    fn take_watch(&mut self) -> Option<PadWatch> {
        lock(&self.pads).take_watch()
    }
    fn put_watch(&mut self, watch: PadWatch) {
        lock(&self.pads).put_watch(watch)
    }
}
