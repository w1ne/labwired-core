// SPDX-License-Identifier: MIT
//! A run-long change-point channel stamped by the bus clock, for a device that
//! learns its value outside the co-simulation step.

use super::trace::{record_change, AnalogSeriesChannel, DEFAULT_SERIES_POINTS};
use crate::telemetry::cycles_to_ns;
use crate::CycleClock;

#[derive(Debug)]
pub struct ClockedSeries {
    clock: CycleClock,
    hz: u64,
    channel: AnalogSeriesChannel,
}

impl ClockedSeries {
    /// `None` when the clock is unknown (`hz == 0`): a time is never guessed.
    pub fn new(name: String, unit: &str, clock: CycleClock, hz: u64) -> Option<Self> {
        let channel = AnalogSeriesChannel {
            name,
            unit: unit.to_owned(),
            points: Vec::new(),
            dropped: 0,
        };
        (hz > 0).then_some(Self { clock, hz, channel })
    }

    /// Record `value` at the present simulated time.
    pub fn record(&mut self, value: f64) {
        if let Some(now) = cycles_to_ns(self.clock.now(), self.hz) {
            record_change(&mut self.channel, DEFAULT_SERIES_POINTS, now, value);
        }
    }

    /// The channel so far and the simulated time it covers.
    pub fn snapshot(&self) -> Option<(AnalogSeriesChannel, u64)> {
        let end_ns = cycles_to_ns(self.clock.now(), self.hz)?;
        Some((self.channel.clone(), end_ns))
    }
}
