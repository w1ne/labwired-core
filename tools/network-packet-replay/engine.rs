// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! The event loop: slot start, CSMA-CA, transmission and exchange completion.
use crate::air::{airtime_ns, filter, CsmaCa, CCA_NS, TURNAROUND_NS};
use crate::event_scheduler::{EventScheduler, ScheduledEvent};
use crate::medium::Media;
use crate::outcome::Outcome;
use crate::scenario::{
    Config, RfConfig, ACK_GUARD_NS, BINS, CCA, CHANNEL, COMPLETE, DATA_LEN, RETRY, RETRY_COMPLETE,
    TX,
};
use crate::wire::{
    crc_ok, decode, digest, high_water_rss_kib, mac_random, mark_unique, matching_ack, mpdu,
    schedule,
};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Default)]
struct DropCounts {
    cells: Vec<u64>,
    bins: Vec<u64>,
}

struct InFlight {
    mpdu: Vec<u8>,
    started_ns: u64,
    created_ns: u64,
    round: u32,
    retry: bool,
}
#[derive(Clone, Copy)]
struct Access {
    nb: u8,
    retry: bool,
    slot_ns: u64,
}
/// One scheduler event being handled.
#[derive(Clone, Copy)]
struct Event {
    now: u64,
    kind: u32,
    id: usize,
    round: u32,
    cell: usize,
    bin: usize,
    created_ns: u64,
}

struct Replay<'a> {
    c: Config,
    rf: Option<&'a RfConfig>,
    media: Media,
    csma: Option<CsmaCa>,
    seed: u64,
    s: EventScheduler,
    in_flight: Vec<Option<InFlight>>,
    /// Medium counters already sampled for the replay digest.
    drops_seen: Vec<u64>,
    drops: Arc<Mutex<DropCounts>>,
    access: Vec<Option<Access>>,
    delivered: Vec<u64>,
    acknowledged: Vec<u64>,
    out: Outcome,
    rounds: usize,
    gap: u64,
    exchange_ns: u64,
    retry_span_ns: u64,
}

/// Longest transaction including every permitted CSMA-CA backoff.
fn transaction_span_ns(csma: Option<CsmaCa>) -> u64 {
    airtime_ns(DATA_LEN)
        + TURNAROUND_NS
        + airtime_ns(5)
        + ACK_GUARD_NS
        + csma.map_or(0, |csma| {
            (0..=csma.max_backoffs)
                .map(|nb| csma.backoff_ns(nb, u64::MAX) + CCA_NS)
                .sum::<u64>()
                + TURNAROUND_NS
        })
}

// Convert absolute local deadlines once, without accumulating rounding errors.
fn deadline(local: u64, ppm: i16) -> u64 {
    (u128::from(local) * 1_000_000 / (1_000_000 + i32::from(ppm)) as u128) as u64
}

fn created(c: Config, rf: Option<&RfConfig>, gap: u64, id: usize, round: u32) -> u64 {
    // Release each group at its first slot. Keep subsequent groups and the
    // next round on their original schedule, even for a short final group.
    let width = rf.and_then(|r| r.burst_size).unwrap_or(1);
    let slot = id / c.routers;
    let local = u64::from(round) * c.period_ns + (slot - slot % width) as u64 * gap;
    match rf.and_then(|r| r.cell_clock_ppm.as_ref()) {
        Some(ppm) => deadline(local, ppm[id % c.routers]),
        None => local,
    }
}

pub fn slots_fit(c: Config, rf: Option<&RfConfig>) -> bool {
    let gap = c.period_ns / (c.sensors / c.routers) as u64;
    let span = transaction_span_ns(rf.and_then(|r| r.csma));
    // Keep the entire nominal workload within the horizon and leave room
    // for retries, whose delay is measured in global radio time.
    let skew = rf
        .and_then(|r| r.cell_clock_ppm.as_ref())
        .into_iter()
        .flatten()
        .map(|&ppm| deadline(c.duration_ns, ppm).abs_diff(c.duration_ns))
        .max()
        .unwrap_or(0);
    gap / 2 > span + skew
}

pub fn run(c: Config, rf: Option<&RfConfig>) -> Outcome {
    let started = Instant::now();
    let mut r = Replay::new(c, rf);
    let mut due: Vec<ScheduledEvent> = Vec::new();
    while let Some(now) = r.s.next_event_deadline() {
        assert!(
            now < c.duration_ns,
            "sample or retry extends beyond the declared horizon"
        );
        r.s.advance_to(now);
        r.s.drain_due_into(&mut due);
        r.out.events_processed += due.len() as u64;
        for ev in &due {
            let (kind, id, round) = decode(ev.event_token);
            let e = Event {
                now,
                kind,
                id,
                round,
                cell: id % c.routers,
                bin: (now * BINS as u64 / c.duration_ns) as usize,
                created_ns: created(c, rf, r.gap, id, round),
            };
            // Deadlines are processed in order, and all newly scheduled sends
            // start no earlier than this deadline. Equal-time events remain
            // permitted by the watermark. RF air retains recent energy for
            // the CCA window that ends at this deadline.
            r.media.advance_progress(e.cell, now);
            // (first data bit, is retry) once the MAC may transmit.
            let send = match kind {
                TX | RETRY => r.start(e),
                CCA => r.cca(e),
                _ => {
                    r.complete(e);
                    None
                }
            };
            if let Some((start, retry)) = send {
                r.send(e, start, retry);
            }
        }
    }
    let mut out = r.finish();
    out.wall_s = started.elapsed().as_secs_f64();
    out.peak_rss_kib = high_water_rss_kib();
    out
}

impl<'a> Replay<'a> {
    fn new(c: Config, rf: Option<&'a RfConfig>) -> Self {
        assert!(c.sensors > 0 && c.routers > 0 && c.sensors % c.routers == 0);
        assert!(c.duration_ns % c.period_ns == 0 && c.max_retries <= 1);
        if let Some(rf) = rf {
            rf.validate(c.routers).unwrap();
        }
        let population = c.sensors / c.routers;
        let rounds = (c.duration_ns / c.period_ns) as usize;
        let gap = c.period_ns / population as u64;
        let exchange_ns = transaction_span_ns(None);
        assert!(
            gap >= 2 * exchange_ns,
            "paired slots require nonoverlapping exchanges"
        );
        let media = Media::build(&c, rf);
        // An ACK can be resolved by any query on the shared medium. Map each
        // transmitting endpoint to its own cell, including router endpoints.
        let mut owners = vec![Vec::new(); if media.shared.is_some() { 1 } else { c.routers }];
        for (cell_id, cell) in media.cells.iter().enumerate() {
            let medium = if media.shared.is_some() { 0 } else { cell_id };
            let map = &mut owners[medium];
            map.resize(map.len().max(cell.router + 1), 0);
            map[cell.router] = cell_id;
        }
        for (id, &endpoint) in media.endpoints.iter().enumerate() {
            let cell = id % c.routers;
            let medium = if media.shared.is_some() { 0 } else { cell };
            let map = &mut owners[medium];
            map.resize(map.len().max(endpoint + 1), 0);
            map[endpoint] = cell;
        }
        let drops = Arc::new(Mutex::new(DropCounts {
            cells: vec![0; c.routers],
            bins: vec![0; BINS],
        }));
        for (medium, owners) in owners.into_iter().enumerate() {
            let counts = Arc::clone(&drops);
            media.cells[medium]
                .air
                .set_interference_observer(move |source, _, start, added| {
                    let bin =
                        (u128::from(start) * BINS as u128 / u128::from(c.duration_ns)) as usize;
                    let mut counts = counts.lock().expect("drop accounting lock poisoned");
                    if added {
                        counts.cells[owners[source]] += 1;
                        counts.bins[bin] += 1;
                    } else {
                        counts.cells[owners[source]] -= 1;
                        counts.bins[bin] -= 1;
                    }
                })
                .unwrap();
        }
        let csma = rf.and_then(|rf| rf.csma);
        let retry_span_ns = transaction_span_ns(csma);
        let mut s = EventScheduler::new();
        for id in 0..c.sensors {
            schedule(&mut s, created(c, rf, gap, id, 0), id, 0, TX);
        }
        let samples = c.sensors * rounds;
        let out = Outcome::new(&c, rf.is_some(), media.blackout.clone());
        Self {
            c,
            rf,
            media,
            csma,
            seed: rf.map_or(0, |rf| rf.seed),
            s,
            in_flight: (0..c.sensors).map(|_| None).collect(),
            drops_seen: vec![0; c.routers],
            drops,
            access: (0..c.sensors).map(|_| None).collect(),
            delivered: vec![0u64; samples.div_ceil(64)],
            acknowledged: vec![0u64; samples.div_ceil(64)],
            out,
            rounds,
            gap,
            exchange_ns,
            retry_span_ns,
        }
    }

    /// A new sample or a deferred retry: send now, or start CSMA-CA.
    fn start(&mut self, e: Event) -> Option<(u64, bool)> {
        let retry = e.kind == RETRY;
        assert!(self.in_flight[e.id].is_none() && self.access[e.id].is_none());
        if !retry {
            self.out.count(e.cell, e.bin, |n| n.generated += 1);
            if (e.round as usize + 1) < self.rounds {
                let next = created(self.c, self.rf, self.gap, e.id, e.round + 1);
                schedule(&mut self.s, next, e.id, e.round + 1, TX);
            }
        }
        let Some(csma) = self.csma else {
            return Some((e.now, retry));
        };
        let wait = csma.backoff_ns(0, mac_random(self.seed, e.id, e.round, retry, 0));
        self.access[e.id] = Some(Access {
            nb: 0,
            retry,
            slot_ns: e.now,
        });
        schedule(&mut self.s, e.now + wait + CCA_NS, e.id, e.round, CCA);
        digest(
            &mut self.out.replay_digest,
            &[e.now, e.id as u64, e.round as u64, e.kind as u64, wait],
        );
        None
    }

    /// The end of one 8-symbol CCA window.
    fn cca(&mut self, e: Event) -> Option<(u64, bool)> {
        let csma = self.csma.expect("CCA events require CSMA-CA");
        let a = self.access[e.id].take().unwrap();
        let cell = &self.media.cells[e.cell];
        let busy = cell.air.cca_busy(
            self.media.endpoints[e.id],
            cell.channel,
            e.now - CCA_NS,
            e.now,
        );
        let rf_counts = self.out.rf.as_mut().unwrap();
        rf_counts.cca_attempts += 1;
        rf_counts.cca_busy += u64::from(busy);
        digest(
            &mut self.out.replay_digest,
            &[
                e.now,
                e.id as u64,
                e.round as u64,
                e.kind as u64,
                u64::from(busy),
            ],
        );
        if !busy {
            // RX-to-TX turnaround after an idle CCA (aTurnaroundTime).
            return Some((e.now + TURNAROUND_NS, a.retry));
        }
        if a.nb < csma.max_backoffs {
            let nb = a.nb + 1;
            let wait = csma.backoff_ns(nb, mac_random(self.seed, e.id, e.round, a.retry, nb));
            self.access[e.id] = Some(Access { nb, ..a });
            schedule(&mut self.s, e.now + wait + CCA_NS, e.id, e.round, CCA);
            return None;
        }
        rf_counts.channel_access_failures += 1;
        if !a.retry && self.c.max_retries > 0 {
            let retry_at = a.slot_ns + self.c.retry_delay_ns;
            assert!(retry_at > e.now);
            if retry_at + self.retry_span_ns < self.c.duration_ns {
                schedule(&mut self.s, retry_at, e.id, e.round, RETRY);
            } else {
                rf_counts.retries_beyond_horizon += 1;
            }
        }
        None
    }

    /// Put one data frame on the air and schedule its completion.
    fn send(&mut self, e: Event, start: u64, retry: bool) {
        let cell = &mut self.media.cells[e.cell];
        if self.rf.is_none() {
            assert!(
                start >= cell.next_free_ns,
                "scenario allowed overlapping RF transactions"
            );
            cell.next_free_ns = start + self.exchange_ns;
        }
        let endpoint = self.media.endpoints[e.id];
        self.media.filters[e.id].listening = true;
        cell.air.set_filter(endpoint, &self.media.filters[e.id]);
        let frame = mpdu(e.id, e.cell, e.round, e.created_ns);
        let data_end = cell
            .air
            .transmit(endpoint, cell.channel, frame.clone(), start);
        assert_eq!(data_end, start + airtime_ns(DATA_LEN));
        let drops = self.new_drops(e.cell);
        self.out.count(e.cell, e.bin, |n| {
            n.attempts += 1;
        });
        self.in_flight[e.id] = Some(InFlight {
            mpdu: frame,
            started_ns: start,
            created_ns: e.created_ns,
            round: e.round,
            retry,
        });
        let kind = if retry { RETRY_COMPLETE } else { COMPLETE };
        schedule(&mut self.s, start + self.exchange_ns, e.id, e.round, kind);
        digest(
            &mut self.out.replay_digest,
            &[start, e.id as u64, e.round as u64, e.kind as u64, drops],
        );
    }

    /// The exchange timeout: the router drains, then the sender checks its ACK.
    fn complete(&mut self, e: Event) {
        let tx = self.in_flight[e.id].take().unwrap();
        assert_eq!(tx.round, e.round);
        assert_eq!(tx.retry, e.kind == RETRY_COMPLETE);
        self.drain_router(e, &tx);
        // The retry decision belongs to the transmitter: only its matching
        // ACK at the explicit timeout controls retransmission. Router
        // delivery is a separate observation and is deduplicated above.
        let sample_index = e.round as usize * self.c.sensors + e.id;
        let cell = &self.media.cells[e.cell];
        let endpoint = self.media.endpoints[e.id];
        let ack_frames: Vec<_> = cell
            .air
            .take_received_heard(endpoint, tx.started_ns, e.now)
            .into_iter()
            .filter_map(|(frame, heard)| heard.then_some(frame))
            .collect();
        let data_end = tx.started_ns + airtime_ns(DATA_LEN);
        let ack = ack_frames
            .iter()
            .any(|frame| matching_ack(frame, cell.router, cell.channel, e.round as u8, data_end));
        if self.rf.is_none() {
            assert!(ack_frames.len() <= 1);
        }
        if ack {
            if mark_unique(&mut self.acknowledged, sample_index) {
                self.out.count(e.cell, e.bin, |n| n.acknowledged += 1);
            }
        } else if !tx.retry && self.c.max_retries > 0 {
            let retry_at = tx.started_ns + self.c.retry_delay_ns;
            assert!(retry_at > e.now);
            match self.out.rf.as_mut() {
                // RF losses can happen in the last hour too.
                Some(rf_counts) if retry_at + self.retry_span_ns >= self.c.duration_ns => {
                    rf_counts.retries_beyond_horizon += 1;
                }
                _ => {
                    assert!(retry_at + self.exchange_ns < self.c.duration_ns);
                    schedule(&mut self.s, retry_at, e.id, e.round, RETRY);
                }
            }
        }
        if self.rf.is_some() {
            // Frames still on the air when the sensor sleeps are lost to it.
            cell.air.abandon_unfinished(endpoint, e.now);
        }
        // Keep the medium counter sampled as before for the replay digest.
        self.new_drops(e.cell);
        let cell = &self.media.cells[e.cell];
        self.media.filters[e.id].listening = false;
        cell.air.set_filter(endpoint, &self.media.filters[e.id]);
        digest(
            &mut self.out.replay_digest,
            &[e.now, e.id as u64, e.round as u64, u64::from(ack)],
        );
    }

    /// Change in blackout drops since the last digest sample. Negative
    /// revisions use their wrapping two's-complement representation.
    fn new_drops(&mut self, cell: usize) -> u64 {
        let medium = if self.media.shared.is_some() { 0 } else { cell };
        let total = self.media.cells[cell].air.interference_drops();
        total.wrapping_sub(std::mem::replace(&mut self.drops_seen[medium], total))
    }

    /// Count the samples the router decoded by `e.now`, once per sample.
    fn drain_router(&mut self, e: Event, tx: &InFlight) {
        let (c, rf) = (self.c, self.rf.is_some());
        let cell = &self.media.cells[e.cell];
        let mut received: Vec<_> = cell
            .air
            .take_received_heard(cell.router, 0, e.now)
            .into_iter()
            .filter_map(|(frame, heard)| heard.then_some(frame))
            .collect();
        if rf {
            // A shared medium also carries other cells' frames and
            // ACKs; the router keeps what its frame filter accepts.
            received.retain(|frame| {
                frame.mpdu.len() == DATA_LEN
                    && filter(&cell.router_filter, &frame.mpdu).accepted
                    && crc_ok(&frame.mpdu)
            });
        } else {
            assert!(
                received.len() <= 1,
                "unexpected cross-transaction observation"
            );
        }
        for frame in received {
            let sample_id = u64::from_le_bytes(frame.mpdu[21..29].try_into().unwrap());
            let sender = (sample_id >> 32) as usize;
            let sender_round = sample_id as u32;
            if !rf {
                assert_eq!(frame.mpdu, tx.mpdu, "router observed a different sample");
                assert_eq!(frame.source, self.media.endpoints[e.id]);
                assert_eq!(frame.channel, CHANNEL);
                assert!(filter(&cell.router_filter, &frame.mpdu).accepted && crc_ok(&frame.mpdu));
                assert_eq!(sample_id, ((e.id as u64) << 32) | e.round as u64);
            }
            assert_eq!(sender % c.routers, e.cell, "frame from another cell");
            assert_eq!(frame.source, self.media.endpoints[sender]);
            // The sender's transaction is still open: completions
            // follow the frame end, and this router drains first.
            let (sender_created, sender_retry) = if sender == e.id {
                (tx.created_ns, tx.retry)
            } else {
                let other = self.in_flight[sender]
                    .as_ref()
                    .expect("router frame without an open transaction");
                assert_eq!(other.mpdu, frame.mpdu);
                (other.created_ns, other.retry)
            };
            assert_eq!(
                u64::from_le_bytes(frame.mpdu[29..37].try_into().unwrap()),
                sender_created
            );
            let sample_index = sender_round as usize * c.sensors + sender;
            let is_new = mark_unique(&mut self.delivered, sample_index);
            if is_new {
                let latency = frame.end_ns - sender_created;
                let delivery_bin = (frame.end_ns * BINS as u64 / c.duration_ns) as usize;
                self.out.count(e.cell, delivery_bin, |n| {
                    n.delivered_unique += 1;
                    n.recovered += u64::from(sender_retry);
                });
                self.out.record_delivery(sender, latency);
                if sender_retry {
                    self.out.recovered_latency_ns += u128::from(latency);
                    self.out.recovered_max_latency_ns =
                        self.out.recovered_max_latency_ns.max(latency);
                }
            } else {
                self.out
                    .count(e.cell, e.bin, |n| n.duplicate_deliveries += 1);
            }
            digest(
                &mut self.out.replay_digest,
                &[frame.end_ns, sample_id, u64::from(is_new)],
            );
        }
    }

    /// Conservation and accounting invariants over the whole run.
    fn finish(mut self) -> Outcome {
        let c = self.c;
        let samples = c.sensors * self.rounds;
        let out = &mut self.out;
        assert!(self.in_flight.iter().all(Option::is_none));
        assert!(self.access.iter().all(Option::is_none));
        let drops = self.drops.lock().expect("drop accounting lock poisoned");
        for (cell, &count) in out.cells.iter_mut().zip(&drops.cells) {
            cell.counts.interference_drops = count;
        }
        for (bin, &count) in out.timeline.iter_mut().zip(&drops.bins) {
            bin.counts.interference_drops = count;
        }
        out.counts.interference_drops = drops.cells.iter().sum();
        assert_eq!(out.counts.interference_drops, drops.bins.iter().sum::<u64>());
        drop(drops);
        let medium_drops = match &self.media.shared {
            Some(air) => air.interference_drops(),
            None => self
                .media
                .cells
                .iter()
                .map(|cell| cell.air.interference_drops())
                .sum(),
        };
        assert_eq!(out.counts.interference_drops, medium_drops);
        assert_eq!(out.counts.generated, samples as u64);
        assert!(out.counts.delivered_unique <= out.counts.generated);
        assert!(out.counts.acknowledged <= out.counts.delivered_unique);
        if self.rf.is_none() {
            assert!(out.counts.attempts >= out.counts.generated);
        }
        let delivered: u64 = self
            .delivered
            .iter()
            .map(|n| u64::from(n.count_ones()))
            .sum();
        assert_eq!(delivered, out.counts.delivered_unique);
        let totals = self.media.totals();
        out.pending_evictions = totals.pending_evictions;
        out.registered_endpoints = totals.registered;
        if let (Some(rf), Some(drops)) = (out.rf.as_mut(), totals.link_drops) {
            rf.medium_link_drops = drops;
            rf.medium_late_publications = totals.late_publications;
            rf.medium_history_evictions = totals.history_evictions;
        }
        // Fail closed: a warning means the counts are not model outputs.
        if let Some(reason) = totals.fidelity_failure() {
            panic!("{reason}: {totals:?}");
        }
        assert_eq!(out.registered_endpoints, c.sensors + c.routers);
        let per_cell: u64 = out.cells.iter().map(|r| r.counts.delivered_unique).sum();
        let per_bin: u64 = out.timeline.iter().map(|r| r.counts.delivered_unique).sum();
        assert_eq!(per_cell, out.counts.delivered_unique);
        assert_eq!(per_bin, out.counts.delivered_unique);
        // Interference drops can only occur in cells the blackout reached.
        for cell in &out.cells {
            assert!(
                cell.counts.interference_drops == 0 || out.blackout.cells.contains(&cell.id),
                "blackout report misses cell {}",
                cell.id
            );
        }
        out.scheduler_high_water = self.s.stats().max_queued_events;
        out.scheduler_past_clamps = self.s.stats().past_schedule_clamps;
        assert_eq!(out.scheduler_past_clamps, 0);
        self.out
    }
}
