//! The MDM9615's UART, `/dev/cu.debug` on iPhone 5.
//!
//! CommCenter's router (libmav_ipc_router_dynamic.dylib, 10B329) opens it with
//! O_RDWR | O_EXCL right after the modem enumerates on HSIC, and holds back all
//! QMI until the modem answers a DIAG echo here. Without the node the open fails
//! with ENOENT and libH5 drops every byte written (0x38702938).
//!
//! What the port speaks at power-on is DIAG in asynchronous HDLC. Requests this
//! module does not know are logged and left unanswered.

use crate::modem_usb::{hdlc_frame, hdlc_payload};

pub const PATH: &str = "/dev/cu.debug";

const TIOCGETA: u32 = 0x402c_7413;
const TIOCSETA: u32 = 0x802c_7414;
/// IOSSIOSPEED: the line rate, set apart from termios (0x387023be in libH5).
const IOSSIOSPEED: u32 = 0x8004_5402;
/// DIAG loopback: the response repeats the request (ETLBBParseEchoResponse
/// compares the whole payload).
const DIAG_ECHO: u8 = 0x7b;
/// ETLRouterSequence: `[0x4b, 0xfd, 0x31, 0x00, action=1, len=1 (u16 LE), enable=1]`
/// switches `/dev/cu.debug` into H5 SLIP framing (libmav_ipc_router_dynamic 0x38b63930).
const ENABLE_H5: [u8; 8] = [0x4b, 0xfd, 0x31, 0x00, 0x01, 0x01, 0x00, 0x01];
/// ETLUARTSetInactivityTimer: `[0x4b, 0xfd, 0x2c, 0x00, ms (u32 LE)]` expects
/// `[0x4b, 0xfd, 0x2c, 0x00, 0x01]` (0x38b7236c).
const SET_INACTIVITY_TIMER: [u8; 4] = [0x4b, 0xfd, 0x2c, 0x00];
/// Larger than any DIAG request, so a stream without flags cannot grow forever.
const MAX_FRAME: usize = 16 << 10;

/// The line and the modem behind it. It belongs to the machine and not to an
/// open file: the router closes and reopens the port to change its speed.
pub struct Uart {
    termios: [u8; 44],
    speed: u32,
    received: Vec<u8>,
    h5: Option<crate::modem_h5::Link>,
    qmi: crate::modem_usb::Qmi,
    peer: Option<std::rc::Weak<crate::files::Endpoint>>,
}
impl Default for Uart {
    fn default() -> Self {
        let mut termios = [0; 44];
        // CREAD | CS8 and 9600 baud, a serial port nobody has configured.
        termios[8..12].copy_from_slice(&0x0000_0b00u32.to_le_bytes());
        for at in [36, 40] { termios[at..at + 4].copy_from_slice(&9600u32.to_le_bytes()); }
        Self { termios, speed: 9600, received: Vec::new(), h5: None, qmi: Default::default(), peer: None }
    }
}
impl Uart {
    /// Forgets half a request left over from an earlier open.
    pub fn open(&mut self) {
        self.received.clear();
        if let Some(link) = &mut self.h5 { link.reopen(); }
        log(format_args!("open speed={} h5={}", self.speed, self.h5.is_some()));
    }

    pub fn attach_peer(&mut self, peer: std::rc::Weak<crate::files::Endpoint>) {
        self.peer = Some(peer);
    }

    /// Pushes a fresh `NAS_SYS_INFO_IND` over H5 UART when USB DMS enters ONLINE mode.
    pub fn notify_online(&mut self, build: &str) {
        let Some(dialect) = crate::modem_mdm9615::dialect(build) else { return; };
        let Some(peer) = self.peer.as_ref().and_then(std::rc::Weak::upgrade) else { return; };
        let Some(link) = self.h5.as_mut() else { return; };
        let inds = self.qmi.online_nas_indications(1, dialect);
        if inds.is_empty() {
            return;
        }
        for ind in inds {
            if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                eprintln!("bb-qmi IND interface=uart-online bytes={} ind={:02x?}", ind.len(), ind);
            }
            for chunk in ind.chunks(crate::modem_h5::MAX_PAYLOAD) {
                link.send(chunk.to_vec());
            }
        }
        let wire = link.flush();
        if !wire.is_empty() {
            let _ = peer.write(&wire);
        }
    }

    /// Pushes unsolicited QMI NAS indications over H5 UART when `modem_usb::set_profile()`
    /// updates cellular data / registration / RAT state mid-session on MDM9615.
    pub fn sync_runtime_profile(&mut self, build: &str) {
        let current_gen = crate::modem_usb::profile_generation();
        if !self.qmi.needs_profile_sync(current_gen) {
            return;
        }
        let Some(dialect) = crate::modem_mdm9615::dialect(build) else { return; };
        let Some(peer) = self.peer.as_ref().and_then(std::rc::Weak::upgrade) else { return; };
        let Some(link) = self.h5.as_mut() else { return; };
        if !self.qmi.sync_runtime_profile(dialect) {
            return;
        }
        let inds = self.qmi.take_indications();
        if inds.is_empty() {
            return;
        }
        for (_, ind) in inds {
            if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                eprintln!("bb-qmi IND interface=uart-profile bytes={} ind={:02x?}", ind.len(), ind);
            }
            for chunk in ind.chunks(crate::modem_h5::MAX_PAYLOAD) {
                link.send(chunk.to_vec());
            }
        }
        let wire = link.flush();
        if !wire.is_empty() {
            let _ = peer.write(&wire);
        }
    }

    /// Resets the UART link and its H5/QMI state when the MDM9615 baseband is hard-reset.
    pub fn reset(&mut self) {
        self.received.clear();
        self.h5 = None;
        self.qmi = Default::default();
        log(format_args!("reset speed={}", self.speed));
    }

    /// `argument` is the ioctl's parameter block, in and out. Returns how much
    /// of it to copy back, or the errno.
    pub fn ioctl(&mut self, request: u32, argument: &mut [u8]) -> Result<usize, u32> {
        const EINVAL: u32 = 22;
        const ENOTTY: u32 = 25;
        let result = match request {
            TIOCGETA => argument.get_mut(..44).ok_or(EINVAL).map(|out| { out.copy_from_slice(&self.termios); 44 }),
            TIOCSETA => argument.get(..44).ok_or(EINVAL).map(|new| { self.termios.copy_from_slice(new); 0 }),
            IOSSIOSPEED => argument.first_chunk().ok_or(EINVAL).map(|speed| { self.speed = u32::from_le_bytes(*speed); 0 }),
            _ => Err(ENOTTY),
        };
        log(format_args!("ioctl request={request:#010x} speed={} result={result:?}", self.speed));
        result
    }

    /// Takes what the host wrote and returns what the modem sends back.
    /// `booted` is false until the second-stage images are in: nothing listens
    /// on the line before that.
    pub fn receive(&mut self, bytes: &[u8], booted: bool, build: &str) -> Vec<u8> {
        let pri = std::cell::Cell::new(None);
        self.receive_with_pri(bytes, booted, build, &pri)
    }

    pub fn receive_with_pri(
        &mut self,
        bytes: &[u8],
        booted: bool,
        build: &str,
        committed_pri: &std::cell::Cell<Option<(u8, u8, u16)>>,
    ) -> Vec<u8> {
        if !booted {
            log(format_args!("dropped bytes={}: the modem has not booted", bytes.len()));
            self.received.clear();
            self.h5 = None;
            self.qmi = Default::default();
            return Vec::new();
        }
        if self.h5.is_some() {
            return self.receive_h5(bytes, build, committed_pri);
        }
        self.received.extend_from_slice(bytes);
        let mut out = Vec::new();
        // Frames end with a flag. The router sends ten more in front of each
        // one to wake the UART, which read as empty frames.
        while let Some(end) = self.received.iter().position(|&byte| byte == 0x7e) {
            let mut frame: Vec<u8> = self.received.drain(..=end).collect();
            if frame.len() == 1 { continue; }
            frame.insert(0, 0x7e);
            match hdlc_payload(&frame) {
                Some(request) if request == ENABLE_H5 => {
                    log(format_args!("h5 enabled"));
                    self.h5 = Some(crate::modem_h5::Link::default());
                    let leftover = std::mem::take(&mut self.received);
                    if !leftover.is_empty() {
                        out.extend(self.receive_h5(&leftover, build, committed_pri));
                    }
                    return out;
                }
                Some(request) => out.extend(diag(&request).map(|response| hdlc_frame(&response)).unwrap_or_default()),
                None => log(format_args!("bad frame bytes={:02x?}", &frame[..frame.len().min(32)])),
            }
        }
        if self.received.len() > MAX_FRAME { self.received.clear(); }
        out
    }

    fn receive_h5(
        &mut self,
        bytes: &[u8],
        build: &str,
        committed_pri: &std::cell::Cell<Option<(u8, u8, u16)>>,
    ) -> Vec<u8> {
        let payloads = self.h5.as_mut().expect("h5 active").receive(bytes);
        for payload in payloads {
            // After `Rerouting for QMI over UART`, libmav_ipc_router sends raw
            // QMUX frames directly as H5 DATA payloads without HDLC framing.
            let is_qmux = payload.len() >= 12
                && payload[0] == 0x01
                && u16::from_le_bytes([payload[1], payload[2]]) as usize + 1 == payload.len();
            if is_qmux {
                let offset = if payload[4] == 0 { 8 } else { 9 };
                let msg = u16::from_le_bytes([payload[offset], payload[offset + 1]]);
                if let Some(reply) = crate::modem_mdm9615::respond_with_pri(&mut self.qmi, 1, &payload, build, committed_pri) {
                    if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                        eprintln!(
                            "bb-qmi OUT interface=uart service={} msg={:#06x} request={:02x?}",
                            payload[4], msg, payload
                        );
                        eprintln!(
                            "bb-qmi IN interface=uart bytes={} reply={:02x?}",
                            reply.len(), reply
                        );
                    }
                    let inds = self.qmi.take_indications();
                    let link = self.h5.as_mut().expect("h5 active");
                    for chunk in reply.chunks(crate::modem_h5::MAX_PAYLOAD) {
                        link.send(chunk.to_vec());
                    }
                    for (_, ind) in inds {
                        if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                            eprintln!(
                                "bb-qmi IND interface=uart bytes={} ind={:02x?}",
                                ind.len(), ind
                            );
                        }
                        for chunk in ind.chunks(crate::modem_h5::MAX_PAYLOAD) {
                            link.send(chunk.to_vec());
                        }
                    }
                } else {
                    log(format_args!(
                        "h5 qmux unhandled service={} msg={:#06x} bytes={:02x?}",
                        payload[4], msg, &payload[..payload.len().min(48)]
                    ));
                }
                continue;
            }
            log(format_args!(
                "h5 data len={} bytes={:02x?}",
                payload.len(),
                &payload[..payload.len().min(48)]
            ));
            let replies = self.feed_hdlc_in_h5(&payload);
            let link = self.h5.as_mut().expect("h5 active");
            for reply in replies {
                for chunk in reply.chunks(crate::modem_h5::MAX_PAYLOAD) {
                    link.send(chunk.to_vec());
                }
            }
        }
        self.h5.as_mut().expect("h5 active").flush()
    }

    fn feed_hdlc_in_h5(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.received.extend_from_slice(bytes);
        let mut replies = Vec::new();
        while let Some(end) = self.received.iter().position(|&byte| byte == 0x7e) {
            let mut frame: Vec<u8> = self.received.drain(..=end).collect();
            if frame.len() == 1 { continue; }
            frame.insert(0, 0x7e);
            match hdlc_payload(&frame) {
                Some(request) => {
                    if let Some(response) = diag(&request) {
                        replies.push(hdlc_frame(&response));
                    }
                }
                None => log(format_args!("h5 bad hdlc bytes={:02x?}", &frame[..frame.len().min(32)])),
            }
        }
        if self.received.len() > MAX_FRAME { self.received.clear(); }
        replies
    }
}

fn diag(request: &[u8]) -> Option<Vec<u8>> {
    let response = match request {
        [DIAG_ECHO, ..] => Some(request.to_vec()),
        _ if request.starts_with(&SET_INACTIVITY_TIMER) => Some(vec![0x4b, 0xfd, 0x2c, 0x00, 0x01]),
        _ => None,
    };
    log(format_args!("diag request={:02x?} answered={}", &request[..request.len().min(48)], response.is_some()));
    response
}

pub(crate) fn log(message: std::fmt::Arguments) {
    if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() { eprintln!("bb-uart {message}"); }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The two pings of run/on2/guest.log, preamble included.
    const PING: [u8; 14] = [0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7b, 0x2c, 0x3d, 0x7e];
    const NAMED_PING: [u8; 26] = [0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7b, 0, 0, 0, 0,
        0x69, 0x6e, 0x69, 0x74, 0x69, 0x61, 0x6c, 0, 0x31, 0x54, 0x7e];

    #[test]
    fn a_ping_is_echoed_byte_for_byte() {
        let mut uart = Uart::default();
        assert_eq!(uart.receive(&PING, true, "10B329"), [0x7e, 0x7b, 0x2c, 0x3d, 0x7e]);
        let reply = uart.receive(&NAMED_PING, true, "10B329");
        assert_eq!(reply, [&[0x7e], &NAMED_PING[10..]].concat());
        assert_eq!(hdlc_payload(&reply).unwrap(), b"\x7b\0\0\0\0initial\0");
    }

    #[test]
    fn requests_may_arrive_split_or_together() {
        let mut uart = Uart::default();
        let mut reply = Vec::new();
        for byte in PING.iter().chain(&NAMED_PING) { reply.extend(uart.receive(&[*byte], true, "10B329")); }
        let mut together = Uart::default();
        assert_eq!(reply, together.receive(&[&PING[..], &NAMED_PING[..]].concat(), true, "10B329"));
        assert_eq!(reply.len(), 5 + 17);
    }

    #[test]
    fn nothing_answers_an_unbooted_modem_a_bad_checksum_or_an_unknown_request() {
        let mut uart = Uart::default();
        assert!(uart.receive(&PING, false, "10B329").is_empty());
        let mut corrupt = NAMED_PING;
        corrupt[16] ^= 1;
        assert!(uart.receive(&corrupt, true, "10B329").is_empty());
        assert!(uart.receive(&hdlc_frame(&[0x4b, 0xfd, 0x31, 0]), true, "10B329").is_empty());
        // None of that leaves the line in a bad state.
        assert_eq!(uart.receive(&PING, true, "10B329").len(), 5);
        uart.receive(&vec![0x55; MAX_FRAME + 1], true, "10B329");
        assert!(uart.received.is_empty());
    }

    #[test]
    fn line_settings_are_kept_and_unknown_ioctls_are_refused() {
        let mut uart = Uart::default();
        let mut termios = [0u8; 44];
        assert_eq!(uart.ioctl(TIOCGETA, &mut termios), Ok(44));
        termios[8..12].copy_from_slice(&0x0003_cb00u32.to_le_bytes()); // what libH5 asks for
        assert_eq!(uart.ioctl(TIOCSETA, &mut termios), Ok(0));
        let mut back = [0u8; 44];
        uart.ioctl(TIOCGETA, &mut back).unwrap();
        assert_eq!(back, termios);
        assert_eq!(uart.ioctl(IOSSIOSPEED, &mut 115_200u32.to_le_bytes()), Ok(0));
        assert_eq!(uart.speed, 115_200);
        assert_eq!(uart.ioctl(0x4004_746a, &mut [0; 4]), Err(25));
        assert_eq!(uart.ioctl(TIOCGETA, &mut [0; 8]), Err(22));
    }

    #[test]
    fn enable_h5_switches_line_to_h5_and_answers_diag_and_qmux_inside_h5() {
        let mut uart = Uart::default();
        assert!(uart.receive(&hdlc_frame(&ENABLE_H5), true, "10B329").is_empty());
        let mut host = crate::modem_h5::tests::Host::default();
        let sync_reply = uart.receive(&host.sync(), true, "10B329");
        assert!(!sync_reply.is_empty());
        let cfg_reply = uart.receive(&host.configure(), true, "10B329");
        assert!(!cfg_reply.is_empty());
        let ping_reply = uart.receive(&host.data(&PING), true, "10B329");
        assert_eq!(host.read(&ping_reply), vec![vec![0x7e, 0x7b, 0x2c, 0x3d, 0x7e]]);
        let timer_req = hdlc_frame(&[0x4b, 0xfd, 0x2c, 0x00, 0xe8, 0x03, 0x00, 0x00]);
        let timer_reply = uart.receive(&host.data(&timer_req), true, "10B329");
        assert_eq!(
            host.read(&timer_reply),
            vec![hdlc_frame(&[0x4b, 0xfd, 0x2c, 0x00, 0x01])]
        );
        // Raw QMUX CTL_SYNC (0x0027) over H5 UART after rerouteQMI.
        let ctl_sync = [0x01, 0x0b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x27, 0x00, 0x00, 0x00];
        let qmi_reply = uart.receive(&host.data(&ctl_sync), true, "10B329");
        let payloads = host.read(&qmi_reply);
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0][..9], [0x01, 0x12, 0x00, 0x80, 0x00, 0x00, 0x01, 0x08, 0x27]);
    }
}
