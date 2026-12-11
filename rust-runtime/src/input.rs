use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
pub type Input = Arc<Mutex<VecDeque<[u8; 20]>>>;
pub fn enqueue(input: &Input, kind: u32, x: f32, y: f32) {
    if !(1..=7).contains(&kind) || !x.is_finite() || !y.is_finite() {
        return;
    }
    let mut packet = [0; 20];
    packet[..4].copy_from_slice(&kind.to_le_bytes());
    packet[4..8].copy_from_slice(&x.clamp(0., 320.).to_le_bytes());
    packet[8..12].copy_from_slice(&y.clamp(0., 480.).to_le_bytes());
    push(input, packet);
}

pub fn push(input: &Input, packet: [u8; 20]) {
    let kind = packet[0];
    let mut queue = input.lock().unwrap();
    // Preserve the first movement, the newest position and every button edge.
    if matches!(kind, 2 | 9) && queue.len() >= 2 && queue[queue.len() - 2][0] == kind && queue.back().unwrap()[0] == kind {
        *queue.back_mut().unwrap() = packet;
    } else {
        queue.push_back(packet);
    }
    if let Some(t)=crate::display::trace_time(){eprintln!("input-queued {t:.6} {kind} {}",queue.len());}
}

pub fn packet_size(packet: &[u8; 20]) -> u32 {
    if packet[0] <= 7 { 12 } else { 20 }
}

use crate::mach::{Envelope, Ports};
use std::time::Duration;

const SAMPLE_INTERVAL: Duration = Duration::from_micros(16_667);
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct TouchDelivery {
    last_sample: Option<Duration>,
    destination: Option<u32>,
    sent_since_sample: bool,
    sampled_input: bool,
    consumed: std::cell::Cell<Option<Duration>>,
}
impl TouchDelivery {
    fn drained(&self, rights: &Ports, pid: u32) -> bool {
        self.destination.is_none_or(|port| rights.queues.borrow().get(&port)
            .is_none_or(|q| !q.iter().any(|msg| Self::is_graphics_event(msg, pid))))
    }
    pub fn wake_delivered(&self, rights: &Ports, pid: u32) -> bool {
        self.drained(rights, pid)
    }
    fn is_pointer(packet: &[u8]) -> bool {
        matches!(u32::from_le_bytes(packet[..4].try_into().unwrap()), 1..=3 | 8..=10)
    }
    pub fn sampled(&mut self, packet: &[u8], now: Duration) {
        self.sampled_input = true;
        if Self::is_pointer(packet) {
            self.last_sample = Some(now);
            self.sent_since_sample = false;
            self.consumed.set(None);
        }
    }
    pub fn sent_device_event(&self, message: &Envelope, pid: u32) -> bool {
        self.sampled_input && Self::is_device_event(message, pid)
    }
    pub fn is_device_event(message: &Envelope, pid: u32) -> bool {
        Self::is_graphics_event(message, pid) && message.bytes.get(24..28).is_some_and(|field| {
            matches!(u32::from_le_bytes(field.try_into().unwrap()), 0x20bb9 | 10 | 11 | 1000 | 1001 | 1010 | 1011)
        })
    }
    pub fn sent(&mut self, dest: u32, message: &Envelope, pid: u32) {
        if self.last_sample.is_some() && Self::is_graphics_event(message, pid) {
            self.destination = Some(dest);
            self.sent_since_sample = true;
            self.consumed.set(None);
        }
    }
    fn is_graphics_event(message: &Envelope, pid: u32) -> bool {
        message.audit[5] == pid && message.bytes.get(20..24) == Some(&123u32.to_le_bytes())
    }
    pub fn ready(&self, packet: &[u8], now: Duration, rights: &Ports, pid: u32) -> bool {
        if !Self::is_pointer(packet) { return true; }
        let Some(last) = self.last_sample else { return true; };
        let age = now.saturating_sub(last);
        if self.destination.is_some() {
            if !self.drained(rights, pid) {
                self.consumed.set(None);
                return age >= DELIVERY_TIMEOUT;
            }
            if self.sent_since_sample {
                // The receiving run loop can drain many Mach messages before dispatching
                // even one touch to UIKit. Space samples from consumption as well as send,
                // allowing both intervals to overlap when drain is observed early.
                let consumed = self.consumed.get().unwrap_or_else(|| {
                    self.consumed.set(Some(now));
                    now
                });
                return age >= SAMPLE_INTERVAL && now.saturating_sub(consumed) >= SAMPLE_INTERVAL;
            }
        }
        age >= SAMPLE_INTERVAL
    }
}

impl crate::machine::Machine {
    pub fn readable_input_bytes(&self) -> u32 {
        let queue=self.world.input.lock().unwrap();
        queue.front().filter(|p| self.threads.touch_delivery.ready(*p,self.world.clock.elapsed(),&self.rights,self.process.pid)).map_or(0, |p| packet_size(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_motion_keeps_first_and_latest_positions_between_button_edges() {
        let input = Input::default();
        for (kind, x) in [(1, 10), (2, 20), (2, 30), (2, 40), (3, 41), (1, 50), (2, 55), (3, 60)] {
            enqueue(&input, kind, x as f32, 40.0);
        }
        let actual: Vec<_> = input.lock().unwrap().iter().map(|p| {
            (p[0], f32::from_le_bytes(p[4..8].try_into().unwrap()) as u32)
        }).collect();
        assert_eq!(actual, [(1, 10), (2, 20), (2, 40), (3, 41), (1, 50), (2, 55), (3, 60)]);
    }
}
