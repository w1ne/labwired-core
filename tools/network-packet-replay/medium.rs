// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! Radio media of one run: isolated ideal cells, or one shared RF medium.
use crate::air::{Ieee802154AirBus, RxFilter};
use crate::scenario::{router_group, sensor_group, Config, RfConfig, CHANNEL};
use crate::wire::radio_filter;
use serde::Serialize;

pub struct Cell {
    pub air: Ieee802154AirBus,
    pub router: usize,
    pub router_filter: RxFilter,
    pub channel: u32,
    pub next_free_ns: u64,
}

/// Where the declared blackout acts. A blackout window belongs to a channel
/// of a medium, so on the shared RF medium it silences every cell on the
/// channel of a declared cell, not only the declared cells.
#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
pub struct Blackout {
    pub channels: Vec<u32>,
    pub cells: Vec<usize>,
}

pub struct Media {
    pub cells: Vec<Cell>,
    /// The one RF medium shared by every cell, in RF mode.
    pub shared: Option<Ieee802154AirBus>,
    pub endpoints: Vec<usize>,
    pub filters: Vec<RxFilter>,
    pub blackout: Blackout,
    /// Last scheduler deadline declared on each distinct medium.
    progress: Vec<Option<u64>>,
}

impl Media {
    pub fn build(c: &Config, rf: Option<&RfConfig>) -> Self {
        let channel_of = |cell: usize| rf.map_or(CHANNEL, |rf| rf.cell_channels[cell]);
        let blackout = match rf {
            // Each ideal cell has its own medium: only declared cells.
            None => Blackout {
                channels: if c.affected_cells > 0 {
                    vec![CHANNEL]
                } else {
                    vec![]
                },
                cells: (0..c.affected_cells).collect(),
            },
            Some(_) => {
                let mut channels: Vec<u32> = (0..c.affected_cells).map(channel_of).collect();
                channels.sort_unstable();
                channels.dedup();
                let cells = (0..c.routers)
                    .filter(|&cell| channels.contains(&channel_of(cell)))
                    .collect();
                Blackout { channels, cells }
            }
        };
        // RF mode: one shared medium, so cells interfere only through declared
        // group path loss. Ideal mode: one isolated medium per cell, unchanged.
        let shared = rf.map(|rf| {
            let senders = rf.burst_size.unwrap_or(1) * c.routers;
            let air = Ieee802154AirBus::with_snapshot_burst(senders);
            air.enable_link_budget(rf.capture_margin_db).unwrap();
            for &channel in &blackout.channels {
                air.add_interference_window(channel, c.fault_start_ns, c.fault_end_ns)
                    .unwrap();
            }
            rf.declare_path_loss(&air, c.routers);
            air
        });
        let cells: Vec<Cell> = (0..c.routers)
            .map(|id| {
                let channel = channel_of(id);
                let air = match &shared {
                    Some(air) => air.clone(),
                    None => {
                        let air = Ieee802154AirBus::with_listening_snapshot();
                        if id < c.affected_cells {
                            air.add_interference_window(CHANNEL, c.fault_start_ns, c.fault_end_ns)
                                .unwrap();
                        }
                        air
                    }
                };
                let router = air.register().unwrap();
                let router_filter = radio_filter(0xFFFF_0000 + id as u64, channel, true, true);
                air.set_filter(router, &router_filter);
                if let Some(rf) = rf {
                    if let Some(window) = rf.router_outage.filter(|w| w.cell == id) {
                        let mut offline = router_filter.clone();
                        offline.listening = false;
                        air.set_filter_at(router, &offline, window.start_ns);
                        air.set_filter_at(router, &router_filter, window.end_ns);
                    }
                    air.set_radio_phy(router, rf.router_radio).unwrap();
                    air.set_radio_group(router, router_group(id)).unwrap();
                }
                Cell {
                    air,
                    router,
                    router_filter,
                    channel,
                    next_free_ns: 0,
                }
            })
            .collect();
        let mut endpoints = Vec::with_capacity(c.sensors);
        let mut filters = Vec::with_capacity(c.sensors);
        for id in 0..c.sensors {
            let cell = &cells[id % c.routers];
            let endpoint = cell.air.register().unwrap();
            let f = radio_filter(id as u64 + 1, cell.channel, false, false);
            cell.air.set_filter(endpoint, &f);
            if let Some(rf) = rf {
                cell.air.set_radio_phy(endpoint, rf.sensor_radio).unwrap();
                if let Some(w) = rf.link_window.filter(|w| w.sensor == id) {
                    for (src, dst) in [(endpoint, cell.router), (cell.router, endpoint)] {
                        cell.air
                            .set_path_loss_window(src, dst, w.start_ns..w.end_ns, w.loss_db)
                            .unwrap();
                    }
                }
                cell.air
                    .set_radio_group(endpoint, sensor_group(id % c.routers))
                    .unwrap();
            }
            endpoints.push(endpoint);
            filters.push(f);
        }
        Self {
            cells,
            shared,
            endpoints,
            filters,
            blackout,
            progress: vec![None; if rf.is_some() { 1 } else { c.routers }],
        }
    }

    /// All events before this deadline have run. Every subsequent replay
    /// transmission starts at or after it, including CSMA turnaround sends.
    pub fn advance_progress(&mut self, cell: usize, now: u64) {
        let medium = if self.shared.is_some() { 0 } else { cell };
        if self.progress[medium] != Some(now) {
            self.cells[cell].air.set_progress_watermark(now);
            self.progress[medium] = Some(now);
        }
    }

    /// Medium-wide counters over every air of the run.
    pub fn totals(&self) -> MediumTotals {
        match &self.shared {
            Some(air) => MediumTotals {
                link_drops: Some(air.link_drops()),
                ..MediumTotals::of(air)
            },
            None => self
                .cells
                .iter()
                .map(|cell| MediumTotals::of(&cell.air))
                .fold(MediumTotals::default(), |t, c| MediumTotals {
                    pending_evictions: t.pending_evictions + c.pending_evictions,
                    registered: t.registered + c.registered,
                    link_drops: None,
                    late_publications: t.late_publications + c.late_publications,
                    history_evictions: t.history_evictions + c.history_evictions,
                }),
        }
    }
}

/// Medium-wide counters of one run.
#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub struct MediumTotals {
    pub pending_evictions: u64,
    pub registered: usize,
    /// Link-budget mode only.
    pub link_drops: Option<u64>,
    pub late_publications: u64,
    pub history_evictions: u64,
}

impl MediumTotals {
    pub fn of(air: &Ieee802154AirBus) -> Self {
        Self {
            pending_evictions: air.pending_evictions(),
            registered: air.registered_count(),
            link_drops: None,
            late_publications: air.late_publications(),
            history_evictions: air.history_evictions(),
        }
    }

    /// The first air fidelity warning that invalidates RF delivery and loss
    /// results, if any. Such a run is rejected, not reported.
    pub fn fidelity_failure(&self) -> Option<&'static str> {
        if self.pending_evictions != 0 {
            Some("buffer eviction would invalidate RF loss claims")
        } else if self.late_publications != 0 {
            Some("late publication: the air kept a decision it could not revise")
        } else if self.history_evictions != 0 {
            Some("receive history eviction: a decision lacked its receive settings")
        } else {
            None
        }
    }
}
