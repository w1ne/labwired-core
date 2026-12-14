// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Arduino Wire on the default NodeMCU pins. The ESP8266 has no I2C
//! controller. Connect slaves to `gpio` and decode the actual GPES/GPEC
//! transitions from core_esp8266_si2c.cpp. A slave can only pull SDA low.

use super::{lock, Esp8266Gpio};
use crate::peripherals::device::{I2cDevice, I2cSlaveHost};

pub(super) const SDA: u8 = 4;
const SCL: u8 = 5;

impl I2cSlaveHost for Esp8266Gpio {
    fn attach_slave(&mut self, device: Box<dyn I2cDevice>) {
        lock(&self.pads).wire.devices.push(device);
    }

    fn attach_slave_with_route(
        &mut self,
        device: Box<dyn I2cDevice>,
        route: Option<&std::collections::BTreeMap<String, String>>,
    ) -> anyhow::Result<()> {
        if let Some(route) = route.filter(|r| !r.is_empty()) {
            anyhow::ensure!(
                route.get("sda").is_some_and(|s| s == "gpio:4")
                    && route.get("scl").is_some_and(|s| s == "gpio:5"),
                "ESP8266 Wire requires SDA gpio:4 and SCL gpio:5"
            );
        }
        self.attach_slave(device);
        Ok(())
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Receive {
        address: bool,
    },
    SlaveAck {
        read: bool,
    },
    Send,
    MasterAck,
}

#[derive(Default)]
pub(super) struct Wire {
    devices: Vec<Box<dyn I2cDevice>>,
    selected: Option<usize>,
    phase: Phase,
    byte: u8,
    bits: u8,
    pub(super) sda_low: bool,
}

impl Wire {
    pub(super) fn attached(&self) -> bool {
        !self.devices.is_empty()
    }

    pub(super) fn edge(&mut self, old: u32, new: u32) {
        let sda = new & (1 << SDA) != 0;
        let scl = new & (1 << SCL) != 0;
        if (old ^ new) & (1 << SCL) != 0 {
            if scl {
                self.sample(sda);
            } else {
                // Change data only while SCL is low, including both ACKs.
                self.sda_low = match self.phase {
                    Phase::SlaveAck { .. } => self.selected.is_some(),
                    Phase::Send => self.byte & (0x80 >> self.bits) == 0,
                    _ => false,
                };
            }
        } else if scl && (old ^ new) & (1 << SDA) != 0 {
            if sda {
                if let Some(i) = self.selected.take() {
                    self.devices[i].stop();
                }
                self.phase = Phase::Idle;
            } else {
                self.bits = 0;
                self.byte = 0;
                self.phase = Phase::Receive { address: true };
            }
        }
    }

    fn send_byte(&mut self, index: usize) {
        self.byte = self.devices[index].read();
        self.bits = 0;
        self.phase = Phase::Send;
    }

    fn sample(&mut self, sda: bool) {
        match self.phase {
            Phase::Idle => {}
            Phase::Receive { address } => {
                self.byte = (self.byte << 1) | u8::from(sda);
                self.bits += 1;
                if self.bits < 8 {
                    return;
                }
                if address {
                    let addr = self.byte >> 1;
                    self.selected = self.devices.iter().position(|d| d.claims_address(addr));
                    if let Some(i) = self.selected {
                        self.devices[i].select_address(addr);
                        self.devices[i].start();
                    }
                } else if let Some(i) = self.selected {
                    self.devices[i].write(self.byte);
                }
                self.phase = Phase::SlaveAck {
                    read: address && sda,
                };
            }
            Phase::SlaveAck { read } => match self.selected {
                None => self.phase = Phase::Idle,
                Some(i) if read => self.send_byte(i),
                Some(_) => {
                    self.byte = 0;
                    self.bits = 0;
                    self.phase = Phase::Receive { address: false };
                }
            },
            Phase::Send => {
                self.bits += 1;
                if self.bits == 8 {
                    self.phase = Phase::MasterAck;
                }
            }
            Phase::MasterAck => {
                if let Some(i) = self.selected.filter(|_| !sda) {
                    self.send_byte(i);
                } else {
                    self.phase = Phase::Idle;
                }
            }
        }
    }
}
