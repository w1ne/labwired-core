// SPDX-License-Identifier: MIT

use crate::{bus::SystemBus, Peripheral, SimResult};
use std::sync::{
    atomic::{AtomicBool, Ordering::SeqCst},
    Arc,
};

// MCUXpresso fsl_clock.h, CLOCK_ControlGate. LPCG uses
// DIRECT.ON and STATUS0.ON. Model immediate acknowledgement only.
#[derive(Debug)]
struct Gate(Arc<AtomicBool>);

impl Peripheral for Gate {
    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(match offset {
            0 | 0x10 => self.0.load(SeqCst) as u8,
            _ => 0,
        })
    }
    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        if offset == 0 {
            self.0.store(value & 1 != 0, SeqCst);
        }
        Ok(())
    }
    fn peek(&self, offset: u64) -> Option<u8> {
        self.read(offset).ok()
    }
    fn needs_legacy_walk(&self) -> bool {
        false
    }
}

/// Preloaded applications start clocked. Both CPUs see the same CCM.
pub(crate) fn connect(
    a: &mut SystemBus,
    b: &mut SystemBus,
    name: &str,
    index: u64,
) -> Arc<AtomicBool> {
    let gate = Arc::new(AtomicBool::new(true));
    for bus in [a, b] {
        bus.replace_or_add_peripheral_at(
            name,
            0x40cc_6000 + index * 0x20,
            0x20,
            None,
            Box::new(Gate(gate.clone())),
        );
    }
    gate
}
