//! In-memory Darwin pseudo-terminal (`/dev/ptmx` + `/dev/ttysNNN`) with
//! 32-bit ARMv7 `termios`, `winsize`, canonical/raw line discipline, and
//! job-control ioctls (`TIOCPTY*`, `TIOCGETA`/`TIOCSETA*`, `TIOCGWINSZ`/`TIOCSWINSZ`,
//! `TIOCGPGRP`/`TIOCSPGRP`, `TIOCSCTTY`, `TIOCNOTTY`, `TIOCFLUSH`).
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
};

// Darwin 32-bit ARMv7 tty/termios ioctl requests (sizeof(struct termios) = 44 = 0x2c).
pub const TIOCFLUSH: u32 = 0x8004_7410;
pub const TIOCGETA: u32 = 0x402c_7413;
pub const TIOCSETA: u32 = 0x802c_7414;
pub const TIOCSETAW: u32 = 0x802c_7415;
pub const TIOCSETAF: u32 = 0x802c_7416;
pub const TIOCPTYUNLK: u32 = 0x2000_7452;
pub const TIOCPTYGNAME: u32 = 0x4080_7453;
pub const TIOCPTYGRANT: u32 = 0x2000_7454;
pub const TIOCSCTTY: u32 = 0x2000_7461;
pub const TIOCSWINSZ: u32 = 0x8008_7467;
pub const TIOCGWINSZ: u32 = 0x4008_7468;
pub const TIOCSTART: u32 = 0x2000_746e;
pub const TIOCSTOP: u32 = 0x2000_746f;
pub const TIOCNOTTY: u32 = 0x2000_7471;
pub const TIOCSPGRP: u32 = 0x8004_7476;
pub const TIOCGPGRP: u32 = 0x4004_7477;
pub const TIOCOUTQ: u32 = 0x4004_7473;
pub const TIOCDRAIN: u32 = 0x2000_745e;

// Darwin termios bit flags.
const ICRNL: u32 = 0x0000_0100;
const IXON: u32 = 0x0000_0200;
const IMAXBEL: u32 = 0x0000_2000;

const OPOST: u32 = 0x0000_0001;
const ONLCR: u32 = 0x0000_0002;

const CS8: u32 = 0x0000_0300;
const CREAD: u32 = 0x0000_0800;
const HUPCL: u32 = 0x0000_4000;

const ECHOKE: u32 = 0x0000_0001;
const ECHOE: u32 = 0x0000_0002;
const ECHOK: u32 = 0x0000_0004;
const ECHO: u32 = 0x0000_0008;
const ECHONL: u32 = 0x0000_0010;
const ECHOCTL: u32 = 0x0000_0040;
const ISIG: u32 = 0x0000_0080;
const ICANON: u32 = 0x0000_0100;
const IEXTEN: u32 = 0x0000_0400;

const VEOF: usize = 0;
const VEOL: usize = 1;
const VERASE: usize = 3;
const VWERASE: usize = 4;
const VKILL: usize = 5;
const VREPRINT: usize = 6;
const VINTR: usize = 8;
const VQUIT: usize = 9;
const VSUSP: usize = 10;
const VDSUSP: usize = 11;
const VSTART: usize = 12;
const VSTOP: usize = 13;
const VLNEXT: usize = 14;
const VDISCARD: usize = 15;
const VMIN: usize = 16;
const VTIME: usize = 17;
const VSTATUS: usize = 18;

#[derive(Clone, Copy, Debug)]
pub struct DarwinTermios {
    pub iflag: u32,
    pub oflag: u32,
    pub cflag: u32,
    pub lflag: u32,
    pub cc: [u8; 20],
    pub ispeed: u32,
    pub ospeed: u32,
}

impl Default for DarwinTermios {
    fn default() -> Self {
        let mut cc = [0xffu8; 20];
        cc[VEOF] = 0x04;     // ^D
        cc[VERASE] = 0x7f;   // DEL
        cc[VWERASE] = 0x17;  // ^W
        cc[VKILL] = 0x15;    // ^U
        cc[VREPRINT] = 0x12; // ^R
        cc[VINTR] = 0x03;    // ^C
        cc[VQUIT] = 0x1c;    // ^\
        cc[VSUSP] = 0x1a;    // ^Z
        cc[VDSUSP] = 0x19;   // ^Y
        cc[VSTART] = 0x11;   // ^Q
        cc[VSTOP] = 0x13;    // ^S
        cc[VLNEXT] = 0x16;   // ^V
        cc[VDISCARD] = 0x0f; // ^O
        cc[VMIN] = 1;
        cc[VTIME] = 0;
        cc[VSTATUS] = 0x14;  // ^T
        Self {
            iflag: ICRNL | IXON | IMAXBEL,
            oflag: OPOST | ONLCR,
            cflag: CS8 | CREAD | HUPCL,
            lflag: ECHOKE | ECHOE | ECHOK | ECHO | ECHOCTL | ISIG | ICANON | IEXTEN,
            cc,
            ispeed: 38400,
            ospeed: 38400,
        }
    }
}

impl DarwinTermios {
    pub fn encode(self) -> [u8; 44] {
        let mut out = [0u8; 44];
        out[0..4].copy_from_slice(&self.iflag.to_le_bytes());
        out[4..8].copy_from_slice(&self.oflag.to_le_bytes());
        out[8..12].copy_from_slice(&self.cflag.to_le_bytes());
        out[12..16].copy_from_slice(&self.lflag.to_le_bytes());
        out[16..36].copy_from_slice(&self.cc);
        out[36..40].copy_from_slice(&self.ispeed.to_le_bytes());
        out[40..44].copy_from_slice(&self.ospeed.to_le_bytes());
        out
    }

    pub fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < 44 {
            return None;
        }
        let u = |i| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
        let mut cc = [0u8; 20];
        cc.copy_from_slice(&raw[16..36]);
        Some(Self {
            iflag: u(0),
            oflag: u(4),
            cflag: u(8),
            lflag: u(12),
            cc,
            ispeed: u(36),
            ospeed: u(40),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Winsize {
    pub row: u16,
    pub col: u16,
    pub xpixel: u16,
    pub ypixel: u16,
}

impl Default for Winsize {
    fn default() -> Self {
        Self {
            row: 24,
            col: 80,
            xpixel: 0,
            ypixel: 0,
        }
    }
}

impl Winsize {
    pub fn encode(self) -> [u8; 8] {
        let mut out = [0u8; 8];
        out[0..2].copy_from_slice(&self.row.to_le_bytes());
        out[2..4].copy_from_slice(&self.col.to_le_bytes());
        out[4..6].copy_from_slice(&self.xpixel.to_le_bytes());
        out[6..8].copy_from_slice(&self.ypixel.to_le_bytes());
        out
    }

    pub fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < 8 {
            return None;
        }
        let u = |i| u16::from_le_bytes(raw[i..i + 2].try_into().unwrap());
        Some(Self {
            row: u(0),
            col: u(2),
            xpixel: u(4),
            ypixel: u(6),
        })
    }
}

pub struct Pty {
    pub id: u32,
    pub slave_name: String,
    pub granted: Cell<bool>,
    pub unlocked: Cell<bool>,
    master_opens: Cell<u32>,
    slave_opens: Cell<u32>,
    slave_ever_opened: Cell<bool>,
    master_to_slave: RefCell<VecDeque<u8>>,
    slave_to_master: RefCell<VecDeque<u8>>,
    line_buf: RefCell<Vec<u8>>,
    pending_eofs: Cell<u32>,
    pub termios: RefCell<DarwinTermios>,
    pub winsize: Cell<Winsize>,
    pub fg_pgrp: Cell<u32>,
    pub session: Cell<u32>,
}

impl Pty {
    fn new(id: u32) -> Rc<Self> {
        Rc::new(Self {
            id,
            slave_name: format!("/dev/ttys{id:03}"),
            granted: Cell::new(false),
            unlocked: Cell::new(false),
            master_opens: Cell::new(0),
            slave_opens: Cell::new(0),
            slave_ever_opened: Cell::new(false),
            master_to_slave: Default::default(),
            slave_to_master: Default::default(),
            line_buf: Default::default(),
            pending_eofs: Cell::new(0),
            termios: RefCell::new(DarwinTermios::default()),
            winsize: Cell::new(Winsize::default()),
            fg_pgrp: Cell::new(0),
            session: Cell::new(0),
        })
    }

    fn echo_byte(out: &mut VecDeque<u8>, b: u8, t: &DarwinTermios) {
        if b == b'\n' && (t.oflag & (OPOST | ONLCR) == (OPOST | ONLCR)) {
            out.push_back(b'\r');
            out.push_back(b'\n');
        } else {
            out.push_back(b);
        }
    }

    /// Host/SSH side writes to PTY master. Returns an optional `(pgrp, signal)`
    /// to deliver when `ISIG` matches `VINTR`/`VQUIT`/`VSUSP`.
    pub fn write_master(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        let t = *self.termios.borrow();
        let mut to_slave = self.master_to_slave.borrow_mut();
        let mut to_master = self.slave_to_master.borrow_mut();
        let mut line = self.line_buf.borrow_mut();
        let mut signal_out = None;
        let canonical = t.lflag & ICANON != 0;
        let echo = t.lflag & ECHO != 0;
        let isig = t.lflag & ISIG != 0;

        for &raw in bytes {
            let b = if (t.iflag & ICRNL != 0) && raw == b'\r' {
                b'\n'
            } else {
                raw
            };
            if isig {
                let sig = if b != 0xff && b == t.cc[VINTR] {
                    Some((2u32, b'C'))
                } else if b != 0xff && b == t.cc[VQUIT] {
                    Some((3u32, b'\\'))
                } else if b != 0xff && b == t.cc[VSUSP] {
                    Some((18u32, b'Z'))
                } else {
                    None
                };
                if let Some((signo, ch)) = sig {
                    line.clear();
                    to_slave.clear();
                    if echo && (t.lflag & ECHOCTL != 0) {
                        to_master.extend([b'^', ch, b'\r', b'\n']);
                    }
                    let pgrp = self.fg_pgrp.get();
                    if pgrp != 0 {
                        signal_out = Some((pgrp, signo));
                    }
                    continue;
                }
            }
            if canonical {
                if (b != 0xff && b == t.cc[VERASE]) || b == 0x08 {
                    if line.pop().is_some() && echo && (t.lflag & ECHOE != 0) {
                        to_master.extend([0x08, b' ', 0x08]);
                    }
                } else if b != 0xff && b == t.cc[VKILL] {
                    line.clear();
                    if echo && (t.lflag & ECHOK != 0) {
                        Self::echo_byte(&mut to_master, b'\n', &t);
                    }
                } else if b != 0xff && b == t.cc[VEOF] {
                    if !line.is_empty() {
                        to_slave.extend(line.drain(..));
                    } else {
                        self.pending_eofs.set(self.pending_eofs.get().saturating_add(1));
                    }
                } else {
                    line.push(b);
                    if echo || (b == b'\n' && (t.lflag & ECHONL != 0)) {
                        Self::echo_byte(&mut to_master, b, &t);
                    }
                    if b == b'\n' || (b != 0xff && b == t.cc[VEOL]) {
                        to_slave.extend(line.drain(..));
                    }
                }
            } else {
                to_slave.push_back(b);
                if echo {
                    Self::echo_byte(&mut to_master, b, &t);
                }
            }
        }
        drop(to_slave);
        drop(to_master);
        drop(line);
        crate::threads::bump_wake_epoch();
        signal_out
    }

    /// Shell/process side writes to PTY slave.
    pub fn write_slave(&self, bytes: &[u8]) {
        let t = *self.termios.borrow();
        let mut to_master = self.slave_to_master.borrow_mut();
        if t.oflag & (OPOST | ONLCR) == (OPOST | ONLCR) {
            for &b in bytes {
                if b == b'\n' {
                    to_master.push_back(b'\r');
                }
                to_master.push_back(b);
            }
        } else {
            to_master.extend(bytes);
        }
        drop(to_master);
        crate::threads::bump_wake_epoch();
    }

    pub fn flush(&self, which: u32) {
        // FREAD = 1, FWRITE = 2, 0 = both.
        if which == 0 || which & 1 != 0 {
            self.master_to_slave.borrow_mut().clear();
            self.line_buf.borrow_mut().clear();
            self.pending_eofs.set(0);
        }
        if which == 0 || which & 2 != 0 {
            self.slave_to_master.borrow_mut().clear();
        }
    }

    pub fn master_available(&self) -> usize {
        self.slave_to_master.borrow().len()
    }

    pub fn slave_available(&self) -> usize {
        self.master_to_slave.borrow().len()
    }

    pub fn master_eof(&self) -> bool {
        self.slave_ever_opened.get() && self.slave_opens.get() == 0
    }

    pub fn slave_eof(&self) -> bool {
        self.master_opens.get() == 0 || self.pending_eofs.get() > 0
    }

    pub fn master_readable(&self) -> bool {
        self.master_available() > 0 || self.master_eof()
    }

    pub fn slave_readable(&self) -> bool {
        self.slave_available() > 0 || self.slave_eof()
    }

    pub fn read_master(&self, max: usize) -> Option<Vec<u8>> {
        let mut q = self.slave_to_master.borrow_mut();
        if !q.is_empty() {
            let n = max.min(q.len());
            return Some(q.drain(..n).collect());
        }
        if self.master_eof() {
            return Some(Vec::new());
        }
        None
    }

    pub fn read_slave(&self, max: usize) -> Option<Vec<u8>> {
        let mut q = self.master_to_slave.borrow_mut();
        if !q.is_empty() {
            let n = max.min(q.len());
            return Some(q.drain(..n).collect());
        }
        let eofs = self.pending_eofs.get();
        if eofs > 0 {
            self.pending_eofs.set(eofs - 1);
            return Some(Vec::new());
        }
        if self.master_opens.get() == 0 {
            return Some(Vec::new());
        }
        None
    }
}

pub enum PtyEnd {
    Master(Rc<Pty>),
    Slave(Rc<Pty>),
}

impl PtyEnd {
    pub fn master(pty: Rc<Pty>) -> Self {
        pty.master_opens.set(pty.master_opens.get().saturating_add(1));
        Self::Master(pty)
    }

    pub fn slave(pty: Rc<Pty>) -> Self {
        pty.slave_ever_opened.set(true);
        pty.slave_opens.set(pty.slave_opens.get().saturating_add(1));
        Self::Slave(pty)
    }

    pub fn pty(&self) -> &Rc<Pty> {
        match self {
            Self::Master(p) | Self::Slave(p) => p,
        }
    }

    pub fn is_master(&self) -> bool {
        matches!(self, Self::Master(_))
    }

    pub fn available(&self) -> usize {
        match self {
            Self::Master(p) => p.master_available(),
            Self::Slave(p) => p.slave_available(),
        }
    }

    pub fn readable(&self) -> bool {
        match self {
            Self::Master(p) => p.master_readable(),
            Self::Slave(p) => p.slave_readable(),
        }
    }

    pub fn peer_closed(&self) -> bool {
        match self {
            Self::Master(p) => p.master_eof(),
            Self::Slave(p) => p.master_opens.get() == 0,
        }
    }

    pub fn read(&self, max: usize) -> Option<Vec<u8>> {
        match self {
            Self::Master(p) => p.read_master(max),
            Self::Slave(p) => p.read_slave(max),
        }
    }
}

impl Drop for PtyEnd {
    fn drop(&mut self) {
        match self {
            Self::Master(p) => {
                p.master_opens.set(p.master_opens.get().saturating_sub(1));
                crate::threads::bump_wake_epoch();
            }
            Self::Slave(p) => {
                p.slave_opens.set(p.slave_opens.get().saturating_sub(1));
                crate::threads::bump_wake_epoch();
            }
        }
    }
}

#[derive(Default)]
pub struct PtyTable {
    next_id: u32,
    active: BTreeMap<u32, Weak<Pty>>,
}

impl PtyTable {
    pub fn open_master(&mut self) -> PtyEnd {
        self.active.retain(|_, w| w.strong_count() > 0);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let pty = Pty::new(id);
        self.active.insert(id, Rc::downgrade(&pty));
        PtyEnd::master(pty)
    }

    pub fn get(&self, id: u32) -> Option<Rc<Pty>> {
        self.active.get(&id).and_then(Weak::upgrade)
    }

    pub fn open_slave_by_path(&self, path: &str) -> Option<PtyEnd> {
        let id = parse_slave_path(path)?;
        let pty = self.get(id)?;
        Some(PtyEnd::slave(pty))
    }

    pub fn slave_exists(&self, path: &str) -> bool {
        parse_slave_path(path).and_then(|id| self.get(id)).is_some()
    }

    pub fn active_slave_names(&self) -> Vec<String> {
        self.active
            .iter()
            .filter_map(|(&id, w)| w.upgrade().map(|_| format!("ttys{id:03}")))
            .collect()
    }
}

pub fn rdev_master(id: u32) -> u32 {
    (15u32 << 24) | (id & 0x00ff_ffff)
}

pub fn rdev_slave(id: u32) -> u32 {
    (16u32 << 24) | (id & 0x00ff_ffff)
}

pub fn parse_slave_path(path: &str) -> Option<u32> {
    let suffix = path.strip_prefix("/dev/ttys")?;
    if suffix.len() == 3 && suffix.bytes().all(|b| b.is_ascii_digit()) {
        suffix.parse().ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_echo_onlcr_and_eof_roundtrip() {
        let mut table = PtyTable::default();
        let master = table.open_master();
        assert_eq!(master.pty().slave_name, "/dev/ttys000");
        assert!(table.slave_exists("/dev/ttys000"));

        let slave = table.open_slave_by_path("/dev/ttys000").unwrap();
        // Type "hi\r" into master: echoed back to master with CRLF, delivered as "hi\n" to slave.
        assert_eq!(master.pty().write_master(b"hi\r"), None);
        assert_eq!(master.read(64).unwrap(), b"hi\r\n");
        assert_eq!(slave.read(64).unwrap(), b"hi\n");

        // Slave writes "ok\n" -> master receives "ok\r\n".
        slave.pty().write_slave(b"ok\n");
        assert_eq!(master.read(64).unwrap(), b"ok\r\n");

        // Ctrl-C generates SIGINT for fg_pgrp.
        master.pty().fg_pgrp.set(42);
        assert_eq!(master.pty().write_master(&[0x03]), Some((42, 2)));
        assert_eq!(master.read(64).unwrap(), b"^C\r\n");

        // Closing slave produces EOF on master.
        drop(slave);
        assert!(master.readable());
        assert_eq!(master.read(64).unwrap(), b"");
    }

    #[test]
    fn termios_and_winsize_encode_decode_darwin32() {
        let t = DarwinTermios::default();
        let raw = t.encode();
        assert_eq!(raw.len(), 44);
        let back = DarwinTermios::decode(&raw).unwrap();
        assert_eq!(back.iflag, t.iflag);
        assert_eq!(back.oflag, t.oflag);
        assert_eq!(back.lflag, t.lflag);
        assert_eq!(back.cc, t.cc);

        let ws = Winsize { row: 40, col: 120, xpixel: 0, ypixel: 0 };
        let wraw = ws.encode();
        assert_eq!(wraw.len(), 8);
        let wback = Winsize::decode(&wraw).unwrap();
        assert_eq!((wback.row, wback.col), (40, 120));
    }
}
