use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::{Rc, Weak},
};
#[derive(Default)]
pub struct Queue {
    read_closed: Cell<bool>,
    write_closed: Cell<bool>,
    bytes: RefCell<VecDeque<u8>>,
    records: RefCell<VecDeque<usize>>,
    rights: RefCell<VecDeque<(usize, Vec<Rc<OpenFile>>)>>,
}
pub struct Endpoint {
    input: Rc<Queue>,
    output: Weak<Queue>,
    pub readable: bool,
    pub writable: bool,
}
impl Endpoint {
    pub fn pair(duplex: bool) -> (Self, Self) {
        let left = Rc::new(Queue::default());
        let right = Rc::new(Queue::default());
        (
            Self {
                input: left.clone(),
                output: Rc::downgrade(&right),
                readable: true,
                writable: duplex,
            },
            Self {
                input: right,
                output: Rc::downgrade(&left),
                readable: duplex,
                writable: true,
            },
        )
    }
    pub fn available(&self) -> usize {
        self.input.records.borrow().front().copied().unwrap_or_else(|| self.input.bytes.borrow().len())
    }
    pub fn closed(&self) -> bool {
        self.output.strong_count() == 0 || self.input.write_closed.get() || self.input.read_closed.get()
    }
    pub fn peek(&self, n: usize) -> Vec<u8> {
        self.input.bytes.borrow().iter().take(n.min(self.available())).copied().collect()
    }
    pub fn attach(&self, files: Vec<Rc<OpenFile>>) -> Result<(), u32> {
        if !files.is_empty() {
            let q = self.output.upgrade().ok_or(32u32)?;
            if q.read_closed.get() || q.write_closed.get(){return Err(32);}
            let pos = q.bytes.borrow().len();
            q.rights.borrow_mut().push_back((pos, files));
        }
        Ok(())
    }
    pub fn take_rights(&self, n: usize) -> Vec<Rc<OpenFile>> {
        let mut queue = self.input.rights.borrow_mut();
        let mut fds = Vec::new();
        while queue.front().is_some_and(|(p, _)| *p < n) {
            fds.extend(queue.pop_front().unwrap().1)
        }
        fds
    }
    pub fn consume(&self, n: usize) {
        let n = if n == 0 { 0 } else { self.input.records.borrow_mut().pop_front().unwrap_or(n) };
        self.input.bytes.borrow_mut().drain(..n);
        self.take_rights(n);
        for (pos, _) in self.input.rights.borrow_mut().iter_mut() {
            *pos -= n;
        }
    }
    pub fn shutdown(&self,how:u32) {
        if how!=1 {self.input.read_closed.set(true);self.input.bytes.borrow_mut().clear();self.input.records.borrow_mut().clear();self.input.rights.borrow_mut().clear();}
        if how!=0 && let Some(dst)=self.output.upgrade(){dst.write_closed.set(true);}
        crate::threads::bump_wake_epoch();
    }
    pub fn post_record(&self, bytes: &[u8]) -> Result<(), u32> {
        let dst = self.output.upgrade().ok_or(32u32)?;
        if dst.bytes.borrow().len() + bytes.len() > 65536 { return Err(55); }
        self.write(bytes)?;
        dst.records.borrow_mut().push_back(bytes.len());
        Ok(())
    }
    pub fn write(&self, bytes: &[u8]) -> Result<(), u32> {
        if !self.writable {
            return Err(9);
        }
        let dst = self.output.upgrade().ok_or(32u32)?;
        if dst.read_closed.get() || dst.write_closed.get(){return Err(32);}
        dst.bytes.borrow_mut().extend(bytes);
        crate::threads::bump_wake_epoch();
        Ok(())
    }
}
#[derive(Debug)]
pub struct NamedSemaphore {
    pub count: Cell<u32>, pub uid: u32, pub gid: u32, pub mode: u32,
}
impl NamedSemaphore {
    pub fn take(&self) -> bool {
        if let Some(count) = self.count.get().checked_sub(1) { self.count.set(count); true } else { false }
    }
}
pub struct OpenFile {
    pub semaphore: Option<Rc<NamedSemaphore>>,
    pub guard: Option<(u64, u32)>,
    pub wide_events: Cell<Option<bool>>,
    pub inet:crate::inet::Inet,
    #[cfg(target_os="macos")]
    pub host: RefCell<Option<crate::host_net::Socket>>,
    pub shm: Option<Rc<crate::shared::Shm>>,
    pub lock: Cell<u32>,
    pub node: Option<crate::pack::Node>,
    pub socket_family: u32,
    pub socket_type: u32,
    pub defunct: Cell<bool>,
    pub socket_error: Cell<u32>,
    pub bound: RefCell<String>,
    pub peer_name: RefCell<String>,
    pub backlog: Cell<Option<usize>>,
    pub pending: RefCell<VecDeque<Rc<OpenFile>>>,
    pub options: RefCell<BTreeMap<(u32, u32), Vec<u8>>>,
    pub name: String,
    pub pos: Cell<usize>,
    pub flags: Cell<u32>,
    pub endpoint: OnceCell<Endpoint>,
    pub event_kernel: Option<Endpoint>,
    pub route_kernel: Option<Endpoint>,
    pub control_kernel: OnceCell<Endpoint>,
    pub ice3_channel: Option<crate::modem_ice3::Ice3Channel>,
    pub phoenix_channel: Option<crate::modem_phoenix::PhoenixChannel>,
    /// The modem's end of an open `/dev/cu.debug`.
    pub modem_uart: Option<Rc<Endpoint>>,
    /// In-memory Darwin PTY endpoint (`/dev/ptmx` master or `/dev/ttysNNN` slave).
    pub pty: Option<crate::pty::PtyEnd>,
}
impl OpenFile {
    pub fn guarded(&self, flag: u32) -> bool { self.guard.is_some_and(|(_, flags)| flags & flag != 0) }
    pub fn new(name: &str, flags: u32) -> Self {
        Self {
            semaphore: None, guard: None, wide_events: Cell::new(None),
            name: name.into(),
            lock: Cell::new(0),
            shm: None,inet:Default::default(),
            #[cfg(target_os="macos")] host: Default::default(),
            node: None,
            socket_family: 0,
            socket_type: 0,
            defunct: Cell::new(false),
            socket_error: Cell::new(0),
            bound: Default::default(),
            peer_name: Default::default(),
            backlog: Default::default(),
            pending: Default::default(),
            options: Default::default(),
            pos: Cell::new(0),
            flags: Cell::new(flags),
            endpoint: Default::default(),
            event_kernel: None,
            route_kernel: None,
            control_kernel: Default::default(),
            ice3_channel: None,
            phoenix_channel: None,
            modem_uart: None,
            pty: None,
        }
    }
}
#[derive(Default, Clone)]
pub struct Files {
    pub open: BTreeMap<u32, Rc<OpenFile>>,
    pub cloexec: BTreeSet<u32>,
}
impl Files {
    pub fn shutdown_sockets(&self, level: u32) {
        for socket in self.open.values() {
            if socket.socket_family == 0 || (level == 1 && socket.socket_family != 1)
                || !socket.defunct_allowed() || socket.defunct.replace(true) {
                continue;
            }
            if let Some(endpoint) = socket.endpoint.get() { endpoint.shutdown(2); }
            #[cfg(target_os="macos")] socket.host.borrow_mut().take();
            socket.pending.borrow_mut().clear();
            socket.backlog.set(None);
            if socket.socket_error.get() == 0 { socket.socket_error.set(9); }
        }
    }
    pub fn insert(&mut self, file: Rc<OpenFile>, min: u32) -> Result<u32, u32> {
        let fd = (min..65536)
            .find(|n| !self.open.contains_key(n))
            .ok_or(24u32)?;
        self.open.insert(fd, file);
        Ok(fd)
    }
    pub fn close_for(&mut self, fd: u32, pid: u32) -> bool {
        if let Some(f) = self.open.get(&fd) {crate::record_locks::RecordLock::release(f,pid);}
        self.close(fd)
    }
    pub fn close(&mut self, fd: u32) -> bool {
        self.cloexec.remove(&fd);
        self.open.remove(&fd).is_some()
    }
    pub fn pair(&mut self, duplex: bool) -> Result<(u32, u32), u32> {
        let (a, b) = Endpoint::pair(duplex);
        let make = |ep| {
            Rc::new(OpenFile {
                endpoint: OnceCell::from(ep),
                socket_family: if duplex { 1 } else { 0 },
                socket_type: 1,
                ..OpenFile::new(
                    if duplex { "socket" } else { "pipe" },
                    if duplex { 2 } else { 0 },
                )
            })
        };
        let rd = self.insert(make(a), 0)?;
        match self.insert(make(b), 0) {
            Ok(wr) => {
                if !duplex {
                    self.open[&wr].flags.set(1)
                }
                Ok((rd, wr))
            }
            Err(e) => {
                self.close(rd);
                Err(e)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kernel_event_reads_preserve_record_boundaries() {
        let (reader, kernel) = Endpoint::pair(false);
        kernel.post_record(b"first").unwrap();
        kernel.post_record(b"second").unwrap();
        assert_eq!(reader.peek(80), b"first");
        assert_eq!(reader.peek(2), b"fi");
        reader.consume(2);
        assert_eq!(reader.available(), 6);
        assert_eq!(reader.peek(80), b"second");
        reader.consume(6);
        assert_eq!(reader.available(), 0);
    }

    #[test]
    fn pipe_dup_and_close() {
        let mut fs = Files::default();
        let (r, w) = fs.pair(false).unwrap();
        let dup = fs.insert(fs.open[&w].clone(), 0).unwrap();
        fs.close(w);
        let reader = fs.open[&r].clone();
        let input = reader.endpoint.get().unwrap();
        assert!(!input.closed());
        fs.open[&dup]
            .endpoint
            .get()
            .unwrap()
            .write(b"hello")
            .unwrap();
        assert_eq!(input.peek(2), b"he");
        input.consume(2);
        fs.close(dup);
        assert!(input.closed());
        assert_eq!(input.peek(99), b"llo");
    }
}
