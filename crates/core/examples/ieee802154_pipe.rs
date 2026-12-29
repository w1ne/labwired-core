// SPDX-License-Identifier: MIT
//! Two external MACs. Request: sender (0/1), channel, PSDU length, PSDU with
//! FCS. Response: length (zero on loss), received PSDU. All fields are bytes.
use labwired_core::peripherals::ieee802154_air::{fcs, Ieee802154AirBus, RxFilter};
use std::io::{self, Read, Write};

fn main() -> io::Result<()> {
    let air = Ieee802154AirBus::with_listening_snapshot();
    let nodes = [air.register().unwrap(), air.register().unwrap()];
    let mut now = 0;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut header = [0; 3];
    while input.read(&mut header[..1])? != 0 {
        input.read_exact(&mut header[1..])?;
        let [sender, channel, len] = header;
        let mut frame = vec![0; usize::from(len)];
        input.read_exact(&mut frame)?;
        if sender > 1
            || !(11..=26).contains(&channel)
            || !(5..=127).contains(&len)
            || fcs(&frame) != 0
        {
            output.write_all(&[0])?;
        } else {
            let tx = nodes[usize::from(sender)];
            let rx = nodes[usize::from(1 - sender)];
            // External MACs handle address filtering and generate their own ACKs.
            air.set_filter(
                rx,
                &RxFilter {
                    channel: channel.into(),
                    listening: true,
                    frame_filter: false,
                    autoack: false,
                    ..Default::default()
                },
            );
            now = air.transmit(tx, channel.into(), frame, now);
            let received = air.take_received_heard(rx, 0, now);
            if let Some((packet, true)) = received.first() {
                output.write_all(&[packet.mpdu.len() as u8])?;
                output.write_all(&packet.mpdu)?;
            } else {
                output.write_all(&[0])?;
            }
            air.set_progress_watermark(now);
        }
        output.flush()?;
    }
    Ok(())
}
