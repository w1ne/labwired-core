// Copyright (C) 2026 Andrii Shylenko — MIT License (see LICENSE).

//! Behavior parity tests for declarative `tcs3200` and `drv2605` (V3 Phase 2 Batch 10).

use std::borrow::Cow;
use std::collections::HashMap;

use labwired_config::DeviceDescriptor;
use labwired_core::bus::{BusResidentDevice, DevicePins};
use labwired_core::peripherals::components::{
    build_i2c_device,
    declarative_gpio::{BoundPin, DeclarativeGpioDevice},
    declarative_i2c::GenericI2cDevice,
};
use labwired_core::peripherals::{i2c::I2cDevice, kit::registry};
use labwired_core::sim_input::{InputChannel, SimInput};

const PORT_D: u64 = 0x2000_0000;
const CPU_HZ: u64 = 16_000_000;

#[derive(Default)]
struct Pads(
    HashMap<(u64, u8), bool>,
    HashMap<(u64, u8), bool>,
    Vec<(u64, u8, String)>,
);
impl DevicePins for Pads {
    fn output_bit(&self, a: u64, b: u8) -> Option<bool> {
        Some(self.0.get(&(a, b)).copied().unwrap_or(false))
    }
    fn drive_idr_bit(&mut self, a: u64, b: u8, high: bool) {
        self.1.insert((a, b), high);
    }
    fn drive_input_bit(&mut self, a: u64, b: u8, high: bool) -> bool {
        self.1.insert((a, b), high);
        true
    }
    fn release_pad_bit(&mut self, a: u64, b: u8, driver: &str) -> bool {
        self.2.push((a, b, driver.to_string()));
        true
    }
}

fn tcs(oe: bool) -> DeclarativeGpioDevice {
    let y = labwired_config::embedded_device_yaml("tcs3200").unwrap();
    let desc = DeviceDescriptor::from_yaml(y).unwrap();
    let p = |r: &str, bit| BoundPin {
        role: r.into(),
        addr: PORT_D,
        bit,
    };
    let mut obs = vec![p("S0", 0), p("S1", 1), p("S2", 2), p("S3", 3)];
    let tied = if oe {
        obs.push(p("OE", 5));
        vec![]
    } else {
        vec![("OE".into(), false)]
    };
    let ch = |k| InputChannel {
        key: Cow::Borrowed(k),
        label: Cow::Borrowed(k),
        unit: Cow::Borrowed("level"),
        min: 0.0,
        max: 255.0,
        default: Some(0.0),
    };
    let cs = Cow::Owned(vec![ch("red"), ch("green"), ch("blue")]);
    DeclarativeGpioDevice::new("tcs0".into(), &desc, obs, vec![p("OUT", 4)], CPU_HZ, cs)
        .unwrap()
        .with_tied_levels(&tied)
}

fn want_half(s0: bool, s1: bool, s2: bool, s3: bool, oe: bool, rgb: [f64; 3]) -> Option<u64> {
    let sc = [0.0, 0.02, 0.20, 1.0][usize::from(s0) * 2 + usize::from(s1)];
    if oe || sc == 0.0 {
        return None;
    }
    let lv = [rgb[0], rgb[2], (rgb[0] + rgb[1] + rgb[2]) / 3.0, rgb[1]]
        [usize::from(s2) * 2 + usize::from(s3)];
    let hz = (100.0 + 599_900.0 * (lv.clamp(0.0, 255.0) / 255.0)) * sc;
    Some(((CPU_HZ as f64) / (2.0 * hz)).round().max(1.0) as u64)
}

#[test]
fn tcs3200_scales_filters_oe_and_inputs_parity() {
    assert!(registry::lookup("tcs3200").is_some());
    let (mut d, mut pads) = (tcs(true), Pads::default());
    let (mut now, mut prev_h, mut prev_dl, mut lvl) = (0u64, None, None, true);
    let pairs = [(false, false), (false, true), (true, false), (true, true)];
    for rgb in [[0.0, 0.0, 0.0], [255.0, 0.0, 0.0], [120.0, 60.0, 30.0]] {
        for (k, v) in [("red", rgb[0]), ("green", rgb[1]), ("blue", rgb[2])] {
            d.set_input(k, v).unwrap();
        }
        for (s0, s1) in pairs {
            for (s2, s3) in pairs {
                for oe in [false, true, false] {
                    for (b, v) in [(0, s0), (1, s1), (2, s2), (3, s3), (5, oe)] {
                        pads.0.insert((PORT_D, b), v);
                    }
                    now += 10;
                    d.service(&mut pads, now);
                    let want = want_half(s0, s1, s2, s3, oe, rgb);
                    let dl = d.next_edge_deadline_cycle(now, 1);
                    if let Some(half) = want {
                        let exp = if want != prev_h {
                            lvl = true;
                            Some(now + half)
                        } else {
                            prev_dl
                        };
                        assert!(!d.idle_skip_safe() && dl == exp && pads.1[&(PORT_D, 4)] == lvl);
                        let mut cur = dl.unwrap();
                        for _ in 0..4 {
                            now = cur;
                            d.service_scheduled_edges(&mut pads, now, 1);
                            lvl = !lvl;
                            cur = now + half;
                            assert!(pads.1[&(PORT_D, 4)] == lvl);
                            assert_eq!(d.next_edge_deadline_cycle(now, 1), Some(cur));
                        }
                        prev_dl = Some(cur);
                    } else {
                        assert!(d.idle_skip_safe() && dl.is_none());
                        prev_dl = None;
                    }
                    prev_h = want;
                }
            }
        }
    }
    let (mut n, mut p) = (tcs(false), Pads::default());
    for (k, v) in [("red", -1.0), ("green", 256.0), ("blue", f64::NAN)] {
        assert!(n.set_input(k, v).is_err());
    }
    p.0.insert((PORT_D, 0), true);
    n.set_input("red", 255.0).unwrap();
    n.service(&mut p, 0);
    assert!(n.next_edge_deadline_cycle(0, 1) == Some(67) && p.1[&(PORT_D, 4)]);
    n.service_scheduled_edges(&mut p, 67, 1);
    assert!(n.next_edge_deadline_cycle(67, 1) == Some(134) && !p.1[&(PORT_D, 4)]);
    // Same rounded half-period after set_input still bumps revision and re-anchors.
    let rev_before = n.schedule_revision();
    n.set_input("red", 255.0).unwrap();
    assert_ne!(n.schedule_revision(), rev_before);
    n.service(&mut p, 80);
    assert!(n.next_edge_deadline_cycle(80, 1) == Some(147) && p.1[&(PORT_D, 4)]);
    // Disabling via power-down releases the pad claim.
    p.2.clear();
    p.0.insert((PORT_D, 0), false);
    n.service(&mut p, 90);
    assert_eq!(n.next_edge_deadline_cycle(90, 1), None);
    assert_eq!(p.2, vec![(PORT_D, 4, "tcs0".to_string())]);
    p.0.insert((PORT_D, 0), true);
    n.set_input("red", 0.0004).unwrap();
    n.service(&mut p, 100);
    assert_eq!(n.next_edge_deadline_cycle(100, 1), Some(100 + 396_271));
    n.service_scheduled_edges(&mut p, u64::MAX, 1);
    assert_eq!(n.next_edge_deadline_cycle(u64::MAX, 1), None);
}

struct D(GenericI2cDevice);
impl D {
    fn rd(&mut self, reg: u8, len: usize) -> Vec<u8> {
        self.0.stop();
        self.0.write(reg);
        let out = (0..len).map(|_| self.0.read()).collect();
        self.0.stop();
        out
    }
    fn wr(&mut self, reg: u8, bs: &[u8]) {
        self.0.stop();
        self.0.write(reg);
        bs.iter().for_each(|&b| self.0.write(b));
        self.0.stop();
    }
    fn g(&mut self, ops: &[(u8, &[u8])], adv: u64, w: (u8, i64, i64)) {
        ops.iter().for_each(|&(r, bs)| self.wr(r, bs));
        if adv > 0 {
            self.0.advance_time_us(adv);
        }
        assert_eq!(self.rd(12, 1)[0], w.0);
        assert_eq!(self.0.metric("sequences_played"), Some(w.1));
        assert_eq!(self.0.metric("total_drive_time_us"), Some(w.2));
    }
}

#[test]
fn drv2605_sequencer_rtp_standby_and_reset_parity() {
    assert!(registry::lookup("drv2605").is_some() && registry::lookup("drv2605l").is_some());
    assert_eq!(
        build_i2c_device("drv2605l", &HashMap::new())
            .unwrap()
            .address(),
        0x5A
    );
    let y = labwired_config::embedded_device_yaml("drv2605").unwrap();
    let mut d = D(GenericI2cDevice::from_yaml(y, 0x5A).unwrap());
    assert!(d.rd(0, 2) == [0xE0, 0x40] && d.rd(0x1A, 4) == [0x36, 0x93, 0xF5, 0xA0]);
    assert!(d.0.metric("is_standby") == Some(1) && d.0.metric("is_driven") == Some(0));
    d.g(&[(0, &[0]), (4, &[1]), (12, &[1])], 100_000, (0, 0, 0));
    assert_eq!(d.rd(0, 1), [0xE0]);
    d.wr(1, &[0]);
    d.wr(4, &[1, 0x85, 0x80, 47, 0]);
    assert_eq!(d.rd(4, 5), [1, 0x85, 0x80, 47, 0]);
    d.wr(12, &[1]);
    assert!(d.0.metric("amplitude") == Some(165) && d.0.observable("amplitude", 0) == Some(165.0));
    d.g(&[(12, &[1])], 20_000, (1, 0, 20_000));
    d.g(&[], 20_000, (1, 0, 40_000));
    assert_eq!(d.0.metric("is_driven"), Some(0));
    d.g(&[], 50_000, (1, 0, 40_000));
    assert_eq!(d.0.metric("amplitude"), Some(128 + ((47 * 37) % 128)));
    d.g(&[], 110_000, (0, 1, 140_000));
    d.g(&[(4, &[1, 2, 3, 0]), (12, &[1])], 500_000, (0, 2, 290_000));
    d.g(&[(4, &[7, 0]), (12, &[1])], 5_000, (1, 2, 295_000));
    d.g(&[(12, &[0])], 0, (0, 3, 295_000));
    d.g(&[(12, &[1])], 3_000, (1, 3, 298_000));
    d.g(&[(1, &[0x40])], 0, (0, 3, 298_000));
    d.g(&[(1, &[0]), (4, &[0]), (12, &[1])], 0, (0, 4, 298_000));
    d.g(&[(4, &[1, 0]), (12, &[1])], 15_000, (1, 4, 313_000));
    d.g(&[(1, &[5])], 100_000, (1, 4, 313_000));
    d.g(&[(1, &[0])], 24_000, (1, 4, 337_000));
    d.g(&[], 1_000, (0, 5, 338_000));
    d.g(&[(1, &[5]), (2, &[0x7F])], 20_000, (0, 5, 358_000));
    d.g(&[(2, &[0])], 20_000, (0, 5, 358_000));
    d.g(&[(1, &[0x80, 4, 7])], 0, (0, 0, 0));
    assert!(d.rd(1, 2) == [0x40, 0] && d.rd(4, 1) == [7] && d.0.metric("is_standby") == Some(1));
}
