//! Outbound Darwin INET sockets. Listening sockets and loopback stay inside the guest.
use crate::{
    cellular_net::{ActiveTransport, SocketShaper},
    files::OpenFile,
    machine::Machine,
};
use anyhow::Result;
use std::{
    cell::{Cell, RefCell},
    io, mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
    rc::Rc,
    time::{Duration, Instant},
};

thread_local! {
    static RETRY_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}
pub(crate) fn retry_blocked<T>(operation: impl FnOnce() -> T) -> T {
    RETRY_AT.with(|at| {
        let previous = at.replace(Some(Instant::now()));
        let result = operation();
        at.set(previous);
        result
    })
}

type Reply = Option<(u32, bool)>;
fn error() -> u32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO) as u32
}
fn fail(e: u32) -> Reply {
    Some((e, true))
}
fn success(n: u32) -> Reply {
    Some((n, false))
}
fn zero(result: i32) -> std::result::Result<(), u32> {
    if result < 0 { Err(error()) } else { Ok(()) }
}

pub struct Socket {
    fd: OwnedFd,
    connecting: Cell<bool>,
    next_poll: [Cell<Option<Instant>>; 2],
    /// True for host-to-guest inbound forwarded streams (`--ssh`, `--forward`,
    /// `--usbmuxd`) so disconnecting virtual Wi-Fi/Cellular never tears down dev tunnels.
    local_forward: bool,
    /// Outbound transport interface bound to this socket (`Wifi` -> `en0`, `Cellular` -> `pdp_ip0`).
    transport: ActiveTransport,
    /// Non-blocking 2G/3G/4G bandwidth & RTT latency shaper (active on `Cellular` only).
    shaper: RefCell<SocketShaper>,
}
impl Socket {
    pub(crate) fn from_accepted(stream: std::net::TcpStream) -> std::result::Result<Self, u32> {
        let fd: OwnedFd = stream.into();
        let raw = fd.as_raw_fd();
        unsafe {
            zero(libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC))?;
            zero(libc::fcntl(raw, libc::F_SETFL, libc::O_NONBLOCK))?;
            let on = 1i32;
            zero(libc::setsockopt(
                raw,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const i32).cast(),
                4,
            ))?;
            let _ = libc::setsockopt(
                raw,
                libc::IPPROTO_TCP,
                libc::TCP_NODELAY,
                (&on as *const i32).cast(),
                4,
            );
        }
        Ok(Self {
            fd,
            connecting: false.into(),
            next_poll: Default::default(),
            local_forward: true,
            transport: ActiveTransport::Wifi,
            shaper: RefCell::new(SocketShaper::new(ActiveTransport::Wifi)),
        })
    }
    #[cfg(test)]
    pub(crate) fn raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }
    fn transport_live(&self, wifi_power: bool) -> bool {
        if self.local_forward {
            return true;
        }
        match self.transport {
            ActiveTransport::Wifi => crate::wireless::wifi_link_up(wifi_power),
            ActiveTransport::Cellular => crate::cellular_net::cellular_data_active(),
            ActiveTransport::Offline => false,
        }
    }
    pub(crate) fn poll_revents(&self, events: i16) -> i16 {
        let mut p = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut p, 1, 0) };
        let mut revents = if rc > 0 { p.revents } else { 0 };
        if self.transport == ActiveTransport::Cellular && !self.local_forward {
            let now = Instant::now();
            let mut shaper = self.shaper.borrow_mut();
            if shaper.connect_wait_until(now).is_some() {
                revents &= !(libc::POLLIN | libc::POLLOUT);
            } else {
                if shaper.rx_wait_until(now).is_some() {
                    revents &= !libc::POLLIN;
                }
                if shaper.tx_wait_until(now).is_some() {
                    revents &= !libc::POLLOUT;
                }
            }
        }
        revents
    }
    fn open(family: u32, kind: u32, transport: ActiveTransport) -> std::result::Result<Self, u32> {
        unsafe {
            let fd = libc::socket(family as i32, kind as i32, 0);
            if fd < 0 {
                return Err(error());
            }
            let fd = OwnedFd::from_raw_fd(fd);
            let raw = fd.as_raw_fd();
            zero(libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC))?;
            zero(libc::fcntl(raw, libc::F_SETFL, libc::O_NONBLOCK))?;
            let on = 1i32;
            zero(libc::setsockopt(
                raw,
                libc::SOL_SOCKET,
                libc::SO_NOSIGPIPE,
                (&on as *const i32).cast(),
                4,
            ))?;
            Ok(Self {
                fd,
                connecting: false.into(),
                next_poll: Default::default(),
                local_forward: false,
                transport,
                shaper: RefCell::new(SocketShaper::new(transport)),
            })
        }
    }
    fn configure(&self, level: u32, option: u32, value: &[u8]) -> std::result::Result<(), u32> {
        zero(unsafe {
            libc::setsockopt(
                self.fd.as_raw_fd(),
                level as i32,
                option as i32,
                value.as_ptr().cast(),
                value.len() as _,
            )
        })
    }
    pub fn ready(&self, write: bool) -> Option<u32> {
        let retry = RETRY_AT.get();
        let next = &self.next_poll[usize::from(write)];
        if self.transport == ActiveTransport::Cellular && !self.local_forward {
            let now = retry.unwrap_or_else(Instant::now);
            let mut shaper = self.shaper.borrow_mut();
            let pending = shaper.connect_wait_until(now).or_else(|| {
                if write {
                    shaper.tx_wait_until(now)
                } else {
                    shaper.rx_wait_until(now)
                }
            });
            if let Some(until) = pending {
                next.set(Some(until.min(now + Duration::from_millis(5))));
                return None;
            }
        }
        if retry.zip(next.get()).is_some_and(|(now, until)| now < until) {
            return None;
        }
        // Darwin poll installs and removes a kernel event registration on each
        // call. Most scheduler retries are for idle sockets. A zero-timeout
        // select can answer those without the registration. Confirm positive
        // observations with poll for its error and hangup flags.
        let fd = self.fd.as_raw_fd();
        if let Some(now) = retry && fd >= 0 && (fd as usize) < libc::FD_SETSIZE {
            let idle = unsafe {
                let mut set: libc::fd_set = mem::zeroed();
                libc::FD_SET(fd, &mut set);
                let (reads, writes) = if write {
                    (ptr::null_mut(), &mut set as *mut _)
                } else {
                    (&mut set as *mut _, ptr::null_mut())
                };
                let mut timeout = libc::timeval { tv_sec: 0, tv_usec: 0 };
                libc::select(fd + 1, reads, writes, ptr::null_mut(), &mut timeout) == 0
            };
            if idle {
                next.set(Some(now + Duration::from_micros(500)));
                return None;
            }
        }
        let mut p = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: if write { libc::POLLOUT } else { libc::POLLIN },
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut p, 1, 0) };
        if result == 0 {
            // Only scheduler retries may use this negative observation. Direct
            // guest polls and expiring waits always consult the host descriptor.
            next.set(retry.map(|now| now + Duration::from_micros(500)));
            return None;
        }
        next.set(None);
        if result < 0 || p.revents & (p.events | libc::POLLERR | libc::POLLHUP) == 0 {
            return None;
        }
        if write {
            return Some(1);
        }
        let mut bytes = 0i32;
        unsafe { libc::ioctl(p.fd, libc::FIONREAD, &mut bytes) };
        Some(bytes.max(0) as u32)
    }
    fn status(&self) -> u32 {
        let mut e = 0i32;
        let mut len = 4;
        unsafe {
            if libc::getsockopt(
                self.fd.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut e as *mut i32).cast(),
                &mut len,
            ) < 0
            {
                return error();
            }
        }
        e as u32
    }
}
// Darwin's control-message header and alignment are identical in both ABIs.
fn packet_option(level: u32, option: u32) -> bool {
    matches!(
        (level as i32, option as i32),
        (
            libc::IPPROTO_IP,
            libc::IP_RECVDSTADDR | libc::IP_RECVIF | libc::IP_RECVTTL
        ) | (
            libc::IPPROTO_IPV6,
            libc::IPV6_RECVPKTINFO | libc::IPV6_RECVHOPLIMIT
        )
    )
}
fn guest_control(data: &[u8], transport: ActiveTransport) -> Vec<u8> {
    let mut result = Vec::new();
    let mut pos = 0;
    while let Some(header) = data.get(pos..pos + 12) {
        let len = u32::from_ne_bytes(header[..4].try_into().unwrap()) as usize;
        if len < 12 || len > data.len() - pos {
            break;
        }
        let level = i32::from_ne_bytes(header[4..8].try_into().unwrap());
        let kind = i32::from_ne_bytes(header[8..].try_into().unwrap());
        let mut content = data[pos + 12..pos + len].to_vec();
        match (level, kind) {
            (libc::IPPROTO_IP, libc::IP_RECVIF) => {
                content = match transport {
                    ActiveTransport::Cellular => crate::cellular_net::pdp_link().to_vec(),
                    _ => crate::wireless::link().to_vec(),
                };
            }
            (libc::IPPROTO_IP, libc::IP_RECVDSTADDR)
                if content.len() == 4 && !(224..=239).contains(&content[0]) =>
            {
                content = match transport {
                    ActiveTransport::Cellular => crate::cellular_net::ipv4_address().to_vec(),
                    _ => crate::wireless::ipv4_address().to_vec(),
                };
            }
            (libc::IPPROTO_IPV6, libc::IPV6_PKTINFO) if content.len() == 20 => {
                let idx: u32 = match transport {
                    ActiveTransport::Cellular => u32::from(crate::cellular_net::CELLULAR_IF_INDEX),
                    _ => 2,
                };
                content[16..].copy_from_slice(&idx.to_ne_bytes())
            }
            _ => {}
        }
        result.extend(((12 + content.len()) as u32).to_ne_bytes());
        result.extend(&header[4..]);
        result.extend(content);
        result.resize(result.len().next_multiple_of(4), 0);
        pos += len.next_multiple_of(4);
    }
    result
}
fn local(addr: &[u8]) -> bool {
    match addr[1] {
        2 => addr[4] == 127 || addr[4..8] == [0; 4],
        30 => {
            let a = std::net::Ipv6Addr::from(<[u8; 16]>::try_from(&addr[8..24]).unwrap());
            a.is_loopback()
                || a.is_unspecified()
                || a.to_ipv4_mapped()
                    .is_some_and(|a| a.is_loopback() || a.is_unspecified())
        }
        _ => true,
    }
}
fn result(value: isize, nonblock: bool) -> Reply {
    if value >= 0 {
        return success(value as u32);
    }
    let e = error();
    if e == libc::EAGAIN as u32 && !nonblock {
        None
    } else {
        fail(e)
    }
}
impl Machine {
    pub(crate) fn host_file_io(&mut self, id: i32, args: [u32; 6]) -> Result<()> {
        if let Some((n, err)) = self.socket_call(id, args)? {
            self.bsd_return(n, err);
        } else {
            self.block_io(crate::threads::Wait::Socket(id, args));
        }
        Ok(())
    }
    pub(crate) fn host_socket_call(
        &mut self,
        s: &Rc<OpenFile>,
        id: i32,
        a: [u32; 6],
    ) -> Result<Option<Reply>> {
        let [_, b, c, d, e, f] = a;
        let header = matches!(id, 27 | 28 | 401 | 402);
        let send = matches!(id, 28 | 402 | 133 | 413);
        let receive = matches!(id, 27 | 401 | 29 | 403);
        let connecting = matches!(id, 98 | 409);
        if s.endpoint.get().is_some() || !matches!(s.socket_family, 2 | 30) {
            return Ok(None);
        }
        let (ptr, n) = if connecting {
            (b, c)
        } else if send && header {
            (self.u32(b)?, self.u32(b + 4)?)
        } else if send {
            (e, f)
        } else {
            (0, 0)
        };
        let width = if s.socket_family == 2 { 16 } else { 28 };
        let mut addr = [0u8; 28];
        if connecting && ptr == 0 {
            return Ok(Some(fail(libc::EFAULT as u32)));
        }
        if ptr != 0 {
            if n < width as u32 {
                return Ok(Some(fail(22)));
            }
            addr[..width].copy_from_slice(&self.read(ptr, width)?);
            if u32::from(addr[1]) != s.socket_family {
                return Ok(Some(fail(47)));
            }
            addr[0] = width as u8;
            if local(&addr) {
                return if s.host.borrow().is_some() {
                    Ok(Some(fail(51)))
                } else {
                    Ok(None)
                };
            }
        }
        if id == 105 && packet_option(b, c) {
            if e != 4 {
                return Ok(Some(fail(22)));
            }
            let value = self.read(d, 4)?;
            if let Some(h) = s.host.borrow().as_ref()
                && let Err(e) = h.configure(b, c, &value)
            {
                return Ok(Some(fail(e)));
            }
            s.options.borrow_mut().insert((b, c), value);
            return Ok(Some(success(0)));
        }
        if id == 105 && s.host.borrow().is_some() {
            if e > 4096 {
                return Ok(Some(fail(22)));
            }
            let Ok(value) = self.read(d, e as usize) else {
                return Ok(Some(fail(14)));
            };
            // Forward safe TCP/socket tuning options (SO_KEEPALIVE, SO_REUSEADDR, TCP_NODELAY) to host.
            let forward = matches!(
                (b as i32, c as i32),
                (libc::SOL_SOCKET, libc::SO_KEEPALIVE | libc::SO_REUSEADDR | libc::SO_SNDBUF | libc::SO_RCVBUF)
                    | (libc::IPPROTO_TCP, libc::TCP_NODELAY)
            );
            if forward && let Some(h) = s.host.borrow().as_ref() {
                let _ = h.configure(b, c, &value);
            }
            s.options.borrow_mut().insert((b, c), value);
            return Ok(Some(success(0)));
        }
        if s.host.borrow().is_none() {
            if ptr == 0 || !(connecting || (send && s.socket_type == 2)) {
                return Ok(None);
            }
            let transport = crate::cellular_net::active_transport(self.world.wifi_power.get());
            if transport == ActiveTransport::Offline {
                crate::cellular_net::record_connect(ActiveTransport::Offline);
                return Ok(Some(fail(libc::ENETUNREACH as u32)));
            }
            if std::env::var_os("ARMV7_TRACE_EGRESS").is_some() {
                eprintln!(
                    "outbound {} via={} family={} type={} port={}",
                    self.program,
                    transport.as_str(),
                    s.socket_family,
                    s.socket_type,
                    u16::from_be_bytes([addr[2], addr[3]])
                );
            }
            match Socket::open(s.socket_family, s.socket_type, transport) {
                Ok(h) => {
                    for (&(level, opt), v) in s.options.borrow().iter() {
                        if packet_option(level, opt)
                            && let Err(e) = h.configure(level, opt, v)
                        {
                            return Ok(Some(fail(e)));
                        }
                    }
                    crate::cellular_net::record_connect(transport);
                    *s.host.borrow_mut() = Some(h);
                }
                Err(e) => return Ok(Some(fail(e))),
            }
        }
        let guard = s.host.borrow();
        let host = guard.as_ref().unwrap();
        let fd = host.fd.as_raw_fd();
        let nonblock = s.flags.get() & 4 != 0;
        if connecting {
            if !host.transport_live(self.world.wifi_power.get()) {
                return Ok(Some(fail(libc::ENETUNREACH as u32)));
            }
            if host.connecting.get() {
                if host.ready(true).is_none() {
                    return Ok(Some(if nonblock { fail(37) } else { None }));
                }
                host.connecting.set(false);
                let err = host.status();
                return Ok(Some(if err == 0 { success(0) } else { fail(err) }));
            }
            let rc = unsafe { libc::connect(fd, addr.as_ptr().cast(), width as _) };
            if rc == 0 {
                if host.transport == ActiveTransport::Cellular
                    && !host.local_forward
                    && host.shaper.borrow_mut().connect_wait_until(Instant::now()).is_some()
                {
                    host.connecting.set(true);
                    return Ok(Some(if nonblock {
                        fail(libc::EINPROGRESS as u32)
                    } else {
                        None
                    }));
                }
                return Ok(Some(success(0)));
            }
            let err = error();
            if err == libc::EINPROGRESS as u32 {
                host.connecting.set(true);
                return Ok(Some(if nonblock { fail(err) } else { None }));
            }
            return Ok(Some(fail(err)));
        }
        if matches!(id, 31 | 32) {
            let mut name = vec![0; 28];
            let mut size = 28;
            let rc = unsafe {
                if id == 31 {
                    libc::getpeername(fd, name.as_mut_ptr().cast(), &mut size)
                } else {
                    libc::getsockname(fd, name.as_mut_ptr().cast(), &mut size)
                }
            };
            if rc < 0 {
                let fallback = if id == 31 {
                    s.inet.peer.borrow().clone()
                } else {
                    s.inet.local.borrow().clone()
                };
                if !fallback.is_empty() {
                    self.put_sockaddr(b, c, &fallback)?;
                    return Ok(Some(success(0)));
                }
                return Ok(Some(fail(error())));
            }
            if id == 32 && name[1] == 2 && name[4..8] != [0; 4] {
                let guest_ip = match host.transport {
                    ActiveTransport::Cellular => crate::cellular_net::ipv4_address(),
                    _ => crate::wireless::ipv4_address(),
                };
                name[4..8].copy_from_slice(&guest_ip);
            }
            if id == 32
                && let Some(port) = s.inet.local.borrow().get(2..4)
            {
                name[2..4].copy_from_slice(port);
            }
            self.put_sockaddr(b, c, &name[..size as usize])?;
            return Ok(Some(success(0)));
        }
        if id == 134 {
            let rc = unsafe { libc::shutdown(fd, b as i32) };
            return Ok(Some(result(rc as isize, true)));
        }
        if id == 118 && b == 0xffff && c == 0x1007 {
            let err = host.status();
            if host.ready(true).is_some() || err != 0 {
                host.connecting.set(false);
            }
            let cap = self.u32(e)?.min(4);
            self.put(d, &err.to_le_bytes()[..cap as usize])?;
            self.put(e, &cap.to_le_bytes())?;
            return Ok(Some(success(0)));
        }
        if id == 121 {
            if !host.transport_live(self.world.wifi_power.get()) {
                return Ok(Some(fail(libc::ENETUNREACH as u32)));
            }
            if host.transport == ActiveTransport::Cellular && !host.local_forward {
                let now = Instant::now();
                let mut shaper = host.shaper.borrow_mut();
                if shaper.connect_wait_until(now).is_some() || shaper.tx_wait_until(now).is_some() {
                    return Ok(Some(if nonblock { fail(libc::EAGAIN as u32) } else { None }));
                }
            }
            let bytes = match self.gather_iov(b,c) { Ok(bytes) => bytes, Err(errno) => return Ok(Some(fail(errno))) };
            let rc = unsafe { libc::send(fd,bytes.as_ptr().cast(),bytes.len(),0) };
            if rc > 0 && !host.local_forward {
                crate::cellular_net::record_tx(host.transport, rc as usize);
                if host.transport == ActiveTransport::Cellular {
                    host.shaper.borrow_mut().charge_tx(Instant::now(), rc as usize);
                }
            }
            return Ok(Some(result(rc,nonblock)));
        }
        if !send && !receive {
            return Ok(None);
        }
        let flags = if header { c } else { d };
        let nonblock = nonblock || flags & 0x80 != 0;
        let allowed = libc::MSG_PEEK
            | libc::MSG_OOB
            | libc::MSG_DONTROUTE
            | libc::MSG_EOR
            | libc::MSG_DONTWAIT;
        let flags = flags as i32 & allowed;
        let (vectors, peer, lenptr) = if header {
            let count = self.u32(b + 12)?;
            if count > 1024 {
                return Ok(Some(fail(22)));
            }
            let p = self.u32(b + 8)?;
            let mut v = Vec::new();
            for i in 0..count {
                let at = p.wrapping_add(8 * i);
                v.push((self.u32(at)?, self.u32(at.wrapping_add(4))?));
            }
            (v, self.u32(b)?, b + 4)
        } else {
            (vec![(b, c)], e, f)
        };
        let total: u64 = vectors.iter().map(|(_, n)| u64::from(*n)).sum();
        if total > 64 << 20 {
            return Ok(Some(fail(22)));
        }
        if send {
            if !host.transport_live(self.world.wifi_power.get()) {
                return Ok(Some(fail(libc::ENETUNREACH as u32)));
            }
            if host.transport == ActiveTransport::Cellular && !host.local_forward {
                let now = Instant::now();
                let mut shaper = host.shaper.borrow_mut();
                if shaper.connect_wait_until(now).is_some() || shaper.tx_wait_until(now).is_some() {
                    return Ok(Some(if nonblock { fail(libc::EAGAIN as u32) } else { None }));
                }
            }
            let mut bytes = Vec::with_capacity(total as usize);
            for (p, n) in vectors {
                bytes.extend(self.read(p, n as usize)?);
            }
            let dest = if ptr != 0 {
                addr.as_ptr().cast()
            } else {
                std::ptr::null()
            };
            let rc = unsafe {
                libc::sendto(
                    fd,
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    flags,
                    dest,
                    if ptr != 0 { width as _ } else { 0 },
                )
            };
            if rc > 0 && !host.local_forward {
                crate::cellular_net::record_tx(host.transport, rc as usize);
                if host.transport == ActiveTransport::Cellular {
                    host.shaper.borrow_mut().charge_tx(Instant::now(), rc as usize);
                }
            }
            return Ok(Some(result(rc, nonblock)));
        }
        if !host.transport_live(self.world.wifi_power.get()) {
            return Ok(Some(fail(libc::ENETUNREACH as u32)));
        }
        if host.ready(false).is_none() && total != 0 {
            return Ok(Some(if nonblock { fail(35) } else { None }));
        }
        let read_len = if host.transport == ActiveTransport::Cellular && !host.local_forward {
            host.shaper.borrow().recv_cap(total as usize)
        } else {
            total as usize
        };
        let mut bytes = vec![0; read_len];
        let mut peeraddr = [0u8; 28];
        let mut size = 28;
        let mut iov = libc::iovec {
            iov_base: bytes.as_mut_ptr().cast(),
            iov_len: bytes.len(),
        };
        let mut msg: libc::msghdr = unsafe { mem::zeroed() };
        msg.msg_name = peeraddr.as_mut_ptr().cast();
        msg.msg_namelen = size;
        msg.msg_iov = ptr::addr_of_mut!(iov);
        msg.msg_iovlen = 1;
        let mut control = [0u32; 128];
        if header {
            msg.msg_control = control.as_mut_ptr().cast();
            msg.msg_controllen = std::mem::size_of_val(&control) as _;
        }
        let rc = unsafe { libc::recvmsg(fd, &mut msg, flags) };
        if rc < 0 {
            return Ok(Some(result(rc, nonblock)));
        }
        if rc > 0 && !host.local_forward {
            crate::cellular_net::record_rx(host.transport, rc as usize);
            if host.transport == ActiveTransport::Cellular {
                host.shaper.borrow_mut().charge_rx(Instant::now(), rc as usize);
            }
        }
        size = msg.msg_namelen;
        let mut rest = &bytes[..rc as usize];
        for (p, n) in vectors {
            let take = rest.len().min(n as usize);
            if take > 0 {
                self.put(p, &rest[..take])?;
            }
            rest = &rest[take..];
        }
        if peer != 0 && lenptr != 0 {
            self.put_sockaddr(peer, lenptr, &peeraddr[..(size as usize).min(28)])?;
        }
        if header {
            let ptr = self.u32(b + 16)?;
            let cap = if ptr == 0 {
                0
            } else {
                self.u32(b + 20)? as usize
            };
            let raw = unsafe {
                std::slice::from_raw_parts(
                    control.as_ptr().cast(),
                    (msg.msg_controllen as usize).min(std::mem::size_of_val(&control)),
                )
            };
            let ancillary = guest_control(raw, host.transport);
            let copied = cap.min(ancillary.len());
            if copied != 0 {
                self.put(ptr, &ancillary[..copied])?;
            }
            if copied < ancillary.len() {
                msg.msg_flags |= libc::MSG_CTRUNC;
            }
            self.put(b + 20, &(copied as u32).to_le_bytes())?;
            self.put(b + 24, &msg.msg_flags.to_le_bytes())?;
        }
        Ok(Some(success(rc as u32)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_poll_observes_input_after_a_blocked_retry() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let socket = Socket {
            fd: reader.into(),
            connecting: false.into(),
            next_poll: Default::default(),
            local_forward: false,
            transport: ActiveTransport::Wifi,
            shaper: RefCell::new(SocketShaper::new(ActiveTransport::Wifi)),
        };
        assert_eq!(retry_blocked(|| socket.ready(false)), None);
        let deadline=socket.next_poll[0].get().unwrap();
        writer.write_all(b"data").unwrap();
        RETRY_AT.set(Some(deadline-Duration::from_micros(1)));
        assert_eq!(socket.ready(false), None);
        RETRY_AT.set(None);
        assert_eq!(socket.ready(false), Some(4));
        assert_eq!(socket.next_poll[0].get(), None);
    }

    #[test]
    fn scheduler_retry_reports_readable_eof_and_writable_socket() {
        use std::os::unix::net::UnixStream;
        let (reader, writer) = UnixStream::pair().unwrap();
        let socket = Socket {
            fd: reader.into(),
            connecting: false.into(),
            next_poll: Default::default(),
            local_forward: false,
            transport: ActiveTransport::Wifi,
            shaper: RefCell::new(SocketShaper::new(ActiveTransport::Wifi)),
        };
        assert_eq!(retry_blocked(|| socket.ready(true)), Some(1));
        drop(writer);
        assert_eq!(retry_blocked(|| socket.ready(false)), Some(0));
    }

    #[test]
    fn ancillary_addresses_refer_to_the_guest_interface() {
        let mut packet = Vec::new();
        for (kind, data) in [
            (libc::IP_RECVDSTADDR, vec![192, 0, 2, 1]),
            (libc::IP_RECVIF, vec![0; 20]),
            (libc::IP_RECVTTL, vec![59]),
        ] {
            packet.extend(((12 + data.len()) as u32).to_ne_bytes());
            packet.extend(libc::IPPROTO_IP.to_ne_bytes());
            packet.extend(kind.to_ne_bytes());
            packet.extend(data);
            packet.resize(packet.len().next_multiple_of(4), 0);
        }
        let result = guest_control(&packet, ActiveTransport::Wifi);
        assert_eq!(&result[12..16], &crate::wireless::ipv4_address());
        assert_eq!(&result[28..45], &crate::wireless::link());
        assert_eq!(result[60], 59);
        assert_eq!(result.len(), 64);

        let cell = guest_control(&packet, ActiveTransport::Cellular);
        assert_eq!(&cell[12..16], &crate::cellular_net::ipv4_address());
        assert_eq!(&cell[28..44], &crate::cellular_net::pdp_link());
    }

    #[test]
    fn disconnected_and_searching_wifi_block_non_loopback_outbound_sockets() -> anyhow::Result<()> {
        use crate::{machine::Machine, macho, pack::Pack, wifi_config::{WifiConfig, WifiConnectionState}};
        let prev = crate::wireless::config();
        let result = (|| -> anyhow::Result<()> {
            let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
            let mut machine = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
            macho::map(&mut machine.vm.cpu, 0x3000, 4096, 3)?;
            // 198.51.100.10:80 (TEST-NET-2 non-loopback)
            let mut remote = [0u8; 16];
            remote[0] = 16;
            remote[1] = 2;
            remote[2..4].copy_from_slice(&80u16.to_be_bytes());
            remote[4..8].copy_from_slice(&[198, 51, 100, 10]);
            machine.put(0x3000, &remote)?;

            let sock = Rc::new(OpenFile {
                socket_family: 2,
                socket_type: 1,
                ..OpenFile::new("socket", 2)
            });

            // Disconnected -> ENETUNREACH (51) without opening a host socket.
            crate::wireless::set_config(WifiConfig {
                state: WifiConnectionState::Disconnected,
                ..WifiConfig::default()
            });
            let reply = machine.host_socket_call(&sock, 98, [0, 0x3000, 16, 0, 0, 0])?;
            assert_eq!(reply, Some(fail(libc::ENETUNREACH as u32)));
            assert!(sock.host.borrow().is_none());

            // Searching -> ENETUNREACH (51) as well.
            crate::wireless::set_config(WifiConfig {
                state: WifiConnectionState::Searching,
                ..WifiConfig::default()
            });
            let reply = machine.host_socket_call(&sock, 98, [0, 0x3000, 16, 0, 0, 0])?;
            assert_eq!(reply, Some(fail(libc::ENETUNREACH as u32)));
            assert!(sock.host.borrow().is_none());

            // Loopback (127.0.0.1:22) is still NOT intercepted by host_net when Disconnected.
            let mut loopback = [0u8; 16];
            loopback[0] = 16;
            loopback[1] = 2;
            loopback[2..4].copy_from_slice(&22u16.to_be_bytes());
            loopback[4..8].copy_from_slice(&[127, 0, 0, 1]);
            machine.put(0x3100, &loopback)?;
            let loop_reply = machine.host_socket_call(&sock, 98, [0, 0x3100, 16, 0, 0, 0])?;
            assert_eq!(loop_reply, None);

            // Inbound host-to-guest forwarded sockets (`from_accepted`, e.g. --ssh)
            // remain able to send even while virtual Wi-Fi is Disconnected.
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            let addr = listener.local_addr()?;
            let mut client = std::net::TcpStream::connect(addr)?;
            let (server_stream, _) = listener.accept()?;
            let fwd_sock = Rc::new(OpenFile {
                socket_family: 2,
                socket_type: 1,
                host: std::cell::RefCell::new(Some(Socket::from_accepted(server_stream).unwrap())),
                ..OpenFile::new("socket", 2)
            });
            machine.put(0x3200, b"SSH-2.0\n")?;
            let fwd_reply = machine.host_socket_call(&fwd_sock, 133, [0, 0x3200, 8, 0, 0, 0])?;
            assert_eq!(fwd_reply, Some(success(8)));
            let mut got = [0u8; 8];
            std::io::Read::read_exact(&mut client, &mut got)?;
            assert_eq!(&got, b"SSH-2.0\n");

            // Reconnecting restores outbound_traffic_allowed.
            crate::wireless::set_config(WifiConfig {
                state: WifiConnectionState::Connected,
                ..WifiConfig::default()
            });
            assert!(crate::wireless::outbound_traffic_allowed(true));
            Ok(())
        })();
        crate::wireless::set_config(prev);
        result
    }

    #[test]
    fn cellular_pdp_socket_transfers_real_tcp_bytes_when_wifi_is_off_and_drops_when_disabled() -> anyhow::Result<()> {
        use crate::{
            baseband::{BasebandRuntime, CellularDataConfig, RadioAccessTech, RegistrationState, SimCardState},
            machine::Machine,
            macho,
            pack::Pack,
            wifi_config::{WifiConfig, WifiConnectionState},
        };
        use std::io::{Read, Write};

        let prev_wifi = crate::wireless::config();
        let prev_bb_on = crate::modem_usb::enabled();
        let prev_prof = crate::modem_usb::active_profile();
        let prev_sim = crate::modem_usb::active_sim();

        let result = (|| -> anyhow::Result<()> {
            // Find a non-loopback local IPv4 if available (via UDP route probe; read-only).
            let probe = std::net::UdpSocket::bind("0.0.0.0:0")?;
            let lan_ip = if probe.connect("8.8.8.8:80").is_ok() {
                match probe.local_addr()?.ip() {
                    std::net::IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
                    _ => None,
                }
            } else {
                None
            };
            let Some(lan_ip) = lan_ip else {
                // Host has no non-loopback IPv4 interface; skip live LAN TCP socket assertion.
                return Ok(());
            };

            let listener = std::net::TcpListener::bind((lan_ip, 0))?;
            let port = listener.local_addr()?.port();
            let server = std::thread::spawn(move || -> anyhow::Result<Vec<u8>> {
                let (mut stream, _) = listener.accept()?;
                let mut req = [0u8; 16];
                stream.read_exact(&mut req)?;
                stream.write_all(b"CELLULAR-PONG-OK")?;
                Ok(req.to_vec())
            });

            crate::cellular_net::reset_telemetry();
            crate::wireless::set_config(WifiConfig {
                state: WifiConnectionState::Disconnected,
                ..WifiConfig::default()
            });
            crate::modem_usb::set_enabled(true);
            crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic("46001")));
            let mut rt = BasebandRuntime::default();
            rt.sim_state = SimCardState::Inserted;
            rt.registration = RegistrationState::Registered;
            rt.rat = RadioAccessTech::Lte;
            rt.data.enabled = true;
            rt.data.apn = "3gnet".into();
            rt.data.latency_ms = Some(25);
            rt.data.shaping_enabled = true;
            crate::modem_usb::set_profile(rt.clone());
            crate::cellular_net::configure_runtime(true, "46001", &rt.data);

            let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
            let mut machine = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
            machine.world.wifi_power.set(false);
            macho::map(&mut machine.vm.cpu, 0x3000, 8192, 3)?;

            let mut remote = [0u8; 16];
            remote[0] = 16;
            remote[1] = 2;
            remote[2..4].copy_from_slice(&port.to_be_bytes());
            remote[4..8].copy_from_slice(&lan_ip.octets());
            machine.put(0x3000, &remote)?;

            let sock = Rc::new(OpenFile {
                socket_family: 2,
                socket_type: 1,
                ..OpenFile::new("socket", 2)
            });

            // Blocking connect cooperates with 25ms RTT deadline via retry loop.
            let t0 = Instant::now();
            loop {
                match machine.host_socket_call(&sock, 98, [0, 0x3000, 16, 0, 0, 0])? {
                    Some(Some((0, false))) => break,
                    Some(Some((e, true))) => anyhow::bail!("unexpected cellular connect error {e}"),
                    Some(None) => std::thread::sleep(Duration::from_millis(5)),
                    other => anyhow::bail!("unexpected cellular connect reply {other:?}"),
                }
            }
            assert!(t0.elapsed() >= Duration::from_millis(20), "cellular RTT should pace connect");

            // getsockname reports pdp_ip0 address (10.64.0.2), NOT en0 (10.0.2.15).
            machine.put(0x3100, &16u32.to_le_bytes())?;
            assert_eq!(machine.host_socket_call(&sock, 32, [0, 0x3110, 0x3100, 0, 0, 0])?, Some(success(0)));
            let local_sa = machine.read(0x3110, 16)?;
            assert_eq!(&local_sa[4..8], &crate::cellular_net::DEFAULT_CELLULAR_IPV4);

            // Real TX + RX over Cellular (pdp_ip0) with Wi-Fi OFF.
            machine.put(0x3200, b"CELLULAR-PING-09")?;
            let tx_reply = machine.host_socket_call(&sock, 133, [0, 0x3200, 16, 0, 0, 0])?;
            assert_eq!(tx_reply, Some(success(16)));

            let mut received = Vec::new();
            while received.len() < 16 {
                match machine.host_socket_call(&sock, 29, [0, 0x3300, 16, 0, 0, 0])? {
                    Some(Some((n, false))) if n > 0 => received.extend(machine.read(0x3300, n as usize)?),
                    Some(None) => std::thread::sleep(Duration::from_millis(5)),
                    other => anyhow::bail!("unexpected cellular recv reply {other:?}"),
                }
            }
            assert_eq!(&received, b"CELLULAR-PONG-OK");
            assert_eq!(server.join().unwrap()?, b"CELLULAR-PING-09");

            let snap = crate::cellular_net::telemetry_snapshot(false);
            assert_eq!(snap.active_transport, ActiveTransport::Cellular);
            assert_eq!(snap.wifi_connects, 0);
            assert_eq!(snap.wifi_tx_bytes, 0);
            assert_eq!(snap.wifi_rx_bytes, 0);
            assert_eq!(snap.cellular_connects, 1);
            assert_eq!(snap.cellular_tx_bytes, 16);
            assert_eq!(snap.cellular_rx_bytes, 16);

            // Disabling cellular data immediately blocks further send/recv with ENETUNREACH.
            rt.data.enabled = false;
            crate::modem_usb::set_profile(rt);
            assert_eq!(
                machine.host_socket_call(&sock, 133, [0, 0x3200, 16, 0, 0, 0])?,
                Some(fail(libc::ENETUNREACH as u32))
            );
            Ok(())
        })();

        crate::wireless::set_config(prev_wifi);
        crate::modem_usb::set_enabled(prev_bb_on);
        crate::modem_usb::set_profile(prev_prof);
        crate::modem_usb::set_sim(prev_sim);
        crate::cellular_net::configure_runtime(false, "46001", &CellularDataConfig::default());
        result
    }
}
