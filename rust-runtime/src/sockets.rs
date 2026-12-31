use crate::{
    files::{Endpoint, OpenFile},
    machine::Machine,
};
use anyhow::{Result, ensure};
use std::{cell::OnceCell, rc::Rc};
impl OpenFile {
    pub(crate) fn defunct_allowed(&self) -> bool {
        self.options.borrow().get(&(0xffff, 0x1100))
            .and_then(|v| v.get(..4))
            .map_or(self.socket_family != 1, |v| v != [0; 4])
    }
}
impl Machine {
    pub fn socket_call(
        &mut self,
        id: i32,
        [fd, b, c, d, e, f]: [u32; 6],
    ) -> Result<Option<(u32, bool)>> {
        macro_rules! err {
            ($n:expr) => {
                return Ok(Some(($n, true)))
            };
        }
        let Some(sock) = self.files.open.get(&fd).cloned() else {
            err!(9)
        };
        if sock.socket_family == 0 {
            err!(38)
        }
        if sock.defunct.get() && !matches!(id, 105 | 118 | 32) {
            err!(match id {
                28|402|133|413|121 => 32,
                104|106 => 22,
                98|409 => 45,
                _ => 57,
            })
        }
        #[cfg(target_os="macos")]
        if let Some(reply) = self.host_socket_call(&sock, id, [fd,b,c,d,e,f])? {return Ok(reply);}
        if matches!(sock.socket_family,2|30)&&matches!(id,104|98|409|31|32){let e=self.inet_endpoint(&sock,id,b,c)?;return Ok(Some((e,e!=0)));}
        if std::env::var_os("ARMV7_TRACE_SOCKETS").is_some()&&matches!(id,27|28|104|106|98|31|32){eprintln!("pid={} {} socket call {id} fd={fd} family={} local={} peer={}",self.process.pid,self.program,sock.socket_family,sock.bound.borrow(),sock.peer_name.borrow());}
        let value = match id {
            104 | 98 | 409 => {
                if sock.socket_family == 32 && sock.socket_type == 2 {
                    if id == 104 {
                        err!(45)
                    }
                    if c < 32 {
                        err!(22)
                    }
                    let addr = self.read(b, 32)?;
                    if addr[1] != 32 {
                        err!(47)
                    }
                    let sysaddr = u16::from_le_bytes([addr[2], addr[3]]);
                    if addr[0] != 32 || sysaddr != 2 {
                        err!(22)
                    }
                    let sc_id = u32::from_le_bytes([addr[4], addr[5], addr[6], addr[7]]);
                    if sc_id != 1 {
                        err!(2)
                    }
                    if sock.endpoint.get().is_some() {
                        err!(56)
                    }
                    let (user, kernel) = Endpoint::pair(true);
                    let _ = sock.endpoint.set(user);
                    let _ = sock.control_kernel.set(kernel);
                    return Ok(Some((0, false)));
                }
                if sock.socket_family != 1 {
                    err!(47)
                }
                if !(3..=255).contains(&c) {
                    err!(22)
                }
                let Ok(addr) = self.read(b, c as usize) else { err!(14) };
                if addr[1] > 1 {
                    err!(47)
                }
                let path =
                    std::str::from_utf8(addr[2..].split(|v| *v == 0).next().unwrap_or_default())?;
                if path.is_empty() {
                    err!(22)
                }
                let path = self.pack.resolve(&self.process.path(path))?;
                if let Some(profile) = &self.process.resolver_profile {
                    let op = if id == 104 { "network-bind" } else { "network-outbound" };
                    if !profile.permits(op,&path,6,false) || (id == 104 && !profile.permits("file-write-create",&path,6,false)) { err!(1); }
                }
                if self.process.tcc_profile && path != "/private/var/tmp/launchd/sock" { err!(1); }
                if id == 104 {
                    if !sock.bound.borrow().is_empty() || self.pack.stat(&path).is_some() {
                        err!(48)
                    }
                    if let Err(n) = self.pack.create(&path, "s", 0o777 & !self.process.umask) {
                        err!(n)
                    }
                    *sock.bound.borrow_mut() = path.clone();
                    self.world
                        .sockets
                        .borrow_mut()
                        .insert(path, Rc::downgrade(&sock));
                } else {
                    let Some(server) = self
                        .world
                        .sockets
                        .borrow()
                        .get(&path)
                        .and_then(|p| p.upgrade())
                    else {
                        err!(if self.pack.stat(&path).is_some() {
                            61
                        } else {
                            2
                        })
                    };
                    if sock.socket_type != server.socket_type {
                        err!(41)
                    }
                    if sock.endpoint.get().is_some() {
                        err!(56)
                    }
                    let Some(limit) = server.backlog.get() else {
                        err!(61)
                    };
                    if server.pending.borrow().len() >= limit {
                        err!(35)
                    }
                    let (a, z) = Endpoint::pair(true);
                    let _ = sock.endpoint.set(a);
                    *sock.peer_name.borrow_mut() = path.clone();
                    let peer = OpenFile {
                        socket_family: 1,
                        socket_type: sock.socket_type,
                        bound: path.into(),
                        peer_name: sock.bound.borrow().clone().into(),
                        endpoint: OnceCell::from(z),
                        options: server.options.clone(),
                        ..OpenFile::new("socket", 2)
                    };
                    server.pending.borrow_mut().push_back(Rc::new(peer));
                    crate::threads::bump_wake_epoch();
                }
                0
            }
            106 => {
                if sock.socket_type != 1 {
                    err!(45)
                }
                if sock.bound.borrow().is_empty() && sock.inet.local.borrow().is_empty() {
                    err!(22)
                }
                sock.backlog.set(Some(b.clamp(1, 128) as usize));
                0
            }
            30 | 404 => {
                if sock.backlog.get().is_none() {
                    err!(22)
                }
                let Some(peer) = sock.pending.borrow().front().cloned() else {
                    if sock.flags.get() & 4 != 0 {
                        err!(35)
                    }
                    return Ok(None);
                };
                if b != 0 && c != 0 {
                    if sock.socket_family==1{self.socket_address(b,c,&peer.peer_name.borrow())?}else{self.put_sockaddr(b,c,&peer.inet.peer.borrow())?}
                }
                let fd = match self.files.insert(peer, 0) {
                    Ok(fd) => fd,
                    Err(n) => err!(n),
                };
                sock.pending.borrow_mut().pop_front();
                fd
            }
            31 | 32 => {
                if id == 31 && sock.endpoint.get().is_none() {
                    err!(57)
                }
                if sock.socket_family == 1 {
                    self.socket_address(
                        b,
                        c,
                        &if id == 31 {
                            sock.peer_name.borrow().clone()
                        } else {
                            sock.bound.borrow().clone()
                        },
                    )?
                } else {
                    let cap = self.u32(c)? as usize;
                    let mut addr = vec![0; if sock.socket_family == 30 { 28 } else { 16 }];
                    addr[0] = addr.len() as u8;
                    addr[1] = sock.socket_family as u8;
                    let n = cap.min(addr.len());
                    self.put(b, &addr[..n])?;
                    self.put(c, &(n as u32).to_le_bytes())?
                }
                0
            }
            134 => {
                if b>2 {err!(22)}
                let Some(ep)=sock.endpoint.get() else {err!(57)};
                ep.shutdown(b);0
            }
            105 => {
                if e > 4096 {
                    err!(22)
                }
                let Ok(value) = self.read(d, e as usize) else { err!(14) };
                if b == 0xffff {
                    if c == 0x1101 { err!(22) }
                    if c == 0x1100 {
                        if value.len() < 4 { err!(22) }
                        if sock.defunct.get() { err!(9) }
                        if value[..4] == [0;4] && self.process.uid != 0 { err!(1) }
                    }
                }
                sock.options.borrow_mut().insert((b, c), value);
                0
            }
            118 => {
                let cap = self.u32(e)? as usize;
                let value = match (b,c) {
                    (0, 1) => Vec::new(), // IPPROTO_IP, IP_OPTIONS: no IP options present
                    (0xffff, 0x1100) => u32::from(sock.defunct_allowed()).to_le_bytes().to_vec(),
                    (0xffff, 0x1101) => u32::from(sock.defunct.get()).to_le_bytes().to_vec(),
                    (0xffff, 0x1007) => sock.socket_error.replace(0).to_le_bytes().to_vec(),
                    _ => sock.options.borrow().get(&(b,c)).cloned().unwrap_or_else(|| vec![0;4]),
                };
                let n = cap.min(value.len());
                if n > 0 {
                    self.put(d, &value[..n])?;
                }
                self.put(e, &(n as u32).to_le_bytes())?;
                0
            }
            27 | 401 | 28 | 402 | 133 | 413 | 29 | 403 => {
                let Some(ep) = sock.endpoint.get() else {
                    if matches!(id, 27 | 401 | 29 | 403) && sock.socket_type != 1 {
                        if sock.flags.get() & 4 != 0 || d & 128 != 0 {
                            err!(35)
                        }
                        return Ok(None);
                    }
                    err!(57)
                };
                let send = matches!(id, 28 | 402 | 133 | 413);
                let header = matches!(id, 27 | 401 | 28 | 402);
                let (vectors, ctrl, clen) = if header {
                    let ptr = self.u32(b + 8)?;
                    let count = self.u32(b + 12)?;
                    if count > 1024 {
                        err!(22)
                    }
                    let mut vec = vec![];
                    for i in 0..count {
                        vec.push((self.u32(ptr + i * 8)?, self.u32(ptr + i * 8 + 4)?))
                    }
                    (vec, self.u32(b + 16)?, self.u32(b + 20)?)
                } else {
                    (vec![(b, c)], 0, 0)
                };
                let total: u64 = vectors.iter().map(|v| u64::from(v.1)).sum();
                if total > 1 << 28 || clen > 1 << 20 {
                    err!(22)
                }
                if send {
                    let mut bytes = vec![];
                    for (addr, len) in vectors {
                        let Ok(part) = self.read(addr, len as usize) else { err!(14) };
                        bytes.extend(part)
                    }
                    let mut rights = vec![];
                    if ctrl != 0 {
                        let mut off = 0;
                        while off + 12 <= clen {
                            let at = ctrl + off;
                            let n = self.u32(at)?;
                            if n < 12 || n > clen - off {
                                err!(22)
                            }
                            if self.u32(at + 4)? == 0xffff && self.u32(at + 8)? == 1 {
                                for i in (12..n - 3).step_by(4) {
                                    let transferred = self.u32(at + i)?;
                                    let Some(file) = self.files.open.get(&transferred) else {
                                        err!(9)
                                    };
                                    if file.guarded(4) {err!(1);}
                                    rights.push(file.clone())
                                }
                            }
                            off += n.next_multiple_of(4);
                        }
                    }
                    if let Err(n) = ep.attach(rights) {
                        err!(n)
                    }
                    if sock.socket_family == 32 && sock.socket_type == 2 {
                        return Ok(Some((total as u32, false)));
                    }
                    if let Err(n) = ep.write(&bytes) {
                        err!(n)
                    }
                    total as u32
                } else {
                    if total != 0 && ep.available() == 0 && !ep.closed() {
                        if sock.flags.get() & 4 != 0 || (if header { c } else { d }) & 128 != 0 {
                            err!(35)
                        }
                        return Ok(None);
                    }
                    let bytes = ep.peek(total as usize);
                    let mut off = 0;
                    for (addr, len) in vectors {
                        let n = (len as usize).min(bytes.len() - off);
                        self.put(addr, &bytes[off..off + n])?;
                        off += n;
                    }
                    let rights = ep.take_rights(off);
                    if header {
                        let count = if ctrl == 0 {
                            0
                        } else {
                            rights.len().min(clen.saturating_sub(12) as usize / 4)
                        };
                        let mut out = vec![];
                        if count != 0 {
                            out.extend(((12 + count * 4) as u32).to_le_bytes());
                            out.extend(0xffffu32.to_le_bytes());
                            out.extend(1u32.to_le_bytes());
                            for file in &rights[..count] {
                                let id = match self.files.insert(file.clone(), 0) {
                                    Ok(fd) => fd,
                                    Err(n) => err!(n),
                                };
                                out.extend(id.to_le_bytes());
                            }
                            self.put(ctrl, &out)?
                        }
                        self.put(b + 20, &(out.len() as u32).to_le_bytes())?;
                        self.put(
                            b + 24,
                            &(if count < rights.len() { 0x20u32 } else { 0 }).to_le_bytes(),
                        )?
                    } else if e != 0 && f != 0 {
                        self.socket_address(e, f, &sock.peer_name.borrow())?
                    }
                    ep.consume(off);
                    off as u32
                }
            }
            _ => err!(45),
        };
        Ok(Some((value, false)))
    }
    fn socket_address(&mut self, addr: u32, size: u32, path: &str) -> Result<()> {
        let cap = self.u32(size)? as usize;
        ensure!(path.len() < 253, "Unix socket path too long");
        let mut out = vec![2, 1];
        if !path.is_empty() {
            out.extend(path.as_bytes());
            out.push(0);
            out[0] = out.len() as u8
        }
        let n = out.len().min(cap);
        self.put(addr, &out[..n])?;
        self.put(size, &(n as u32).to_le_bytes())?;
        Ok(())
    }
}
