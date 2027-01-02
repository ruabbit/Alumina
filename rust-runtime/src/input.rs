use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
pub type Input = Arc<Mutex<VecDeque<[u8; 20]>>>;
static INPUT_EPOCH: AtomicU64 = AtomicU64::new(0);
#[inline]
pub fn input_epoch() -> u64 {
    INPUT_EPOCH.load(Ordering::Acquire)
}
pub fn enqueue(input: &Input, kind: u32, x: f32, y: f32) {
    if !(1..=7).contains(&kind) || !x.is_finite() || !y.is_finite() {
        return;
    }
    let mut packet = [0; 20];
    packet[..4].copy_from_slice(&kind.to_le_bytes());
    packet[4..8].copy_from_slice(&x.to_le_bytes());
    packet[8..12].copy_from_slice(&y.to_le_bytes());
    push_tagged(input, packet, "mouse");
}

pub fn push(input: &Input, packet: [u8; 20]) {
    push_tagged(input, packet, "native");
}

pub fn push_tagged(input: &Input, packet: [u8; 20], source: &str) {
    let kind = packet[0];
    let qlen = {
        let mut queue = input.lock().unwrap();
        // Preserve the first movement, the newest position and every button edge.
        if matches!(kind, 2 | 9) && queue.len() >= 2 && queue[queue.len() - 2][0] == kind && queue.back().unwrap()[0] == kind {
            *queue.back_mut().unwrap() = packet;
        } else {
            queue.push_back(packet);
        }
        let len = queue.len();
        INPUT_EPOCH.fetch_add(1, Ordering::Release);
        if let Some(t)=crate::display::trace_time(){eprintln!("input-queued {t:.6} {kind} {len}");}
        len
    };
    if crate::perf_trace::active() && (1..=10).contains(&kind) {
        let x = f32::from_le_bytes(packet[4..8].try_into().unwrap());
        let y = f32::from_le_bytes(packet[8..12].try_into().unwrap());
        crate::perf_trace::record_input("queued", source, u32::from(kind), x, y, qlen);
    }
}

/// Keep a contact on the panel of the guest that reads it. The hosts queue points
/// without knowing the model, so the edge is applied when the guest takes the packet.
pub fn clamp_to_screen(packet: &mut [u8; 20], screen: crate::display::ScreenSize) {
    if !(1..=7).contains(&packet[0]) { return; }
    let (width, height) = screen.points();
    for (at, max) in [(4, width), (8, height)] {
        let value = f32::from_le_bytes(packet[at..at + 4].try_into().unwrap());
        packet[at..at + 4].copy_from_slice(&value.clamp(0., max).to_le_bytes());
    }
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
    pub fn sent(&mut self, dest: u32, message: &Envelope, pid: u32) -> bool {
        if self.last_sample.is_some() && Self::is_graphics_event(message, pid) {
            self.destination = Some(dest);
            self.sent_since_sample = true;
            self.consumed.set(None);
            return true;
        }
        false
    }
    pub(crate) fn is_graphics_event(message: &Envelope, pid: u32) -> bool {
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
                // even one touch to UIKit. Space samples from actual consumption time
                // (recorded when receive_msg drains the tracked graphics event) as well as
                // send time, falling back to first-observed drain time when queues are
                // popped directly without receive_msg.
                let consumed = self.consumed.get().unwrap_or_else(|| {
                    let observed = self
                        .destination
                        .and_then(|port| rights.touch_consumed_at(port, pid))
                        .filter(|&at| at >= last && at <= now)
                        .unwrap_or(now);
                    self.consumed.set(Some(observed));
                    observed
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
    fn contacts_stay_on_the_panel_of_the_reading_guest() {
        use crate::display::ScreenSize;
        let read = |x, y, screen| {
            let input = Input::default();
            enqueue(&input, 1, x, y);
            let mut packet = input.lock().unwrap().pop_front().unwrap();
            clamp_to_screen(&mut packet, screen);
            [4, 8].map(|at| f32::from_le_bytes(packet[at..at + 4].try_into().unwrap()))
        };
        for (screen, height) in [(ScreenSize::RETINA_3_5, 480.), (ScreenSize::RETINA_4, 568.)] {
            assert_eq!(read(400., 900., screen), [320., height]);
            assert_eq!(read(-5., -1., screen), [0., 0.]);
            assert_eq!(read(46., 435., screen), [46., 435.]);
        }
        // The iPhone 5 dock lies below the edge of the shorter panel.
        assert_eq!(read(46., 523., ScreenSize::RETINA_4), [46., 523.]);
        assert_eq!(read(46., 523., ScreenSize::RETINA_3_5), [46., 480.]);
        // Keyboard packets carry other fields at the same offsets.
        let mut key = [0xff; 20]; key[0] = 11;
        let before = key;
        clamp_to_screen(&mut key, ScreenSize::RETINA_3_5);
        assert_eq!(key, before);
    }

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
