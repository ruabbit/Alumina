//! The modem's end of H5, the reliable link libH5Dynamic.dylib (10B329) runs
//! over the iPhone 5 UART.
//!
//! It is the Bluetooth three-wire transport with Apple's header: SLIP frames
//! (0x386ffd54), a sliding window of up to seven packets, and link messages
//! that bring the link up. One difference from the Bluetooth layout matters:
//! the length's low byte has a header byte of its own and its top four bits
//! share a byte with the packet type (0x386ff62c, 0x386ff6e4).
//!
//! The host starts every exchange, so the modem only answers link messages. The
//! line loses nothing, so there is no resend timer on this side.

use std::collections::VecDeque;

const END: u8 = 0xc0;
const ESCAPE: u8 = 0xdb;

const ACK: u8 = 0;
const DATA: u8 = 1;
const LINK_CONTROL: u8 = 15;

// Link messages, from the table at 0x3ad70380.
const SYNC: [u8; 2] = [0x01, 0x7e];
const SYNC_RESPONSE: [u8; 2] = [0x02, 0x7d];
const CONFIG: [u8; 2] = [0x03, 0xfc];
const CONFIG_RESPONSE: [u8; 2] = [0x04, 0x7b];
const WAKEUP: [u8; 2] = [0x05, 0xfa];
const WOKEN: [u8; 2] = [0x06, 0xf9];
const SLEEP: [u8; 2] = [0x07, 0x78];

const WINDOW: u8 = 7;
/// Version 1 in the configuration field's top three bits (0x387005f8).
const VERSION: u8 = 1 << 5;
/// The header's length field has twelve bits.
pub const MAX_PAYLOAD: usize = 0xfff;

/// The CRC-16 both HDLC and H5 use.
fn crc(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0xffff, |crc, &byte| {
        (0..8).fold(crc ^ u16::from(byte), |crc, _| (crc >> 1) ^ if crc & 1 == 1 { 0x8408 } else { 0 })
    })
}

#[derive(Debug, PartialEq)]
struct Packet {
    sequence: u8,
    acknowledge: u8,
    integrity: bool,
    reliable: bool,
    kind: u8,
    payload: Vec<u8>,
}
impl Packet {
    fn encode(&self) -> Vec<u8> {
        let length = self.payload.len();
        debug_assert!(length <= MAX_PAYLOAD);
        let mut packet = vec![
            self.sequence | self.acknowledge << 3 | u8::from(self.integrity) << 6 | u8::from(self.reliable) << 7,
            self.kind | (length >> 4) as u8 & 0xf0,
            length as u8,
        ];
        packet.push(!packet.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte)));
        packet.extend(&self.payload);
        if self.integrity { packet.extend((!crc(&packet)).to_le_bytes()); }
        let mut frame = vec![END];
        for byte in packet {
            match byte {
                END => frame.extend([ESCAPE, 0xdc]),
                ESCAPE => frame.extend([ESCAPE, 0xdd]),
                _ => frame.push(byte),
            }
        }
        frame.push(END);
        frame
    }

    /// `frame` is what lies between two END bytes.
    fn decode(frame: &[u8]) -> Option<Self> {
        let mut packet = Vec::with_capacity(frame.len());
        let mut bytes = frame.iter();
        while let Some(&byte) = bytes.next() {
            packet.push(if byte != ESCAPE { byte } else {
                match bytes.next()? { 0xdc => END, 0xdd => ESCAPE, _ => return None }
            });
        }
        let header: [u8; 4] = *packet.first_chunk()?;
        if header.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte)) != 0xff { return None; }
        let integrity = header[0] & 0x40 != 0;
        if integrity {
            if crc(&packet) != 0xf0b8 { return None; }
            packet.truncate(packet.len() - 2);
        }
        let payload = packet.split_off(4);
        if payload.len() != usize::from(header[1] & 0xf0) << 4 | usize::from(header[2]) { return None; }
        Some(Self {
            sequence: header[0] & 7,
            acknowledge: header[0] >> 3 & 7,
            integrity,
            reliable: header[0] & 0x80 != 0,
            kind: header[1] & 0xf,
            payload,
        })
    }
}

pub struct Link {
    active: bool,
    /// The sequence number the host's next data packet has to carry.
    expected: u8,
    /// The sequence number of the next packet sent from here.
    next: u8,
    unacknowledged: u8,
    window: u8,
    integrity: bool,
    owes_acknowledgement: bool,
    received: Vec<u8>,
    waiting: VecDeque<Vec<u8>>,
    out: Vec<u8>,
}
impl Default for Link {
    fn default() -> Self {
        Self {
            active: false,
            expected: 0,
            next: 0,
            unacknowledged: 0,
            window: WINDOW,
            integrity: true,
            owes_acknowledgement: false,
            received: Vec::new(),
            waiting: VecDeque::new(),
            out: Vec::new(),
        }
    }
}
impl Link {
    pub fn active(&self) -> bool { self.active }

    /// Drops a frame cut short by the host closing the port.
    pub fn reopen(&mut self) { self.received.clear(); }

    /// Takes bytes off the line and returns the data packets' payloads.
    pub fn receive(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.received.extend_from_slice(bytes);
        let mut payloads = Vec::new();
        while let Some(end) = self.received.iter().position(|&byte| byte == END) {
            let frame: Vec<u8> = self.received.drain(..=end).collect();
            // The host puts up to three END bytes in front of a frame.
            if frame.len() == 1 { continue; }
            match Packet::decode(&frame[..end]) {
                Some(packet) => payloads.extend(self.accept(packet)),
                None => log(format_args!("h5 bad frame bytes={:02x?}", &frame[..frame.len().min(32)])),
            }
        }
        // No frame is longer than its fully escaped packet.
        if self.received.len() > 2 * (MAX_PAYLOAD + 6) { self.received.clear(); }
        payloads
    }

    /// Queues one payload for the host.
    pub fn send(&mut self, payload: Vec<u8>) { self.waiting.push_back(payload); }

    /// What goes out on the line now: link messages, then as much queued data
    /// as the window takes, or a bare acknowledgement if no data carries it.
    pub fn flush(&mut self) -> Vec<u8> {
        while self.active && self.unacknowledged < self.window && let Some(payload) = self.waiting.pop_front() {
            let sequence = self.next;
            self.next = (self.next + 1) & 7;
            self.unacknowledged += 1;
            self.transmit(DATA, sequence, true, payload);
        }
        if std::mem::take(&mut self.owes_acknowledgement) { self.transmit(ACK, 0, false, Vec::new()); }
        std::mem::take(&mut self.out)
    }

    fn transmit(&mut self, kind: u8, sequence: u8, reliable: bool, payload: Vec<u8>) {
        let packet = Packet { sequence, acknowledge: self.expected, integrity: self.integrity, reliable, kind, payload };
        self.out.extend(packet.encode());
        // Every packet acknowledges what has arrived so far.
        self.owes_acknowledgement = false;
    }

    fn accept(&mut self, packet: Packet) -> Option<Vec<u8>> {
        let outstanding = self.next.wrapping_sub(packet.acknowledge) & 7;
        if self.active && outstanding < self.unacknowledged { self.unacknowledged = outstanding; }
        match packet.kind {
            LINK_CONTROL => { self.link_message(&packet.payload); None }
            DATA if !self.active => { log(format_args!("h5 data before the link is up")); None }
            DATA if !packet.reliable => Some(packet.payload),
            DATA => {
                self.owes_acknowledgement = true;
                if packet.sequence != self.expected {
                    log(format_args!("h5 data sequence={} expected={}", packet.sequence, self.expected));
                    return None;
                }
                self.expected = (self.expected + 1) & 7;
                Some(packet.payload)
            }
            ACK => None,
            kind => { log(format_args!("h5 unknown packet type={kind}")); None }
        }
    }

    fn link_message(&mut self, message: &[u8]) {
        let (Some(name), configuration) = (message.first_chunk::<2>(), message.get(2)) else { return };
        log(format_args!("h5 link message={message:02x?} active={}", self.active));
        let answer = match *name {
            // The host starts over, after enabling H5 and each time it reopens
            // the port. Everything in flight is gone.
            SYNC => {
                *self = Self { received: std::mem::take(&mut self.received), out: std::mem::take(&mut self.out), ..Self::default() };
                SYNC_RESPONSE.to_vec()
            }
            CONFIG => {
                // Both sides settle on the smaller window and use the checksum
                // only if both want it (0x3870064c).
                if let Some(&field) = configuration {
                    self.window = self.window.min(field & 7);
                    self.integrity &= field & 0x10 != 0;
                }
                self.active = true;
                [&CONFIG_RESPONSE[..], &[self.window | u8::from(self.integrity) << 4 | VERSION]].concat()
            }
            WAKEUP => WOKEN.to_vec(),
            SLEEP => return,
            _ => return,
        };
        self.transmit(LINK_CONTROL, 0, false, answer);
    }
}

fn log(message: std::fmt::Arguments) { crate::modem_uart::log(message); }

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The host's end, as far as the tests need it.
    #[derive(Default)]
    pub(crate) struct Host { sequence: u8, expected: u8 }
    impl Host {
        fn control(&self, message: &[u8]) -> Vec<u8> {
            Packet { sequence: 0, acknowledge: self.expected, integrity: true, reliable: false, kind: LINK_CONTROL, payload: message.to_vec() }.encode()
        }
        pub(crate) fn sync(&mut self) -> Vec<u8> { *self = Self::default(); self.control(&SYNC) }
        pub(crate) fn configure(&self) -> Vec<u8> { self.control(&[3, 0xfc, 0x37]) }
        pub(crate) fn data(&mut self, payload: &[u8]) -> Vec<u8> {
            let packet = Packet { sequence: self.sequence, acknowledge: self.expected, integrity: true, reliable: true, kind: DATA, payload: payload.to_vec() };
            self.sequence = (self.sequence + 1) & 7;
            packet.encode()
        }
        /// The payloads in `bytes`, checking that they acknowledge everything sent.
        pub(crate) fn read(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
            let mut payloads = Vec::new();
            for packet in packets(bytes) {
                assert_eq!(packet.acknowledge, self.sequence);
                if packet.kind != DATA { continue; }
                assert_eq!((packet.sequence, packet.reliable), (self.expected, true));
                self.expected = (self.expected + 1) & 7;
                payloads.push(packet.payload);
            }
            payloads
        }
    }
    fn packets(bytes: &[u8]) -> Vec<Packet> {
        bytes.split(|&byte| byte == END).filter(|frame| !frame.is_empty()).map(|frame| Packet::decode(frame).unwrap()).collect()
    }
    fn up() -> (Link, Host) {
        let (mut link, mut host) = (Link::default(), Host::default());
        link.receive(&host.sync());
        link.receive(&host.configure());
        link.flush();
        assert!(link.active());
        (link, host)
    }

    #[test]
    fn the_header_follows_libh5_and_not_bluetooth() {
        // 0x123 bytes: the top four bits next to the type, then the low byte.
        let packet = Packet { sequence: 5, acknowledge: 2, integrity: false, reliable: true, kind: DATA, payload: vec![0; 0x123] };
        let frame = packet.encode();
        assert_eq!(frame[..5], [0xc0, 0x95, 0x11, 0x23, 0x36]);
        assert_eq!(Packet::decode(&frame[1..frame.len() - 1]).unwrap(), packet);
    }

    #[test]
    fn frames_escape_their_delimiters_and_reject_damage() {
        let packet = Packet { sequence: 0, acknowledge: 0, integrity: true, reliable: true, kind: DATA, payload: vec![0xc0, 0xdb, 0x7e] };
        let frame = packet.encode();
        // header[0] is 0xc0 (reliable | integrity), which is itself SLIP-escaped as [0xdb, 0xdc].
        assert_eq!(frame[1..3], [0xdb, 0xdc]);
        assert_eq!(frame[6..11], [0xdb, 0xdc, 0xdb, 0xdd, 0x7e]);
        let inner = &frame[1..frame.len() - 1];
        assert_eq!(Packet::decode(inner).unwrap(), packet);
        for at in 0..inner.len() {
            let mut damaged = inner.to_vec();
            damaged[at] ^= 1;
            assert_eq!(Packet::decode(&damaged), None, "byte {at}");
        }
        for length in 0..inner.len() { assert_eq!(Packet::decode(&inner[..length]), None, "length {length}"); }
    }

    #[test]
    fn the_link_comes_up_with_the_messages_libh5_expects() {
        let (mut link, mut host) = (Link::default(), Host::default());
        assert!(link.receive(&host.data(b"early")).is_empty());
        assert!(link.flush().is_empty());
        link.receive(&host.sync());
        assert_eq!(packets(&link.flush()).pop().unwrap().payload, [2, 0x7d]);
        assert!(!link.active());
        link.receive(&host.configure());
        let answer = packets(&link.flush()).pop().unwrap();
        assert_eq!((answer.kind, &answer.payload[..]), (LINK_CONTROL, &[4, 0x7b, 0x37][..]));
        link.receive(&host.control(&WAKEUP));
        assert_eq!(packets(&link.flush()).pop().unwrap().payload, WOKEN);
        link.receive(&host.control(&SLEEP));
        assert!(link.flush().is_empty());
    }

    #[test]
    fn a_host_without_checksums_or_a_full_window_is_matched() {
        let (mut link, mut host) = (Link::default(), Host::default());
        link.receive(&host.sync());
        link.receive(&host.control(&[3, 0xfc, 0x22]));
        link.flush();
        for _ in 0..5 { link.send(vec![1]); }
        let sent = packets(&link.flush());
        assert_eq!(sent.len(), 2);
        assert!(sent.iter().all(|packet| !packet.integrity));
    }

    #[test]
    fn data_is_acknowledged_once_and_in_order() {
        let (mut link, mut host) = up();
        let first = host.data(b"one");
        assert_eq!(link.receive(&first), [b"one"]);
        // Nothing to say: a bare acknowledgement.
        let answer = packets(&link.flush());
        assert_eq!((answer.len(), answer[0].kind, answer[0].acknowledge), (1, ACK, 1));
        // The same packet again is acknowledged and not delivered twice.
        assert!(link.receive(&first).is_empty());
        assert_eq!(packets(&link.flush())[0].acknowledge, 1);
        // An answer carries the acknowledgement itself.
        assert_eq!(link.receive(&host.data(b"two")), [b"two"]);
        link.send(b"reply".to_vec());
        assert_eq!(host.read(&link.flush()), [b"reply"]);
        assert!(link.flush().is_empty());
    }

    #[test]
    fn the_window_holds_packets_back_until_the_host_acknowledges() {
        let (mut link, mut host) = up();
        for value in 0..20u8 { link.send(vec![value]); }
        let mut seen = Vec::new();
        loop {
            let sent = host.read(&link.flush());
            if sent.is_empty() { break; }
            assert!(sent.len() <= 7);
            seen.extend(sent.concat());
            let acknowledgement = Packet { sequence: 0, acknowledge: host.expected, integrity: true, reliable: false, kind: ACK, payload: Vec::new() };
            link.receive(&acknowledgement.encode());
        }
        assert_eq!(seen, (0..20).collect::<Vec<u8>>());
    }

    #[test]
    fn a_sync_starts_the_numbering_over() {
        let (mut link, mut host) = up();
        link.receive(&host.data(b"one"));
        link.send(b"lost".to_vec());
        link.receive(&host.sync());
        assert!(!link.active());
        assert_eq!(packets(&link.flush()).len(), 1);
        link.receive(&host.configure());
        link.flush();
        assert_eq!(link.receive(&host.data(b"again")), [b"again"]);
    }
}
