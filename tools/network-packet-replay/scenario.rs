// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! Scenario inputs: the fixed fleet schedule and the opt-in RF file.
use crate::air::{CsmaCa, Ieee802154AirBus, RadioPhy};
use serde::Deserialize;

pub const SECOND: u64 = 1_000_000_000;
pub const CHANNEL: u32 = 11;
pub const PAN: u16 = 0xABCD;
pub const DATA_LEN: usize = 39;
pub const ACK_GUARD_NS: u64 = 16_000;
pub const BINS: usize = 60;
// Scheduler event kinds.
pub const TX: u32 = 0;
pub const RETRY: u32 = 1;
pub const COMPLETE: u32 = 2;
pub const RETRY_COMPLETE: u32 = 3;
pub const CCA: u32 = 4;

#[derive(Clone, Copy)]
pub struct Config {
    pub key: &'static str,
    pub sensors: usize,
    pub routers: usize,
    pub duration_ns: u64,
    pub period_ns: u64,
    pub fault_start_ns: u64,
    pub fault_end_ns: u64,
    /// Cells whose channel the scenario blacks out. On a shared RF medium
    /// the blackout covers that channel, so it can reach more cells.
    pub affected_cells: usize,
    pub max_retries: u8,
    pub retry_delay_ns: u64,
}
impl Config {
    pub fn full(key: &'static str, sensors: usize, period_s: u64) -> Option<Self> {
        let routers = 25;
        if sensors == 0 || sensors > 60_000 || sensors % routers != 0 {
            return None;
        }
        // Each blackout must contain whole rounds. The event token has 13 round bits.
        if period_s == 0 || 3600 % period_s != 0 || 36_000 / period_s > 8192 {
            return None;
        }
        let period_ns = period_s * SECOND;
        let gap = period_ns / (sensors / routers) as u64;
        Some(Self {
            key,
            sensors,
            routers,
            duration_ns: 36_000 * SECOND,
            period_ns,
            fault_start_ns: 7200 * SECOND,
            fault_end_ns: 10_800 * SECOND,
            affected_cells: if key == "healthy" { 0 } else { 5 },
            max_retries: u8::from(key == "retry"),
            retry_delay_ns: 3600 * SECOND + gap / 2,
        })
    }
}

#[derive(Deserialize, serde::Serialize, Clone, Copy, Debug)]
#[serde(deny_unknown_fields)]
pub struct RouterOutage {
    pub cell: usize,
    pub start_ns: u64,
    pub end_ns: u64,
}

/// A temporary reciprocal path loss between one sensor and its router.
#[derive(Deserialize, serde::Serialize, Clone, Copy, Debug)]
#[serde(deny_unknown_fields)]
pub struct LinkWindow {
    pub sensor: usize,
    pub start_ns: u64,
    pub end_ns: u64,
    pub loss_db: i16,
}

/// Opt-in RF medium. Every value is a caller input with stated provenance;
/// the replay supplies no default calibration.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct RfConfig {
    pub provenance: String,
    pub capture_margin_db: f64,
    pub sensor_radio: RadioPhy,
    pub router_radio: RadioPhy,
    /// IEEE 802.15.4 2.4-GHz channel (11..=26) of each cell.
    pub cell_channels: Vec<u32>,
    /// Signed frequency error of each cell's reporting clock.
    pub cell_clock_ppm: Option<Vec<i16>>,
    /// Adjacent sensors per cell releasing a sample at the same local deadline.
    pub burst_size: Option<usize>,
    pub router_outage: Option<RouterOutage>,
    pub link_window: Option<LinkWindow>,
    /// Sensor <-> own router, both directions.
    pub intra_cell_loss_db: i16,
    /// Between two sensors of one cell; `null` makes them hidden terminals.
    pub sensor_to_sensor_loss_db: Option<i16>,
    /// `[from cell][to cell]` loss between any radios of two cells; `null`
    /// is no coupling. The diagonal must be `null`.
    pub inter_cell_loss_db: Vec<Vec<Option<i16>>>,
    /// Unslotted CSMA-CA before every data frame; `null` sends at the slot.
    pub csma: Option<CsmaCa>,
    /// Seeds the deterministic backoff draws.
    pub seed: u64,
}
impl RfConfig {
    pub fn validate(&self, routers: usize) -> Result<(), String> {
        let loss_ok = |l: i16| l >= 0;
        if self.provenance.trim().is_empty() {
            return Err("rf config needs a provenance statement".into());
        }
        if !(self.capture_margin_db.is_finite() && self.capture_margin_db >= 0.0) {
            return Err("capture_margin_db must be finite and non-negative".into());
        }
        if self
            .cell_clock_ppm
            .as_ref()
            .is_some_and(|v| v.len() != routers)
        {
            return Err(format!("cell_clock_ppm needs {routers} frequency offsets"));
        }
        if self.cell_channels.len() != routers
            || self.cell_channels.iter().any(|ch| !(11..=26).contains(ch))
        {
            return Err(format!("cell_channels needs {routers} channels in 11..=26"));
        }
        if !loss_ok(self.intra_cell_loss_db)
            || self.sensor_to_sensor_loss_db.is_some_and(|l| !loss_ok(l))
        {
            return Err("path loss must be non-negative".into());
        }
        if self.inter_cell_loss_db.len() != routers
            || self.inter_cell_loss_db.iter().enumerate().any(|(a, row)| {
                row.len() != routers
                    || row[a].is_some()
                    || row.iter().flatten().any(|&l| !loss_ok(l))
            })
        {
            return Err(format!(
                "inter_cell_loss_db must be {routers}x{routers}, non-negative, null diagonal"
            ));
        }
        if let Some(csma) = self.csma {
            csma.validate()?;
        }
        Ok(())
    }
    pub fn declare_path_loss(&self, air: &Ieee802154AirBus, routers: usize) {
        for cell in 0..routers {
            let (s, r) = (sensor_group(cell), router_group(cell));
            air.set_group_path_loss(s, r, self.intra_cell_loss_db)
                .unwrap();
            air.set_group_path_loss(r, s, self.intra_cell_loss_db)
                .unwrap();
            if let Some(loss) = self.sensor_to_sensor_loss_db {
                air.set_group_path_loss(s, s, loss).unwrap();
            }
            for (other, loss) in self.inter_cell_loss_db[cell].iter().enumerate() {
                let Some(loss) = *loss else { continue };
                for from in [sensor_group(cell), router_group(cell)] {
                    for to in [sensor_group(other), router_group(other)] {
                        air.set_group_path_loss(from, to, loss).unwrap();
                    }
                }
            }
        }
    }
}
pub fn sensor_group(cell: usize) -> u32 {
    2 * cell as u32
}
pub fn router_group(cell: usize) -> u32 {
    2 * cell as u32 + 1
}
