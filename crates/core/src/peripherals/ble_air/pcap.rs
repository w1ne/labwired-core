// SPDX-License-Identifier: MIT
//! Wireshark capture of a world's bounded BLE transmit history. The
//! reconstructed CRC belongs only to the export, never to radio delivery.
use super::BleAirBus;

// LINKTYPE_BLUETOOTH_LE_LL_WITH_PHDR numbers RF channels in order of
// frequency, starting at 2402 MHz. BLE data numbering skips the three
// primary advertising channels.
fn rf_index(channel: u8) -> Result<u8, &'static str> {
    match channel {
        37 => Ok(0),
        38 => Ok(12),
        39 => Ok(39),
        0..=10 => Ok(channel + 1),
        11..=36 => Ok(channel + 2),
        _ => Err("invalid BLE channel"),
    }
}

// Bluetooth Core, Vol 6 Part B §3.1.1. PDU bytes arrive least significant
// bit first. Reflect the 24-bit seed and polynomial (0x65b) for this order.
fn crc_bytes(pdu: &[u8], init: u32) -> [u8; 3] {
    let mut state = init.reverse_bits() >> 8;
    for &byte in pdu {
        state ^= u32::from(byte);
        for _ in 0..8 {
            state = (state >> 1) ^ if state & 1 == 1 { 0xda6000 } else { 0 };
        }
    }
    let [a, b, c, _] = state.to_le_bytes();
    [a, b, c]
}

impl BleAirBus {
    /// Return the last 200 transmissions in world-time order as nanosecond
    /// PCAP. An untimed frame is an error, never a fabricated timestamp.
    pub fn pcap(&self) -> Result<Vec<u8>, &'static str> {
        let mut frames = self.trace_snapshot();
        frames.sort_unstable_by_key(|f| (f.air_ns, f.seq));
        let mut bytes =
            Vec::with_capacity(24 + frames.iter().map(|f| 33 + f.pdu.len()).sum::<usize>());
        // Little-endian PCAP 2.4, nanosecond resolution, snaplen 65535.
        for word in [0xa1b23c4du32, 0x00040002, 0, 0, 65535, 256] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        for f in frames {
            let time = f.air_ns.ok_or("BLE frame has no world timestamp")?;
            let secs = u32::try_from(time / 1_000_000_000)
                .map_err(|_| "BLE timestamp exceeds PCAP range")?;
            let channel = rf_index(f.channel)?;
            if f.pdu.len() < 2 || f.pdu.len() != 2 + usize::from(f.pdu[1]) {
                return Err("invalid BLE PDU length");
            }
            // Ten-byte RF pseudo-header, access address, PDU and CRC.
            let size = 17 + f.pdu.len() as u32;
            for word in [secs, (time % 1_000_000_000) as u32, size, size] {
                bytes.extend_from_slice(&word.to_le_bytes());
            }
            // Only dewhitened is set. No measured RSSI, noise or CRC verdict.
            bytes.extend_from_slice(&[channel, 0x80, 0x80, 0, 0, 0, 0, 0, 1, 0]);
            bytes.extend_from_slice(&f.access_address.to_le_bytes());
            bytes.extend_from_slice(&f.pdu);
            bytes.extend_from_slice(&crc_bytes(&f.pdu, f.crc_init));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peripherals::ble_air::BleAirFrame;

    #[test]
    fn capture_preserves_time_frequency_and_crc_without_consuming_the_air() {
        let air = BleAirBus::new();
        let mut f = BleAirFrame {
            seq: 0,
            source: 1,
            channel: 38,
            access_address: 0x8e89bed6,
            crc_init: 0x555555,
            pdu: vec![2, 6, 1, 2, 3, 4, 5, 6],
            air_ns: Some(2_000_000_000),
        };
        air.transmit(f.clone());
        f.channel = 37;
        f.air_ns = Some(1_000_000_009);
        air.transmit(f.clone());
        let bytes = air.pcap().unwrap();
        assert_eq!(&bytes[24..32], &[1, 0, 0, 0, 9, 0, 0, 0]);
        assert_eq!((bytes[40], bytes[81]), (0, 12));
        assert_eq!(&bytes[50..54], &[0xd6, 0xbe, 0x89, 0x8e]);
        assert_eq!(&bytes[62..65], &[0x7f, 0xc5, 0xd0]);
        assert_eq!(air.pcap().unwrap(), bytes);
        f.air_ns = None;
        air.transmit(f);
        assert!(air.pcap().is_err());
    }
}
