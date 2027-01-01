//! Host-to-guest inbound TCP port forwarding (e.g. `--forward 2222:22`).
//!
//! Binds non-blocking TCP listeners on the host (defaulting to `127.0.0.1` for
//! safety). When a host client connects, the accepted host socket is wrapped
//! directly in a `host_net::Socket` and queued onto the matching guest
//! listening socket's `pending` backlog, waking any guest blocked in
//! `accept` / `select` / `poll` / `kevent`.
use crate::files::OpenFile;
use crate::inet::Inet;
use anyhow::{Context, Result, bail, ensure};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    rc::{Rc, Weak},
    sync::{Arc, Mutex, mpsc},
};

/// A single dynamic inbound TCP connection injected by an external bridge
/// (such as the virtual `usbmuxd` server) targeting an arbitrary guest port.
pub struct DynamicConnectRequest {
    pub guest_port: u16,
    pub stream: TcpStream,
    pub peer_addr: SocketAddr,
    pub reply: mpsc::SyncSender<std::result::Result<(), u32>>,
}

#[derive(Clone, Default)]
pub struct DynamicForwardQueue {
    inner: Arc<Mutex<VecDeque<DynamicConnectRequest>>>,
}

impl DynamicForwardQueue {
    pub fn push(&self, req: DynamicConnectRequest) {
        self.inner.lock().unwrap().push_back(req);
        crate::threads::bump_wake_epoch();
    }

    fn drain_all(&self) -> Vec<DynamicConnectRequest> {
        let mut q = self.inner.lock().unwrap();
        q.drain(..).collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortForwardSpec {
    pub host_addr: SocketAddr,
    pub guest_port: u16,
}

impl PortForwardSpec {
    /// Parse `HOST_PORT:GUEST_PORT` (binds `127.0.0.1`) or `HOST_IP:HOST_PORT:GUEST_PORT`.
    pub fn parse(spec: &str) -> Result<Self> {
        let trimmed = spec.trim();
        ensure!(!trimmed.is_empty(), "empty --forward specification");
        // Split from the right so IPv6 bracketed addresses like `[::1]:2222:22` also work.
        let (left, guest_str) = trimmed
            .rsplit_once(':')
            .with_context(|| format!("invalid --forward {spec:?}: expected [HOST:]HOST_PORT:GUEST_PORT"))?;
        let guest_port: u16 = guest_str
            .parse()
            .with_context(|| format!("invalid guest port in --forward {spec:?}"))?;
        ensure!(guest_port != 0, "guest port in --forward {spec:?} must be non-zero");

        let host_addr = if let Some((ip_part, host_port_str)) = left.rsplit_once(':') {
            let host_port: u16 = host_port_str
                .parse()
                .with_context(|| format!("invalid host port in --forward {spec:?}"))?;
            let ip_clean = ip_part
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(ip_part);
            let ip: IpAddr = ip_clean
                .parse()
                .with_context(|| format!("invalid host IP {ip_part:?} in --forward {spec:?}"))?;
            SocketAddr::new(ip, host_port)
        } else {
            let host_port: u16 = left
                .parse()
                .with_context(|| format!("invalid host port in --forward {spec:?}"))?;
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), host_port)
        };
        if host_addr.port() == 0 {
            bail!("host port in --forward {spec:?} must be non-zero");
        }
        Ok(Self {
            host_addr,
            guest_port,
        })
    }
}

struct ActiveForward {
    spec: PortForwardSpec,
    listener: TcpListener,
}

#[derive(Default)]
pub struct PortForwarder {
    forwards: Vec<ActiveForward>,
    dynamic: Option<DynamicForwardQueue>,
}

impl PortForwarder {
    pub fn bind(specs: &[PortForwardSpec]) -> Result<Self> {
        let mut forwards = Vec::with_capacity(specs.len());
        for spec in specs {
            let listener = TcpListener::bind(spec.host_addr).map_err(|e| {
                if e.kind() == io::ErrorKind::AddrInUse {
                    anyhow::anyhow!(
                        "port conflict: host forward {} -> guest:{} is already in use by another instance or process (override with --ssh-port <PORT> or --forward <PORT>:{})",
                        spec.host_addr,
                        spec.guest_port,
                        spec.guest_port
                    )
                } else {
                    anyhow::Error::new(e).context(format!(
                        "bind host forward {} -> guest:{}",
                        spec.host_addr, spec.guest_port
                    ))
                }
            })?;
            listener
                .set_nonblocking(true)
                .context("set forward listener non-blocking")?;
            forwards.push(ActiveForward {
                spec: spec.clone(),
                listener,
            });
        }
        Ok(Self {
            forwards,
            dynamic: None,
        })
    }

    pub fn enable_dynamic(&mut self) -> DynamicForwardQueue {
        if let Some(q) = &self.dynamic {
            return q.clone();
        }
        let q = DynamicForwardQueue::default();
        self.dynamic = Some(q.clone());
        q
    }

    pub fn is_empty(&self) -> bool {
        self.forwards.is_empty() && self.dynamic.is_none()
    }

    pub fn summary(&self) -> Vec<(SocketAddr, u16)> {
        self.forwards
            .iter()
            .map(|f| (f.listener.local_addr().unwrap_or(f.spec.host_addr), f.spec.guest_port))
            .collect()
    }

    /// Poll all bound host listeners and hand off any new inbound connections
    /// to the corresponding guest TCP listening socket.
    #[cfg(target_os = "macos")]
    pub fn poll(&self, inet: &BTreeMap<(u32, u32, u16), Weak<OpenFile>>) -> usize {
        let mut accepted = 0usize;
        for fwd in &self.forwards {
            loop {
                match fwd.listener.accept() {
                    Ok((stream, peer_addr)) => {
                        let guest_port = fwd.spec.guest_port;
                        if enqueue_stream(inet, guest_port, stream, peer_addr).is_ok() {
                            accepted += 1;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        if let Some(dyn_q) = &self.dynamic {
            for req in dyn_q.drain_all() {
                let res = enqueue_stream(inet, req.guest_port, req.stream, req.peer_addr);
                if res.is_ok() {
                    accepted += 1;
                }
                let _ = req.reply.try_send(res);
            }
        }
        if accepted > 0 {
            crate::threads::bump_wake_epoch();
        }
        accepted
    }

    #[cfg(not(target_os = "macos"))]
    pub fn poll(&self, _inet: &BTreeMap<(u32, u32, u16), Weak<OpenFile>>) -> usize {
        0
    }
}

#[cfg(target_os = "macos")]
fn enqueue_stream(
    inet: &BTreeMap<(u32, u32, u16), Weak<OpenFile>>,
    guest_port: u16,
    stream: TcpStream,
    peer_addr: SocketAddr,
) -> std::result::Result<(), u32> {
    let server = inet
        .get(&(2, 1, guest_port))
        .and_then(Weak::upgrade)
        .or_else(|| inet.get(&(30, 1, guest_port)).and_then(Weak::upgrade));
    let Some(server) = server else {
        drop(stream);
        return Err(3); // USBMUXD_RESULT_CONNREFUSED
    };
    let Some(cap) = server.backlog.get() else {
        drop(stream);
        return Err(3);
    };
    if server.pending.borrow().len() >= cap {
        drop(stream);
        return Err(3);
    }
    let family = server.socket_family;
    let Ok(host_sock) = crate::host_net::Socket::from_accepted(stream) else {
        return Err(1);
    };
    let mut local = server.inet.local.borrow().clone();
    if local.is_empty() {
        local = make_sockaddr(
            family,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), guest_port),
        );
    }
    let peer = make_sockaddr(family, peer_addr);
    let file = OpenFile {
        socket_family: family,
        socket_type: 1,
        inet: Inet {
            local: RefCell::new(local),
            peer: RefCell::new(peer),
        },
        host: RefCell::new(Some(host_sock)),
        options: server.options.clone(),
        ..OpenFile::new("socket", 2)
    };
    server.pending.borrow_mut().push_back(Rc::new(file));
    Ok(())
}

fn make_sockaddr(family: u32, addr: SocketAddr) -> Vec<u8> {
    if family == 30 {
        let mut out = vec![0u8; 28];
        out[0] = 28;
        out[1] = 30;
        out[2..4].copy_from_slice(&addr.port().to_be_bytes());
        let v6 = match addr.ip() {
            IpAddr::V6(ip) => ip,
            IpAddr::V4(ip) => ip.to_ipv6_mapped(),
        };
        out[8..24].copy_from_slice(&v6.octets());
        out
    } else {
        let mut out = vec![0u8; 16];
        out[0] = 16;
        out[1] = 2;
        out[2..4].copy_from_slice(&addr.port().to_be_bytes());
        let v4 = match addr.ip() {
            IpAddr::V4(ip) => ip,
            IpAddr::V6(ip) => ip.to_ipv4_mapped().unwrap_or(Ipv4Addr::LOCALHOST),
        };
        out[4..8].copy_from_slice(&v4.octets());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_and_guest_forward_specs() {
        let a = PortForwardSpec::parse("2222:22").unwrap();
        assert_eq!(a.host_addr, "127.0.0.1:2222".parse().unwrap());
        assert_eq!(a.guest_port, 22);

        let b = PortForwardSpec::parse("0.0.0.0:2223:22").unwrap();
        assert_eq!(b.host_addr, "0.0.0.0:2223".parse().unwrap());
        assert_eq!(b.guest_port, 22);

        let c = PortForwardSpec::parse("[::1]:2224:22").unwrap();
        assert_eq!(c.host_addr, "[::1]:2224".parse().unwrap());
        assert_eq!(c.guest_port, 22);

        assert!(PortForwardSpec::parse("2222").is_err());
        assert!(PortForwardSpec::parse("0:22").is_err());
        assert!(PortForwardSpec::parse("2222:0").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn inbound_host_connection_enqueues_on_guest_listener() {
        use std::io::{Read, Write};
        use std::net::TcpStream;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let fwd = PortForwarder {
            forwards: vec![ActiveForward {
                spec: PortForwardSpec {
                    host_addr: addr,
                    guest_port: 22,
                },
                listener,
            }],
            dynamic: None,
        };

        let server = Rc::new(OpenFile {
            socket_family: 2,
            socket_type: 1,
            inet: Inet {
                local: RefCell::new(make_sockaddr(2, "0.0.0.0:22".parse().unwrap())),
                peer: Default::default(),
            },
            ..OpenFile::new("socket", 2)
        });
        server.backlog.set(Some(8));

        let mut inet = BTreeMap::new();
        inet.insert((2, 1, 22), Rc::downgrade(&server));

        let mut client = TcpStream::connect(addr).unwrap();
        client.write_all(b"SSH-2.0-test\r\n").unwrap();

        let mut accepted = 0;
        for _ in 0..50 {
            accepted += fwd.poll(&inet);
            if accepted > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(accepted, 1);
        let peer_file = server.pending.borrow_mut().pop_front().expect("queued peer");
        assert_eq!(peer_file.socket_family, 2);
        assert!(peer_file.host.borrow().is_some());

        // Verify bidirectional data flows through the wrapped host fd.
        let host = peer_file.host.borrow();
        let host = host.as_ref().unwrap();
        for _ in 0..50 {
            if host.ready(false).is_some_and(|n| n >= 14) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(host.ready(false).unwrap_or(0) >= 14);
        let mut buf = [0u8; 32];
        let n = unsafe { libc::recv(host.raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
        assert_eq!(&buf[..n as usize], b"SSH-2.0-test\r\n");

        let reply = b"SSH-2.0-OpenSSH_6.7\r\n";
        let w = unsafe { libc::send(host.raw_fd(), reply.as_ptr().cast(), reply.len(), 0) };
        assert_eq!(w as usize, reply.len());

        let mut client_buf = [0u8; 32];
        let got = client.read(&mut client_buf).unwrap();
        assert_eq!(&client_buf[..got], reply);
    }
}
