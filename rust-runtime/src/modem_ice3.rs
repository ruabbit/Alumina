//! Minimal high-fidelity Infineon X-GOLD 618 (ICE3) virtual baseband for iPhone 4 (`iPhone3,1`).
//!
//! Strictly gated on `Device::is_ice3_baseband()` (`Device::IPhone3_1`) so `iPhone4,1` (Qualcomm
//! Trek USB-QMI) and `iPod4,1` are completely unaffected even when sharing build `"10B329"`.
//!
//! Architecture verified by disassembly of `iPhone3,1-10B329` `CommCenterClassic`, `locationd`,
//! and `AppleSerialMultiplexer.framework`:
//! - `CommCenterClassic` opens `/dev/mux.spi-baseband` and calls `ASMIOCCREATEDLCI` (`0xc070780a`)
//!   or `ASMIOCCREATEDLCIEXT` (`0xc0787814`). The kernel returns the created device path
//!   `"/dev/dlci.spi-baseband.<desired_name>"` in `struct[0x30..0x70]`.
//! - Userspace performs NO GSM 07.10 framing: `ATCSFileDescriptorIPCDriver` opens each
//!   `/dev/dlci.spi-baseband.<name>` and exchanges plain-text AT commands & URCs via `read`/`write`/`select`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

thread_local! {
    /// Weak reference to the currently open `/dev/dlci.spi-baseband.chatty` sender endpoint.
    /// `CommCenterClassic` (`GsmRegistrationModel` @ `0x78fc8`) registers all unsolicited
    /// registration/signal URCs (`+creg`, `+cgreg`, `+xreg`, `+xsigstr`) on `ch=chatty` while
    /// sending commands on `ch=reg`. Using `Weak` ensures zero stale handles after close.
    static CHATTY_PEER: RefCell<Option<Weak<crate::files::Endpoint>>> = const { RefCell::new(None) };
}

pub const MUX_PATH: &str = "/dev/mux.spi-baseband";
pub const DLCI_PREFIX: &str = "/dev/dlci.spi-baseband.";
pub const GPS_PATH: &str = "/dev/tty.gps";

// AppleSerialMultiplexer ioctl request codes (from AppleSerialMultiplexer.framework @ 0x33c61000).
pub const ASMIOCCREATEDLCI: u32 = 0xc070_780a; // _IOWR('x', 10, 112)
pub const ASMIOCCREATEDLCIEXT: u32 = 0xc078_7814; // _IOWR('x', 20, 120)
pub const ASMIOC_GET_FATAL_OR_MODE: u32 = 0x4004_7896; // _IOR('x', 150, 4)
pub const ASMIOC_GET_STATS: u32 = 0x4040_78e6; // _IOR('x', 230, 64)
pub const ASMIOC_GET_FATAL_ERROR_CODE: u32 = 0x4004_7990; // _IOR('y', 144, 4) -> 0 (kASMFatalErrorNone)
pub const ASMIOC_GET_FATAL_ERROR_STR: u32 = 0x4100_7991; // _IOR('y', 145, 256)
pub const ASMIOC_Y_GET_U32: u32 = 0x4004_79ae; // _IOR('y', 174, 4)

pub fn is_ice3_device_path(path: &str) -> bool {
    matches!(
        path,
        MUX_PATH | GPS_PATH | "/dev/mux.log" | "/dev/uart.umts" | "/dev/uart.debug"
    ) || path.starts_with(DLCI_PREFIX)
}

pub fn is_dlci_path(path: &str) -> bool {
    path.starts_with(DLCI_PREFIX)
}

fn trace_enabled() -> bool {
    std::env::var_os("ARMV7_TRACE_RADIO").is_some()
        || std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
}

/// Handle ioctls on `/dev/mux.spi-baseband`, `/dev/dlci.spi-baseband.*`, `/dev/tty.gps`,
/// `/dev/uart.umts`, `/dev/uart.debug`, `/dev/mux.log`.
///
/// Returns `Some(Ok(writeback_len))` if handled (with `arg_buf[..writeback_len]` to copy back to
/// guest memory), `Some(Err(errno))` on error, or `None` if not an ICE3-specific ioctl.
pub fn handle_ioctl(path: &str, req: u32, arg_buf: &mut [u8]) -> Option<Result<usize, u32>> {
    if !is_ice3_device_path(path) {
        return None;
    }
    match req {
        ASMIOCCREATEDLCI | ASMIOCCREATEDLCIEXT => {
            let expected = if req == ASMIOCCREATEDLCI { 112 } else { 120 };
            if arg_buf.len() < expected {
                return Some(Err(22)); // EINVAL
            }
            let dlci = u32::from_le_bytes(arg_buf[4..8].try_into().unwrap());
            let name_bytes = &arg_buf[8..40];
            let name_end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
            let desired = std::str::from_utf8(&name_bytes[..name_end])
                .unwrap_or("")
                .trim()
                .to_string();
            let suffix = if desired.is_empty() {
                format!("dlci_{dlci}")
            } else {
                desired.clone()
            };
            let created = format!("{DLCI_PREFIX}{suffix}");
            let out_slot = &mut arg_buf[0x30..0x70];
            out_slot.fill(0);
            let n = created.len().min(out_slot.len() - 1);
            out_slot[..n].copy_from_slice(&created.as_bytes()[..n]);
            if trace_enabled() {
                eprintln!(
                    "ice3-mux ioctl={req:#010x} dlci={dlci} desired={desired:?} -> {created:?}"
                );
            }
            Some(Ok(expected))
        }
        ASMIOC_GET_FATAL_OR_MODE | ASMIOC_GET_FATAL_ERROR_CODE | ASMIOC_Y_GET_U32 => {
            if arg_buf.len() < 4 {
                return Some(Err(22));
            }
            arg_buf[..4].fill(0);
            if trace_enabled() {
                eprintln!("ice3-ioctl path={path} req={req:#010x} -> u32(0)");
            }
            Some(Ok(4))
        }
        ASMIOC_GET_FATAL_ERROR_STR => {
            if arg_buf.len() < 256 {
                return Some(Err(22));
            }
            arg_buf[..256].fill(0);
            Some(Ok(256))
        }
        ASMIOC_GET_STATS => {
            if arg_buf.len() < 64 {
                return Some(Err(22));
            }
            arg_buf[..64].fill(0);
            Some(Ok(64))
        }
        // AppleSerialMultiplexer control / power / disengage ioctls ('x' = 0x78, 'y' = 0x79)
        0x8030_7864
        | 0x8004_7869
        | 0x8004_786e
        | 0x8004_7878
        | 0x8004_78a0
        | 0x8010_7828
        | 0x2000_7832
        | 0x2000_7846
        | 0x2000_78c8
        | 0x2000_78d2
        | 0x800c_79f4
        | 0x8008_79f5
        // CommCenterClassic serial control ioctls ('T' = 0x54)
        | 0x8004_5402
        | 0x8004_5408
        | 0x8004_5409
        | 0x8004_5410
        // Standard BSD tty / serial ioctls (TIOCFLUSH, TIOCEXCL, TIOCNXCL, TIOCSETA*, TIOCSDTR, TIOCCDTR, TIOCMSET)
        | 0x8004_7410
        | 0x2000_740d
        | 0x2000_740e
        | 0x802c_7414
        | 0x802c_7415
        | 0x802c_7416
        | 0x2000_7479
        | 0x2000_7478
        | 0x8004_746d => {
            if trace_enabled() {
                eprintln!("ice3-ioctl path={path} req={req:#010x} -> 0");
            }
            Some(Ok(0))
        }
        // TIOCGETA (struct termios, 44 bytes on 32-bit Darwin)
        0x402c_7413 => {
            if arg_buf.len() < 44 {
                return Some(Err(22));
            }
            arg_buf[..44].fill(0);
            // c_cflag (offset 8): CS8 (0x300) | CREAD (0x800) | CLOCAL (0x8000)
            arg_buf[8..12].copy_from_slice(&0x0000_8b00u32.to_le_bytes());
            // c_ispeed (offset 36), c_ospeed (offset 40): 115200
            arg_buf[36..40].copy_from_slice(&115_200u32.to_le_bytes());
            arg_buf[40..44].copy_from_slice(&115_200u32.to_le_bytes());
            Some(Ok(44))
        }
        // TIOCMGET: report DTR|RTS|CTS|DSR|CD active
        0x4004_746a => {
            if arg_buf.len() < 4 {
                return Some(Err(22));
            }
            arg_buf[..4].copy_from_slice(&0x0000_0166u32.to_le_bytes());
            Some(Ok(4))
        }
        _ => {
            if trace_enabled() {
                eprintln!("ice3-ioctl UNKNOWN path={path} req={req:#010x} -> 0");
            }
            // For any unknown _IOR / _IOWR on an ICE3 device, zero-fill its output size.
            let dir = req >> 28;
            let sz = ((req >> 16) & 0x1fff) as usize;
            if matches!(dir, 4 | 0xc) && sz <= arg_buf.len() {
                arg_buf[..sz].fill(0);
                Some(Ok(sz))
            } else {
                Some(Ok(0))
            }
        }
    }
}

/// Modem version of the `ICE3_*.bbfw` shipped with each iPhone 4 GSM build.
pub fn version(build: &str) -> &'static str {
    match build {
        "9A334" => "04.11.08",
        "9B206" => "04.12.01",
        "10A403" => "04.12.02",
        _ => "04.12.05",
    }
}

/// Per-open-channel plain-text AT command responder for `/dev/dlci.spi-baseband.*`.
pub struct Ice3Channel {
    pub name: String,
    version: &'static str,
    pub peer: Rc<crate::files::Endpoint>,
    rx_buf: RefCell<Vec<u8>>,
    echo: RefCell<bool>,
    creg_mode: RefCell<u8>,
    cgreg_mode: RefCell<u8>,
    xreg_mode: RefCell<u8>,
    cops_format: RefCell<u8>,
    cfun_state: RefCell<u8>,
}

impl Ice3Channel {
    pub fn new(path: &str, peer: crate::files::Endpoint, build: &str) -> Self {
        let short = path.strip_prefix(DLCI_PREFIX).unwrap_or(path).to_string();
        let peer = Rc::new(peer);
        if short == "chatty" {
            CHATTY_PEER.with(|c| *c.borrow_mut() = Some(Rc::downgrade(&peer)));
        }
        if trace_enabled() {
            eprintln!("ice3-ch open path={path} short={short}");
        }
        Self {
            name: short,
            version: version(build),
            peer,
            rx_buf: RefCell::new(Vec::new()),
            echo: RefCell::new(false),
            creg_mode: RefCell::new(2),
            cgreg_mode: RefCell::new(2),
            xreg_mode: RefCell::new(1),
            cops_format: RefCell::new(2),
            cfun_state: RefCell::new(1),
        }
    }

    fn emit_urc(&self, urc: &str) {
        if urc.is_empty() {
            return;
        }
        // Deliver to self (e.g. ch=reg) and also to ch=chatty if distinct and open,
        // ensuring GsmRegistrationModel's URC dispatcher receives it immediately.
        let _ = self.peer.write(urc.as_bytes());
        let chatty = CHATTY_PEER.with(|c| c.borrow().as_ref().and_then(Weak::upgrade));
        if let Some(ep) = chatty {
            if !Rc::ptr_eq(&ep, &self.peer) {
                if trace_enabled() {
                    let esc = urc.replace('\r', "\\r").replace('\n', "\\n");
                    eprintln!("ice3-urc dst=reg+chatty from={} urc={:?}", self.name, esc);
                }
                let _ = ep.write(urc.as_bytes());
            }
        }
    }

    /// Feed bytes written by the guest into this AT channel and push any replies/URCs back to the
    /// guest's readable endpoint.
    pub fn feed_tx(&self, bytes: &[u8]) {
        let mut buf = self.rx_buf.borrow_mut();
        buf.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(pos) = buf.iter().position(|&b| b == b'\r' || b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let trimmed = String::from_utf8_lossy(&line)
                .trim_matches(|c| c == '\r' || c == '\n' || c == ' ' || c == '\t')
                .to_string();
            if !trimmed.is_empty() {
                lines.push(trimmed);
            }
        }
        drop(buf);

        for line in lines {
            let (reply, urc) = self.process_line(&line);
            if trace_enabled() {
                let esc = reply.replace('\r', "\\r").replace('\n', "\\n");
                eprintln!("ice3-at ch={} tx={:?} rx={:?}", self.name, line, esc);
            }
            let _ = self.peer.write(reply.as_bytes());
            if !urc.is_empty() {
                self.emit_urc(&urc);
            }
        }
    }

    fn process_line(&self, raw: &str) -> (String, String) {
        let up = raw.trim().to_ascii_uppercase();
        if up == "AT" || up == "ATE0" || up == "ATE1" || up == "ATV1" || up == "ATQ0" || up == "ATX4" {
            if up == "ATE0" {
                *self.echo.borrow_mut() = false;
            } else if up == "ATE1" {
                *self.echo.borrow_mut() = true;
            }
            return ("\r\nOK\r\n".into(), String::new());
        }
        // Strip leading "AT" if present (ATDispatcher always sends "at..." or "+...").
        let body = up.strip_prefix("AT").unwrap_or(&up).trim();
        if body.is_empty() {
            return ("\r\nOK\r\n".into(), String::new());
        }
        // Combined basic commands like "E0V1" or "E0Q0V1"
        if !body.starts_with('+') && !body.starts_with('^') && !body.starts_with('&') {
            if body.contains("E0") {
                *self.echo.borrow_mut() = false;
            }
            return ("\r\nOK\r\n".into(), String::new());
        }

        // Split compound ';'-separated AT commands if any
        if body.contains(';') && !body.starts_with("+CRSM") && !body.starts_with("+COPS") && !body.starts_with("+XDRV") {
            let mut out = String::new();
            let mut urcs = String::new();
            for part in body.split(';').filter(|p| !p.trim().is_empty()) {
                let (resp, urc) = self.dispatch_one(part.trim());
                out.push_str(&resp);
                urcs.push_str(&urc);
            }
            if !out.contains("OK\r\n") && !out.contains("ERROR\r\n") {
                out.push_str("\r\nOK\r\n");
            }
            return (out, urcs);
        }

        self.dispatch_one(body)
    }

    fn active_carrier_and_profile(&self) -> (String, String, String, crate::baseband::BasebandRuntime) {
        let profile = crate::modem_usb::active_profile();
        if let Some(sim) = crate::modem_usb::active_sim() {
            (sim.carrier.clone(), sim.iccid_digits(), sim.imsi_digits(), profile)
        } else {
            (
                "46007".to_owned(),
                "89860070191234567890".to_owned(),
                "460070123456789".to_owned(),
                profile,
            )
        }
    }

    fn reg_stat_code(profile: &crate::baseband::BasebandRuntime) -> u8 {
        use crate::baseband::{RegistrationState, SimCardState};
        if profile.sim_state != SimCardState::Inserted {
            return 0;
        }
        match profile.registration {
            RegistrationState::Registered => 1,
            RegistrationState::Searching => 2,
            RegistrationState::NoService => 0,
            RegistrationState::Roaming => 5,
        }
    }

    fn xsigstr_urc(profile: &crate::baseband::BasebandRuntime) -> String {
        if !profile.is_camped(true) {
            return String::new();
        }
        let rat = profile.rat.ice3_sig_rat();
        if rat == 0 {
            // 2G GSM/GPRS/EDGE: derive level from RSSI only (RSCP/Ec/Io N/A on 2G).
            let rssi_idx = ((i32::from(profile.signal.rssi_dbm) + 113).clamp(0, 63)) as u8;
            return format!("\r\n+XSIGSTR: 0,{rssi_idx},0\r\n");
        }
        let rscp_idx = ((i32::from(profile.signal.rscp_dbm) + 116).clamp(0, 91)) as u8;
        let ecn0_idx = ((i32::from(profile.signal.ecio_db) * 2 + 52).clamp(0, 49)) as u8;
        if profile.signal == crate::baseband::SignalCellConfig::default() && rat == 2 {
            "\r\n+XSIGSTR: 2,60,46\r\n".into()
        } else {
            format!("\r\n+XSIGSTR: {rat},{rscp_idx},{ecn0_idx}\r\n")
        }
    }

    /// Returns `(synchronous_response_on_self, unsolicited_urc_for_chatty)`.
    fn dispatch_one(&self, cmd: &str) -> (String, String) {
        let (carrier, iccid, imsi, profile) = self.active_carrier_and_profile();
        let sim_state = profile.sim_state;
        let stat = Self::reg_stat_code(&profile);
        let act = profile.rat.ice3_act();
        let lac_hex = format!("{:04X}", profile.signal.lac);
        let cid_hex = if profile.signal.cell_id == crate::baseband::DEFAULT_CELL_ID {
            "00056789".to_owned()
        } else {
            format!("{:08X}", profile.signal.cell_id)
        };
        let sig_urc = Self::xsigstr_urc(&profile);
        // --- Firmware / hardware identity (iPhone 4 iOS 6.1.3 ICE3_04.12.05_BOOT_02.13) ---
        // CommCenterClassic @ 0x70b1e..0x70cb6 parses:
        //   strchr(',') -> strchr('"') -> strstr("ICE") -> skip "ICE3" -> first digit -> up to '"' => "04.12.05"
        //   BOOTLOADER_VERSION: -> up to '"' => "02.13"
        if cmd == "+XGENDATA" {
            return (
                format!("\r\n+XGENDATA: 2,\"    ICE3_MODEM_{}\"\r\n+XGENDATA: 2,\"    BOOTLOADER_VERSION: 02.13\"\r\n\r\nOK\r\n", self.version),
                String::new(),
            );
        }
        if cmd == "+CGMR" || cmd == "+GMR" {
            return (format!("\r\n{}\r\n\r\nOK\r\n", self.version), String::new());
        }
        if cmd == "+CGMI" || cmd == "+GMI" {
            return ("\r\nInfineon\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CGMM" || cmd == "+GMM" {
            return ("\r\nXMM6180\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CGSN" || cmd == "+GSN" {
            return ("\r\n012339001234561\r\n\r\nOK\r\n".into(), String::new());
        }

        // --- Functionality level ---
        if cmd == "+CFUN?" {
            let st = *self.cfun_state.borrow();
            return (format!("\r\n+CFUN: {st}\r\n\r\nOK\r\n"), String::new());
        }
        if let Some(rest) = cmd.strip_prefix("+CFUN=") {
            if let Ok(v) = rest.split(',').next().unwrap_or("1").parse::<u8>() {
                *self.cfun_state.borrow_mut() = v;
            }
            return ("\r\nOK\r\n".into(), String::new());
        }

        // --- SIM state & identity ---
        if cmd == "+XSIMSTATE=1" {
            let st = u8::from(sim_state != crate::baseband::SimCardState::NotInserted);
            return (
                format!("\r\nOK\r\n\r\n+XSIMSTATE: {st}\r\n"),
                String::new(),
            );
        }
        if cmd == "+XSIMSTATE?" {
            let st = u8::from(sim_state != crate::baseband::SimCardState::NotInserted);
            return (format!("\r\n+XSIMSTATE: 1,{st}\r\n\r\nOK\r\n"), String::new());
        }
        if cmd == "+CPIN?" {
            return match sim_state {
                crate::baseband::SimCardState::Inserted => ("\r\n+CPIN: READY\r\n\r\nOK\r\n".into(), String::new()),
                crate::baseband::SimCardState::PinLocked => ("\r\n+CPIN: SIM PIN\r\n\r\nOK\r\n".into(), String::new()),
                crate::baseband::SimCardState::NotInserted => ("\r\n+CME ERROR: 10\r\n".into(), String::new()),
            };
        }
        if cmd == "+XPINCNT" {
            return ("\r\n+XPINCNT: 3,3,10,10\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CCID" || cmd == "+CCID?" {
            if sim_state == crate::baseband::SimCardState::NotInserted {
                return ("\r\n+CME ERROR: 10\r\n".into(), String::new());
            }
            return (
                format!("\r\n+CCID: {iccid}\r\n\r\nOK\r\n"),
                String::new(),
            );
        }
        if cmd == "+CIMI" {
            if sim_state != crate::baseband::SimCardState::Inserted {
                let err = if sim_state == crate::baseband::SimCardState::PinLocked { 11 } else { 10 };
                return (format!("\r\n+CME ERROR: {err}\r\n"), String::new());
            }
            return (format!("\r\n{imsi}\r\n\r\nOK\r\n"), String::new());
        }
        if cmd == "+CNUM" {
            return ("\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CLCK=\"FD\",2" {
            return ("\r\n+CLCK: 0\r\n\r\nOK\r\n".into(), String::new());
        }
        if let Some(args) = cmd.strip_prefix("+CRSM=") {
            return (Self::handle_crsm(args, &carrier, &iccid, &imsi, &profile), String::new());
        }

        // --- Network registration & carrier ---
        if cmd == "+CREG?" {
            let m = *self.creg_mode.borrow();
            let line = if matches!(stat, 1 | 5) {
                format!("\r\n+CREG: {m},{stat},\"{lac_hex}\",\"{cid_hex}\",{act}\r\n\r\nOK\r\n")
            } else {
                format!("\r\n+CREG: {m},{stat}\r\n\r\nOK\r\n")
            };
            return (line, String::new());
        }
        if let Some(rest) = cmd.strip_prefix("+CREG=") {
            let m = rest.parse::<u8>().unwrap_or(2);
            *self.creg_mode.borrow_mut() = m;
            let urc = if m >= 1 {
                if matches!(stat, 1 | 5) {
                    format!("\r\n+CREG: 2,{stat},\"{lac_hex}\",\"{cid_hex}\",{act}\r\n")
                } else {
                    format!("\r\n+CREG: 2,{stat}\r\n")
                }
            } else {
                String::new()
            };
            return ("\r\nOK\r\n".into(), urc);
        }
        if cmd == "+CGREG?" {
            let m = *self.cgreg_mode.borrow();
            let ps_stat = if profile.ps_attached(true) { stat } else { 0 };
            let line = if matches!(ps_stat, 1 | 5) {
                format!("\r\n+CGREG: {m},{ps_stat},\"{lac_hex}\",\"{cid_hex}\",{act}\r\n\r\nOK\r\n")
            } else {
                format!("\r\n+CGREG: {m},{ps_stat}\r\n\r\nOK\r\n")
            };
            return (line, String::new());
        }
        if let Some(rest) = cmd.strip_prefix("+CGREG=") {
            let m = rest.parse::<u8>().unwrap_or(2);
            *self.cgreg_mode.borrow_mut() = m;
            let ps_stat = if profile.ps_attached(true) { stat } else { 0 };
            let urc = if m >= 1 {
                if matches!(ps_stat, 1 | 5) {
                    format!("\r\n+CGREG: 2,{ps_stat},\"{lac_hex}\",\"{cid_hex}\",{act}\r\n")
                } else {
                    format!("\r\n+CGREG: 2,{ps_stat}\r\n")
                }
            } else {
                String::new()
            };
            return ("\r\nOK\r\n".into(), urc);
        }
        if cmd == "+XREG?" {
            let m = *self.xreg_mode.borrow();
            return (format!("\r\n+XREG: {m},{stat},{act}\r\n\r\nOK\r\n"), String::new());
        }
        if let Some(rest) = cmd.strip_prefix("+XREG=") {
            let m = rest.parse::<u8>().unwrap_or(1);
            *self.xreg_mode.borrow_mut() = m;
            let urc = if m >= 1 {
                format!("\r\n+XREG: {stat},{act}\r\n")
            } else {
                String::new()
            };
            return ("\r\nOK\r\n".into(), urc);
        }
        if cmd == "+COPS?" {
            let fmt = *self.cops_format.borrow();
            if !matches!(stat, 1 | 5) {
                return ("\r\n+COPS: 0\r\n\r\nOK\r\n".into(), String::new());
            }
            let op = if fmt == 2 {
                carrier.as_str()
            } else {
                profile.effective_long_name(Some(carrier.as_str())).unwrap_or(carrier.as_str())
            };
            return (
                format!("\r\n+COPS: 0,{fmt},\"{op}\",{act}\r\n\r\nOK\r\n"),
                sig_urc,
            );
        }
        if let Some(rest) = cmd.strip_prefix("+COPS=") {
            let parts: Vec<&str> = rest.split(',').collect();
            if parts.len() >= 2 && parts[0] == "3" {
                if let Ok(fmt) = parts[1].parse::<u8>() {
                    *self.cops_format.borrow_mut() = fmt;
                }
                return ("\r\nOK\r\n".into(), String::new());
            }
            if parts.first().copied() == Some("0") {
                let ps_stat = if profile.ps_attached(true) { stat } else { 0 };
                let urc = if matches!(stat, 1 | 5) {
                    format!(
                        "\r\n+CREG: 2,{stat},\"{lac_hex}\",\"{cid_hex}\",{act}\r\n\r\n+CGREG: 2,{ps_stat},\"{lac_hex}\",\"{cid_hex}\",{act}\r\n\r\n+XREG: {stat},{act}\r\n{sig_urc}"
                    )
                } else {
                    format!("\r\n+CREG: 2,{stat}\r\n\r\n+CGREG: 2,0\r\n\r\n+XREG: {stat},{act}\r\n")
                };
                return ("\r\nOK\r\n".into(), urc);
            }
            return ("\r\nOK\r\n".into(), String::new());
        }
        if let Some(rest) = cmd.strip_prefix("+XCOPS=") {
            let mode = rest.split(',').next().unwrap_or("9").trim();
            let op_name = profile
                .effective_long_name(Some(carrier.as_str()))
                .unwrap_or(carrier.as_str());
            let hex_name: String = op_name.bytes().map(|b| format!("{b:02X}")).collect();
            return (
                format!("\r\n+XCOPS: {mode},\"{hex_name}\"\r\n\r\nOK\r\n"),
                String::new(),
            );
        }
        if cmd == "+XCFC" || cmd.starts_with("+XCFC=") {
            // Return ERROR so CommCenterClassic does not persist UnconditionalCallForwardingActiveValue
            // (avoiding the call-forwarding status-bar icon on reboot).
            return ("\r\nERROR\r\n".into(), String::new());
        }

        // --- PDP cellular data context (reject empty-APN activation cleanly so CommCenterClassic
        //     never enters pdp_0 HEX->AT mode-switch timeout & BasebandN90 sel=7 reset loop) ---
        if cmd == "+CGDCONT?" {
            let apn = profile.effective_apn();
            return (
                format!("\r\n+CGDCONT: 1,\"IP\",\"{apn}\",\"\",0,0\r\n\r\nOK\r\n"),
                String::new(),
            );
        }
        if cmd.starts_with("+CGDCONT=") {
            return ("\r\nOK\r\n".into(), String::new());
        }
        if cmd.starts_with("+CGACT=1") {
            return ("\r\n+CME ERROR: 30\r\n".into(), String::new());
        }
        if cmd == "+XDNS?" {
            return (
                "\r\n+XDNS: 1,\"8.8.8.8\",\"8.8.4.4\"\r\n\r\nOK\r\n".into(),
                String::new(),
            );
        }
        if cmd.starts_with("+CGPADDR=") {
            return (
                "\r\n+CGPADDR: 1,\"10.0.0.2\"\r\n\r\nOK\r\n".into(),
                String::new(),
            );
        }
        if cmd.starts_with("+CGDATA=") {
            return ("\r\nCONNECT\r\n".into(), String::new());
        }

        // --- Signal strength ---
        if cmd == "+CSQ" {
            let csq = if matches!(stat, 1 | 5) {
                if profile.signal == crate::baseband::SignalCellConfig::default() {
                    31
                } else {
                    profile.signal.csq_rssi()
                }
            } else {
                99
            };
            return (format!("\r\n+CSQ: {csq},99\r\n\r\nOK\r\n"), String::new());
        }
        if cmd == "+XCSQ" {
            let csq = if matches!(stat, 1 | 5) {
                if profile.signal == crate::baseband::SignalCellConfig::default() {
                    31
                } else {
                    profile.signal.csq_rssi()
                }
            } else {
                99
            };
            return (format!("\r\n+XCSQ: {csq},99,255,255\r\n\r\nOK\r\n"), String::new());
        }
        if cmd == "+XMER=1" {
            return ("\r\nOK\r\n".into(), sig_urc);
        }
        if cmd == "+XSIGSTR=1" {
            return ("\r\nOK\r\n".into(), sig_urc);
        }
        if cmd == "+XSIGSTR?" {
            return ("\r\n+XSIGSTR: 1\r\n\r\nOK\r\n".into(), String::new());
        }

        // --- Common Infineon ICE3 setup / driver commands ---
        if cmd == "+XDRV=10,6" {
            return (
                "\r\n+XDRV: 10,6,0x0000\r\n\r\nOK\r\n".into(),
                String::new(),
            );
        }
        if cmd == "+XCELLINFO?" {
            return ("\r\n+XCELLINFO: 0\r\n\r\nOK\r\n".into(), String::new());
        }

        if trace_enabled() {
            eprintln!("ice3-at UNHANDLED ch={} cmd={:?} -> OK", self.name, cmd);
        }
        ("\r\nOK\r\n".into(), String::new())
    }

    fn handle_crsm(
        args: &str,
        carrier: &str,
        iccid: &str,
        imsi: &str,
        profile: &crate::baseband::BasebandRuntime,
    ) -> String {
        if profile.sim_state == crate::baseband::SimCardState::NotInserted {
            return "\r\n+CME ERROR: 10\r\n".into();
        }
        let parts: Vec<u32> = args
            .split(',')
            .filter_map(|p| p.trim().parse::<u32>().ok())
            .collect();
        let command = parts.first().copied().unwrap_or(0);
        let file_id = parts.get(1).copied().unwrap_or(0);
        if profile.sim_state == crate::baseband::SimCardState::PinLocked && file_id != 0x2FE2 {
            // SW=6982 (105, 130): Security status not satisfied while PIN1 locked.
            return "\r\n+CRSM: 105,130,\"\"\r\n\r\nOK\r\n".into();
        }
        let bcd_hex = |digits: &str, prefix_len: bool| -> String {
            let bytes: Vec<u8> = digits.bytes().filter(|b| b.is_ascii_digit()).collect();
            let mut out = Vec::new();
            if prefix_len {
                let mut stream = Vec::with_capacity(bytes.len() + 1);
                stream.push(9); // odd-length IMSI parity nibble
                for b in &bytes {
                    stream.push(b - b'0');
                }
                out.push((stream.len() / 2) as u8);
                for pair in stream.chunks(2) {
                    let lo = pair[0] & 0x0f;
                    let hi = pair.get(1).copied().unwrap_or(0x0f) & 0x0f;
                    out.push(lo | (hi << 4));
                }
            } else {
                for pair in bytes.chunks(2) {
                    let lo = (pair[0] - b'0') & 0x0f;
                    let hi = pair.get(1).map(|b| (b - b'0') & 0x0f).unwrap_or(0x0f);
                    out.push(lo | (hi << 4));
                }
            }
            out.iter().map(|b| format!("{b:02X}")).collect()
        };
        let mnc_len = carrier.len().saturating_sub(3).clamp(2, 3) as u8;
        match (command, file_id) {
            (192, ef @ (0x6FAD | 0x6F46 | 0x2FE2 | 0x6F07)) => {
                let len = match ef {
                    0x6FAD => 4u16,
                    0x6F46 => 17u16,
                    0x2FE2 => 10u16,
                    0x6F07 => 9u16,
                    _ => unreachable!(),
                };
                format!(
                    "\r\n+CRSM: 144,0,\"0000{:04X}{:04X}040000000000020000\"\r\n\r\nOK\r\n",
                    len,
                    ef & 0xffff
                )
            }
            // READ BINARY (176) EF_AD (0x6FAD): MNC length = 2 or 3
            (176, 0x6FAD) => format!("\r\n+CRSM: 144,0,\"000000{mnc_len:02X}\"\r\n\r\nOK\r\n"),
            // READ BINARY (176) EF_SPN (0x6F46)
            (176, 0x6F46) => {
                let mut spn = [0xffu8; 17];
                spn[0] = 0x00;
                let name = profile.effective_spn(Some(carrier)).unwrap_or(carrier);
                let take = name.len().min(16);
                spn[1..1 + take].copy_from_slice(&name.as_bytes()[..take]);
                let hex: String = spn.iter().map(|b| format!("{b:02X}")).collect();
                format!("\r\n+CRSM: 144,0,\"{hex}\"\r\n\r\nOK\r\n")
            }
            // READ BINARY (176) EF_ICCID (0x2FE2)
            (176, 0x2FE2) => {
                let hex = bcd_hex(iccid, false);
                format!("\r\n+CRSM: 144,0,\"{hex}\"\r\n\r\nOK\r\n")
            }
            // READ BINARY (176) EF_IMSI (0x6F07)
            (176, 0x6F07) => {
                let hex = if imsi == "460070123456789" {
                    "084906701032547698".to_owned()
                } else {
                    bcd_hex(imsi, true)
                };
                format!("\r\n+CRSM: 144,0,\"{hex}\"\r\n\r\nOK\r\n")
            }
            // Unmodeled optional SIM/CPHS EFs: SW=6A82 (106, 130) File Not Found.
            _ => "\r\n+CRSM: 106,130,\"\"\r\n\r\nOK\r\n".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::Endpoint;

    #[test]
    fn asmioc_create_dlci_and_ext_write_device_path_at_offset_0x30() {
        for (req, size, dlci, name, expected) in [
            (ASMIOCCREATEDLCI, 112usize, 1u32, "low", "/dev/dlci.spi-baseband.low"),
            (ASMIOCCREATEDLCIEXT, 120usize, 5u32, "extra_0", "/dev/dlci.spi-baseband.extra_0"),
        ] {
            let mut buf = vec![0u8; size];
            buf[0..4].copy_from_slice(&0x1du32.to_le_bytes());
            buf[4..8].copy_from_slice(&dlci.to_le_bytes());
            buf[8..8 + name.len()].copy_from_slice(name.as_bytes());
            let res = handle_ioctl(MUX_PATH, req, &mut buf).unwrap().unwrap();
            assert_eq!(res, size);
            let out = &buf[0x30..0x70];
            let nul = out.iter().position(|&b| b == 0).unwrap();
            assert_eq!(&out[..nul], expected.as_bytes());
        }
    }

    #[test]
    fn ice3_at_state_machine_serves_xgendata_sim_registration_and_signal() {
        let (chatty_user, chatty_peer) = Endpoint::pair(true);
        let _chatty = Ice3Channel::new("/dev/dlci.spi-baseband.chatty", chatty_peer, "10B329");
        let (user, peer) = Endpoint::pair(true);
        let ch = Ice3Channel::new("/dev/dlci.spi-baseband.reg", peer, "10B329");

        let drain = |ep: &Endpoint| -> String {
            let avail = ep.available();
            let data = ep.peek(avail);
            ep.consume(avail);
            String::from_utf8(data).unwrap()
        };
        let exchange = |cmd: &str| -> String {
            ch.feed_tx(cmd.as_bytes());
            drain(&user)
        };

        let xgen = exchange("at+xgendata\r");
        assert!(xgen.contains("+XGENDATA: 2,\"    ICE3_MODEM_04.12.05\""));
        assert!(xgen.contains("BOOTLOADER_VERSION: 02.13\""));
        assert!(exchange("at+cpin?\r").contains("+CPIN: READY"));
        assert!(exchange("at+cimi\r").contains("460070123456789"));
        let xsim = exchange("at+xsimstate=1\r");
        assert!(xsim.contains("+XSIMSTATE: 1"));
        assert!(!xsim.contains("+XSIM: 6"));
        let creg_self = exchange("at+creg=2\r");
        assert!(creg_self.contains("+CREG: 2,1,"));
        assert!(drain(&chatty_user).contains("+CREG: 2,1,"));
        let cops0_self = exchange("at+cops=0\r");
        assert!(cops0_self.contains("+CREG: 2,1,"));
        let cops0_urc = drain(&chatty_user);
        assert!(cops0_urc.contains("+CREG: 2,1,"));
        assert!(cops0_urc.contains("+CGREG: 2,1,"));
        assert!(cops0_urc.contains("+XREG: 1,2"));
        assert!(cops0_urc.contains("+XSIGSTR: 2,60,46"));
        assert!(exchange("at+cops?\r").contains("\"46007\""));
        assert!(drain(&chatty_user).contains("+XSIGSTR: 2,60,46"));
        let _ = exchange("at+xsigstr=1\r");
        assert!(drain(&chatty_user).contains("+XSIGSTR: 2,60,46"));
        assert!(exchange("at+csq\r").contains("+CSQ: 31,99"));
        assert!(exchange("at+crsm=176,28589,0,0,4\r").contains("00000002"));
        // Unmodeled CPHS/VMW EFs must return SW=6A82 (106,130), never 0xFF.
        assert!(exchange("at+crsm=192,28433\r").contains("+CRSM: 106,130,\"\""));
        assert!(exchange("at+crsm=176,28618,0,0,16\r").contains("+CRSM: 106,130,\"\""));
        assert!(exchange("at+xcops=7\r").contains("+XCOPS: 7,\"3436303037\""));
        assert!(exchange("at+xcops=9,\"46007\",\"1234\"\r").contains("+XCOPS: 9,\"3436303037\""));
        assert!(exchange("at+xcfc\r").contains("ERROR"));
        assert!(exchange("at+cgact=1,1\r").contains("+CME ERROR: 30"));
        assert!(exchange("at+xdns?\r").contains("+XDNS: 1,"));
        assert!(exchange("at+cgpaddr=1\r").contains("+CGPADDR: 1,"));
        assert!(exchange("at+cgdata=\"M-RAW_IP\",1\r").contains("CONNECT"));
    }

    #[test]
    fn each_build_reports_the_modem_version_of_its_own_firmware() {
        for (build, expected) in [("9A334", "04.11.08"), ("9B206", "04.12.01"), ("10A403", "04.12.02"), ("10B329", "04.12.05")] {
            let (_user, peer) = Endpoint::pair(true);
            let ch = Ice3Channel::new("/dev/dlci.spi-baseband.low", peer, build);
            assert!(ch.dispatch_one("+XGENDATA").0.contains(&format!("ICE3_MODEM_{expected}\"")));
            assert!(ch.dispatch_one("+CGMR").0.contains(expected));
        }
    }

    #[test]
    fn ice3_gating_is_strictly_isolated_from_iphone4_1_10b329() {
        use crate::pack::Device;
        assert!(Device::IPhone3_1.is_ice3_baseband());
        assert!(Device::IPhone3_2.is_ice3_baseband());
        assert!(!Device::IPhone4_1.is_ice3_baseband());
        assert!(!Device::IPod4_1.is_ice3_baseband());
        assert!(is_ice3_device_path(MUX_PATH));
        assert!(is_ice3_device_path("/dev/dlci.spi-baseband.low"));
        assert!(is_ice3_device_path(GPS_PATH));
        assert!(!is_ice3_device_path("/dev/null"));

        // Verify 0x40047990 (_IOR('y', 144, 4) getFatalErrorCode) writes 4 zero bytes.
        let mut out4 = [0xAAu8; 4];
        assert_eq!(handle_ioctl(MUX_PATH, ASMIOC_GET_FATAL_ERROR_CODE, &mut out4), Some(Ok(4)));
        assert_eq!(out4, [0, 0, 0, 0]);
        let mut out256 = [0xBBu8; 256];
        assert_eq!(handle_ioctl(MUX_PATH, ASMIOC_GET_FATAL_ERROR_STR, &mut out256), Some(Ok(256)));
        assert!(out256.iter().all(|&b| b == 0));
    }

    #[test]
    fn ice3_honors_sim_states_roaming_no_service_and_three_digit_mnc() {
        use crate::baseband::{BasebandRuntime, RegistrationState, SimCardState};
        let (_user, peer) = Endpoint::pair(true);
        let ch = Ice3Channel::new("/dev/dlci.spi-baseband.reg", peer, "10B329");
        let prev_sim = crate::modem_usb::active_sim();
        let prev_prof = crate::modem_usb::active_profile();

        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic("310410")));
        let mut roam = BasebandRuntime::default();
        roam.registration = RegistrationState::Roaming;
        crate::modem_usb::set_profile(roam);
        assert!(ch.dispatch_one("+CREG?").0.contains("+CREG: 2,5,"));
        assert!(ch.dispatch_one("+CRSM=176,28589,0,0,4").0.contains("00000003"));

        let mut pin = BasebandRuntime::default();
        pin.sim_state = SimCardState::PinLocked;
        crate::modem_usb::set_profile(pin);
        assert!(ch.dispatch_one("+CPIN?").0.contains("+CPIN: SIM PIN"));
        assert!(ch.dispatch_one("+CREG?").0.contains("+CREG: 2,0"));
        assert!(ch.dispatch_one("+CRSM=176,28423,0,0,9").0.contains("+CRSM: 105,130"));

        let mut absent = BasebandRuntime::default();
        absent.sim_state = SimCardState::NotInserted;
        crate::modem_usb::set_profile(absent);
        assert!(ch.dispatch_one("+CPIN?").0.contains("+CME ERROR: 10"));
        assert!(ch.dispatch_one("+CSQ").0.contains("+CSQ: 99,99"));

        // Only-APN readback diff via AT+CGDCONT?.
        let mut apn1 = BasebandRuntime::default();
        apn1.data.apn = "cmnet".into();
        crate::modem_usb::set_profile(apn1);
        assert!(ch.dispatch_one("+CGDCONT?").0.contains("+CGDCONT: 1,\"IP\",\"cmnet\""));
        let mut apn2 = BasebandRuntime::default();
        apn2.data.apn = "test.apn".into();
        crate::modem_usb::set_profile(apn2);
        assert!(ch.dispatch_one("+CGDCONT?").0.contains("+CGDCONT: 1,\"IP\",\"test.apn\""));

        crate::modem_usb::set_sim(prev_sim);
        crate::modem_usb::set_profile(prev_prof);
    }
}
