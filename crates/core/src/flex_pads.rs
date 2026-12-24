// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Pad levels of the Flex buses. A bus exchanges whole bytes in one call; the
//! levels those bytes put on the wired pads are laid out here and the runtime
//! applies each one at its own time, so a logic trace shows the real bus.

use labwired_config::{FlexI2cPads, FlexSpiPads};
use std::collections::VecDeque;
use std::sync::Arc;

pub(crate) struct PadLevel {
    pub time_ns: u64,
    pub signal: Arc<str>,
    pub level: bool,
}

/// Levels still to come, in time order.
pub(crate) type PadQueue = VecDeque<PadLevel>;

/// (quarter of the bit period, is SCL, level)
type I2cLevel = (u64, bool, bool);

/// `count` periods of a `1 / parts` fraction of a bit at `hz`, from `start_ns`.
fn at(start_ns: u64, count: u64, parts: u64, hz: u32) -> u64 {
    start_ns + count * 1_000_000_000 / (parts * u64::from(hz))
}

/// SPI bytes, MSB first. Data changes half a period before the sampling edge.
pub(crate) fn spi(
    queue: &mut PadQueue,
    pads: &FlexSpiPads,
    (hz, mode): (u32, u8),
    start_ns: u64,
    mosi: &[u8],
    miso: &[u8],
) {
    let [sck, tx, rx] =
        [&pads.sck, &pads.mosi, &pads.miso].map(|pad| pad.as_deref().map(Arc::<str>::from));
    let (idle, late) = (mode & 2 != 0, mode & 1 != 0);
    let mut push = |half: u64, signal: &Option<Arc<str>>, level: bool| {
        if let Some(signal) = signal {
            let time_ns = at(start_ns, half, 2, hz);
            queue.push_back(PadLevel {
                time_ns,
                signal: signal.clone(),
                level,
            });
        }
    };
    for bit in 0..8 * mosi.len() {
        let level = |bytes: &[u8]| {
            bytes
                .get(bit / 8)
                .map(|byte| byte >> (7 - bit % 8) & 1 == 1)
        };
        let half = 2 * bit as u64;
        // CPHA 1 puts the leading clock edge where the data changes.
        if late {
            push(half, &sck, !idle);
        }
        for (pad, bytes) in [(&tx, mosi), (&rx, miso)] {
            if let Some(level) = level(bytes) {
                push(half, pad, level);
            }
        }
        push(half + 1, &sck, idle == late);
        if !late {
            push(half + 2, &sck, idle);
        }
    }
}

/// One I2C transfer as `crate::flex_i2c` times it: a bit period each for
/// START, every bit with its ACK, a repeated START and STOP.
pub(crate) fn i2c(
    queue: &mut PadQueue,
    pads: &FlexI2cPads,
    hz: u32,
    start_ns: u64,
    transfer: &crate::flex_i2c::FlexI2cTransfer,
    read_only: bool,
) {
    let (sda, scl) = (Arc::<str>::from(&*pads.sda), Arc::<str>::from(&*pads.scl));
    let mut slot = 0u64;
    let mut period = |levels: &[I2cLevel]| {
        for &(quarter, clock, level) in levels {
            let signal = if clock { scl.clone() } else { sda.clone() };
            let time_ns = at(start_ns, 4 * slot + quarter, 4, hz);
            queue.push_back(PadLevel {
                time_ns,
                signal,
                level,
            });
        }
        slot += 1;
    };
    let byte = |period: &mut dyn FnMut(&[I2cLevel]), byte: u8, ack: bool| {
        for bit in (0..8).rev().map(|bit| byte >> bit & 1 == 1).chain([!ack]) {
            period(&[(1, false, bit), (2, true, true), (4, true, false)]);
        }
    };
    let address = transfer.address << 1;
    period(&[(2, false, false), (4, true, false)]);
    byte(&mut period, address | u8::from(read_only), transfer.ack);
    for data in &transfer.write {
        byte(&mut period, *data, true);
    }
    if !transfer.read.is_empty() {
        if !read_only {
            period(&[
                (1, false, true),
                (2, true, true),
                (3, false, false),
                (4, true, false),
            ]);
            byte(&mut period, address | 1, true);
        }
        for (index, data) in transfer.read.iter().enumerate() {
            byte(&mut period, *data, index + 1 < transfer.read.len());
        }
    }
    period(&[(1, false, false), (2, true, true), (3, false, true)]);
}

/// One 8N1 character, LSB first.
pub(crate) fn uart(queue: &mut PadQueue, tx: &str, baud: u32, start_ns: u64, byte: u8) {
    let signal = Arc::<str>::from(tx);
    let frame = u16::from(byte) << 1 | 1 << 9;
    for bit in 0..10 {
        let (time_ns, level) = (at(start_ns, bit, 1, baud), frame >> bit & 1 == 1);
        queue.push_back(PadLevel {
            time_ns,
            signal: signal.clone(),
            level,
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::flex::FlexRuntime;
    use labwired_config::FLEX_SPI_CS_HELD;

    const BOARD: &str = r#"
schema_version: 1
name: "pads"
ports:
  - {name: cs, signal: cs, kind: bool, access: write, initial: 1}
  - {name: sck, signal: sck, kind: bool, access: write, initial: 0}
  - {name: mosi, signal: mosi, kind: bool, access: write, initial: 0}
  - {name: miso, signal: miso, kind: bool, access: write, initial: 0}
  - {name: sda, signal: sda, kind: bool, access: write, initial: 1}
  - {name: scl, signal: scl, kind: bool, access: write, initial: 1}
  - {name: tx, signal: tx, kind: bool, access: write, initial: 1}
cosim_models: []
spi_buses:
  - name: spi
    frequency_hz: 1000000
    pads: {sck: sck, mosi: mosi, miso: miso}
    devices: [{id: imu, type: adxl345_spi, cs: 17, cs_signal: cs}]
i2c_buses:
  - {name: i2c, frequency_hz: 400000, pads: {sda: sda, scl: scl}, devices: [{id: env, type: bme280, config: {i2c_address: 118}}]}
uart_buses: [{name: uart, baud_rate: 115200, tx_signal: tx, devices: []}]
"#;

    /// The level of `data` at each `clock` edge to `edge`, from the capture alone.
    fn sampled(runtime: &mut FlexRuntime, clock: &str, edge: bool, data: &str) -> Vec<bool> {
        let trace = runtime.digital_trace_snapshot(0);
        let id = |name: &str| trace.channels.iter().find(|c| c.signal == name).unwrap().id;
        let (clock, data) = (id(clock), id(data));
        let mut level = data == id("sda") || data == id("tx");
        let mut bits = Vec::new();
        for event in &trace.edges {
            if event.ch == data {
                level = event.value == 1;
            } else if event.ch == clock && event.value == u8::from(edge) {
                bits.push(level);
            }
        }
        bits
    }

    fn octets(bits: &[bool], stride: usize) -> Vec<u8> {
        let byte = |bits: &[bool]| {
            bits[..8]
                .iter()
                .fold(0, |byte, bit| byte << 1 | u8::from(*bit))
        };
        bits.chunks_exact(stride).map(byte).collect()
    }

    #[test]
    fn a_held_chip_select_frames_single_bytes_and_the_pads_carry_them() {
        for mode in 0..4u32 {
            let mut runtime = FlexRuntime::from_yaml(BOARD).unwrap();
            let cs = runtime.port_id("cs").unwrap();
            let mut read_id = |hold: bool| {
                runtime.write(cs, f64::from(u8::from(!hold))).unwrap();
                let miso = [0x80, 0x00].map(|byte| {
                    let moved = runtime.spi_transfer(0, FLEX_SPI_CS_HELD, &[byte]).unwrap();
                    runtime.advance_ns(moved.duration_ns).unwrap();
                    moved.miso.first().copied()
                });
                runtime.write(cs, 1.0).unwrap();
                miso[1]
            };
            // With CS high the device must not answer.
            assert_eq!(read_id(false), None);
            assert_eq!(read_id(true), Some(0xE5));
            runtime.spi_configure(0, 2_000_000, mode).unwrap();
            let before = runtime.digital_trace_snapshot(0).edges.len();
            runtime.write(cs, 0.0).unwrap();
            let moved = runtime
                .spi_transfer(0, FLEX_SPI_CS_HELD, &[0x80, 0x55])
                .unwrap();
            assert_eq!(moved.duration_ns, 8_000);
            runtime.advance_ns(moved.duration_ns).unwrap();
            runtime.write(cs, 1.0).unwrap();
            assert!(runtime.digital_trace_snapshot(0).edges.len() > before);
            let sampling = matches!(mode, 0 | 3);
            let tail = |bits: Vec<bool>| octets(&bits[bits.len() - 16..], 8);
            assert_eq!(
                tail(sampled(&mut runtime, "sck", sampling, "mosi")),
                [0x80, 0x55]
            );
            assert_eq!(
                tail(sampled(&mut runtime, "sck", sampling, "miso"))[1],
                0xE5
            );
            let frames = runtime.spi_trace_snapshot(0).transfers;
            let last = frames.last().unwrap();
            assert_eq!((last.cs, &last.mosi[..]), (17, &[0x80, 0x55][..]));

            // A run may end inside a frame. Naming the held chip keeps it selected.
            runtime.write(cs, 0.0).unwrap();
            runtime.spi_transfer(0, 17, &[0x80]).unwrap();
            let id = runtime.spi_transfer(0, FLEX_SPI_CS_HELD, &[0]).unwrap();
            assert_eq!(id.miso, [0xE5]);
            let count = |runtime: &FlexRuntime| runtime.spi_transfer_count(0, Some(17), None);
            let closed = count(&runtime).unwrap();
            runtime.close_spi_frames();
            assert_eq!(count(&runtime), Some(closed + 1));
        }
    }

    #[test]
    fn i2c_and_uart_pads_decode_to_the_transferred_bytes() {
        let mut runtime = FlexRuntime::from_yaml(BOARD).unwrap();
        let moved = runtime.i2c_transfer(0, 0x76, &[0xD0], 1).unwrap();
        runtime.advance_ns(moved.duration_ns).unwrap();
        // Address+W, pointer, the repeated START's clock, address+R, chip id.
        let bits = sampled(&mut runtime, "scl", true, "sda");
        assert_eq!(octets(&bits[..18], 9), [0xEC, 0xD0]);
        assert_eq!(octets(&bits[19..37], 9), [0xED, 0x60]);
        assert_eq!((bits[8], bits[36], bits.len()), (false, true, 38));

        let start = runtime.time_ns();
        runtime.uart_write(0, 0x35).unwrap();
        runtime.advance_ns(86_806).unwrap();
        let trace = runtime.digital_trace_snapshot(0);
        let tx = trace.channels.iter().find(|c| c.signal == "tx").unwrap().id;
        let at = |bit: u64| start + bit * 1_000_000_000 / 115_200;
        let edges: Vec<_> = trace.edges.iter().filter(|e| e.ch == tx).collect();
        let times: Vec<_> = edges.iter().map(|e| e.time_ns).collect();
        // 0x35 LSB first: 0 | 1 0 1 0 1 1 0 0 | 1.
        assert_eq!(times, [0, 1, 2, 3, 4, 5, 7, 9].map(at));
    }
}
