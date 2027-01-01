use crate::files::OpenFile;
use crate::{
    machine::{Machine, reg, set},
    macho::{copy_in, map, word},
};
use anyhow::{Context, Result, ensure};
use icicle_vm::cpu::{ValueSource, mem::perm};
use std::rc::Rc;
static TRACE_PAGES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

impl Machine {
    /// Which device files CommCenter opens and writes (ALUMINA_TRACE_BB_OPEN).
    fn trace_modem_files(&self) -> bool {
        self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_BB_OPEN").is_some()
    }
    fn signal_process_group(&self, pgrp: u32, sig: u32) {
        if pgrp == 0 || sig == 0 {
            return;
        }
        let targets: Vec<u32> = self
            .world
            .records
            .borrow()
            .iter()
            .filter_map(|(&pid, (proc, _))| (proc.group == pgrp).then_some(pid))
            .collect();
        let mut signals = self.world.signals.borrow_mut();
        for pid in targets {
            signals.entry(pid).or_default().push((0, sig));
        }
        drop(signals);
        crate::threads::bump_wake_epoch();
    }
    pub(crate) fn bsd_return(&mut self, value: u32, error: bool) {
        let cpu = &mut self.vm.cpu;
        cpu.write_var(cpu.arch.sleigh.get_varnode("CY").unwrap(), u8::from(error));
        set(cpu, 0, value)
    }
    pub(crate) fn gather_iov(&mut self, addr: u32, count: u32) -> std::result::Result<Vec<u8>, u32> {
        if !(1..=1024).contains(&count) { return Err(22); }
        let table = self.read(addr, count as usize * 8).map_err(|_| 14u32)?;
        let mut bytes = Vec::new();
        for entry in table.chunks_exact(8) {
            let base = u32::from_le_bytes(entry[..4].try_into().unwrap());
            let len = u32::from_le_bytes(entry[4..].try_into().unwrap()) as usize;
            if bytes.len() + len > i32::MAX as usize { return Err(22); }
            if len == 0 { continue; }
            if u64::from(base) + len as u64 > 1 << 32 { return Err(14); }
            for at in (0..len).step_by(65536) {
                let data = self.read(base + at as u32, (len - at).min(65536)).map_err(|_| 14u32)?;
                bytes.try_reserve(data.len()).map_err(|_| 12u32)?;
                bytes.extend(data);
            }
        }
        Ok(bytes)
    }
    #[cfg(target_os = "macos")]
    fn if_media_ioctl(
        &mut self,
        address: u32,
        supported: &[u32],
        current: u32,
        mask: u32,
        status: u32,
    ) -> std::result::Result<(), u32> {
        self.read(address, 40).map_err(|_| 14u32)?;
        let write_word = |machine: &mut Self, offset: u32, value: u32| {
            machine
                .put(address + offset, &value.to_le_bytes())
                .map_err(|_| 14u32)
        };
        write_word(self, 16, current)?;
        write_word(self, 20, mask)?;
        write_word(self, 24, status)?;
        write_word(self, 28, current)?;
        let requested = self.u32(address + 32).map_err(|_| 14u32)? as i32;
        if requested < 0 {
            return Err(22);
        }
        let total = i32::try_from(supported.len()).unwrap_or(i32::MAX);
        let count = if requested == 0 { total } else { requested.min(total) };
        if requested > 0 {
            let list = self.u32(address + 36).map_err(|_| 14u32)?;
            let mut words = Vec::with_capacity(count as usize);
            words.extend(&supported[..count as usize]);
            self.put(list, &words.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>())
                .map_err(|_| 14u32)?;
        }
        write_word(self, 32, count as u32)?;
        if requested > 0 && count < total {
            return Err(7);
        }
        Ok(())
    }
    pub(crate) fn copy_path(&mut self, address: u32) -> std::result::Result<String, u32> {
        let mut name = Vec::new();
        for index in 0..1024 {
            let at = address.checked_add(index).ok_or(14u32)?;
            let [byte] = self.vm.cpu.mem.read::<1>(u64::from(at), icicle_vm::cpu::mem::perm::READ).map_err(|_| 14u32)?;
            if byte == 0 {
                if name.is_empty() { return Err(2); }
                return String::from_utf8(name).map_err(|_| 92);
            }
            name.push(byte);
        }
        Err(63) // ENAMETOOLONG
    }
    pub fn syscall(&mut self, raw: i32) -> Result<()> {
        #[cfg(target_os="macos")]
        if self.radio_dispatch(raw)? {return Ok(());}
        let args: [u32; 8] = std::array::from_fn(|i| reg(&self.vm.cpu, i));
        let (id, args) = if raw == 0 {
            (args[0] as i32, &args[1..])
        } else {
            (raw, &args[..])
        };
        let [a, b, c, d, e, f, g] = args[..7].try_into().unwrap();

        if *TRACE_PAGES.get_or_init(|| std::env::var_os("ALUMINA_TRACE_PAGES").is_some()) {
            let second = self.world.clock.elapsed().as_millis() / 1000;
            if self.page_sample != Some(second) {
                self.page_sample = Some(second);
                // `total` counts every page index this process has ever needed. A
                // process that keeps growing here will eventually exhaust `cap`.
                let mem = &self.vm.cpu.mem;
                eprintln!(
                    "pages guest_ms={} pid={} program={} total={} free={} cap={} entries={}",
                    self.world.clock.elapsed().as_millis(),
                    self.process.pid,
                    self.program,
                    mem.total_pages(),
                    mem.free_pages(),
                    mem.capacity(),
                    mem.mapping.len(),
                );
            }
        }

        if matches!(id, 363 | 368 | 369) && self.program.ends_with("/locationd") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
            eprintln!(
                "loc-syscall guest_ms={} tid={} id={id} a={a:#x} b={b:#x} c={c:#x} d={d:#x} e={e:#x} ready={} blocked={} workers={}",
                self.world.clock.elapsed().as_millis(),
                self.threads.tid,
                self.thread_ready_count(),
                self.thread_blocked_count(),
                self.worker_count(),
            );
        }
        if id < 0 {
            self.usage.mach_calls = self.usage.mach_calls.wrapping_add(1);
            let v = self.trap(id, a, b, c, d, e)?;
            set(&mut self.vm.cpu, 0, v);
            return Ok(());
        }
        self.usage.bsd_calls = self.usage.bsd_calls.wrapping_add(1);
        let identity = self.threads.identity;
        let (uid, gid) = identity.unwrap_or((self.process.uid, self.process.gid));
        let mut error = false;
        macro_rules! err {
            ($e:expr) => {{
                self.bsd_return($e, true);
                return Ok(());
            }};
        }
        if let Some(profile) = self.process.resolver_profile.clone() && let Err(code) = self.resolver_syscall(&profile, id, [a,b,c,d,e]) { err!(code); }
        if self.process.tcc_profile && let Err(code) = self.tcc_syscall(id, a, b, c, d, e) { err!(code); }
        // close/dup still operate on the descriptor after a forced unmount.
        if matches!(id, 3|4|121|412|13|54|95|124|139|153|154|199|201|228|235|237|239|241|339|343|344|346|396|397|408|414|415)
            && self.files.open.get(&a).and_then(|f| f.node.as_ref()).is_some_and(|n| n.borrow().revoked()) { err!(5); }
        let value = match id {
            57 => {
                let target = match self.copy_path(a) { Ok(s) => s, Err(e) => err!(e) };
                let link = match self.copy_path(b) { Ok(s) => self.process.path(&s), Err(e) => err!(e) };
                let node = match self.pack.create(&link, "l", 0o777 & !self.process.umask) { Ok(n) => n, Err(e) => err!(e) };
                let mut node = node.borrow_mut();
                node.meta[4] = target.into();
                node.owner = [uid, gid];
                0
            }
            58 | 128 => {
                let from = self.string(a)?;
                let from = self.process.path(&from);
                if id == 128 {
                    let to = self.string(b)?;
                    let to = self.process.path(&to);
                    if let Err(e) = self.pack.rename(&from, &to) {
                        err!(e)
                    }
                    0
                } else {
                    let path = match self.pack.leaf(&from) {
                        Ok(p) => p,
                        Err(e) => err!(e),
                    };
                    let Some(meta) = self.pack.raw(&path) else {
                        err!(2)
                    };
                    if meta[1] != "l" {
                        err!(22)
                    }
                    let target = meta[4].as_str().unwrap_or("").as_bytes();
                    let n = target.len().min(c as usize);
                    self.put(b, &target[..n])?;
                    n as u32
                }
            }

            142 => {
                if b != 0 {
                    let Ok(interval) = self.read(b, 8) else {
                        err!(14)
                    };
                    if (word(&interval, 0)? as i32) < 0 || word(&interval, 4)? >= 1_000_000_000 {
                        err!(22)
                    }
                }
                if self.put(a, &crate::io_service::device_uuid()).is_err() {
                    err!(14)
                }
                0
            }
            242 => {
                let path = self.string(a)?;
                if self.pack.stat(&self.process.path(&path)).is_none() {
                    err!(2)
                }
                if !matches!(b, 0x800c4102 | 0x80004102) {
                    err!(25)
                }
                let Ok(raw) = self.read(c, 12) else { err!(14) };
                let (base, count, width) = (word(&raw, 0)?, word(&raw, 4)?, word(&raw, 8)?);
                if count > 1024 || width > 256 || (width == 0 && count != 0) {
                    err!(22)
                }
                let Ok(bytes) = self.read(base, (count * width) as usize) else {
                    err!(14)
                };
                let values = bytes
                    .chunks(width.max(1) as usize)
                    .map(|slot| slot.split(|v| *v == 0).next().unwrap().to_vec())
                    .collect();
                self.world.package_extensions.replace(values);
                0
            }
            234..=241 => match self.extended_attribute(id, [a, b, c, d, e, f]) {
                Ok(n) => n,
                Err(errno) => err!(errno),
            },
            220 | 228 => {
                let n = self.attributes(id == 228, [a, b, c, d, e])?;
                if n != 0 {
                    err!(n)
                }
                0
            }
            95 | 408 => {
                let Some(file) = self.files.open.get(&a) else {
                    err!(9)
                };
                if file.node.is_none() {
                    err!(22)
                }
                0
            }
            306..=308 => {
                let (n, failed) = self.psynch_rw(id, a, b, c, d)?;
                error = failed;
                n
            }
            430 => {
                if std::env::var_os("ARMV7_TRACE_SOCKETS").is_some() {
                    eprintln!("pid={} export fileport fd={a}", self.process.pid);
                }
                let Some(file) = self.files.open.get(&a).cloned() else {
                    err!(9)
                };
                if file.guarded(8) {err!(1);}
                let p = self.rights.alloc("fileport");
                if self.put(b, &p.to_le_bytes()).is_err() {
                    self.rights.discard_fileport(p);
                    err!(14)
                }
                self.rights.port_objects.insert(p, crate::mach::PortObject::File(file));
                0
            }
            431 => {
                if std::env::var_os("ARMV7_TRACE_SOCKETS").is_some() {
                    eprintln!(
                        "pid={} import fileport port={a} exists={}",
                        self.process.pid,
                        matches!(self.rights.port_objects.get(&a), Some(crate::mach::PortObject::File(_)))
                    );
                }
                let Some(crate::mach::PortObject::File(file)) = self.rights.port_objects.get(&a).cloned() else {
                    err!(22)
                };
                match self.files.insert(file, 0) {
                    Ok(fd) => fd,
                    Err(e) => err!(e),
                }
            }
            301..=305 | 312 => {
                let (v, failed) = self.psynch(id, [a, b, c, d, e, f, g])?;
                error = failed;
                v
            }
            7 | 400 => {
                let wait = crate::threads::Wait::Child(a, b, c, d);
                if let Some((v, err)) = self.poll_wait(&wait)? {
                    error = err;
                    v
                } else {
                    self.block_io(wait);
                    0
                }
            }
            336 if a == 2 && matches!(c, 2 | 4) => {
                let size = if c == 2 { 232 } else { 96 };
                if g < size { err!(12); }
                if b == self.process.pid {
                    let bytes = self.process_info(c);
                    if self.put(f, &bytes).is_err() { err!(14); }
                    size
                } else {
                    let result = crate::task_info::ProcessInfoResult::default();
                    self.world.task_queries.borrow_mut().push(crate::task_info::TaskQuery::ProcessInfo {
                        target: b, caller_uid: uid, flavor: c, result: result.clone(),
                    });
                    self.block_io(crate::threads::Wait::ProcessInfo(f, result));
                    0
                }
            }
            336 if a == 2 && c == 11 => { // PROC_PIDPATHINFO
                if g < 1024 {err!(12);}
                if g > 4096 {err!(84);}
                let node = if b == self.process.pid { self.process.executable.clone() } else {
                    self.world.records.borrow().get(&b).and_then(|(p,_)| p.executable.clone())
                };
                let Some(node) = node.filter(|_| !self.world.exits.borrow().contains_key(&b)) else {err!(3);};
                let vnode = node.borrow();
                if !vnode.linked || vnode.revoked() {err!(2);}
                let path = vnode.meta[0].as_str().context("executable vnode path")?;
                if path.len()+1 > g as usize {err!(28);}
                if self.put(f, &[path.as_bytes(), &[0]].concat()).is_err() {err!(14);}
                0  // libproc returns strlen of the copied path.
            }
            336 if a == 5 && c == 2 => { // PROC_SELFSET_THREADNAME
                if b != self.process.pid { err!(22); }
                if g > 63 { err!(63); }
                let Ok(name) = self.read(f, g as usize) else { err!(14); };
                self.threads.names.insert(self.threads.tid, name);
                0
            }
            336 if a == 8 => { // PROC_INFO_CALL_DIRTYCONTROL
                // A job that has exited but not been reaped still has its
                // state, because launchd reads it while reaping.
                let own = b == self.process.pid;
                if !own && self.world.proc_events.borrow().get(&b).is_some_and(|ev| ev.reaped) {
                    err!(3);
                }
                let (dirty, target_uid, target_parent) = if own {
                    (self.process.dirty.clone(), self.process.uid, self.process.parent)
                } else {
                    let found = self.world.records.borrow().get(&b)
                        .map(|(process, _)| (process.dirty.clone(), process.uid, process.parent));
                    let Some((dirty, uid, parent)) = found else { err!(3); };
                    (dirty, uid, parent)
                };
                let caller = crate::process::DirtyCaller {
                    root: uid == 0,
                    same_user: own || target_uid == uid,
                    target_is_self: own,
                    target_is_child: target_parent == self.process.pid,
                };
                let result = crate::process::dirty_control(&dirty, caller, c, d);
                match result {
                    Ok((value, true)) => {
                        self.post_signal(b, 0, 9);
                        value
                    }
                    Ok((value, false)) => value,
                    Err(code) => err!(code),
                }
            }
            336 => {
                if a != 2 || c != 13 {
                    err!(45)
                }
                let record = self.world.records.borrow().get(&b).cloned();
                let Some((process, program)) = record else {
                    err!(3)
                };
                let zombie = self.world.exits.borrow().contains_key(&b);
                if zombie && d == 0 {
                    err!(3)
                }
                if g < 64 {
                    err!(12)
                }
                let mut data = [0; 64];
                for (off, val) in [
                    (0, b),
                    (4, process.parent),
                    (8, process.group),
                    (12, if zombie { 5 } else { 2 }),
                    (36, process.uid),
                    (40, process.gid),
                    (44, process.uid),
                    (48, process.gid),
                    (52, process.uid),
                    (56, process.gid),
                ] {
                    data[off..off + 4].copy_from_slice(&val.to_le_bytes())
                }
                let name = program.rsplit('/').next().unwrap_or("").as_bytes();
                let n = name.len().min(16);
                data[16..16 + n].copy_from_slice(&name[..n]);
                self.put(f, &data)?;
                64
            }
            2 | 66 => self.fork_process()?,
            59 | 244 => {
                let (path, argv, environ) = if id == 59 { (a, b, c) } else { (b, d, e) };
                let name = self.string(path)?;
                let path = self.pack.resolve(&self.process.path(&name))?;
                if self.pack.stat(&path).is_none() {
                    err!(2)
                }
                let args = self.exec_args(argv)?;
                let env = self.exec_args(environ)?;
                if id == 59 {
                    if let Ok(raw) = self.pack.file(&path)
                        && !raw.starts_with(b"#!")
                        && crate::macho::arm_slice(&raw).is_err()
                    {
                        err!(8) // ENOEXEC
                    }
                    self.exec_guest(&path, &args, &env)?;
                    return Ok(());
                }
                let attr = if c != 0 { self.u32(c + 4)? } else { 0 };
                let flags = if attr != 0 {
                    self.u32(attr)? & 65535
                } else {
                    0
                };
                let mut child_bootstrap = None;
                let mut watchports = Vec::new();
                if c != 0 && std::env::var_os("ALUMINA_TRACE_SPAWN").is_some() {
                    eprintln!("spawn {path} attr flags={flags:#x} binpref=[{:#x},{:#x},{:#x},{:#x}]", self.u32(c + 16)?, self.u32(c + 20)?, self.u32(c + 24)?, self.u32(c + 28)?);
                }
                if c != 0 && self.u32(c + 16)? != 0 {
                    let length = self.u32(c + 16)? as usize;
                    if !(8..=65536).contains(&length) { err!(22); }
                    let ptr = self.u32(c + 20)?;
                    let Ok(actions) = self.read(ptr, length) else { err!(14); };
                    let count = word(&actions, 4)? as usize;
                    if count > (length - 8) / 24 { err!(22); }
                    for action in actions[8..].chunks_exact(24).take(count) {
                        let kind = word(action, 0)?;
                        let port = word(action, 8)?;
                        let which = word(action, 20)?;
                        if std::env::var_os("ARMV7_TRACE_SPAWN").is_some() {
                            eprintln!("spawn {path} port action={kind} port={port:#x} selector={which} flags={flags:#x}");
                        }
                        if kind == 0 && which == 4 && flags & 64 != 0 {
                            if port != 0 && !self.rights.has_send(self.process.pid, port) { err!(22); }
                            child_bootstrap = Some(port);
                        } else if kind == 3 {
                            if !self.rights.has_send(self.process.pid, port) { err!(22); }
                            watchports.push(port);
                        } else { err!(45); }
                    }
                }
                let mut files = self.files.clone();
                if c != 0 {
                    let actions = self.u32(c + 12)?;
                    if actions != 0 {
                        let len = self.u32(c + 8)?;
                        let count = self.u32(actions + 4)?;
                        if count > 1024 || 8 + 1040 * count > len {
                            err!(22)
                        }
                        for i in 0..count {
                            let at = actions + 8 + 1040 * i;
                            let op = self.u32(at)?;
                            let fd = self.u32(at + 4)?;
                            let Some(f) = files.open.get(&fd).cloned() else {
                                err!(9)
                            };
                            match op {
                                1 => {
                                    files.close(fd);
                                }
                                2 => {
                                    let dest = self.u32(at + 8)?;
                                    files.close(dest);
                                    files.open.insert(dest, f);
                                }
                                3 => {
                                    files.cloexec.remove(&fd);
                                }
                                _ => err!(45),
                            }
                        }
                    }
                }
                let mask = if flags & 8 != 0 {
                    self.u32(attr + 8)?
                } else {
                    self.threads.sigmask
                };
                let pgid = if flags & 2 != 0 {
                    Some(self.u32(attr + 12)?)
                } else {
                    None
                };

                let replacing = flags & 64 != 0;
                let pid = if replacing {
                    self.process.pid
                } else {
                    self.fork_process()?
                };
                let task = if replacing {
                    &mut *self
                } else {
                    self.siblings.last_mut().unwrap()
                };
                let orig = std::mem::replace(&mut task.files, files);
                if let Err(e) = task.exec_guest(&path, &args, &env) {
                    task.files = orig;
                    if !replacing {
                        self.siblings.pop();
                        self.world.parents.borrow_mut().remove(&pid);
                    }
                    return Err(e);
                }
                if let Some(port) = child_bootstrap { task.rights.bootstrap = Some(port); }
                for port in watchports { task.rights.set_watchport_owner(port, pid); }
                if flags & 128 != 0 { task.process.suspend_count.set(1); }
                task.threads.sigmask = mask;
                if let Some(g) = pgid {
                    task.process.group = if g == 0 { pid } else { g };
                }
                if replacing {
                    return Ok(());
                }
                if a != 0 {
                    self.put(a, &pid.to_le_bytes())?
                }
                0
            }
            1 => {
                self.exit_code = Some(a & 255);
                0
            }
            4 | 397 | 121 | 412 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    if self.trace_modem_files() {
                        let bytes = self.read(b, c.min(32) as usize).unwrap_or_default();
                        eprintln!("bb-write fd={} closed errno=9 length={c} prefix={bytes:02x?} tid={}", a as i32, self.threads.tid);
                    }
                    err!(9)
                };
                if file.name.starts_with("/dev/") && self.trace_modem_files() {
                    let bytes = self.read(b, c.min(32) as usize).unwrap_or_default();
                    eprintln!("bb-write fd={a} name={:?} length={c} prefix={bytes:02x?} tid={}", file.name, self.threads.tid);
                }
                if file.flags.get() & 3 == 0 {
                    err!(9)
                }
                if file.defunct.get() { err!(32) }
                #[cfg(target_os="macos")]
                if file.host.borrow().is_some() {
                    let operation = if matches!(id,121|412) { 121 } else { 133 };
                    return self.host_file_io(operation,[a,b,c,0,0,0]);
                }
                let bytes = if matches!(id,121|412) {
                    match self.gather_iov(b,c) { Ok(data) => data, Err(errno) => err!(errno) }
                } else {
                    if c > i32::MAX as u32 { err!(22); }
                    // A write may be short, so an enormous one is split by its caller.
                    match self.read(b, c.min(256 << 20) as usize) { Ok(data) => data, Err(_) => err!(14) }
                };
                let byte_count = bytes.len() as u32;
                #[cfg(target_os="macos")]
                if let Some(route)=&file.route_kernel {
                    if bytes.len()<92||bytes[2]!=5||u16::from_le_bytes([bytes[0],bytes[1]]) as usize!=bytes.len(){err!(22);}
                    if !matches!(bytes[3],4|17){err!(45);}
                    if bytes.len()<108||bytes[93]!=2 {
                        err!(51);
                    }
                    let seq=u32::from_le_bytes(bytes[20..24].try_into()?);
                    let dst: [u8; 4] = bytes[96..100].try_into()?;
                    let reply = match crate::cellular_net::active_transport(self.world.wifi_power.get()) {
                        crate::cellular_net::ActiveTransport::Wifi => crate::wireless::route_message(self.process.pid, seq, dst),
                        crate::cellular_net::ActiveTransport::Cellular => crate::cellular_net::pdp_route_message(self.process.pid, seq, dst),
                        crate::cellular_net::ActiveTransport::Offline => err!(3),
                    };
                    if let Err(e)=route.write(&reply){err!(e);}self.bsd_return(byte_count,false);return Ok(());
                }
                if file.socket_family == 32 && file.socket_type == 2 {
                    if file.endpoint.get().is_none() {
                        err!(57)
                    }
                    self.bsd_return(byte_count, false);
                    return Ok(());
                }
                if let Some(ch) = &file.ice3_channel {
                    ch.feed_tx(&bytes);
                } else if let Some(ch) = &file.phoenix_channel {
                    let now = self.world.clock.elapsed();
                    let delayed = ch.feed_tx(&bytes);
                    if !delayed.is_empty() {
                        let mut pending = self.world.phoenix_pending_writes.borrow_mut();
                        for (delay, frame) in delayed {
                            pending.push((now + delay, std::rc::Rc::downgrade(&ch.peer), frame));
                        }
                    }
                } else if let Some(modem) = &file.modem_uart {
                    let reply = self.world.modem_uart.borrow_mut().receive_with_pri(
                        &bytes,
                        self.world.modem_sah_complete.get(),
                        self.pack.build,
                        &self.world.modem_pri,
                    );
                    if !reply.is_empty() && let Err(e) = modem.write(&reply) { err!(e) }
                } else if let Some(pty) = &file.pty {
                    match pty {
                        crate::pty::PtyEnd::Master(p) => {
                            if let Some((pgrp, sig)) = p.write_master(&bytes) {
                                self.signal_process_group(pgrp, sig);
                            }
                        }
                        crate::pty::PtyEnd::Slave(p) => {
                            p.write_slave(&bytes);
                        }
                    }
                } else if let Some(ep) = file.endpoint.get() {
                    if let Err(e) = ep.write(&bytes) {
                        err!(e)
                    }
                } else {
                    match file.name.as_str() {
                        "/dev/console" => {
                            self.stdout.extend(bytes)
                        }
                        "/dev/null" => {}
                        _ => {
                            let Some(node) = &file.node else { err!(9) };
                            let pos = if file.flags.get() & 8 != 0 {
                                node.borrow().meta[4].as_u64().unwrap_or(0) as usize
                            } else {
                                file.pos.get()
                            };
                            self.pack.write_node(node, pos, &bytes)?;
                            if file.name.ends_with(".log") && !bytes.is_empty() {
                                let base = file.name.rsplit('/').next().unwrap_or(&file.name);
                                self.stdout
                                    .extend_from_slice(format!("[{base}] ").as_bytes());
                                self.stdout
                                    .extend_from_slice(&bytes[..bytes.len().min(8192)]);
                            }
                            file.pos.set(pos + bytes.len());
                        }
                    }
                }
                byte_count
            }
            5 | 398 | 441 => {
                let (guard, b, c) = if id == 441 {
                    if d & 0x1000000 == 0 || c & 2 == 0 || c & !15 != 0 {err!(22);}
                    let Ok(bytes) = self.read(b, 8) else {err!(14);};
                    let token = u64::from_le_bytes(bytes.try_into().unwrap());
                    if token == 0 {err!(22);}
                    (Some((token,c)),d,e)
                } else {(None,b,c)};
                let name = match self.copy_path(a) {Ok(p) => p, Err(e) => err!(e)};
                let name = self.process.path(&name);
                let path = self.pack.resolve(&name)?;
                let modem = self.pack.device.modem_node(&path, crate::modem_usb::enabled());
                let ice3_dev = modem == Some(crate::pack::ModemNode::Ice3);
                let phoenix_dev = modem == Some(crate::pack::ModemNode::Phoenix);
                let uart_dev = modem == Some(crate::pack::ModemNode::Mdm9615Uart);
                let pty_master = path == "/dev/ptmx";
                let pty_tty = path == "/dev/tty";
                let pty_slave = self.world.ptys.borrow().slave_exists(&path);
                let device = ice3_dev
                    || phoenix_dev
                    || uart_dev
                    || pty_master
                    || pty_tty
                    || pty_slave
                    || matches!(
                        path.as_str(),
                        "/dev/urandom" | "/dev/random" | "/dev/null" | "/dev/console" | "/dev/tlinput"
                    );
                if path == "/dev/tlinput" && b & 3 != 0 {
                    err!(13)
                }
                let mut file = OpenFile::new(&path, b);
                file.guard = guard;
                if pty_master {
                    file.pty = Some(self.world.ptys.borrow_mut().open_master());
                } else if pty_tty {
                    let Some(tty_id) = self.process.controlling_tty else {
                        err!(6) // ENXIO
                    };
                    let Some(pty) = self.world.ptys.borrow().get(tty_id) else {
                        err!(6)
                    };
                    file.pty = Some(crate::pty::PtyEnd::slave(pty));
                } else if pty_slave {
                    let Some(end) = self.world.ptys.borrow().open_slave_by_path(&path) else {
                        err!(2)
                    };
                    file.pty = Some(end);
                } else if ice3_dev {
                    let (user, peer) = crate::files::Endpoint::pair(true);
                    let _ = file.endpoint.set(user);
                    file.ice3_channel = Some(crate::modem_ice3::Ice3Channel::new(&path, peer, self.pack.build));
                } else if phoenix_dev {
                    let (user, peer) = crate::files::Endpoint::pair(true);
                    let _ = file.endpoint.set(user);
                    file.phoenix_channel = Some(crate::modem_phoenix::PhoenixChannel::new(&path, peer, self.pack.build));
                } else if uart_dev {
                    let (user, peer) = crate::files::Endpoint::pair(true);
                    let _ = file.endpoint.set(user);
                    let peer = std::rc::Rc::new(peer);
                    let weak = std::rc::Rc::downgrade(&peer);
                    file.modem_uart = Some(peer);
                    let mut uart = self.world.modem_uart.borrow_mut();
                    uart.open();
                    uart.attach_peer(weak);
                }
                if !device {
                    let exists = self.pack.stat(&path);
                    if self.program.ends_with("/CommCenter")
                        && (std::env::var_os("ALUMINA_TRACE_BB_OPEN").is_some()
                            || (path.ends_with("/Trek-personalized.zip")
                                && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()))
                    {
                        eprintln!("bb-open path={path:?} flags={b:#x} present={}", exists.is_some());
                    }
                    if exists.is_some() && b & 0xa00 == 0xa00 {
                        err!(17)
                    }
                    let node = if exists.is_some() {
                        self.pack.node(&path)
                    } else if b & 0x200 != 0 {
                        match self.pack.create(&path, "f", c & !self.process.umask) {
                            Ok(n) => {
                                n.borrow_mut().owner = [uid, gid];
                                Some(n)
                            }
                            Err(e) => err!(e),
                        }
                    } else {
                        if self.pack.device.is_ice3_baseband()
                            && self.program.ends_with("/CommCenterClassic")
                            && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                            && path.starts_with("/dev/")
                        {
                            eprintln!("ice3-open-fail path={path:?} flags={b:#x} errno=2");
                        }
                        if self.trace_modem_files() { eprintln!("bb-open-fail path={path:?} errno=2 tid={}", self.threads.tid); }
                        err!(2)
                    };
                    if let Some(n) = &node {
                        if n.borrow().meta[1] == "d" && b & 3 != 0 {
                            err!(21)
                        }
                        if b & 0x400 != 0 && b & 3 != 0 {
                            self.pack.truncate_node(n, 0)?;
                        }
                    }
                    file.node = node;
                }
                match self.files.insert(Rc::new(file), 0) {
                    Ok(fd) => {if b & 0x1000000 != 0 {self.files.cloexec.insert(fd);} fd},
                    Err(e) => err!(e),
                }
            }
            3 | 396 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    err!(9)
                };
                if file.flags.get() & 3 == 1 {
                    err!(9)
                }
                if file.defunct.get() { err!(57) }
                ensure!(c < 1 << 28, "guest read length exceeds limit");
                if file.name == "/dev/tlinput" {
                    if c == 0 {
                        self.bsd_return(0, false);
                        return Ok(());
                    }
                    if c < 12 {
                        err!(22)
                    }
                    let wait = crate::threads::Wait::Input(b, c);
                    if let Some((n, e)) = self.poll_wait(&wait)? {
                        self.bsd_return(n, e);
                    } else if file.flags.get() & 4 != 0 {
                        err!(35)
                    } else {
                        self.block_io(wait);
                    }
                    return Ok(());
                }
                #[cfg(target_os="macos")]
                if file.host.borrow().is_some() {return self.host_file_io(29,[a,b,c,0,0,0]);}
                let pos = file.pos.get();
                let data = if let Some(pty) = &file.pty {
                    if c == 0 {
                        vec![]
                    } else if let Some(bytes) = pty.read(c as usize) {
                        bytes
                    } else if file.flags.get() & 4 != 0 {
                        err!(35)
                    } else {
                        self.block_io(crate::threads::Wait::Read(a, b, c));
                        return Ok(());
                    }
                } else if let Some(ep) = file.endpoint.get() {
                    if !ep.readable {
                        err!(9)
                    }
                    if c != 0 && ep.available() == 0 && !ep.closed() {
                        if file.flags.get() & 4 != 0 {
                            err!(35)
                        }
                        self.block_io(crate::threads::Wait::Read(a, b, c));
                        return Ok(());
                    }
                    ep.peek(c as usize)
                } else {
                    match file.name.as_str() {
                        "/dev/urandom" | "/dev/random" => {
                            let mut v = vec![0; c as usize];
                            getrandom::fill(&mut v)
                                .map_err(|e| anyhow::anyhow!("random source: {e}"))?;
                            v
                        }
                        "/dev/null" | "/dev/console" => vec![],
                        _ => {
                            let Some(node) = &file.node else { err!(9) };
                            if node.borrow().meta[1] == "d" {
                                err!(21)
                            }
                            self.pack.read_node(node, pos, c as usize)?
                        }
                    }
                };
                if self.program.ends_with("/CommCenter")
                    && file.name.ends_with("/Trek-personalized.zip")
                    && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                {
                    eprintln!(
                        "bb-file read fd={a} pos={pos} requested={c} bytes={} prefix={:02x?}",
                        data.len(),
                        &data[..data.len().min(16)],
                    );
                }
                self.put(b, &data)?;
                if let Some(ep) = file.endpoint.get() {
                    ep.consume(data.len())
                } else {
                    file.pos.set(pos + data.len())
                }
                data.len() as u32
            }
            6 | 399 | 442 => {
                let Some(file) = self.files.open.get(&a) else {err!(9);};
                if id == 442 {
                    let Some((token, _)) = file.guard else {err!(22);};
                    let Ok(bytes) = self.read(b, 8) else {err!(14);};
                    if token != u64::from_le_bytes(bytes.try_into().unwrap()) {err!(1);}
                } else if file.guarded(1) {err!(1);}

                if !self.close_descriptor(a) {
                    err!(9)
                }
                0
            }
            131 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    err!(9)
                };
                if file.node.is_none() {
                    err!(45)
                }
                let mode = b & !4;
                if !matches!(mode, 1 | 2 | 8) {
                    err!(22)
                }
                if mode == 8 {
                    file.lock.set(0);
                    0
                } else if file.lock.get() == mode {
                    0
                } else {
                    file.lock.set(0);
                    let wait = crate::threads::Wait::Lock(a, mode);
                    if let Some((v, err)) = self.poll_wait(&wait)? {
                        error = err;
                        v
                    } else if b & 4 != 0 {
                        err!(35)
                    } else {
                        self.block_io(wait);
                        0
                    }
                }
            }
            9 => {
                let old = self.string(a)?;
                let new = self.string(b)?;
                if let Err(e) = self
                    .pack
                    .hard_link(&self.process.path(&old), &self.process.path(&new))
                {
                    err!(e)
                }
                0
            }
            10 | 137 => {
                let name = self.string(a)?;
                if let Err(e) = self.pack.unlink(&self.process.path(&name), id == 137) {
                    err!(e)
                }
                0
            }
            136 => {
                let name = self.string(a)?;
                match self
                    .pack
                    .create(&self.process.path(&name), "d", b & !self.process.umask)
                {
                    Ok(n) => n.borrow_mut().owner = [uid, gid],
                    Err(e) => err!(e),
                }
                0
            }
            15 | 16 | 34 | 35 | 123 | 124 | 138 | 139 | 364 => {
                if matches!(id, 35 | 123 | 124 | 139) {
                    if self.files.open.get(&a).is_some_and(|f| f.pty.is_some()) {
                        self.bsd_return(0, false);
                        return Ok(());
                    }
                } else {
                    let name = self.string(a)?;
                    let path = self.process.path(&name);
                    if self.world.ptys.borrow().slave_exists(&path)
                        || matches!(path.as_str(), "/dev/ptmx" | "/dev/tty")
                    {
                        self.bsd_return(0, false);
                        return Ok(());
                    }
                }
                let node = if matches!(id, 35 | 123 | 124 | 139) {
                    let Some(file) = self.files.open.get(&a) else {
                        err!(9)
                    };
                    let Some(node) = &file.node else { err!(22) };
                    node.clone()
                } else {
                    let name = self.string(a)?;
                    let path = self.process.path(&name);
                    let node = if id == 364 && path != "/" {
                        self.pack
                            .leaf(&path)
                            .ok()
                            .and_then(|key| self.pack.node_at(key))
                    } else {
                        self.pack.node(&path)
                    };
                    let Some(node) = node else { err!(2) };
                    node
                };
                let mut n = node.borrow_mut();
                match id {
                    16 | 123 | 364 => {
                        if uid != 0
                            && (uid != n.owner[0]
                                || (b != u32::MAX && b != uid)
                                || (c != u32::MAX
                                    && c != self.process.gid
                                    && !self.process.groups.contains(&c)))
                        {
                            err!(1)
                        }
                        if b != u32::MAX {
                            n.owner[0] = b;
                        }
                        if c != u32::MAX {
                            n.owner[1] = c;
                        }
                    }
                    15 | 124 => n.meta[2] = (b & 4095).into(),
                    34 | 35 => n.flags = b,
                    _ => {
                        let clock = self
                            .world
                            .clock
                            .calendar()
                            .duration_since(std::time::UNIX_EPOCH)?;
                        let now = u64::from(clock.as_secs() as u32)
                            | (u64::from(clock.subsec_nanos()) << 32);
                        let mut times = n.times.unwrap_or_else(|| crate::pack::file_times(&n.meta));
                        if b != 0 {
                            let Ok(buf) = self.read(b, 16) else { err!(14) };
                            for (i, t) in times[..2].iter_mut().enumerate() {
                                let us = word(&buf, 8 * i + 4)?;
                                if us >= 1_000_000 {
                                    err!(22)
                                }
                                *t = u64::from(word(&buf, 8 * i)?) | ((u64::from(us) * 1000) << 32);
                            }
                        } else {
                            times[..2].fill(now);
                        }
                        times[2] = now;
                        n.meta[3] = (i64::from(times[1] as i32) * 1000
                            + (times[1] >> 32) as i64 / 1_000_000)
                            .into();
                        n.times = Some(times);
                    }
                }
                n.changes[3] += 1;
                0
            }
            60 => {
                let old = self.process.umask;
                self.process.umask = a & 511;
                old
            }
            23 | 126 | 127 | 181 | 182 | 183 => {
                if let Err(e) = self.process.set_ids(id, a, b) {
                    err!(e)
                }
                0
            }
            79 => {
                // getgroups(gidsetsize, grouplist)
                let count = self.process.groups.len() as u32;
                if a == 0 {
                    count
                } else if a < count {
                    err!(22)
                } else {
                    let groups = self.process.groups.clone();
                    for (i, g) in groups.into_iter().enumerate() {
                        if self.put(b + 4 * i as u32, &g.to_le_bytes()).is_err() {
                            err!(14)
                        }
                    }
                    count
                }
            }
            80 | 243 => {
                if uid != 0 {
                    err!(1)
                }
                let n = a.min(16);
                if a > 16 {
                    err!(22)
                }
                let mut groups = vec![];
                for i in 0..n {
                    groups.push(self.u32(b + 4 * i)?)
                }
                self.process.groups = groups;
                0
            }
            83 => {
                // setitimer(which, value, ovalue)
                if a > 2 { err!(22) }
                if b != 0 && self.read(b, 16).is_err() { err!(14) }
                if c != 0 && self.put(c, &[0; 16]).is_err() { err!(14) }
                0
            }
            86 => {
                // getitimer(which, value)
                if a > 2 { err!(22) }
                if b != 0 && self.put(b, &[0; 16]).is_err() { err!(14) }
                0
            }
            75 => {
                if let Err(e) = self.madvise(a, b, c) { err!(e); }
                0
            }
            159 => {
                let Ok(name) = self.string(a) else { err!(14) };
                if name.is_empty() { err!(2); }
                let path = self.process.path(&name);
                let busy = self.pack.on_data_volume(&self.process.cwd) || self.world.records.borrow().iter().any(|(pid, (p, _))| {
                    *pid != self.process.pid && !self.world.exits.borrow().contains_key(pid) && self.pack.on_data_volume(&p.cwd)
                });
                if let Err(e) = self.pack.unmount(&path, uid, b, busy) { err!(e); }
                0
            }
            347 => {
                let count = 1 + u32::from(self.pack.on_data_volume("/private/var") && self.pack.stat("/private/var").is_some());
                if a == 0 { count } else {
                    if (b as i32) < 0 { err!(22); }
                    let n = count.min(b / 2168);
                    for k in 0..n {
                        let Some(dst) = a.checked_add(k * 2168) else {err!(14)};
                        if self.put(dst, &volume(k == 1)).is_err() { err!(14); }
                    }
                    n
                }
            }
            345 | 346 => {
                let path = if id == 345 {
                    let name = match self.copy_path(a) { Ok(value) => value, Err(code) => err!(code) };
                    let Ok(path) = self.pack.resolve(&self.process.path(&name)) else { err!(62); };
                    if self.pack.stat(&path).is_none() { err!(2); }
                    path
                } else {
                    let Some(fd) = self.files.open.get(&a) else { err!(9); };
                    fd.node
                        .as_ref()
                        .and_then(|n| n.borrow().meta[0].as_str().map(str::to_owned))
                        .unwrap_or_else(|| fd.name.clone())
                };
                if self.put(b, &volume(self.pack.on_data_volume(&path))).is_err() { err!(14); }
                0
            }
            344 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    err!(9)
                };
                let Some(node) = &file.node else { err!(20); };
                let dir = node.borrow();
                if dir.meta[1] != "d" { err!(20); }
                let dir = dir.meta[0].as_str().unwrap_or(&file.name);
                let parent = dir.rsplit_once('/').map(|p| p.0).filter(|p| !p.is_empty()).unwrap_or("/");
                let mut listed = self.pack.list(dir);
                if dir == "/dev" {
                    for slave in self.world.ptys.borrow().active_slave_names() {
                        let full = format!("/dev/{slave}");
                        if !listed.iter().any(|(n, _)| n == &slave) {
                            listed.push((slave, serde_json::json!([full, "c", 0o620, 0, 0])));
                        }
                    }
                }
                let entries_count = listed.len();
                let entries = [(".".into(), serde_json::json!([dir, "d"])), ("..".into(), serde_json::json!([parent, "d"]))]
                    .into_iter().chain(listed);
                let start = file.pos.get();
                if std::env::var_os("ALUMINA_TRACE_DIR").is_some() && self.program.ends_with("launchctl") {
                    eprintln!("getdirentries pid={} dir={dir} start={start} cap={c}", self.process.pid);
                }
                let mut buffer = Vec::new();
                let mut count = 0;
                for (i, (name, meta)) in entries.enumerate().skip(start) {
                    let n = (22 + name.len()).next_multiple_of(8);
                    if buffer.len() + n > c as usize {
                        if count == 0 {
                            err!(22)
                        }
                        break;
                    }
                    let mut entry = vec![0; n];
                    let id = match name.as_str() {
                        "." => node.borrow().inode,
                        ".." => self.pack.file_id(parent).unwrap_or(2),
                        _ => {
                            let full = format!("{}/{}", dir.trim_end_matches('/'), name);
                            self.pack.file_id(&full).unwrap_or_else(|| inode(&full))
                        }
                    };
                    entry[..8].copy_from_slice(&id.to_le_bytes());
                    entry[8..16].copy_from_slice(&((i + 1) as u64).to_le_bytes());
                    entry[16..18].copy_from_slice(&(n as u16).to_le_bytes());
                    entry[18..20].copy_from_slice(&(name.len() as u16).to_le_bytes());
                    entry[20] = match meta[1].as_str() {
                        Some("c") => 2,
                        Some("d") => 4,
                        Some("l") => 10,
                        Some("f") => 8,
                        _ => 0,
                    };
                    entry[21..21 + name.len()].copy_from_slice(name.as_bytes());
                    buffer.extend(entry);
                    count += 1;
                }
                self.put(b, &buffer)?;
                if d != 0 {
                    self.put(d, &(start as u64).to_le_bytes())?
                }
                if std::env::var_os("ALUMINA_TRACE_DIR").is_some() && self.program.ends_with("launchctl") {
                    eprintln!("getdirentries pid={} dir={dir} start={start} -> count={count} bytes={} total_entries={}", self.process.pid, buffer.len(), entries_count);
                }
                file.pos.set(start + count);
                buffer.len() as u32
            }
            20 => self.process.pid,
            39 => self.process.parent,
            81 => self.process.group,
            82 => {
                // setpgid(pid, pgid)
                let target = if a == 0 { self.process.pid } else { a };
                let pgid = if b == 0 { target } else { b };
                if target == self.process.pid {
                    self.process.group = pgid;
                    if let Some((proc, _)) = self.world.records.borrow_mut().get_mut(&target) {
                        proc.group = pgid;
                    }
                    0
                } else {
                    let found = if let Some((proc, _)) = self.world.records.borrow_mut().get_mut(&target) {
                        proc.group = pgid;
                        true
                    } else {
                        false
                    };
                    if found { 0 } else { err!(3) }
                }
            }
            151 => {
                // getpgid(pid)
                if a == 0 || a == self.process.pid {
                    self.process.group
                } else {
                    let pg = self.world.records.borrow().get(&a).map(|(p, _)| p.group);
                    match pg {
                        Some(g) => g,
                        None => err!(3),
                    }
                }
            }
            310 => {
                if a != 0 && a != self.process.pid {
                    err!(3)
                }
                self.process.session
            }
            147 => match self.process.setsid() {
                Ok(k) => k,
                Err(e) => err!(e),
            },
            12 | 13 => {
                let path = if id == 13 {
                    let Some(f) = self.files.open.get(&a) else {
                        err!(9)
                    };
                    f.node
                        .as_ref()
                        .and_then(|n| n.borrow().meta[0].as_str().map(str::to_owned))
                        .unwrap_or_else(|| f.name.clone())
                } else {
                    let name = self.string(a)?;
                    self.process.path(&name)
                };
                let path = self.pack.resolve(&path)?;
                if path != "/" {
                    let Some(stat) = self.pack.stat(&path) else {
                        err!(2)
                    };
                    if stat[1] != "d" {
                        err!(20)
                    }
                }
                self.process.cwd = path;
                0
            }
            49 => {
                let login = format!("{}\0", self.process.login);
                if (b as usize) < login.len() {
                    err!(34)
                }
                self.put(a, login.as_bytes())?;
                0
            }
            50 => {
                if uid != 0 {
                    err!(1)
                }
                let name = self.string(a)?;
                if name.len() >= 255 {
                    err!(22)
                }
                self.process.login = name;
                0
            }
            36 => 0, // The guest filesystem has no delayed writes.
            46 => {
                if !(1..=31).contains(&a) || (b != 0 && matches!(a, 9 | 17)) {
                    err!(22)
                }
                let new = if b != 0 {
                    Some(self.read(b, 16)?)
                } else {
                    None
                };
                if c != 0 {
                    let mut out = [0; 12];
                    if let Some(prev) = self.process.actions.get(&a) {
                        out[..4].copy_from_slice(&prev[..4]);
                        out[4..].copy_from_slice(&prev[8..]);
                    }
                    self.put(c, &out)?
                }
                if let Some(data) = new {
                    self.process.actions.insert(a, data);
                }
                0
            }
            48 | 329 => {
                let old = self.threads.sigmask;
                let bits = if b == 0 { 0 } else { self.u32(b)? };
                let new = if b == 0 {
                    old
                } else {
                    (match a {
                        1 => old | bits,
                        2 => old & !bits,
                        3 => bits,
                        _ => err!(22),
                    }) & !0x10100
                };
                if c != 0 {
                    self.put(c, &old.to_le_bytes())?
                }
                self.threads.sigmask = new;
                0
            }
            169 | 170 if b == 7 && (id == 169 || self.pack.ios6()) => {
                let target_pid = if a == 0 { self.process.pid } else { a };
                let audited = id == 170;
                if audited && e == 0 { err!(22); }
                if target_pid == crate::location_sim::HOST_LOCATION_SIM_PID
                    && self.program.ends_with("/locationd")
                {
                    if audited {
                        let Ok(token) = self.read(e, 32) else { err!(14); };
                        if token[20..24] != crate::location_sim::HOST_LOCATION_SIM_PID.to_le_bytes()
                            || token[28..32] != crate::location_sim::HOST_LOCATION_SIM_VERSION.to_le_bytes()
                        {
                            err!(3);
                        }
                    }
                    let bytes = crate::location_sim::host_sim_entitlement_blob();
                    if (d as usize) < bytes.len() {
                        if self.pack.ios6() && d >= 8 {
                            let mut header = [0u8; 8];
                            header[4..].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
                            if self.put(c, &header).is_err() { err!(14); }
                        }
                        err!(34);
                    }
                    if self.put(c, &bytes).is_err() { err!(14); }
                    0
                } else {
                let subject = if target_pid == self.process.pid { self.process.clone() } else {
                    if !self.pack.ios6() && uid != 0 { err!(1); }
                    if self.world.exits.borrow().contains_key(&target_pid) { err!(3); }
                    let target = self.world.records.borrow().get(&target_pid).map(|(p, _)| p.clone());
                    let Some(target) = target else { err!(3); };
                    target
                };
                if audited {
                    let Ok(token) = self.read(e, 32) else { err!(14); };
                    if token[20..24] != subject.pid.to_le_bytes() || token[28..32] != subject.image_version.to_le_bytes() { err!(3); }
                }
                if self.pack.ios6() && subject.firmware_entitlements.is_none() { err!(22); }
                let bytes = subject.entitlement_blob.as_deref().unwrap_or(&[0; 8]);
                if (d as usize) < bytes.len() {
                    if self.pack.ios6() && d >= 8 {
                        let mut header = [0u8; 8];
                        header[4..].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
                        if self.put(c, &header).is_err() { err!(14); }
                    }
                    err!(34);
                }
                if self.put(c, bytes).is_err() { err!(14); }
                0
                }
            }
            433 | 434 | 436 => {
                if id == 436 && !matches!(b, 1 | 2) { err!(22) }
                let records = self.world.records.borrow();
                let target = if a == self.process.pid {Some(&self.process)} else {records.get(&a).map(|(target,_)|target)};
                let result = target.filter(|target| a != 0 && !self.world.exits.borrow().contains_key(&a)
                    && (uid == 0 || target.pid == self.process.pid ||
                        [target.uid,target.real_uid,target.saved_uid].iter().all(|id| *id == uid)
                        && target.groups.iter().chain([&target.gid]).all(|g| self.process.groups.contains(g) || *g == self.process.gid)))
                    .ok_or(1u32).and_then(|target| {
                        if id == 436 { return Ok(0); }
                        let old = target.suspend_count.get();
                        let new = if id == 433 {old.checked_add(1)} else {old.checked_sub(1)}.ok_or(22u32)?;
                        target.suspend_count.set(new);
                        Ok(0)
                    });
                drop(records);
                if id == 436 && result.is_ok() {
                    if a == self.process.pid {
                        self.files.shutdown_sockets(b);
                    } else {
                        let result = Rc::new(std::cell::Cell::new(None));
                        self.world.task_queries.borrow_mut().push(crate::task_info::TaskQuery::ShutdownSockets {
                            target: a, level: b, result: result.clone(),
                        });
                        self.block_io(crate::threads::Wait::TaskResult(result));
                    }
                }
                match result {Ok(value) => value, Err(code) => err!(code)}
            }
            96 | 100 => {
                if b>i32::MAX as u32 || a>4 || id==100 && a==4 {err!(22);}
                if a==3 {
                    if b!=0 {err!(22);}
                    let thread=self.threads.tid;
                    if id==100 {u32::from(self.threads.background.contains(&thread))}
                    else {
                        let background=c&0x1000!=0;
                        if background {self.threads.background.insert(thread);} else {self.threads.background.remove(&thread);}
                        self.process.io_policy.insert(thread,if background {3} else {0});
                        0
                    }
                } else {
                    let key=|process:&crate::process::Process| match a {1=>process.group, 2=>process.uid, _=>process.pid};
                    let who=if b==0 {key(&self.process)} else {b};
                    let records=self.world.records.borrow();
                    let exits=self.world.exits.borrow();
                    let mut lowest=None;
                    let mut failure=0;
                    for target in std::iter::once(&self.process).chain(records.values().map(|(process,_)|process).filter(|process|process.pid!=self.process.pid)) {
                        if key(target)!=who || exits.contains_key(&target.pid) {continue;}
                        let old=target.nice.get();
                        lowest=Some(lowest.map_or(old,|v:i32|v.min(old)));
                        if id==96 {
                            let value=(c as i32).clamp(-20,20);
                            if uid!=0 && self.process.real_uid!=0 && uid!=target.uid && self.process.real_uid!=target.uid {failure=1;}
                            else if a==4 {target.background.set(c==0x1000);}
                            else if uid!=0 && value<old {failure=13;}
                            else {target.nice.set(value);}
                        }
                    }
                    drop(exits);drop(records);
                    let Some(lowest)=lowest else {err!(3);};
                    if failure!=0 {err!(failure);}
                    if id==100 {lowest as u32} else {0}
                }
            }
            323 => { // process_policy, process-wide application type
                if !matches!(a, 1 | 2) { err!(22); }
                if f != self.process.pid {
                    let target = self.world.records.borrow().get(&f).map(|(process, _)| process.uid);
                    let Some(owner) = target else { err!(3); };
                    if uid != 0 && self.process.real_uid != 0 && uid != owner && self.process.real_uid != owner { err!(1); }
                }
                // Embedded XNU rejects the reserved application-type subpolicies.
                if c == 6 && d <= 4 { err!(45); }
                err!(22)
            }
            322 => {
                let scope = self.u32(b)?;
                if scope > 1 || self.u32(b + 4)? != 0 {
                    err!(22)
                }
                let key = if scope == 0 { 0 } else { self.threads.tid };
                match a {
                    1 => {
                        let policy = self.process.io_policy.get(&key).copied().unwrap_or_else(||if self.process.background.get(){3}else{0});
                        self.put(b + 8, &policy.to_le_bytes())?
                    }
                    2 => {
                        let policy = self.u32(b + 8)?;
                        if policy > 3 {
                            err!(22)
                        }
                        self.process.io_policy.insert(key, policy);
                    }
                    _ => err!(22),
                }
                0
            }
            42 | 135 => {
                let duplex = id == 135;
                if duplex {
                    if a != 1 {
                        err!(47)
                    }
                    if !(1..=2).contains(&b) || c != 0 {
                        err!(43)
                    }
                    self.read(d, 8)?;
                }
                let (rd, wr) = match self.files.pair(duplex) {
                    Ok(fds) => fds,
                    Err(e) => err!(e),
                };
                if duplex {
                    if let Err(e) = self.put(d, &[rd.to_le_bytes(), wr.to_le_bytes()].concat()) {
                        self.files.close(rd);
                        self.files.close(wr);
                        return Err(e);
                    }
                    0
                } else {
                    set(&mut self.vm.cpu, 1, wr);
                    rd
                }
            }
            30 | 404 | 104 | 106 | 98 | 409 | 105 | 118 | 31 | 32 | 27 | 401 | 28 | 402 | 133
            | 413 | 29 | 403 | 134 => {
                let params = [a, b, c, d, e, f];
                if let Some((v, err)) = self.socket_call(id, params)? {
                    error = err;
                    v
                } else {
                    self.block_io(crate::threads::Wait::Socket(id, params));
                    0
                }
            }
            97 => {
                let valid = match a {
                    1 | 2 | 30 => matches!(b, 1 | 2),
                    17 => b == 3,
                    29 => b == 3 && c == 2,
                    32 => (b == 3 && matches!(c, 0 | 1)) || (b == 2 && c == 2),
                    _ => err!(47),
                };
                if a == 32 && std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                    eprintln!("kernel event socket {} type={b} protocol={c}", self.program);
                }
                if !valid {
                    err!(43)
                }
                if a == 29 && uid != 0 {
                    err!(1)
                }
                #[cfg(target_os="macos")]
                if a==17 {let (user,kernel)=crate::files::Endpoint::pair(true);let route=OpenFile{socket_family:a,socket_type:b,route_kernel:Some(kernel),endpoint:std::cell::OnceCell::from(user),..OpenFile::new("socket",2)};let result=self.files.insert(Rc::new(route),0);match result{Ok(fd)=>self.bsd_return(fd,false),Err(e)=>self.bsd_return(e,true)};return Ok(());}
                if a == 32 && b == 3 {
                    let (reader, sender) = crate::files::Endpoint::pair(false);
                    let file = Rc::new(OpenFile {
                        socket_family: a, socket_type: b, event_kernel: Some(sender),
                        endpoint: std::cell::OnceCell::from(reader), ..OpenFile::new("socket", 2)
                    });
                    let fd = match self.files.insert(file.clone(), 0) { Ok(fd) => fd, Err(e) => err!(e) };
                    let mut subscribers = self.world.event_sockets.borrow_mut();
                    subscribers.retain(|weak| weak.strong_count() != 0);
                    subscribers.push(Rc::downgrade(&file));
                    drop(subscribers);
                    self.bsd_return(fd, false);
                    return Ok(());
                }
                match self.files.insert(
                    Rc::new(OpenFile {
                        socket_family: a,
                        socket_type: b,
                        ..OpenFile::new("socket", 2)
                    }),
                    0,
                ) {
                    Ok(fd) => fd,
                    Err(e) => err!(e),
                }
            }
            26 => match a {
                0 => { self.process.traced = true; 0 } // PT_TRACE_ME
                31 if self.process.traced => { self.exit_code = Some(45); 0 }
                31 => { self.process.deny_attach = true; 0 }
                _ => {
                    let target = if b == self.process.pid { Some(self.process.clone()) }
                        else { self.world.records.borrow().get(&b).map(|(p, _)| p.clone()) };
                    let Some(target) = target else {err!(3)};
                    if matches!(a, 10 | 14) && target.deny_attach {
                        self.world.signals.borrow_mut().entry(self.process.pid).or_default().push((0, 11));
                        err!(1);
                    }
                    if !matches!(a, 10 | 14) && (!target.traced || target.parent != self.process.pid) { err!(1); }
                    eprintln!("{}: unsupported ptrace request {a}",self.program);
                    err!(45);
                }
            },
            268 | 270 => {
                let name = match self.copy_path(a) { Ok(n) => n, Err(e) => err!(e) };
                if name.len() >= 31 {err!(63);}
                let existing = self.world.semaphores.borrow().get(&name).cloned();
                let create = b & 0x200 != 0;
                let sem = if let Some(sem) = existing {
                    if id == 268 && create && b & 0x800 != 0 {err!(17);}
                    let requested = if id == 270 {2} else {match b & 3 {0 => 4, 1 => 2, 2 => 6, _ => err!(22)}};
                    let shift = if uid == sem.uid {6} else if gid == sem.gid || self.process.groups.contains(&sem.gid) {3} else {0};
                    if uid != 0 && (sem.mode >> shift) & requested != requested && !(id == 270 && uid == sem.uid) {err!(13);}
                    sem
                } else {
                    if id == 270 || !create {err!(2);}
                    if d > 32767 {err!(22);}
                    Rc::new(crate::files::NamedSemaphore { count: d.into(), uid, gid, mode: c & !self.process.umask & 0o777 })
                };
                if id == 270 {self.world.semaphores.borrow_mut().remove(&name); 0} else {
                    let file = OpenFile { semaphore: Some(sem.clone()), ..OpenFile::new("semaphore", b) };
                    let fd = match self.files.insert(Rc::new(file),0) { Ok(fd) => fd, Err(e) => err!(e) };
                    self.files.cloexec.insert(fd);
                    self.world.semaphores.borrow_mut().insert(name,sem);
                    fd
                }
            }
            269 | 271..=273 | 420 => {
                let Some(file) = self.files.open.get(&a) else {err!(9);};
                let Some(sem) = file.semaphore.clone() else {err!(9);};
                match id {
                    269 => {self.files.close(a);}
                    273 if sem.count.get() == 32767 => err!(84),
                    273 => { sem.count.set(sem.count.get() + 1); crate::threads::bump_wake_epoch(); }
                    _ if sem.take() => {},
                    272 => err!(35),
                    _ => self.block_io(crate::threads::Wait::NamedSemaphore(sem)),
                }
                0
            }
            285 => {
                const KAUTH_UID_NONE: u32 = u32::MAX - 100;
                if self.process.uid != 0 { err!(1); }
                self.threads.identity = match (identity, a) {
                    (Some(_), KAUTH_UID_NONE) => None,
                    (None, id) if id != KAUTH_UID_NONE => Some((a, b)),
                    _ => err!(1),
                };
                0
            }
            286 => {
                let Some((user, group)) = identity else { err!(3); };
                if self.put(a, &user.to_le_bytes()).is_err() || self.put(b, &group.to_le_bytes()).is_err() { err!(14); }
                0
            }
            24 => identity.map_or(self.process.real_uid, |pair| pair.0),
            25 => uid,
            43 => gid,
            47 => identity.map_or(self.process.real_gid, |pair| pair.1),
            327 => {
                u32::from(uid != self.process.real_uid || self.process.gid != self.process.real_gid)
            }
            372 => {
                set(&mut self.vm.cpu, 1, 0);
                self.threads.tid
            }
            41 | 90 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    err!(9)
                };
                if file.guarded(2) || id == 90 && a != b && self.files.open.get(&b).is_some_and(|f| f.guarded(1)) {err!(1);}
                if id == 90 {
                    if b >= 65536 {
                        err!(9)
                    }
                    if a != b {
                        self.close_descriptor(b);
                        self.files.open.insert(b, file);
                    }
                    b
                } else {
                    match self.files.insert(file, 0) {
                        Ok(fd) => fd,
                        Err(e) => err!(e),
                    }
                }
            }
            92 | 406 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    err!(9)
                };
                match b {
                    0 | 67 => {
                        if file.guarded(2) {err!(1);}
                        if c >= 65536 {
                            err!(22)
                        }
                        let fd = match self.files.insert(file, c) {
                            Ok(fd) => fd,
                            Err(e) => err!(e),
                        };
                        if b == 67 {
                            self.files.cloexec.insert(fd);
                        }
                        fd
                    }
                    1 => self.files.cloexec.contains(&a) as u32,
                    2 => {
                        if c & 1 == 0 && file.guard.is_some() {err!(1);}
                        if c & 1 != 0 {
                            self.files.cloexec.insert(a);
                        } else {
                            self.files.cloexec.remove(&a);
                        }
                        0
                    }
                    3 => file.flags.get(),
                    4 => {
                        file.flags.set((file.flags.get() & 3) | (c & !3));
                        0
                    }
                    7..=9 => {
                        if let Err(e) = self.record_lock(a, b, c) {
                            err!(e)
                        }
                        0
                    }
                    48 | 51 if file.node.is_some() => 0,
                    63 | 64 => {
                        let Some(node) = &file.node else { err!(22) };
                        if b == 63 {
                            node.borrow().protection_class
                        } else {
                            if !(1..=6).contains(&c) {
                                err!(22)
                            }
                            node.borrow_mut().protection_class = c;
                            0
                        }
                    }
                    61 => {
                        let Some(node) = file.node.as_ref() else {
                            err!(9)
                        };
                        let n = node.borrow().meta[4].as_u64().unwrap_or(0) as usize;
                        let offset = self.u32(c + 8)?;
                        let size = self.u32(c + 12)?;
                        let start = u64::from(self.u32(c)?) | (u64::from(self.u32(c + 4)?) << 32);
                        let data = self.pack.read_node(node, 0, n)?;
                        if let Err(e) = crate::signature::verify(&data, start, offset, size) {
                            err!(e)
                        }
                        0
                    }
                    50 if file.name.starts_with('/') => {
                        let path = file
                            .node
                            .as_ref()
                            .and_then(|n| n.borrow().meta[0].as_str().map(str::to_owned))
                            .unwrap_or_else(|| file.name.clone());
                        self.put(c, &[path.as_bytes(), &[0]].concat())?;
                        0
                    }
                    _ => err!(22),
                }
            }
            111 | 410 => {
                self.threads
                    .suspend_masks
                    .insert(self.threads.tid, self.threads.sigmask);
                self.threads.sigmask = a & !0x10100;
                self.block_io(crate::threads::Wait::Signal);
                0
            }
            37 | 328 => {
                if b > 31 {
                    err!(22)
                }
                let (pid, tid) = if id == 328 {
                    let Some(tid) = self.thread_for_port(a) else {
                        err!(3)
                    };
                    (self.process.pid, tid)
                } else {
                    let pid = if a == 0 { self.process.pid } else { a };
                    if pid != self.process.pid
                        && !self.world.parents.borrow().contains_key(&pid)
                        && pid != 1
                    {
                        err!(3)
                    }
                    (pid, 0)
                };
                if b != 0 {
                    if b == 6 && std::env::var_os("ARMV7_TRACE_ABORT").is_some() {
                        eprintln!("guest SIGABRT sender={} target={pid} thread={tid}", self.program);
                        self.trace_stack();
                    }
                    self.post_signal(pid, tid, b);
                }
                0
            }
            52 => {
                let mask = self
                    .world
                    .signals
                    .borrow()
                    .get(&self.process.pid)
                    .map_or(0, |q| q.iter().fold(0u32, |v, (_, n)| v | (1 << (n - 1))));
                if a != 0 {
                    self.put(a, &mask.to_le_bytes())?
                }
                0
            }
            184 => {
                self.return_signal(a)?;
                return Ok(());
            }
            331 => {
                let tid = self.threads.tid;
                let previous = self.threads.signal_disabled.contains(&tid);
                if a != 0 {
                    self.threads.signal_disabled.insert(tid);
                } else {
                    self.threads.signal_disabled.remove(&tid);
                }
                previous as u32
            }
            332 => {
                let Some(tid) = self.thread_for_port(a) else {
                    err!(3)
                };
                self.cancel_thread(tid);
                0
            }
            333 => {
                let tid = self.threads.tid;
                match a {
                    1 => {
                        self.threads.cancel_disabled.remove(&tid);
                    }
                    2 => {
                        self.threads.cancel_disabled.insert(tid);
                    }
                    0 if !self.threads.cancel_disabled.contains(&tid)
                        && self.threads.pending_cancel.remove(&tid) => {}
                    _ => err!(22),
                }
                0
            }
            367 => {
                if self.thread_registration.is_none() {
                    err!(22)
                }
                self.threads
                    .work
                    .get_or_insert_with(|| crate::threads::WorkQueue {
                        limits: [2; 4],
                        jobs: vec![],
                    });
                0
            }
            368 => {
                if a == 0x10 {
                    if !self.pack.ios6() || self.thread_registration.is_none() {err!(22);}
                    self.bsd_return(0, false);
                    return Ok(());
                }
                let Some(q) = self.threads.work.as_mut() else {
                    err!(22)
                };
                match a {
                    1 => {
                        if d & !0x10003 != 0 {
                            err!(22)
                        }
                        q.jobs.push(crate::threads::WorkRequest { item: Some(b), priority: d, count: 1 });
                        self.dispatch_work()?;
                    }
                    0x20 if self.pack.ios6() => {
                        if c as i32 <= 0 || d & !0x10003 != 0 {err!(22);}
                        q.jobs.push(crate::threads::WorkRequest { item: None, priority: d, count: c });
                        self.dispatch_work()?;
                    }
                    4 => {
                        if !self.threads.workers.contains_key(&self.threads.tid) {
                            err!(22)
                        }
                        // WQOPS_THREAD_RETURN is only ever issued from the
                        // _pthread_wqthread loop head, between items. A return
                        // address inside a libdispatch drain means the thread
                        // is being parked mid-drain, which would leave the
                        // serial queue's "on target" bit set forever.
                        if self.program.ends_with("/locationd") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
                            let lr = reg(&self.vm.cpu, 14) & !1;
                            let inside_drain = (0x392a581c..=0x392a594a).contains(&lr) || (0x392a5d98..=0x392a5e12).contains(&lr);
                            eprintln!(
                                "loc-park guest_ms={} tid={} lr={lr:#x} inside_drain={inside_drain} ready={} blocked={}",
                                self.world.clock.elapsed().as_millis(),
                                self.threads.tid,
                                self.thread_ready_count(),
                                self.thread_blocked_count(),
                            );
                        }
                        self.block_io(crate::threads::Wait::WorkIdle(
                            self.world.clock.now() + std::time::Duration::from_secs(5),
                        ));
                    }
                    8 => {
                        if d > 4 {
                            err!(22)
                        }
                        if d == 4 {
                            q.limits.fill(c)
                        } else {
                            q.limits[d as usize] = c
                        }
                        self.dispatch_work()?
                    }
                    _ => err!(45),
                }
                0
            }
            361 => {
                if a != 0 && b != 0 {
                    self.vm
                        .cpu
                        .mem
                        .unmap_memory_len(a.into(), (b as u64).next_multiple_of(4096));
                }
                if d != 0 {
                    if !self.rights.is_semaphore(d) {
                        err!(22)
                    }
                    self.rights.signal_semaphore(d);
                }
                self.threads.workers.remove(&self.threads.tid);
                self.threads.terminating = true;
                self.threads.yield_now = true;
                0
            }
            360 => self.create_thread(a, b, c, d, e)?,
            362 => match self.files.insert(Rc::new(OpenFile::new("kqueue", 2)), 0) {
                Ok(fd) => fd,
                Err(e) => err!(e),
            },
            369 => {
                let (v, err) = self.kevent_records(a,b,c,d,e,g,true)?;
                error = err;
                v
            }
            363 => {
                let (v, err) = self.kevent(a, b, c, d, e, f)?;
                error = err;
                v
            }
            93 | 407 => {
                let wait = crate::threads::Wait::Select {
                    n: a,
                    sets: [b, c, d],
                    deadline: self.deadline(e, true)?,
                };
                if let Some((v, err)) = self.poll_wait(&wait)? {
                    error = err;
                    v
                } else {
                    self.block_io(wait);
                    0
                }
            }
            230 | 417 => {
                let timeout_ms = c as i32;
                let deadline = if timeout_ms < 0 {
                    None
                } else {
                    Some(self.world.clock.now() + std::time::Duration::from_millis(timeout_ms as u64))
                };
                let wait = crate::threads::Wait::Poll {
                    fds: a,
                    nfds: b,
                    deadline,
                };
                if let Some((v, err)) = self.poll_wait(&wait)? {
                    error = err;
                    v
                } else {
                    self.block_io(wait);
                    0
                }
            }
            120 | 411 => {
                // readv / readv_nocancel
                let Some(file) = self.files.open.get(&a).cloned() else { err!(9) };
                if file.flags.get() & 3 == 1 { err!(9) }
                if file.defunct.get() { err!(57) }
                if !(1..=1024).contains(&c) { err!(22) }
                let Ok(table) = self.read(b, c as usize * 8) else { err!(14) };
                let mut iovs = Vec::with_capacity(c as usize);
                let mut total = 0usize;
                for entry in table.chunks_exact(8) {
                    let base = u32::from_le_bytes(entry[..4].try_into().unwrap());
                    let len = u32::from_le_bytes(entry[4..].try_into().unwrap()) as usize;
                    if total.saturating_add(len) > i32::MAX as usize { err!(22) }
                    total += len;
                    iovs.push((base, len));
                }
                if total == 0 {
                    0
                } else {
                    let data = if let Some(pty) = &file.pty {
                        if let Some(bytes) = pty.read(total) {
                            bytes
                        } else if file.flags.get() & 4 != 0 {
                            err!(35)
                        } else {
                            // Fall back to blocking on first non-empty iov via Read
                            let (first_base, first_len) = iovs.iter().copied().find(|&(_, l)| l > 0).unwrap();
                            self.block_io(crate::threads::Wait::Read(a, first_base, first_len as u32));
                            return Ok(());
                        }
                    } else if let Some(ep) = file.endpoint.get() {
                        if !ep.readable { err!(9) }
                        if ep.available() == 0 && !ep.closed() {
                            if file.flags.get() & 4 != 0 { err!(35) }
                            let (first_base, first_len) = iovs.iter().copied().find(|&(_, l)| l > 0).unwrap();
                            self.block_io(crate::threads::Wait::Read(a, first_base, first_len as u32));
                            return Ok(());
                        }
                        let bytes = ep.peek(total);
                        ep.consume(bytes.len());
                        bytes
                    } else if let Some(node) = &file.node {
                        if node.borrow().meta[1] == "d" { err!(21) }
                        let pos = file.pos.get();
                        let bytes = self.pack.read_node(node, pos, total)?;
                        file.pos.set(pos + bytes.len());
                        bytes
                    } else {
                        err!(9)
                    };
                    let mut rest = data.as_slice();
                    for (base, len) in iovs {
                        let take = rest.len().min(len);
                        if take > 0 {
                            if self.put(base, &rest[..take]).is_err() { err!(14) }
                            rest = &rest[take..];
                        }
                    }
                    data.len() as u32
                }
            }
            334 | 423 => {
                if !self.rights.is_semaphore(a) || b != 0 && !self.rights.is_semaphore(b) {
                    err!(22)
                }
                if c != 0 && (f >> 31 != 0 || g >= 1_000_000_000) {
                    err!(22)
                }
                let duration = std::time::Duration::new(((f as u64) << 32) | e as u64, g);
                let base = if d != 0 {
                    self.world.clock.now()
                } else {
                    self.world.clock.origin
                };
                let deadline = if c == 0 {
                    None
                } else {
                    base.checked_add(duration)
                };
                if b != 0 {
                    self.rights.signal_semaphore(b);
                }
                let wait = crate::threads::Wait::Semaphore(a, deadline);
                if let Some((v, err)) = self.poll_wait(&wait)? {
                    error = err;
                    v
                } else {
                    self.block_io(wait);
                    0
                }
            }
            122 => {
                if uid != 0 { err!(1); }
                if b != 0 && self.read(b, 8).is_err() { err!(14); }
                if a != 0 {
                    let Ok(tv) = self.read(a, 8) else { err!(14); };
                    let seconds = word(&tv, 0)? as i32;
                    let micros = word(&tv, 4)?;
                    if seconds < 0 || micros >= 1_000_000 { err!(22); }
                    let timestamp = std::time::UNIX_EPOCH + std::time::Duration::new(seconds as u64, micros * 1000);
                    self.world.clock.set_calendar(timestamp);
                    for (port, kind) in self.world.calendar_notifications.take() {
                        self.rights.enqueue_kernel(port, vec![18 << 8, 24, 0, port, 0, 950 + kind]);
                    }
                }
                0
            }
            440 if self.pack.ios6() => match self.memory_status(uid, a, b, c, d, e) { Ok(value) => value, Err(code) => err!(code) },
            117 => {
                let usage = match a as i32 {
                    0 => self.resource_usage(),
                    -1 => self.usage.children,
                    _ => err!(22),
                };
                if self.put(b, &usage.bytes()).is_err() { err!(14); }
                0
            }
            116 => {
                let t = self
                    .world
                    .clock
                    .calendar()
                    .duration_since(std::time::UNIX_EPOCH)?;
                if b != 0 {
                    self.put(b, &[0; 8])?
                }
                set(&mut self.vm.cpu, 1, t.subsec_micros());
                t.as_secs() as u32
            }
            153 | 414 | 154 | 415 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    err!(9)
                };
                let Some(node) = file.node.as_ref() else {
                    err!(29)
                };
                let offset = ((u64::from(e) << 32) | u64::from(d)) as i64;
                if offset < 0 {
                    err!(22)
                }
                if matches!(id, 153 | 414) {
                    let bytes = self.pack.read_node(node, offset as usize, c as usize)?;
                    if self.program.ends_with("/CommCenter")
                        && file.name.ends_with("/Trek-personalized.zip")
                        && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                    {
                        eprintln!(
                            "bb-file pread fd={a} offset={offset} requested={c} bytes={} prefix={:02x?}",
                            bytes.len(),
                            &bytes[..bytes.len().min(16)],
                        );
                    }
                    self.put(b, &bytes)?;
                    bytes.len() as u32
                } else {
                    if file.flags.get() & 3 == 0 {
                        err!(9)
                    }
                    if c > i32::MAX as u32 { err!(22); }
                    let Ok(bytes) = self.read(b, c.min(256 << 20) as usize) else { err!(14); };
                    self.pack.write_node(node, offset as usize, &bytes)?;
                    bytes.len() as u32
                }
            }
            199 => {
                let Some(file) = self.files.open.get(&a) else {
                    err!(9)
                };
                if file.node.is_none() {
                    err!(29)
                }
                let offset = ((u64::from(c) << 32) | u64::from(b)) as i64;
                let base = match d {
                    0 => 0,
                    1 => file.pos.get() as u64,
                    2 => file.node.as_ref().unwrap().borrow().meta[4]
                        .as_u64()
                        .unwrap_or(0),
                    _ => err!(22),
                };
                let Some(pos) = base
                    .checked_add_signed(offset)
                    .filter(|p| *p <= i64::MAX as u64)
                else {
                    err!(22)
                };
                file.pos.set(pos as usize);
                set(&mut self.vm.cpu, 1, (pos >> 32) as u32);
                if self.program.ends_with("/CommCenter")
                    && file.name.ends_with("/Trek-personalized.zip")
                    && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                {
                    eprintln!("bb-file seek fd={a} base={d} offset={offset} pos={pos}");
                }
                pos as u32
            }
            266 | 267 => {
                let key = self.string(a)?;
                let name = key.strip_prefix('/').unwrap_or(&key);
                if name.is_empty() || name.contains('/') {
                    err!(22)
                }
                if id == 267 {
                    if self.world.shms.borrow_mut().remove(name).is_none() {
                        err!(2)
                    }
                    0
                } else {
                    let old = self.world.shms.borrow().get(name).cloned();
                    let data = match old {
                        Some(_) if b & 0xa00 == 0xa00 => err!(17),
                        Some(data) => data,
                        None if b & 0x200 != 0 => {
                            let data =
                                crate::shared::Shm::new(c & !self.process.umask & 0o777, vec![]);
                            self.world
                                .shms
                                .borrow_mut()
                                .insert(name.to_string(), data.clone());
                            data
                        }
                        None => err!(2),
                    };
                    let fd = match self.files.insert(
                        Rc::new(OpenFile {
                            shm: Some(data),
                            ..OpenFile::new(&key, b)
                        }),
                        0,
                    ) {
                        Ok(fd) => fd,
                        Err(e) => err!(e),
                    };
                    self.files.cloexec.insert(fd);
                    fd
                }
            }
            200 | 201 => {
                if c != 0 || b > 0x10000000 {
                    err!(22)
                }
                let node;
                let mut backing = None;
                if id == 201 {
                    let Some(f) = self.files.open.get(&a) else {
                        err!(9)
                    };
                    if f.flags.get() & 3 == 0 {
                        err!(22)
                    }
                    node = f.node.clone();
                    backing = f.shm.clone();
                } else {
                    let path = self.string(a)?;
                    node = self.pack.node(&self.process.path(&path));
                }
                if let Some(shm) = backing {
                    let mut v = shm.data.borrow_mut();
                    if !v.is_empty() {
                        err!(22)
                    }
                    v.resize((b as usize).next_multiple_of(4096), 0);
                    shm.len.set(b);
                } else {
                    let Some(node) = node else {
                        err!(if id == 200 { 2 } else { 22 })
                    };
                    if node.borrow().meta[1] != "f" {
                        err!(21)
                    }
                    self.pack.truncate_node(&node, b as usize)?;
                }
                0
            }
            194 | 195 => {
                let key = a & 4095;
                let max = match key {
                    0 | 1 => i64::MAX as u64,
                    2 | 5 => 0x20000000,
                    3 => 0x800000,
                    4 => 0,
                    6 => 65536,
                    7 => 512,
                    8 => 1024,
                    _ => err!(22),
                };
                let old = self.process.limits.get(&key).copied().unwrap_or((max, max));
                if id == 195 {
                    let buf = self.read(b, 16)?;
                    let cur = u64::from_le_bytes(buf[..8].try_into()?);
                    let hard = u64::from_le_bytes(buf[8..].try_into()?);
                    if cur > hard {
                        err!(22)
                    }
                    if uid != 0 && hard > old.1 {
                        err!(1)
                    }
                    self.process.limits.insert(key, (cur, hard));
                } else {
                    self.put(b, &[old.0.to_le_bytes(), old.1.to_le_bytes()].concat())?
                }
                0
            }
            294 => {
                let file = self.pack.file(self.pack.device.dyld_cache())?;
                ensure!(file.starts_with(b"dyld_v1"), "invalid shared cache");
                let start = word(&file, 16)? as usize;
                let count = word(&file, 20)? as usize;
                ensure!(
                    count > 0 && start + 32 * count <= file.len(),
                    "invalid shared-cache map table"
                );
                let mut cache_regions = Vec::new();
                let mut image_map = Vec::new();
                if let Some(cache) = self.staged_cache.take() {
                    let mem = &mut self.vm.cpu.mem;
                    let mut merged = mem.mapping.clone();
                    for (lo, hi, region) in cache.iter() {
                        ensure!(
                            merged.insert(lo..=hi, region.clone()).is_ok(),
                            "dyld shared cache overlaps process memory"
                        );
                    }
                    mem.restore_virtual_mapping(merged);
                    self.vm.jit.clear_fast_lookup();
                    self.cache_mapped = true;
                }
                let mut executable = Vec::new();
                let mut base = None;
                if !self.cache_mapped {
                    self.vm.cpu.mem.set_capacity(131072);
                }
                for i in 0..count {
                    let s = &file[start + i * 32..];
                    let u = |o| u64::from_le_bytes(s[o..o + 8].try_into().unwrap());
                    let addr = u(0);
                    let size = u(8);
                    let off = usize::try_from(u(16))?;
                    let prot = word(s, 28)?;
                    let addr = u32::try_from(addr)?;
                    if prot & 6 == 4 {
                        executable.push((addr, size, off));
                        self.vm.share_text(
                            u64::from(addr)..u64::from(addr) + size,
                            &self.world.lifts,
                        );
                    }
                    base.get_or_insert(addr);
                    image_map.push((addr, u32::try_from(size)?, u32::try_from(off)?));
                    cache_regions.push((u64::from(addr), u64::from(addr) + size));
                    self.regions.record(addr.into(), size, off as u64, word(s, 24)?, 1, false);
                    if !self.cache_mapped {
                        map(&mut self.vm.cpu, addr, size, prot)?;
                        let end = off
                            .checked_add(usize::try_from(size)?)
                            .context("shared cache overflow")?;
                        let data = file.get(off..end).context("bad shared cache extent")?;
                        self.vm
                            .cpu
                            .mem
                            .write_bytes_large(addr.into(), data, perm::NONE)
                            .map_err(|e| anyhow::anyhow!("shared cache map: {e:?}"))?;
                    }
                }
                if !self.cache_mapped && self.world.shared_cache.borrow().is_none() {
                    #[cfg(target_os="macos")]
                    if self.pack.build == "10B329" { crate::launch_cache::install(self, &file)?; }
                    let mem = &mut self.vm.cpu.mem;
                    let current = mem.take_virtual_mapping();
                    let mut cache = icicle_vm::cpu::mem::VirtualMemoryMap::default();
                    for (lo, hi, region) in current.iter() {
                        if cache_regions
                            .iter()
                            .any(|(start, end)| *start <= lo && hi < *end)
                        {
                            cache.insert(lo..=hi, region.clone()).unwrap();
                        }
                    }
                    mem.restore_virtual_mapping(cache);
                    let image = mem.snapshot();
                    mem.restore_virtual_mapping(current);
                    self.vm.jit.clear_fast_lookup();
                    *self.world.shared_cache.borrow_mut() = Some(image);
                }
                if self.pack.device == crate::pack::Device::IPhone4_1 && self.pack.build == "9A334" && self.world.n94_boot && self.vm.enable_jit && !self.world.lifts.has_archive() && std::env::var_os("ARMV7_TRAIN_LIFTS").is_none() {
                    self.world.compiler.get_or_init(|| crate::startup::Pool::start(self.template.clone(), file.clone(), executable));
                }
                let world = self.world.clone();
                let exports = world
                    .gl_exports
                    .get_or_init(|| crate::gli::export_sites(&file, &image_map));
                let accel = world
                    .native_accel
                    .get_or_init(|| crate::native_accel::discover(&file, &image_map));
                crate::native_accel::install(&self.world.lifts, accel);
                let sites = exports.iter().map(|s| (s.addr, s.id)).collect();
                let mut gli = std::mem::take(&mut self.gli);
                let init = gli.install(self, std::sync::Arc::new(sites), exports);
                self.gli = gli;
                init?;
                #[cfg(target_os="macos")]
                if self.pack.n94_snapshot && matches!(self.pack.build, "9A334" | "9B206") {world.net_adapter.get_or_init(||crate::wireless::guest::Adapter::for_cache(&file, self.pack.device, self.pack.build)).install(self)?;}
                self.cache_mapped = true;
                self.put(a, &u64::from(base.unwrap()).to_le_bytes())?;
                0
            }
            197 => {
                if b == 0 || b > 0x20000000 || c & !7 != 0 {
                    err!(22)
                }
                if d & 0x1000 == 0
                    && self.program.ends_with("/CommCenter")
                    && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                    && self
                        .files
                        .open
                        .get(&e)
                        .is_some_and(|file| file.name.ends_with("/Trek-personalized.zip"))
                {
                    eprintln!(
                        "bb-file mmap fd={e} offset={} size={b} prot={c:#x} flags={d:#x}",
                        u64::from(f) | (u64::from(g) << 32),
                    );
                }
                let size = (b as u64).next_multiple_of(4096);
                let trace_usblib = d & 0x1000 == 0
                    && self.program.ends_with("/CommCenter")
                    && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some()
                    && self.files.open.get(&e).is_some_and(|file| file.name.ends_with("/IOUSBLib"));
                let mut shared = None;
                let mut maximum = 7;
                let bytes = if d & 0x1000 == 0 {
                    let Some(file) = self.files.open.get(&e).cloned() else {
                        err!(9)
                    };
                    let offset = (u64::from(f) | (u64::from(g) << 32)) as usize;
                    if offset % 4096 != 0 {
                        err!(22)
                    }
                    if d & 1 != 0 && file.flags.get() & 3 == 0 {
                        if c & 2 != 0 { err!(13) }
                        maximum &= !2;
                    }
                    if let Some(shm) = &file.shm {
                        if offset
                            .checked_add(size as usize)
                            .is_none_or(|end| end > shm.data.borrow().len())
                        {
                            err!(22)
                        }
                        if d & 1 != 0 {
                            shared = Some((shm.data.clone(), offset));
                            None
                        } else {
                            Some(shm.data.borrow()[offset..offset + size as usize].to_vec())
                        }
                    } else if let Some(node) = &file.node {
                        if d & 1 != 0 && c & 4 == 0 && node.borrow().meta[1] == "f" {
                            shared = Some((self.pack.file_backing(node)?, offset));
                            None
                        } else {
                            Some(self.pack.read_node(node, offset, size as usize)?)
                        }
                    } else {
                        err!(19)
                    }
                } else {
                    None
                };
                let addr = if d & 16 != 0 {
                    if a % 4096 != 0 {
                        err!(22)
                    }
                    self.vm.cpu.mem.unmap_memory_len(a.into(), size);
                    self.purgeable.remove(a.into(), size);
                    map(&mut self.vm.cpu, a, size, c)?;
                    a
                } else {
                    self.allocate(b, c)?
                };
                // Private file-backed executable mappings include plugins outside the dyld cache.
                if c & 6 == 4 && d & 0x1000 == 0 && shared.is_none() {
                    self.vm.share_text(u64::from(addr)..u64::from(addr) + size, &self.world.lifts);
                }
                let mapping_offset = if d & 0x1000 == 0 { u64::from(f) | (u64::from(g) << 32) } else { 0 };
                self.regions.record(addr.into(), size, mapping_offset, maximum, if shared.is_some() {0} else {1}, shared.is_some());
                if d & 0x1000 == 0 && self.program.ends_with("/Setup") && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                    && let Some(file) = self.files.open.get(&e)
                {
                    let length = file.node.as_ref().map(|node| node.borrow().meta[4].clone());
                    eprintln!("file-map pid={} addr={addr:#x} requested={b} offset={mapping_offset} file_size={length:?} name={}", self.process.pid, file.name);
                }
                if trace_usblib {
                    if mapping_offset == 0 { crate::modem_usb::set_usblib_base(addr as u32); }
                    eprintln!("bb-usblib mmap addr={addr:#x} size={size:#x} offset={mapping_offset:#x}");
                }
                if let Some(bytes) = bytes {
                    copy_in(&mut self.vm.cpu, addr, &bytes, perm::NONE)?;
                }
                if let Some((data, offset)) = shared {
                    self.vm.cpu.mem.unmap_memory_len(addr.into(), size);
                    let map = crate::shared::SharedMap {
                        base: addr,
                        offset,
                        prot: c,
                        data,
                    };
                    let handler = self.vm.cpu.mem.register_io_handler(map.clone());
                    self.shared_maps.push(map);
                    ensure!(
                        self.vm.cpu.mem.map_memory_len(addr.into(), size, handler),
                        "shared mapping collision"
                    );
                }
                addr
            }
            65 | 405 => {
                if a % 4096 != 0 || b == 0 || c & 0x11 == 0x11 { err!(22) }
                let end = u64::from(a) + u64::from(b).next_multiple_of(4096);
                if end > 1 << 32 { err!(12) }
                let ranges = self.vm.cpu.mem.mapping.overlapping_iter(u64::from(a)..end);
                let mut shared = false;
                let mut hole = false;
                for (_,_,mapping) in ranges {
                    match mapping {
                        None => { hole = true; break; }
                        Some(icicle_vm::cpu::mem::MemoryMapping::Io(_)) => shared = true,
                        _ => (),
                    }
                }
                if hole { err!(12) }
                // File mappings and vnode reads share the same backing. An explicit
                // synchronous flush also commits the persistent guest volume.
                #[cfg(target_os="macos")]
                if shared && c & (1|4|8) == 0 && let Some(volume) = &self.world.user_volume
                    && volume.save(&self.pack).is_err() { err!(5) }
                0
            }
            73 => {
                if !self
                    .vm
                    .cpu
                    .mem
                    .unmap_memory_len(a.into(), (b as u64).next_multiple_of(4096))
                {
                    err!(22)
                }
                self.purgeable
                    .remove(a.into(), (b as u64).next_multiple_of(4096));
                0
            }
            74 => {
                if c & !7 != 0 || a % 4096 != 0 {
                    err!(22)
                }
                if let Err(status) = self.protect_pages(a.into(), u64::from(b).next_multiple_of(4096), c, false) {
                    err!(if status == 2 {13} else {12})
                }
                0
            }
            33 | 338 | 339 | 340 | 343 => {
                let by_fd = matches!(id,339|343);
                let path = if by_fd {
                    let Some(file) = self.files.open.get(&a) else {
                        err!(9)
                    };
                    file.name.clone()
                } else {
                    let name = self.string(a)?;
                    self.process.path(&name)
                };
                if by_fd && path == "kqueue" {
                    let stat = self.kqueue_stat(a);
                    if self.put(b, &stat).is_err() || id == 343 && c != 0 && self.put(d, &0u32.to_le_bytes()).is_err() { err!(14); }
                    self.bsd_return(0, false);
                    return Ok(());
                }
                let directory_required = !by_fd && (path.ends_with('/') || path.ends_with("/.") || path.ends_with("/.."));
                let node = if by_fd {
                    self.files.open.get(&a).and_then(|f| f.node.clone())
                } else if id == 340 && !directory_required {
                    self.pack
                        .leaf(&path)
                        .ok()
                        .and_then(|p| self.pack.node_at(p))
                } else {
                    self.pack.node(&path)
                };
                let mut out = [0u8; 108];
                let (kind, mode, size, time) = if let Some(shm) = self
                    .files
                    .open
                    .get(&a)
                    .filter(|_| by_fd)
                    .and_then(|f| f.shm.as_ref())
                {
                    (0o100000, shm.mode as u16, shm.len.get() as u64, [0; 4])
                } else if by_fd
                    && self
                        .files
                        .open
                        .get(&a)
                        .is_some_and(|f| f.socket_family != 0)
                {
                    (0o140000, 0o777, 0, [0; 4])
                } else if (by_fd && self.files.open.get(&a).is_some_and(|f| f.pty.is_some()))
                    || ((matches!(
                        path.as_str(),
                        "/dev/console" | "/dev/null" | "/dev/random" | "/dev/urandom" | "/dev/tlinput" | "/dev/ptmx" | "/dev/tty"
                    ) || self.world.ptys.borrow().slave_exists(&path)
                        || self.pack.device.modem_node(&path, crate::modem_usb::enabled()).is_some())
                        && node.is_none())
                {
                    (0o020000, 0o666, 0, [0; 4])
                } else if by_fd
                    && node.is_none()
                    && self
                        .files
                        .open
                        .get(&a)
                        .is_some_and(|f| f.endpoint.get().is_some())
                {
                    (0o010000, 0o600, 0, [0; 4])
                } else if let Some(n) = &node {
                    let vnode = n.borrow();
                    let s = &vnode.meta;
                    if directory_required && s[1] != "d" { err!(20); }
                    (
                        match s[1].as_str() {
                            Some("d") => 0o040000,
                            Some("c") => 0o020000,
                            Some("l") => 0o120000,
                            Some("s") => 0o140000,
                            Some("p") => 0o010000,
                            _ => 0o100000,
                        },
                        s[2].as_u64().unwrap_or(0) as u16,
                        if s[1] == "l" {
                            s[4].as_str().map_or(0, |target| target.len() as u64)
                        } else {
                            s[4].as_u64().unwrap_or(0)
                        },
                        vnode.times.unwrap_or_else(|| crate::pack::file_times(s)),
                    )
                } else {
                    err!(2)
                };
                if id != 33 {
                    out[0] = 1;
                    out[4..6].copy_from_slice(&(kind | mode).to_le_bytes());
                    out[6] = 1;
                    if let Some(n) = &node {
                        let n = n.borrow();
                        out[0] = if n.is_data() { 2 } else { 1 };
                        out[6] = u8::from(n.linked);
                        out[16..20].copy_from_slice(&n.owner[0].to_le_bytes());
                        out[20..24].copy_from_slice(&n.owner[1].to_le_bytes());
                        out[80..84].copy_from_slice(&n.flags.to_le_bytes());
                    }
                    let inode_number = node.as_ref().map_or_else(|| inode(&path), |node| node.borrow().inode);
                    out[8..16].copy_from_slice(&inode_number.to_le_bytes());
                    if by_fd {
                        if let Some(pty) = self.files.open.get(&a).and_then(|f| f.pty.as_ref()) {
                            let rdev = if pty.is_master() {
                                crate::pty::rdev_master(pty.pty().id)
                            } else {
                                crate::pty::rdev_slave(pty.pty().id)
                            };
                            out[24..28].copy_from_slice(&rdev.to_le_bytes());
                        }
                    } else if let Some(id) = crate::pty::parse_slave_path(&path) {
                        out[24..28].copy_from_slice(&crate::pty::rdev_slave(id).to_le_bytes());
                    }
                    for (p, t) in [28, 36, 44, 52].into_iter().zip(time) {
                        out[p..p + 8].copy_from_slice(&t.to_le_bytes())
                    }
                    out[60..68].copy_from_slice(&size.to_le_bytes());
                    out[68..76].copy_from_slice(&size.div_ceil(512).to_le_bytes());
                    out[76..80].copy_from_slice(&4096u32.to_le_bytes());
                    if self.put(b,&out).is_err() || id==343 && c!=0 && self.put(d,&0u32.to_le_bytes()).is_err() {err!(14);}
                }
                0
            }
            202 => {
                let code = self.sysctl([a, b, c, d, e, f])?;
                if code != 0 {
                    err!(code)
                }
                0
            }
            357 => {
                let token = self.process.audit_token();
                let mut info = [0u8; 48];
                info[..4].copy_from_slice(&token[0].to_le_bytes());
                if uid != 0 {
                    info[4..12].fill(0xff);
                }
                info[16..20].copy_from_slice(&4u32.to_le_bytes()); // AU_IPv4
                info[36..40].copy_from_slice(&token[6].to_le_bytes());
                let size = info.len().min(b as usize);
                if size != 0 && self.put(a, &info[..size]).is_err() {
                    err!(14)
                }
                0
            }
            366 => {
                self.thread_registration = Some((a, b, c));
                0
            }
            381 => {
                let policy = self.string(a);
                if std::env::var_os("ALUMINA_TRACE_MAC_POLICY").is_some() {
                    let fields = self.read(c, 24).unwrap_or_default();
                    let words: Vec<_> = fields.chunks_exact(4).map(|v| u32::from_le_bytes(v.try_into().unwrap())).collect();
                    let argument = if matches!(b, 1 | 5 | 13) { words.first().and_then(|&p| self.copy_path(p).ok()) } else { None };
                    eprintln!("pid={} {} mac_policy={:?} op={b} args={words:x?} name={argument:?}", self.process.pid, self.program, policy.as_deref().ok());
                }
                if policy.as_deref().ok() != Some("Sandbox") {
                    err!(78)
                }
                if self.pack.ios6() && b == 1 {
                    if let Err(code) = self.apply_named_profile(c) { err!(code); }
                } else if self.pack.ios6() && b == 2 {
                    if let Err(code) = self.query_ios6_profile(c) { err!(code); }
                } else if self.pack.ios6() && (5..=7).contains(&b) {
                    if let Err(code) = self.privacy_extension(b, c) { err!(code); }
                } else if self.pack.ios6() && matches!(b, 4 | 13) {
                    if let Err(code) = self.container_call(b, c, uid) { err!(code); }
                } else if b == 2 {
                    let ptr = self.u32(c)?;
                    self.put(ptr, &[0; 8])?;
                } else {
                    err!(78)
                }
                0
            }
            // Boot processes share XNU's default, non-joinable audit session.
            428 => err!(22),
            432 => {
                let session = self.process.audit_token()[6];
                if uid != 0 && a != u32::MAX && a != session {
                    err!(1)
                }
                err!(22)
            }
            54 => {
                let Some(file) = self.files.open.get(&a).cloned() else {
                    if self.pack.device.is_ice3_baseband()
                        && self.program.ends_with("/CommCenterClassic")
                        && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                    {
                        eprintln!("ice3-ioctl-ebadf fd={a} req={b:#010x}");
                    }
                    err!(9)
                };
                if self.program == "/usr/sbin/wifid" && std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                    eprintln!("wifid ioctl family={} request={b:#010x}", file.socket_family);
                }
                if file.name=="/dev/tlinput" && b==0x20007401 {
                    let deadline=self.world.clock.now()+std::time::Duration::from_secs(10);
                    let wait=crate::threads::Wait::InputWake(deadline);
                    if self.poll_wait(&wait)?.is_none() {
                        self.block_io(wait);
                    } else {
                        self.bsd_return(0,false);
                    }
                    return Ok(());
                }
                if b == 0x4004667f && (file.socket_family != 0 || file.endpoint.get().is_some() || file.pty.is_some()) {
                    let bytes = if let Some(pty) = &file.pty {
                        pty.available() as u32
                    } else {
                        file.endpoint.get().map_or(0, |ep| ep.available() as u32)
                    };
                    #[cfg(target_os = "macos")]
                    let bytes = file.host.borrow().as_ref().map_or(bytes, |host| host.ready(false).unwrap_or(0));
                    self.put(c, &bytes.to_le_bytes())?;
                    self.bsd_return(0, false);
                    return Ok(());
                }
                if b == 0x8004667e
                    && (file.socket_family != 0
                        || file.endpoint.get().is_some()
                        || file.pty.is_some()
                        || self.pack.device.modem_node(&file.name, crate::modem_usb::enabled()).is_some())
                {
                    let flags = file.flags.get() & !4;
                    file.flags.set(flags | if self.u32(c)? != 0 { 4 } else { 0 });
                    self.bsd_return(0, false);
                    return Ok(());
                }
                if let Some(pty_end) = &file.pty {
                    let pty = pty_end.pty();
                    match b {
                        crate::pty::TIOCPTYGRANT => {
                            if !pty_end.is_master() { err!(25); }
                            pty.granted.set(true);
                        }
                        crate::pty::TIOCPTYUNLK => {
                            if !pty_end.is_master() { err!(25); }
                            pty.unlocked.set(true);
                        }
                        crate::pty::TIOCPTYGNAME => {
                            if !pty_end.is_master() { err!(25); }
                            let mut buf = [0u8; 128];
                            let name = pty.slave_name.as_bytes();
                            let n = name.len().min(127);
                            buf[..n].copy_from_slice(&name[..n]);
                            if self.put(c, &buf).is_err() { err!(14); }
                        }
                        crate::pty::TIOCGETA => {
                            let raw = pty.termios.borrow().encode();
                            if self.put(c, &raw).is_err() { err!(14); }
                        }
                        crate::pty::TIOCSETA | crate::pty::TIOCSETAW | crate::pty::TIOCSETAF => {
                            let Ok(raw) = self.read(c, 44) else { err!(14); };
                            let Some(t) = crate::pty::DarwinTermios::decode(&raw) else { err!(22); };
                            *pty.termios.borrow_mut() = t;
                            if b == crate::pty::TIOCSETAF {
                                pty.flush(1);
                            }
                        }
                        crate::pty::TIOCGWINSZ => {
                            let raw = pty.winsize.get().encode();
                            if self.put(c, &raw).is_err() { err!(14); }
                        }
                        crate::pty::TIOCSWINSZ => {
                            let Ok(raw) = self.read(c, 8) else { err!(14); };
                            let Some(ws) = crate::pty::Winsize::decode(&raw) else { err!(22); };
                            pty.winsize.set(ws);
                            let pgrp = pty.fg_pgrp.get();
                            if pgrp != 0 {
                                self.signal_process_group(pgrp, 28); // SIGWINCH
                            }
                        }
                        crate::pty::TIOCGPGRP => {
                            let pgrp = pty.fg_pgrp.get();
                            if self.put(c, &pgrp.to_le_bytes()).is_err() { err!(14); }
                        }
                        crate::pty::TIOCSPGRP => {
                            let Ok(pgrp) = self.u32(c) else { err!(14); };
                            pty.fg_pgrp.set(pgrp);
                        }
                        crate::pty::TIOCSCTTY => {
                            self.process.controlling_tty = Some(pty.id);
                            pty.session.set(self.process.session);
                            pty.fg_pgrp.set(self.process.group);
                        }
                        crate::pty::TIOCNOTTY => {
                            if self.process.controlling_tty == Some(pty.id) {
                                self.process.controlling_tty = None;
                            }
                        }
                        crate::pty::TIOCFLUSH => {
                            let which = if c != 0 { self.u32(c).unwrap_or(0) } else { 0 };
                            pty.flush(which);
                        }
                        crate::pty::TIOCOUTQ => {
                            let outq = pty_end.available() as u32;
                            if self.put(c, &outq.to_le_bytes()).is_err() { err!(14); }
                        }
                        crate::pty::TIOCSTART | crate::pty::TIOCSTOP | crate::pty::TIOCDRAIN => {}
                        _ => err!(25),
                    }
                    self.bsd_return(0, false);
                    return Ok(());
                }
                let modem = self.pack.device.modem_node(&file.name, crate::modem_usb::enabled());
                if file.modem_uart.is_some() {
                    let size = ((b >> 16) & 0x1fff) as usize;
                    // IOC_IN requests bring their argument along.
                    let mut argument = if b & 0x8000_0000 != 0 {
                        match self.read(c, size) { Ok(bytes) => bytes, Err(_) => err!(14) }
                    } else { vec![0; size] };
                    let result = self.world.modem_uart.borrow_mut().ioctl(b, &mut argument);
                    match result {
                        Ok(written) => if written > 0 && self.put(c, &argument[..written]).is_err() { err!(14) },
                        Err(errno) => err!(errno),
                    }
                    self.bsd_return(0, false);
                    return Ok(());
                }
                if modem == Some(crate::pack::ModemNode::Ice3) {
                    let dir = b >> 28;
                    let sz = ((b >> 16) & 0x1fff) as usize;
                    let mut buf = if matches!(dir, 8 | 0xc) && sz > 0 {
                        match self.read(c, sz) {
                            Ok(v) => v,
                            Err(_) => err!(14),
                        }
                    } else {
                        vec![0u8; sz]
                    };
                    if let Some(res) = crate::modem_ice3::handle_ioctl(&file.name, b, &mut buf) {
                        match res {
                            Ok(wb) => {
                                if wb > 0 && self.put(c, &buf[..wb]).is_err() {
                                    err!(14)
                                }
                                self.bsd_return(0, false);
                                return Ok(());
                            }
                            Err(e) => err!(e),
                        }
                    }
                }
                if modem == Some(crate::pack::ModemNode::Phoenix) {
                    let dir = b >> 28;
                    let sz = ((b >> 16) & 0x1fff) as usize;
                    let mut buf = if matches!(dir, 8 | 0xc) && sz > 0 {
                        match self.read(c, sz) {
                            Ok(v) => v,
                            Err(_) => err!(14),
                        }
                    } else {
                        vec![0u8; sz]
                    };
                    if let Some(res) = crate::modem_phoenix::handle_ioctl(&file.name, b, &mut buf) {
                        match res {
                            Ok(wb) => {
                                if wb > 0 && self.put(c, &buf[..wb]).is_err() {
                                    err!(14)
                                }
                                self.bsd_return(0, false);
                                return Ok(());
                            }
                            Err(e) => err!(e),
                        }
                    }
                }
                if file.socket_family==32 {
                    if file.socket_type == 2 {
                        match b {
                            // CTLIOCGINFO: struct ctl_info { u32 ctl_id; char ctl_name[96]; }.
                            0xc0644e03 => {
                                let raw = match self.read(c + 4, 96) {
                                    Ok(v) => v,
                                    Err(_) => err!(14),
                                };
                                let name = raw.split(|&byte| byte == 0).next().unwrap_or_default();
                                if name == b"com.apple.network.statistics" {
                                    if self.put(c, &1u32.to_le_bytes()).is_err() {
                                        err!(14)
                                    }
                                } else {
                                    err!(2)
                                }
                            }
                            _ => err!(25),
                        }
                        self.bsd_return(0, false);
                        return Ok(());
                    }
                    const FILTER:(u32,u32)=(32,1);
                    match b {
                        0x800c6502 => {file.options.borrow_mut().insert(FILTER,self.read(c,12)?);},
                        0x400c6503 => {let v=file.options.borrow().get(&FILTER).cloned().unwrap_or_else(|| [u32::MAX, 0, 0].into_iter().flat_map(u32::to_le_bytes).collect());self.put(c,&v)?;},
                        0x40046501 => self.put(c,&self.world.event_id.get().to_le_bytes())?,
                        _ => err!(25),
                    }
                    self.bsd_return(0,false);return Ok(());
                }
                if !matches!(file.socket_family, 2 | 30) {
                    if self.pack.device.is_ice3_baseband()
                        && self.program.ends_with("/CommCenterClassic")
                        && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                    {
                        eprintln!("ice3-ioctl-enotty fd={a} path={:?} req={b:#010x}", file.name);
                    }
                    err!(25)
                }
                #[cfg(target_os = "macos")]
                if self.pack.ios6() && matches!(b, 0x802069c8 | 0xc02069c9) {
                    if let Err(errno) = self.wifi_ioctl(c, b == 0x802069c8, uid) { err!(errno); }
                    self.bsd_return(0, false);
                    return Ok(());
                }
                #[cfg(target_os="macos")]
                let if_raw = match self.read(c,16) {
                    Ok(v) => v,
                    Err(_) => err!(14),
                };
                #[cfg(target_os = "macos")]
                if if_raw.starts_with(b"en0\0") {
                    use crate::wireless::*;
                    match b {0xc0206988=>self.put(c+16,&0u32.to_le_bytes())?,0xc0206911=>self.put(c+16,&interface_flags(self.world.wifi_power.get()).to_le_bytes())?,0xc0206921=>self.put(c+16,&sockaddr(ipv4_address()))?,0xc0206923=>self.put(c+16,&sockaddr(ipv4_broadcast()))?,0xc0206925=>self.put(c+16,&sockaddr(ipv4_mask()))?,0xc0206933=>self.put(c+16,&1500u32.to_le_bytes())?,0xc0286938=>{let status=if self.world.wifi_power.get(){if snapshot().current.is_some(){3}else{1}}else{0};if let Err(errno)=self.if_media_ioctl(c,&[0x80],0x80,0,status){err!(errno);}},_=>{
                        self.bsd_return(45,true);return Ok(());
                    }}
                    self.bsd_return(0,false);return Ok(());
                }
                #[cfg(target_os = "macos")]
                if if_raw.starts_with(b"pdp_ip0\0") && self.pack.device.has_baseband() {
                    use crate::cellular_net::*;
                    use crate::wireless::sockaddr;
                    match b {
                        0xc0206988 => self.put(c + 16, &0u32.to_le_bytes())?,
                        0xc0206911 => self.put(c + 16, &pdp_interface_flags().to_le_bytes())?,
                        0xc0206921 => self.put(c + 16, &sockaddr(ipv4_address()))?,
                        0xc0206922 | 0xc0206923 => self.put(c + 16, &sockaddr(ipv4_gateway()))?,
                        0xc0206925 => self.put(c + 16, &sockaddr(ipv4_mask()))?,
                        0xc0206933 => self.put(c + 16, &CELLULAR_MTU.to_le_bytes())?,
                        0xc0286938 => {
                            let status = if cellular_data_active() { 3 } else { 1 };
                            if let Err(errno) = self.if_media_ioctl(c, &[0x20], 0x20, 0, status) {
                                err!(errno);
                            }
                        }
                        _ => {
                            self.bsd_return(45, true);
                            return Ok(());
                        }
                    }
                    self.bsd_return(0, false);
                    return Ok(());
                }
                if b==0xc1206949 && file.socket_family==30 {let name=self.read(c,16)?;let address=self.read(c+16,28)?;
                    if !name.starts_with(b"lo0\0")||!self.world.loop_addresses.borrow().contains_key(&(30,address)){err!(49);}self.put(c+16,&0u32.to_le_bytes())?;self.bsd_return(0,false);return Ok(());}
                if !matches!(b, 0xc0206911 | 0x80206910 | 0x8040691a | 0x8078691a) {
                    err!(25)
                }
                let name = self.read(c, 16)?;
                if name.split(|v| *v == 0).next() != Some(b"lo0") {
                    err!(6)
                }
                match b {
                    0xc0206911 => self.put(c + 16, &self.world.loop_flags.get().to_le_bytes())?,
                    0x80206910 => {
                        if uid != 0 {
                            err!(1)
                        }
                        let flags = self.u32(c + 16)? as u16;
                        self.world.loop_flags.set(flags)
                    }
                    _ => {
                        if uid != 0 {
                            err!(1)
                        }
                        let width = if file.socket_family == 30 { 28 } else { 16 };
                        let address = self.read(c + 16, width)?;
                        let mut destination = self.read(c + 16 + width as u32, width)?;
                        let mut mask = self.read(c + 16 + 2 * width as u32, width)?;
                        if destination[0] == 0 {
                            destination.fill(0);
                            destination[0] = width as u8;
                            destination[1] = file.socket_family as u8;
                        }
                        mask[0] = width as u8;
                        let mut addresses = self.world.loop_addresses.borrow_mut();
                        let key = (file.socket_family, address);
                        if addresses.contains_key(&key) {
                            drop(addresses);
                            err!(17)
                        }
                        addresses.insert(key, (mask, destination));
                    }
                }
                0
            }
            89 => self
                .process
                .limits
                .get(&8)
                .map_or(1024, |(cur, _)| (*cur).min(65536) as u32),
            // Embedded XNU without CONFIG_FREEZE accepts the hibernation hint.
            435 => 0,
            180 => 0,
            _ => {
                if self
                    .world
                    .missing_calls
                    .borrow_mut()
                    .insert((self.program.clone(), id))
                {
                    self.stdout.extend_from_slice(
                        format!(
                            "{}: unimplemented BSD syscall {id} (ENOSYS)\n",
                            self.program
                        )
                        .as_bytes(),
                    );
                }
                err!(78)
            }
        };
        self.bsd_return(value, error);
        Ok(())
    }
}

pub(crate) fn inode(path: &str) -> u64 {
    path.bytes()
        .fold(2166136261u32, |hash, b| {
            (hash ^ u32::from(b)).wrapping_mul(16777619)
        })
        .max(2) as u64
}
fn volume(data: bool) -> Vec<u8> {
    let mut v = vec![0; 2168];
    for (i, n) in [
        (0, 4096u32),
        (4, 65536),
        (48, if data { 2 } else { 1 }),
        (52, 17),
        (60, 17),
        (64, if data { 0 } else { 0x4000 }),
    ] {
        v[i..i + 4].copy_from_slice(&n.to_le_bytes())
    }
    for (i, n) in [0x100000u64, 0x80000, 0x80000, 65536, 32768]
        .iter()
        .enumerate()
    {
        v[8 + i * 8..16 + i * 8].copy_from_slice(&n.to_le_bytes())
    }
    for (i, s) in [
        (72, "hfs"),
        (88, if data { "/private/var" } else { "/" }),
        (
            1112,
            if data {
                "/dev/disk0s1s2"
            } else {
                "/dev/disk0s1s1"
            },
        ),
    ] {
        v[i..i + s.len()].copy_from_slice(s.as_bytes())
    }
    v
}

#[cfg(test)]
#[test]
fn vectored_writes_use_one_file_offset_and_report_invalid_memory() -> Result<()> {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
    let node = m.pack.create("/out", "f", 0o600).unwrap();
    let fd = m.files.insert(Rc::new(OpenFile { node:Some(node.clone()), ..OpenFile::new("/out",2) }),0).unwrap();
    let base = m.allocate(4096, 3)?;
    m.put(base+80,b"abcdef")?;
    let vectors = [base+82, 3, 0, 0, base+80, 2];
    m.put(base, &vectors.into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>())?;
    for id in [121, 412] {
        for (i,v) in [fd,base,3].into_iter().enumerate() { set(&mut m.vm.cpu,i,v); }
        m.syscall(id)?;
        assert_eq!(reg(&m.vm.cpu,0),5);
    }
    assert_eq!(m.pack.read_node(&node,0,10)?,b"cdeabcdeab");
    assert_eq!(m.gather_iov(base,1025), Err(22));
    m.put(base,&u32::MAX.to_le_bytes())?;
    assert_eq!(m.gather_iov(base,3), Err(14));
    Ok(())
}

#[cfg(test)]
#[test]
fn file_mappings_share_writes_through_rename_and_respect_the_end_of_file() -> Result<()> {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
    let node = m.pack.create("/pixels", "f", 0o600).unwrap();
    m.pack.truncate_node(&node, 1024)?;
    let fd = m.files.insert(Rc::new(OpenFile { node:Some(node.clone()), ..OpenFile::new("/pixels",2) }),0).unwrap();
    let map_file = |m: &mut Machine, fd, prot, flags| -> Result<u32> {
        for (i,v) in [0,4096,prot,flags,fd,0,0].into_iter().enumerate() {set(&mut m.vm.cpu,i,v);}
        m.syscall(197)?;
        Ok(reg(&m.vm.cpu,0))
    };
    let pixels = map_file(&mut m,fd,3,1)?;
    m.put(pixels+16,b"RGBA")?;
    m.put(pixels+1024,b"padding")?;
    m.pack.rename("/pixels","/keyboard").unwrap();
    assert_eq!(m.pack.read_node(&node,16,4)?,b"RGBA");
    assert!(m.pack.read_node(&node,1024,8)?.is_empty());
    let readonly = m.files.insert(Rc::new(OpenFile { node:Some(node.clone()), ..OpenFile::new("/keyboard",0) }),0).unwrap();
    let second = map_file(&mut m,readonly,1,1)?;
    assert_eq!(m.read(second+16,4)?,b"RGBA");
    assert_eq!(m.protect_pages(second.into(),4096,3,false),Err(2));
    let private = map_file(&mut m,readonly,3,2)?;
    m.put(private+16,b"copy")?;
    assert_eq!(m.read(second+16,4)?,b"RGBA");
    m.pack.truncate_node(&node,2048)?;
    assert_eq!(m.read(second+1024,7)?,[0;7]);
    m.pack.write_node(&node,16,b"keys")?;
    assert_eq!(m.read(second+16,4)?,b"keys");
    m.pack.truncate_node(&node,0)?;
    assert!(m.read(second,1).is_err());
    Ok(())
}

#[cfg(test)]
#[test]
fn writes_from_unmapped_buffers_return_guest_errors() -> Result<()> {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
    let node = m.pack.create("/out", "f", 0o600).unwrap();
    let fd = m.files.insert(Rc::new(OpenFile { node:Some(node.clone()), ..OpenFile::new("/out",2) }),0).unwrap();
    let base = m.allocate(4096, 3)?;
    m.put(base, b"good")?;
    for (id, buffer, length, expected) in [(4, 0x10, 4, 14), (4, base, 0x2000_0000, 14), (4, base, u32::MAX, 22),
        (154, 0x10, 4, 14), (154, base, u32::MAX, 22), (4, base, 4, 4)] {
        for (i,v) in [fd,buffer,length,0,0].into_iter().enumerate() { set(&mut m.vm.cpu,i,v); }
        m.syscall(id)?;
        assert_eq!(reg(&m.vm.cpu,0),expected,"syscall {id} buffer {buffer:#x} length {length:#x}");
    }
    assert_eq!(m.pack.read_node(&node,0,10)?,b"good");
    Ok(())
}

#[cfg(test)]
#[test]
fn statfs_bad_pointers_return_guest_errors_and_the_next_call_succeeds() -> Result<()> {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
    let addr = m.allocate(4096, 3)?;
    m.put(addr, b"/\0")?;
    let call = |m: &mut Machine, id, path, out| -> Result<u32> {
        set(&mut m.vm.cpu,0,path); set(&mut m.vm.cpu,1,out); m.syscall(id)?;
        Ok(reg(&m.vm.cpu,0))
    };
    assert_eq!(call(&mut m,345,0,addr+1024)?,14);
    assert_eq!(call(&mut m,345,addr,0)?,14);
    assert_eq!(call(&mut m,345,addr+1,addr+1024)?,2);
    assert_eq!(call(&mut m,346,u32::MAX,addr+1024)?,9);
    assert_eq!(call(&mut m,345,addr,addr+1024)?,0);
    assert_eq!(m.u32(addr+1024)?,4096);
    Ok(())
}

#[cfg(test)]
#[test]
fn if_media_ioctl_follows_xnu_list_and_error_semantics() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut machine = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
        let request = machine.allocate(4096, 3)?;
        let list = machine.allocate(4096, 3)?;
        let supported = [0x80u32, 0x180];

        let setup = |machine: &mut Machine, count: i32, pointer: u32| {
            machine.put(request, &[0; 40])?;
            machine.put(request, b"en0\0")?;
            machine.put(request + 32, &(count as u32).to_le_bytes())?;
            machine.put(request + 36, &pointer.to_le_bytes())?;
            machine.put(list, &[0xa5; 8])?;
            Ok::<(), anyhow::Error>(())
        };

        setup(&mut machine, 0, 0)?;
        machine
            .if_media_ioctl(request, &supported, 0x80, 0, 3)
            .map_err(anyhow::Error::msg)?;
        assert_eq!(machine.u32(request + 16)?, 0x80);
        assert_eq!(machine.u32(request + 20)?, 0);
        assert_eq!(machine.u32(request + 24)?, 3);
        assert_eq!(machine.u32(request + 28)?, 0x80);
        assert_eq!(machine.u32(request + 32)?, 2);

        setup(&mut machine, 2, list)?;
        assert!(machine.if_media_ioctl(request, &supported, 0x80, 0, 3).is_ok());
        assert_eq!(
            machine.read(list, 8)?,
            supported
                .iter()
                .flat_map(|word| u32::to_le_bytes(*word))
                .collect::<Vec<_>>()
        );

        setup(&mut machine, 9, list)?;
        assert!(machine.if_media_ioctl(request, &supported, 0x80, 0, 3).is_ok());
        assert_eq!(machine.u32(request + 32)?, 2);
        assert_eq!(
            machine.read(list, 8)?,
            supported
                .iter()
                .flat_map(|word| u32::to_le_bytes(*word))
                .collect::<Vec<_>>()
        );

        setup(&mut machine, 1, list)?;
        assert_eq!(machine.if_media_ioctl(request, &supported, 0x80, 0, 3), Err(7));
        assert_eq!(machine.u32(request + 32)?, 1);
        assert_eq!(machine.u32(list)?, 0x80);

        setup(&mut machine, -1, list)?;
        assert_eq!(machine.if_media_ioctl(request, &supported, 0x80, 0, 3), Err(22));

        setup(&mut machine, 1, 0)?;
        assert_eq!(machine.if_media_ioctl(request, &supported, 0x80, 0, 3), Err(14));

        setup(&mut machine, 1, u32::MAX)?;
        assert_eq!(machine.if_media_ioctl(request, &supported, 0x80, 0, 3), Err(14));

        assert_eq!(
            machine.if_media_ioctl(u32::MAX - 20, &supported, 0x80, 0, 3),
            Err(14)
        );

        let fd = machine
            .files
            .insert(Rc::new(OpenFile { socket_family: 2, ..OpenFile::new("socket", 2) }), 0)
            .unwrap();
        machine.world.wifi_power.set(false);
        setup(&mut machine, 0, 0)?;
        set(&mut machine.vm.cpu, 0, fd);
        set(&mut machine.vm.cpu, 1, 0xc0286938);
        set(&mut machine.vm.cpu, 2, request);
        machine.syscall(54)?;
        assert_eq!(reg(&machine.vm.cpu, 0), 0);
        assert_eq!(machine.u32(request + 24)?, 0);
        assert_eq!(machine.u32(request + 32)?, 1);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn stat_devices_symlinks_sockets_getpath_and_trailing_slash_rmdir() -> Result<()> {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
    for dir in [
        "/private",
        "/private/var",
        "/private/var/run",
        "/private/var/root",
        "/private/var/root/Library",
        "/private/var/root/Library/Lockdown",
        "/private/var/root/Library/Lockdown/tmp",
    ] {
        m.pack.create(dir, "d", 0o755).unwrap();
    }
    let var_link = m.pack.create("/var", "l", 0o777).unwrap();
    var_link.borrow_mut().meta[4] = "private/var".into();
    m.pack.create("/private/var/run/lockdown.sock", "s", 0o666).unwrap();

    let buf = m.allocate(4096, 3)?;
    // lstat64 on symlink reports S_IFLNK and target length.
    m.put(buf, b"/var\0")?;
    set(&mut m.vm.cpu, 0, buf);
    set(&mut m.vm.cpu, 1, buf + 256);
    m.syscall(340)?;
    assert_eq!(reg(&m.vm.cpu, 0), 0);
    let st = m.read(buf + 256, 108)?;
    assert_eq!(u16::from_le_bytes([st[4], st[5]]), 0o120777);
    assert_eq!(u64::from_le_bytes(st[60..68].try_into().unwrap()), 11);

    // stat64 on Unix socket through symlink + double slash reports S_IFSOCK.
    m.put(buf, b"/var/run//lockdown.sock\0")?;
    set(&mut m.vm.cpu, 0, buf);
    set(&mut m.vm.cpu, 1, buf + 256);
    m.syscall(338)?;
    assert_eq!(reg(&m.vm.cpu, 0), 0);
    let st = m.read(buf + 256, 108)?;
    assert_eq!(u16::from_le_bytes([st[4], st[5]]), 0o140666);

    // fstat64 on /dev/urandom succeeds with S_IFCHR.
    m.put(buf, b"/dev/urandom\0")?;
    for (i, v) in [buf, 0, 0].into_iter().enumerate() { set(&mut m.vm.cpu, i, v); }
    m.syscall(5)?;
    let dev_fd = reg(&m.vm.cpu, 0);
    set(&mut m.vm.cpu, 0, dev_fd);
    set(&mut m.vm.cpu, 1, buf + 256);
    m.syscall(339)?;
    assert_eq!(reg(&m.vm.cpu, 0), 0);
    let st = m.read(buf + 256, 108)?;
    assert_eq!(u16::from_le_bytes([st[4], st[5]]), 0o020666);

    // open through /var alias + double slash, rename, then F_GETPATH returns live canonical path.
    m.put(buf, b"/var/root//Library/Lockdown/data_ark.plist\0")?;
    for (i, v) in [buf, 0x202, 0o600].into_iter().enumerate() { set(&mut m.vm.cpu, i, v); }
    m.syscall(5)?;
    let fd = reg(&m.vm.cpu, 0);
    m.pack.rename(
        "/var/root//Library/Lockdown/data_ark.plist",
        "/private/var/root/Library/Lockdown/data_ark.bak",
    ).unwrap();
    for (i, v) in [fd, 50, buf + 512].into_iter().enumerate() { set(&mut m.vm.cpu, i, v); }
    m.syscall(92)?;
    assert_eq!(reg(&m.vm.cpu, 0), 0);
    assert_eq!(m.string(buf + 512)?, "/private/var/root/Library/Lockdown/data_ark.bak");

    // rmdir with trailing slash removes directory; unlink with trailing slash fails with EPERM.
    assert_eq!(m.pack.unlink("/var/root//Library/Lockdown/tmp/", false), Err(1));
    assert_eq!(m.pack.unlink("/var/root//Library/Lockdown/tmp/", true), Ok(()));
    assert!(m.pack.stat("/private/var/root/Library/Lockdown/tmp").is_none());
    Ok(())
}

#[cfg(test)]
#[test]
fn sys_control_socket_supports_network_statistics_without_event_delivery() -> Result<()> {
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
    let buf = m.allocate(4096, 3)?;

    // 1. socket(PF_SYSTEM=32, SOCK_DGRAM=2, SYSPROTO_CONTROL=2) succeeds and is NOT registered in event_sockets.
    for (i, v) in [32u32, 2, 2].into_iter().enumerate() { set(&mut m.vm.cpu, i, v); }
    m.syscall(97)?;
    let fd = reg(&m.vm.cpu, 0);
    assert!(fd >= 3);
    assert!(m.world.event_sockets.borrow().is_empty(), "SYSPROTO_CONTROL must not join event_sockets");

    // 2. CTLIOCGINFO resolves "com.apple.network.statistics" -> ctl_id = 1 and rejects unknown names with ENOENT.
    let mut ctl_info = [0u8; 100];
    let nstat = b"com.apple.network.statistics";
    ctl_info[4..4 + nstat.len()].copy_from_slice(nstat);
    m.put(buf, &ctl_info)?;
    for (i, v) in [fd, 0xc0644e03, buf].into_iter().enumerate() { set(&mut m.vm.cpu, i, v); }
    m.syscall(54)?;
    assert_eq!(reg(&m.vm.cpu, 0), 0);
    let ctl_id = m.u32(buf)?;
    assert_eq!(ctl_id, 1);

    let mut unknown = [0u8; 100];
    let bad = b"com.apple.unknown.ctl";
    unknown[4..4 + bad.len()].copy_from_slice(bad);
    m.put(buf + 128, &unknown)?;
    for (i, v) in [fd, 0xc0644e03, buf + 128].into_iter().enumerate() { set(&mut m.vm.cpu, i, v); }
    m.syscall(54)?;
    assert_eq!(reg(&m.vm.cpu, 0), 2); // ENOENT

    // 3. connect(sockaddr_ctl): bad sc_id -> ENOENT, valid sc_id -> 0, second connect -> EISCONN.
    let mut sc = [0u8; 32];
    sc[0] = 32; // sc_len
    sc[1] = 32; // AF_SYSTEM
    sc[2..4].copy_from_slice(&2u16.to_le_bytes()); // AF_SYS_CONTROL
    sc[4..8].copy_from_slice(&99u32.to_le_bytes());
    m.put(buf + 256, &sc)?;
    assert_eq!(m.socket_call(98, [fd, buf + 256, 32, 0, 0, 0])?, Some((2, true)));

    sc[4..8].copy_from_slice(&ctl_id.to_le_bytes());
    m.put(buf + 256, &sc)?;
    assert_eq!(m.socket_call(98, [fd, buf + 256, 32, 0, 0, 0])?, Some((0, false)));
    assert_eq!(m.socket_call(98, [fd, buf + 256, 32, 0, 0, 0])?, Some((56, true))); // EISCONN

    // 4. send consumes NStat request bytes and returns length; non-blocking recv returns EAGAIN (35) and not EOF.
    let mut req = [0u8; 20];
    req[8..12].copy_from_slice(&0x3eau32.to_le_bytes()); // NSTAT_MSG_TYPE_ADD_ALL_SRCS
    req[16..20].copy_from_slice(&1u32.to_le_bytes()); // NSTAT_PROVIDER_ROUTE
    m.put(buf + 320, &req)?;
    assert_eq!(m.socket_call(133, [fd, buf + 320, 20, 0, 0, 0])?, Some((20, false)));

    let sock = m.files.open.get(&fd).unwrap().clone();
    sock.flags.set(sock.flags.get() | 4); // O_NONBLOCK
    assert!(!sock.endpoint.get().unwrap().closed(), "connected control socket must stay open");
    assert_eq!(m.socket_call(29, [fd, buf + 512, 64, 0, 0, 0])?, Some((35, true))); // EAGAIN

    // 5. Contrast with SYSPROTO_EVENT (32, 3, 1): only event socket joins event_sockets; control socket stays isolated.
    for (i, v) in [32u32, 3, 1].into_iter().enumerate() { set(&mut m.vm.cpu, i, v); }
    m.syscall(97)?;
    let ev_fd = reg(&m.vm.cpu, 0);
    assert_eq!(m.world.event_sockets.borrow().len(), 1);
    let ev_sock = m.files.open.get(&ev_fd).unwrap();
    assert!(ev_sock.event_kernel.is_some());
    assert!(sock.event_kernel.is_none());
    Ok(())
}

/// open(2), stat64(2) and access(2) each look a modem node up on their own.
#[cfg(test)]
#[test]
fn the_iphone5_uart_opens_and_stats_only_while_its_modem_is_enabled() -> Result<()> {
    use crate::machine::{reg, set};
    use crate::pack::Device;
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let buf = 0x2000;
    for (device, enabled) in [(Device::IPhone5_1, false), (Device::IPhone5_2, false), (Device::IPhone4_1, true), (Device::IPhone5_1, true)] {
        let _switch = crate::modem_usb::test_switch(enabled);
        let mut pack = crate::pack::Pack::empty();
        pack.device = device;
        pack.build = "10B329";
        let mut m = Machine::empty(pack, &resources, "/probe", false)?;
        crate::macho::map(&mut m.vm.cpu, buf.into(), 4096, 3)?;
        m.put(buf, b"/dev/cu.debug\0")?;
        let mut call = |m: &mut Machine, id: i32, arguments: [u32; 3]| -> Result<(u32, bool)> {
            for (i, value) in arguments.into_iter().enumerate() { set(&mut m.vm.cpu, i, value); }
            m.syscall(id)?;
            Ok((reg(&m.vm.cpu, 0), m.vm.cpu.read_var::<u8>(m.vm.cpu.arch.sleigh.get_varnode("CY").unwrap()) != 0))
        };
        let present = enabled && device == Device::IPhone5_1;
        for id in [338, 340] {
            let (value, failed) = call(&mut m, id, [buf, buf + 256, 0])?;
            assert_eq!((value, failed), if present { (0, false) } else { (2, true) }, "{device:?} {enabled} stat {id}");
        }
        assert_eq!(call(&mut m, 33, [buf, 0, 0])?.1, !present, "{device:?} {enabled} access");
        let (fd, failed) = call(&mut m, 5, [buf, 0x802, 0])?;
        assert_eq!(failed, !present, "{device:?} {enabled} open");
        if !present { assert_eq!(fd, 2); continue; }
        assert_eq!(call(&mut m, 339, [fd, buf + 256, 0])?, (0, false));
        let stat = m.read(buf + 256, 108)?;
        assert_eq!(u16::from_le_bytes([stat[4], stat[5]]) & 0o170000, 0o020000);
        // The transport libH5 builds: termios out and in, then a ping.
        assert_eq!(call(&mut m, 54, [fd, 0x402c_7413, buf + 512])?, (0, false));
        assert_eq!(call(&mut m, 54, [fd, 0x802c_7414, buf + 512])?, (0, false));
        let ping = [0x7e, 0x7b, 0x2c, 0x3d, 0x7e];
        m.put(buf + 64, &ping)?;
        assert_eq!(call(&mut m, 4, [fd, buf + 64, 5])?, (5, false));
        assert_eq!(m.files.open[&fd].endpoint.get().unwrap().available(), 0, "the modem is not booted yet");
        m.world.modem_sah_complete.set(true);
        assert_eq!(call(&mut m, 4, [fd, buf + 64, 5])?, (5, false));
        assert_eq!(call(&mut m, 3, [fd, buf + 128, 64])?, (5, false));
        assert_eq!(m.read(buf + 128, 5)?, ping);
    }
    Ok(())
}

#[test]
fn fstat64_reports_fifo_and_socket_modes() -> Result<()> {
    use crate::machine::{reg, set};
    let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/probe", false)?;
    let buf = 0x2000u32;
    crate::macho::map(&mut m.vm.cpu, buf.into(), 4096, 3)?;
    let cy = m.vm.cpu.arch.sleigh.get_varnode("CY").unwrap();

    // pipe() -> fstat64 on read and write ends reports S_IFIFO (0o010000).
    m.syscall(42)?;
    assert_eq!(m.vm.cpu.read_var::<u8>(cy), 0);
    let rfd = reg(&m.vm.cpu, 0);
    let wfd = reg(&m.vm.cpu, 1);
    for fd in [rfd, wfd] {
        set(&mut m.vm.cpu, 0, fd);
        set(&mut m.vm.cpu, 1, buf);
        m.syscall(339)?;
        assert_eq!(m.vm.cpu.read_var::<u8>(cy), 0);
        let st = m.read(buf, 108)?;
        assert_eq!(u16::from_le_bytes([st[4], st[5]]) & 0o170000, 0o010000);
    }

    // socket(AF_UNIX, SOCK_STREAM, 0) -> fstat64 reports S_IFSOCK (0o140000).
    set(&mut m.vm.cpu, 0, 1);
    set(&mut m.vm.cpu, 1, 1);
    set(&mut m.vm.cpu, 2, 0);
    m.syscall(97)?;
    assert_eq!(m.vm.cpu.read_var::<u8>(cy), 0);
    let sfd = reg(&m.vm.cpu, 0);
    set(&mut m.vm.cpu, 0, sfd);
    set(&mut m.vm.cpu, 1, buf + 256);
    m.syscall(339)?;
    assert_eq!(m.vm.cpu.read_var::<u8>(cy), 0);
    let st = m.read(buf + 256, 108)?;
    assert_eq!(u16::from_le_bytes([st[4], st[5]]) & 0o170000, 0o140000);
    Ok(())
}
