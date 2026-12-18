// SPDX-License-Identifier: MIT
//! ESP32-S31 fast-boot register subset. Header names below refer to
//! ESP-IDF release/v6.2 components/soc/esp32s31/register/soc.
//! No cache timing, flash programming, fuse burning or watchdog countdown.
use crate::{Peripheral, SimResult};
use labwired_config::PeripheralConfig;

pub fn try_build(kind: &str, cfg: &PeripheralConfig) -> Option<Box<dyn Peripheral>> {
    Some(match kind {
        "esp32s31_gpio" => Box::new(crate::peripherals::esp32c3::gpio::Esp32c3Gpio::for_esp32s31()),
        // uart_reg.h FIFO..CONF1, FSM_STATUS +0x70 and REG_UPDATE +0x98.
        "esp32s31_uart" => Box::new(
            crate::peripherals::esp_uart::EspUart::new_with_cpu_clock(
                cfg.config
                    .get("echo_stdout")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                cfg.irq?,
                320_000_000,
            )
            .with_uart_sclk_hz(40_000_000)
            .with_c6_reg_map(),
        ),
        "esp32s31_regs" | "esp32s31_efuse" => {
            let mut r = Registers::new(cfg.base_address);
            if kind == "esp32s31_efuse" {
                // efuse_reg.h RD_MAC_SYS0/1, local unicast 02:00:00:00:00:01.
                // RD_MAC_SYS3 WAFER_VERSION_{MAJOR,MINOR} [23:18] = rev 0.
                // S31 has no DIS_APP_CPU field. IDF esp_chip_info sets cores=2.
                r.words[0x50 / 4] = 1;
                r.words[0x54 / 4] = 0x0200;
                // RD_USR_DATA0..7, efuse/esp32s31/esp_efuse_table.csv BLK3.
                if let Some(bytes) = cfg.config.get("user_data").and_then(|v| v.as_sequence()) {
                    for (i, b) in bytes.iter().take(32).enumerate() {
                        r.words[0x88 / 4 + i / 4] |=
                            (u8::try_from(b.as_u64()?).ok()? as u32) << (8 * (i % 4));
                    }
                }
            }
            Box::new(r)
        }
        _ => return None,
    })
}

#[derive(Debug)]
struct Registers {
    base: u64,
    words: Vec<u32>,
    clock: crate::CycleClock,
    analog: std::collections::BTreeMap<u16, u8>,
}
impl Registers {
    fn new(base: u64) -> Self {
        let mut words = vec![0; 1024];
        // hp_sys_clkrst_reg.h FLASH_CTRL0: SYS, PLL and CORE gates,
        // SRC_SEL=2 (CPLL), DIV_NUM=3. hal/mspi_ll.h 80 MHz handoff.
        if base == 0x20587024 {
            words[(0x64 - 0x24) / 4] = 0x7c1;
        }
        if base == 0x20701000 {
            // lp_clkrst_reg.h HPCORE{0,1}_RESET_CAUSE[6:1], HP_CLK_CTRL
            // CLK_XTAL_FREQ[6:0]. reset_reasons.h RESET_REASON_CHIP_POWER_ON.
            words[0x30 / 4] = 2;
            words[0x34 / 4] = 2;
            words[0x48 / 4] = 40;
        }
        Self {
            base,
            words,
            clock: Default::default(),
            analog: Default::default(),
        }
    }

    // include/modem/i2c_ana_mst_reg.h I2C{0,1}_CTRL REGI2C_RTC_*
    // BUSY[25] clears immediately. WR_CNTL[24], DATA[23:16], ADDR and SLAVE_ID.
    fn analog_transaction(&mut self, cmd: u32) -> u32 {
        let key = cmd as u16;
        if cmd & (1 << 24) != 0 {
            let data = (cmd >> 16) as u8;
            self.analog.insert(key, data);
            // soc/regi2c_lp_bias.h: ULP slave 0x61 IR_RESETB[0] starts
            // OCode calibration. O_DONE_FLAG and BG_O_DONE_FLAG in register 3.
            if key == 0x61 {
                self.analog.insert(0x361, if data & 1 != 0 { 9 } else { 0 });
            }
        }
        (cmd & 0x0100_ffff) | (u32::from(*self.analog.get(&key).unwrap_or(&0)) << 16)
    }

    fn sample(&self, o: u64) -> u32 {
        let v = self.words[o as usize / 4];
        match self.base + o {
            // cache_reg.h LOCK_CTRL.LOCK_DONE, SYNC_CTRL.SYNC_DONE and
            // L1_{ICACHE0,ICACHE1,DCACHE}_{PRELOAD,AUTOLOAD}_CTRL.DONE.
            0x2c00008c => (v & !3) | 4,
            0x2c00009c => (v & !15) | 16,
            0x2c0000ac | 0x2c0000b8 | 0x2c0000dc | 0x2c0000e8 | 0x2c0000fc | 0x2c000138 => v | 2,
            // hp_sys_clkrst_reg.h ANA_PLL_CTRL0.CPU_PLL_CAL_END
            0x20587174 => v | 4,
            _ => v,
        }
    }
    fn store(&mut self, offset: u64, mut value: u32) {
        // All bases from reg_base.h. Decode absolute addresses so the
        // SMP gate and doorbells can occupy holes in the system banks.
        match self.base + offset {
            0x2071502c..=0x2071518c => return, // efuse_reg.h RD_* shadow
            // cache_reg.h L1_CACHE_FREEZE_CTRL: each EN has DONE two bits up.
            0x2c000030 => {
                let en = value & 0x11111;
                value = (value & !0x44444) | (en << 2);
            }
            // hp_sys_clkrst_reg.h ROOT_CLK_CTRL0.SOC_CLK_UPDATE (WTC)
            0x20587014 => value &= !1,
            0x2010f800 | 0x2010f804 => value = self.analog_transaction(value),
            // timer_group_reg.h RTCCALICFG START, MAX, RDY and
            // RTCCALICFG1 VALUE[31:7]. RC_SLOW only. clk_tree_defs.h:
            // count 40 MHz crystal periods during MAX cycles at 136 kHz.
            0x20580068 | 0x20581068 => {
                value &= !(1 << 15);
                if value >> 31 != 0 {
                    let cycles = (value >> 16) & 0x7fff;
                    self.words[0x6c / 4] = (cycles * 40000 / 136) << 7;
                    value |= 1 << 15;
                }
            }
            // rtc_timer_reg.h UPDATE.MAIN_TIMER_UPDATE captures the 48-bit
            // slow clock into MAIN_BUF0_LOW/HIGH.
            0x20800010 if value & (1 << 27) != 0 => {
                let ticks = u128::from(self.clock.now()) * 136000 / 320000000;
                self.words[0x14 / 4] = ticks as u32;
                self.words[0x18 / 4] = (ticks >> 32) as u32 & 0xffff;
                value &= !(1 << 27);
            }
            // spi1_mem_c_reg.h CMD FLASH_RDID/USR, USER2.USR_COMMAND_VALUE,
            // W0. JEDEC EF 40 18 (16 MiB), status register idle.
            0x20501000 => {
                let op = self.words[0x20 / 4] & 0xff;
                if value & (1 << 28) != 0 || (value & (1 << 18) != 0 && op == 0x9f) {
                    self.words[0x58 / 4] = 0x1840ef;
                } else if value & (1 << 18) != 0 && op == 5 {
                    self.words[0x58 / 4] = 0;
                }
                value = 0;
            }
            // spi_mem_c_reg.h, spi_mem_s_reg.h, spi1_mem_s_reg.h CMD.USR.
            0x20500000 | 0x20502000 | 0x20503000 => value &= !(1 << 18),
            _ => {}
        }
        self.words[offset as usize / 4] = value;
    }
}
impl Peripheral for Registers {
    fn attach_cycle_clock(&mut self, clock: crate::CycleClock) {
        self.clock = clock;
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
    fn read(&self, o: u64) -> SimResult<u8> {
        Ok((self.read_u32(o & !3)? >> (8 * (o % 4))) as u8)
    }
    fn write(&mut self, o: u64, v: u8) -> SimResult<()> {
        let shift = 8 * (o % 4);
        self.store(
            o & !3,
            (self.words[o as usize / 4] & !(255 << shift)) | ((v as u32) << shift),
        );
        Ok(())
    }
    fn read_u32(&self, o: u64) -> SimResult<u32> {
        Ok(self.sample(o))
    }
    fn write_u32(&mut self, o: u64, v: u32) -> SimResult<()> {
        self.store(o, v);
        Ok(())
    }
}
