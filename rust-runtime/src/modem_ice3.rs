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

    /// Returns `(synchronous_response_on_self, unsolicited_urc_for_chatty)`.
    fn dispatch_one(&self, cmd: &str) -> (String, String) {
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

        // --- SIM state & identity (46007 test SIM) ---
        if cmd == "+XSIMSTATE=1" {
            return (
                "\r\nOK\r\n\r\n+XSIMSTATE: 1\r\n".into(),
                String::new(),
            );
        }
        if cmd == "+XSIMSTATE?" {
            return ("\r\n+XSIMSTATE: 1,1\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CPIN?" {
            return ("\r\n+CPIN: READY\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+XPINCNT" {
            return ("\r\n+XPINCNT: 3,3,10,10\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CCID" || cmd == "+CCID?" {
            return (
                "\r\n+CCID: 89860070191234567890\r\n\r\nOK\r\n".into(),
                String::new(),
            );
        }
        if cmd == "+CIMI" {
            return ("\r\n460070123456789\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CNUM" {
            return ("\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+CLCK=\"FD\",2" {
            return ("\r\n+CLCK: 0\r\n\r\nOK\r\n".into(), String::new());
        }
        if let Some(args) = cmd.strip_prefix("+CRSM=") {
            return (Self::handle_crsm(args), String::new());
        }

        // --- Network registration & carrier (46007, UMTS/3G) ---
        if cmd == "+CREG?" {
            let m = *self.creg_mode.borrow();
            return (
                format!("\r\n+CREG: {m},1,\"1234\",\"00056789\",2\r\n\r\nOK\r\n"),
                String::new(),
            );
        }
        if let Some(rest) = cmd.strip_prefix("+CREG=") {
            let m = rest.parse::<u8>().unwrap_or(2);
            *self.creg_mode.borrow_mut() = m;
            let urc = if m >= 1 {
                "\r\n+CREG: 2,1,\"1234\",\"00056789\",2\r\n".into()
            } else {
                String::new()
            };
            return ("\r\nOK\r\n".into(), urc);
        }
        if cmd == "+CGREG?" {
            let m = *self.cgreg_mode.borrow();
            return (
                format!("\r\n+CGREG: {m},1,\"1234\",\"00056789\",2\r\n\r\nOK\r\n"),
                String::new(),
            );
        }
        if let Some(rest) = cmd.strip_prefix("+CGREG=") {
            let m = rest.parse::<u8>().unwrap_or(2);
            *self.cgreg_mode.borrow_mut() = m;
            let urc = if m >= 1 {
                "\r\n+CGREG: 2,1,\"1234\",\"00056789\",2\r\n".into()
            } else {
                String::new()
            };
            return ("\r\nOK\r\n".into(), urc);
        }
        if cmd == "+XREG?" {
            let m = *self.xreg_mode.borrow();
            return (format!("\r\n+XREG: {m},1,2\r\n\r\nOK\r\n"), String::new());
        }
        if let Some(rest) = cmd.strip_prefix("+XREG=") {
            let m = rest.parse::<u8>().unwrap_or(1);
            *self.xreg_mode.borrow_mut() = m;
            let urc = if m >= 1 {
                "\r\n+XREG: 1,2\r\n".into()
            } else {
                String::new()
            };
            return ("\r\nOK\r\n".into(), urc);
        }
        if cmd == "+COPS?" {
            let fmt = *self.cops_format.borrow();
            let op = if fmt == 2 { "46007" } else { "46007" };
            return (
                format!("\r\n+COPS: 0,{fmt},\"{op}\",2\r\n\r\nOK\r\n"),
                "\r\n+XSIGSTR: 2,60,46\r\n".into(),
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
                // Automatic registration: emit 5-field registered UMTS URCs + 5-bar +XSIGSTR
                // (+CREG: <n=2>,<stat=1>,"<lac>","<ci>",<act=2 UMTS>;
                //  +XSIGSTR: <rat=2 UMTS>,<rscp_idx=60 => -56 dBm>,<ecn0_idx=46 => -3 dB>).
                return (
                    "\r\nOK\r\n".into(),
                    "\r\n+CREG: 2,1,\"1234\",\"00056789\",2\r\n\r\n+CGREG: 2,1,\"1234\",\"00056789\",2\r\n\r\n+XREG: 1,2\r\n\r\n+XSIGSTR: 2,60,46\r\n".into(),
                );
            }
            return ("\r\nOK\r\n".into(), String::new());
        }
        if let Some(rest) = cmd.strip_prefix("+XCOPS=") {
            // CommCenterClassic @ 0x80f48..0x80fcc checks field 0 == requested mode (e.g. 9 / 7)
            // and decodes field 1 via ATResponse::getStringFieldInternal (HEX -> "46007").
            let mode = rest.split(',').next().unwrap_or("9").trim();
            return (
                format!("\r\n+XCOPS: {mode},\"3436303037\"\r\n\r\nOK\r\n"),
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

        // --- Signal strength (5 full bars: UMTS RSCP=-56 dBm, EcN0=-3 dB) ---
        if cmd == "+CSQ" {
            return ("\r\n+CSQ: 31,99\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+XCSQ" {
            return ("\r\n+XCSQ: 31,99,255,255\r\n\r\nOK\r\n".into(), String::new());
        }
        if cmd == "+XMER=1" {
            return (
                "\r\nOK\r\n".into(),
                "\r\n+XSIGSTR: 2,60,46\r\n".into(),
            );
        }
        if cmd == "+XSIGSTR=1" {
            return (
                "\r\nOK\r\n".into(),
                "\r\n+XSIGSTR: 2,60,46\r\n".into(),
            );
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

    fn handle_crsm(args: &str) -> String {
        let parts: Vec<u32> = args
            .split(',')
            .filter_map(|p| p.trim().parse::<u32>().ok())
            .collect();
        let command = parts.first().copied().unwrap_or(0);
        let file_id = parts.get(1).copied().unwrap_or(0);
        match (command, file_id) {
            // GET RESPONSE (192): return GSM 11.11 SELECT status ONLY for modeled EFs;
            // all unmodeled optional EFs (CPHS VMW 0x6F11, CFF 0x6F13, ON 0x6F14, MWIS 0x6FCA, ...)
            // return SW=6A82 (File Not Found) so we never fabricate 0xFF flags/voicemails.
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
            // READ BINARY (176) EF_AD (0x6FAD): MNC length = 2
            (176, 0x6FAD) => "\r\n+CRSM: 144,0,\"00000002\"\r\n\r\nOK\r\n".into(),
            // READ BINARY (176) EF_SPN (0x6F46): "46007"
            (176, 0x6F46) => {
                "\r\n+CRSM: 144,0,\"003436303037FFFFFFFFFFFFFFFFFFFFFF\"\r\n\r\nOK\r\n".into()
            }
            // READ BINARY (176) EF_ICCID (0x2FE2)
            (176, 0x2FE2) => {
                "\r\n+CRSM: 144,0,\"98680007912143658709\"\r\n\r\nOK\r\n".into()
            }
            // READ BINARY (176) EF_IMSI (0x6F07): 460070123456789
            (176, 0x6F07) => {
                "\r\n+CRSM: 144,0,\"084906701032547698\"\r\n\r\nOK\r\n".into()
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
}
