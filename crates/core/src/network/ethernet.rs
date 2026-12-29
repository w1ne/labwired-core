// SPDX-License-Identifier: MIT
//! Point-to-point, in-process Ethernet. Frames exclude preamble and FCS.
//! Queue order is determined by the world step order. No host networking.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Debug)]
struct Cable {
    up: bool,
    queues: [VecDeque<Vec<u8>>; 2],
    sent: [u64; 2],
    dropped: [u64; 2],
}

#[derive(Clone, Debug)]
pub struct EthernetPort {
    cable: Arc<Mutex<Cable>>,
    side: usize,
}

impl EthernetPort {
    pub fn pair() -> (Self, Self) {
        let cable = Arc::new(Mutex::new(Cable {
            up: true,
            queues: Default::default(),
            sent: [0; 2],
            dropped: [0; 2],
        }));
        (
            Self {
                cable: cable.clone(),
                side: 0,
            },
            Self { cable, side: 1 },
        )
    }
    pub fn link_up(&self) -> bool {
        self.cable.lock().unwrap().up
    }
    pub fn set_link(&self, up: bool) {
        let mut c = self.cable.lock().unwrap();
        c.up = up;
        if !up {
            for i in 0..2 {
                c.dropped[1 - i] += c.queues[i].len() as u64;
                c.queues[i].clear();
            }
        }
    }
    /// Accepted and dropped frames from this end, including drops on disconnect.
    pub fn counters(&self) -> (u64, u64) {
        let c = self.cable.lock().unwrap();
        (c.sent[self.side], c.dropped[self.side])
    }
    pub fn send(&self, frame: Vec<u8>) -> bool {
        let mut c = self.cable.lock().unwrap();
        if !c.up || !(14..=1522).contains(&frame.len()) || c.queues[1 - self.side].len() >= 64 {
            c.dropped[self.side] += 1;
            return false;
        }
        c.sent[self.side] += 1;
        c.queues[1 - self.side].push_back(frame);
        true
    }
    pub fn receive(&self) -> Option<Vec<u8>> {
        self.cable.lock().unwrap().queues[self.side].pop_front()
    }
}
