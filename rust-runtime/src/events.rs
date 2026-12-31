use crate::machine::Machine;
use anyhow::Result;
use std::collections::BTreeMap;
const NOTE_EXIT: u32 = 0x80000000;
const NOTE_FORK: u32 = 0x40000000;
const NOTE_EXEC: u32 = 0x20000000;
const NOTE_REAP: u32 = 0x10000000;
const NOTE_EXITSTATUS: u32 = 0x04000000;

#[derive(Clone, Copy, Default)]
pub struct ProcessEvents {
    pub forks: u64,
    pub execs: u64,
    pub exited: bool,
    pub reaped: bool,
}
impl ProcessEvents {
    fn changes(self, seen: Self) -> u32 {
        u32::from(self.forks != seen.forks)*NOTE_FORK | u32::from(self.execs != seen.execs)*NOTE_EXEC |
        u32::from(self.exited && !seen.exited)*NOTE_EXIT | u32::from(self.reaped && !seen.reaped)*NOTE_REAP
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub ident: u64,
    pub filter: i16,
    pub flags: u16,
    pub fflags: u32,
    data: i64,
    udata: u64,
    ext: [u64; 2],
}
impl Event {
    fn decode(raw: &[u8]) -> Self {
        let u32_at = |i| u32::from_le_bytes(raw[i..i+4].try_into().unwrap());
        let u64_at = |i| u64::from_le_bytes(raw[i..i+8].try_into().unwrap());
        let wide = raw.len() == 48;
        let at = if wide { 8 } else { 4 };
        Self {
            ident: if wide { u64_at(0) } else { u32_at(0).into() },
            filter: i16::from_le_bytes(raw[at..at+2].try_into().unwrap()),
            flags: u16::from_le_bytes(raw[at+2..at+4].try_into().unwrap()) & 0x0fff,
            fflags: u32_at(at+4),
            data: if wide { u64_at(16) as i64 } else { i64::from(u32_at(12) as i32) },
            udata: if wide { u64_at(24) } else { u32_at(16).into() },
            ext: if wide { [u64_at(32), u64_at(40)] } else { [0; 2] },
        }
    }
    fn encode(self, wide: bool) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(if wide {48} else {20});
        if wide {bytes.extend(self.ident.to_le_bytes());} else {bytes.extend((self.ident as u32).to_le_bytes());}
        bytes.extend(self.filter.to_le_bytes());
        bytes.extend(self.flags.to_le_bytes());
        bytes.extend(self.fflags.to_le_bytes());
        if wide {
            bytes.extend(self.data.to_le_bytes());
            bytes.extend(self.udata.to_le_bytes());
            for word in self.ext { bytes.extend(word.to_le_bytes()); }
        } else {
            bytes.extend((self.data as i32).to_le_bytes());
            bytes.extend((self.udata as u32).to_le_bytes());
        }
        bytes
    }
}
type EventKey = (usize, u64, i16);
#[derive(Default)]
pub struct Events {
    proc_seen: BTreeMap<EventKey,ProcessEvents>,
    vnode_seen: BTreeMap<EventKey, [u64; 7]>,
    timers: BTreeMap<EventKey, (u64, u64)>,
    triggered: std::collections::BTreeSet<EventKey>,
    pub queue: BTreeMap<EventKey, Event>,
}
impl Events {
    /// Guest time of the nearest `EVFILT_TIMER` of this process.
    pub fn next_timer_ns(&self) -> Option<u64> {
        self.timers.values().map(|&(at, _)| at).min()
    }
}
impl Machine {
    pub(crate) fn close_descriptor(&mut self, fd: u32) -> bool {
        let Some(file) = self.files.open.get(&fd) else { return false; };
        if !self.events.queue.is_empty() {
            let queue = (file.name == "kqueue" && !self.files.open.iter().any(|(&other, f)|
                other != fd && std::rc::Rc::ptr_eq(f, file))).then(|| std::rc::Rc::as_ptr(file) as usize);
            let keep = |&(owner, ident, filter): &EventKey| {
                Some(owner) != queue && !(ident == u64::from(fd) && matches!(filter, -1 | -2 | -4))
            };
            self.events.queue.retain(|k,_| keep(k));
            self.events.vnode_seen.retain(|k,_| keep(k));
            if queue.is_some() {
                self.events.timers.retain(|k,_| keep(k));
                self.events.proc_seen.retain(|k,_| keep(k));
                self.events.triggered.retain(keep);
            }
        }
        self.files.close_for(fd, self.process.pid)
    }
    pub fn ready_event(&self, fd: u32) -> Option<(EventKey, i64)> {
        self.ready_events(fd).next()
    }
    pub(crate) fn kqueue_stat(&self, fd: u32) -> [u8; 108] {
        let mut stat = [0; 108];
        stat[4..6].copy_from_slice(&0o010000u16.to_le_bytes());
        stat[60..68].copy_from_slice(&(self.ready_events(fd).count() as u64).to_le_bytes());
        let stride: u32 = if self.files.open[&fd].wide_events.get() == Some(true) {48} else {20};
        stat[76..80].copy_from_slice(&stride.to_le_bytes());
        stat
    }
    fn ready_events(&self, fd: u32) -> impl Iterator<Item=(EventKey, i64)> + '_ {
        let owner = self.files.open.get(&fd).map(|f| std::rc::Rc::as_ptr(f) as usize);
        self.events.queue.iter().filter_map(move |(&key, ev)| {
            let (q, ident, filter) = key;
            if Some(q) != owner || ev.flags & 8 != 0 {
                return None;
            }
            let ident = ident as u32;
            let file = self.files.open.get(&ident);
            let data = match filter {
                -4 => {
                    let node = file?.node.as_ref()?.borrow();
                    let seen = self.events.vnode_seen.get(&key)?;
                    let mut changed = u32::from(node.revoked()) << 6;
                    for (i, count) in node.changes.iter().enumerate() {
                        if *count != seen[i] {changed |= 1 << i;}
                    }
                    let pending = changed & ev.fflags;
                    (pending != 0).then_some(pending)
                }
                -5 => {
                    let current = self.world.proc_events.borrow().get(&ident).copied().unwrap_or_default();
                    let seen = self.events.proc_seen.get(&key).copied().unwrap_or_default();
                    let mask = ev.fflags;
                    let pending = current.changes(seen) & mask;
                    (pending != 0).then_some(pending)
                }
                -7 => {
                    let &(at, period) = self.events.timers.get(&key)?;
                    let now = self.world.clock.elapsed().as_nanos() as u64;
                    (now >= at)
                        .then(|| (1 + (now - at) / period.max(1)).min(u64::from(u32::MAX)) as u32)
                }
                -10 => self
                    .events
                    .triggered
                    .contains(&key)
                    .then_some(0),
                -8 if self.rights.kind(ident) != Some("set") => Some(0),
                -8 => self.rights.readable(ident),
                -1 | -2 if file.is_some_and(|f| f.defunct.get()) => Some(0),
                -1 if file.is_some_and(|f| f.name == "/dev/tlinput") => {
                    let bytes=self.readable_input_bytes();
                    (bytes != 0).then_some(bytes)
                }
                #[cfg(target_os="macos")]
                -1|-2 if file.is_some_and(|f| f.host.borrow().is_some()) => file?.host.borrow().as_ref()?.ready(filter == -2),
                -1 if file.is_some_and(|f| f.pty.is_some()) => {
                    let pty = file?.pty.as_ref()?;
                    pty.readable().then(|| pty.available() as u32)
                }
                -2 if file.is_some_and(|f| f.pty.is_some()) => Some(1),
                -1 if file.is_some_and(|f| f.backlog.get().is_some()) => file
                    .map(|f| f.pending.borrow().len() as u32)
                    .filter(|n| *n != 0),
                -1 => file
                    .and_then(|f| f.endpoint.get())
                    .filter(|e| e.available() > 0 || e.closed())
                    .map(|e| e.available() as u32),
                -2 => file
                    .and_then(|f| f.endpoint.get())
                    .filter(|e| e.writable)
                    .map(|_| 1),
                _ => None,
            };
            data.map(|d| (key, if filter == -10 {ev.data} else {i64::from(d)}))
        })
    }
    pub fn deliver_events(&mut self, fd: u32, out: u32, cap: u32) -> Result<u32> {
        if cap == 0 {
            return Ok(0);
        }
        let Some((key, data)) = self.ready_event(fd) else {
            return Ok(0);
        };
        let mut record = self.events.queue[&key];
        let wide = self.files.open[&fd].wide_events.get() == Some(true);
        record.data = data;
        let ident = key.1 as u32;
        if key.2 == -8 && self.rights.kind(ident) != Some("set") {
            record.flags |= 0x8010;
        }
        if key.2 == -4 {
            record.fflags = data as u32;
            record.data = 0;
            let node = self.files.open[&ident].node.as_ref().unwrap().borrow();
            self.events.vnode_seen.insert(key,node.changes);
            if node.revoked() {record.flags |= 0x8010;}
        }
        if key.2 == -5 {
            let mask = record.fflags;
            let mut pending = data as u32;
            let mut value = 0;
            if pending & NOTE_EXIT != 0 && mask & NOTE_EXITSTATUS != 0 {
                pending |= NOTE_EXITSTATUS;
                value = self.world.exits.borrow().get(&ident).copied().unwrap_or(0);
            }
            if pending & NOTE_REAP != 0 || pending & NOTE_EXIT != 0 && mask & NOTE_REAP == 0 {
                record.flags |= 0x8010; // EV_ONESHOT | EV_EOF
            }
            record.fflags = pending;
            record.data = i64::from(value);
        }
        if key.2 == -8 && wide && self.rights.kind(ident) == Some("set") && record.fflags & 2 != 0 {
            let size = self.rights.queues.borrow()[&(data as u32)][0].bytes.len();
            let (Ok(buffer), Ok(capacity)) = (u32::try_from(record.ext[0]), u32::try_from(record.ext[1])) else {
                record.fflags = 0x10004008;
                record.data = 0;
                self.put(out, &record.encode(wide))?;
                return Ok(1);
            };
            record.fflags = self.receive_msg(buffer, capacity, ident, record.fflags)?.unwrap_or(0x10004003);
            record.ext[1] = size as u64;
            record.data = 0;
        }
        self.put(out, &record.encode(wide))?;
        if key.2 == -5 {
            self.events.proc_seen.insert(key,self.world.proc_events.borrow().get(&ident).copied().unwrap_or_default());
        }
        if record.flags & (0x20 | 0x10) != 0 {self.events.triggered.remove(&key);}
        if let Some((next, period)) = self.events.timers.get_mut(&key) {
            *next = next.saturating_add(period.saturating_mul(data as u64));
        }
        if record.flags & 128 != 0 {
            self.events.queue.get_mut(&key).unwrap().flags |= 8;
        }
        if record.flags & 16 != 0 {
            self.events.proc_seen.remove(&key);
            self.events.timers.remove(&key);
            self.events.vnode_seen.remove(&key);
            self.events.queue.remove(&key);
        }
        Ok(1)
    }
    pub fn kevent(
        &mut self,
        fd: u32,
        changes: u32,
        n: u32,
        out: u32,
        capacity: u32,
        timeout: u32,
    ) -> Result<(u32, bool)> {
        self.kevent_records(fd, changes, n, out, capacity, timeout, false)
    }
    pub fn kevent_records(&mut self, fd: u32, changes: u32, n: u32, out: u32, capacity: u32,
        timeout: u32, wide: bool) -> Result<(u32, bool)> {
        let Some(file) = self.files.open.get(&fd).filter(|file| file.name == "kqueue") else {return Ok((9,true));};
        if n > 65536 || capacity > 65536 || file.wide_events.get().is_some_and(|mode| mode != wide) {return Ok((22,true));}
        let queue = std::rc::Rc::as_ptr(file) as usize;
        file.wide_events.set(Some(wide));
        let stride = if wide {48} else {20};
        let Ok(records) = self.read(changes, n as usize * stride) else {return Ok((14,true));};
        let mut receipts = 0;
        for raw in records.chunks_exact(stride) {
            let event = Event::decode(raw);
            let (ident, filter, flags) = (event.ident as u32, event.filter, event.flags);
            let key = (queue, event.ident, filter);
            let mut err = 0u32;
            if !matches!(filter, -1 | -2 | -4 | -5 | -6 | -7 | -8 | -10) {
                // Report unavailable filters when registering them. CoreFoundation
                // chooses its event source from the result of this call.
                err = 22;
            } else if flags & 2 != 0 {
                self.events.timers.remove(&key);
                self.events.triggered.remove(&key);
                self.events.vnode_seen.remove(&key);
                self.events.proc_seen.remove(&key);
                if self.events.queue.remove(&key).is_none() {
                    err = 2
                }
            } else if flags & 1 != 0 {
                let mut ev = event;
                if filter == -8 && !self.events.queue.contains_key(&key) {
                    err = match self.rights.kind(ident) { Some("set") => 0, Some(_) => 45, None => 2 };
                }
                if filter == -4 {
                    match self.files.open.get(&ident) {
                        Some(file) if file.node.is_some() => {self.events.vnode_seen.entry(key).or_insert_with(|| file.node.as_ref().unwrap().borrow().changes);}
                        Some(_) => err = 22,
                        None => err = 9,
                    }
                }
                if filter == -5 {
                    let mask = event.fflags;
                    let current = self.world.proc_events.borrow().get(&ident).copied().unwrap_or_default();
                    if mask & 7 != 0 {err = 45;}
                    else if ident != self.process.pid && !self.world.parents.borrow().contains_key(&ident) && !self.world.records.borrow().contains_key(&ident) || current.exited {err = 3;}
                    else if mask & (NOTE_EXIT|NOTE_EXITSTATUS) == (NOTE_EXIT|NOTE_EXITSTATUS) && self.world.parents.borrow().get(&ident) != Some(&self.process.pid) {err = 13;}
                    else {self.events.proc_seen.entry(key).or_insert(current); ev.flags |= 0x20;}
                }
                if filter == -7 {
                    let ff = event.fflags;
                    let val = event.data;
                    let unit = match ff & 7 {
                        0 => 1_000_000,
                        1 => 1_000_000_000,
                        2 => 1000,
                        4 => 1,
                        _ => 0,
                    };
                    if val < 0 || unit == 0 {
                        err = 22;
                    } else {
                        let duration = (val as u64).saturating_mul(unit).max(1);
                        let mut delay = duration;
                        if ff & 8 != 0 {
                            let epoch = self.world.clock.calendar()
                                .duration_since(std::time::UNIX_EPOCH)?
                                .as_nanos() as u64;
                            delay = duration.saturating_sub(epoch);
                            ev.flags |= 16;
                        }
                        ev.flags |= 32;
                        self.events.timers.insert(
                            key,
                            ((self.world.clock.elapsed().as_nanos() as u64).saturating_add(delay), duration),
                        );
                    }
                }
                if matches!(filter, -1 | -2) && !self.files.open.contains_key(&ident) {
                    err = 9;
                }
                if err == 0 {
                    self.events.queue.insert(key, ev);
                }
            } else if !self.events.queue.contains_key(&key) {
                err = 2
            }
            if err == 0
                && let Some(ev) = self.events.queue.get_mut(&key)
            {
                if flags & 4 != 0 {
                    ev.flags &= !8;
                }
                if flags & 8 != 0 {
                    ev.flags |= 8;
                }
                if filter == -10 && event.fflags & 0x01000000 != 0 {
                    self.events.triggered.insert(key);
                }
            }
            if err != 0 || flags & 64 != 0 {
                if receipts == capacity {
                    if err != 0 {
                        return Ok((err, true));
                    }
                    break;
                }
                let mut ev = event;
                ev.flags = 0x4000;
                ev.data = i64::from(err);
                let Some(at) = out.checked_add(stride as u32 * receipts) else {return Ok((14,true));};
                if self.put(at, &ev.encode(wide)).is_err() {return Ok((14,true));}
                receipts += 1;
            }
        }
        if receipts == 0 && capacity != 0 {
            let deadline = self.deadline(timeout, false)?;
            let wait = crate::threads::Wait::Events(fd, out, capacity, deadline);
            if let Some(v) = self.poll_wait(&wait)? {
                return Ok(v);
            }
            self.block_io(wait);
        }
        Ok((receipts, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::OpenFile, macho::map, pack::Pack};
    use std::{path::Path,rc::Rc};

    #[test]
    fn descriptor_reuse_does_not_deliver_a_retired_callback() -> Result<()> {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        let file = Rc::new(OpenFile::new("kqueue", 0));
        let queue = m.files.insert(file.clone(), 0).unwrap();
        let alias = m.files.insert(file, 0).unwrap();
        let (rd, wr) = m.files.pair(false).unwrap();
        let note = Event { ident: rd.into(), filter: -1, flags: 1, fflags: 0, data: 0, udata: 0x1234, ext: [0;2] };
        m.put(0x2000,&note.encode(false))?;
        assert_eq!(m.kevent(queue,0x2000,1,0,0,0)?,(0,false));
        assert!(m.close_descriptor(queue));
        m.files.open[&wr].endpoint.get().unwrap().write(b"a").unwrap();
        assert_eq!(m.deliver_events(alias,0x2100,1)?,1);
        assert_eq!(m.u32(0x2110)?,0x1234);
        let replacement = m.files.open[&rd].clone();
        assert!(m.close_descriptor(rd));
        m.files.open.insert(rd, replacement);
        assert_eq!(m.deliver_events(alias,0x2100,1)?,0);
        Ok(())
    }
    #[test]
    fn wide_user_event_round_trips_the_full_record() -> Result<()> {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        let q = m.files.insert(Rc::new(OpenFile::new("kqueue", 0)),0).unwrap();
        let record = Event { ident: 1 << 40, filter: -10, flags: 0x21, fflags: 0x01000000,
            data: -0x1_0000_1234, udata: u64::MAX-5, ext: [1 << 50, 2 << 40] };
        m.put(0x2000, &record.encode(true))?;
        assert_eq!(m.kevent_records(q,0x2000,1,0x2100,1,0,true)?,(1,false));
        let got = Event::decode(&m.read(0x2100,48)?);
        assert_eq!((got.ident, got.data, got.udata, got.ext), (record.ident, record.data, record.udata, record.ext));
        assert_eq!(m.deliver_events(q,0x2100,1)?,0);
        assert_eq!(m.kevent(q,0,0,0,0,0)?, (22,true));
        Ok(())
    }
    #[test]
    fn fstat_reports_kqueue_record_width_and_pending_events() -> Result<()> {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        for wide in [false, true] {
            let q = m.files.insert(Rc::new(OpenFile::new("kqueue", 2)), 0).unwrap();
            let event = Event { ident: 1, filter: -10, flags: 0x21, fflags: 0x01000000, data: 0, udata: 0, ext: [0;2] };
            m.put(0x2000, &event.encode(wide))?;
            assert_eq!(m.kevent_records(q, 0x2000, 1, 0, 0, 0, wide)?, (0, false));
            for count in [1u64, 0] {
                crate::machine::set(&mut m.vm.cpu, 0, q);
                crate::machine::set(&mut m.vm.cpu, 1, 0x2200);
                m.syscall(339)?;
                let mut expected = [0; 108];
                expected[4..6].copy_from_slice(&0o010000u16.to_le_bytes());
                expected[60..68].copy_from_slice(&count.to_le_bytes());
                expected[76] = if wide {48} else {20};
                assert_eq!(m.read(0x2200, 108)?, expected);
                assert_eq!(m.deliver_events(q, 0x2100, 1)?, count as u32);
            }
        }
        Ok(())
    }
    #[test]
    fn vnode_watch_delivers_new_changes_to_file_and_parent_once() -> Result<()> {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        let q = m.files.insert(Rc::new(OpenFile::new("kqueue", 0)), 0).unwrap();
        let directory = m.pack.create("/prefs", "d", 0o755).unwrap();
        let file = m.pack.create("/prefs/settings", "f", 0o644).unwrap();
        let initial_times = file.borrow().times.unwrap();
        assert_ne!(initial_times[3], 0);
        m.world.clock.advance(std::time::Duration::from_secs(1));
        for (node, mask) in [(directory, 2), (file.clone(), 7)] {
            let mut open = OpenFile::new("watch", 0);
            open.node = Some(node);
            let fd = m.files.insert(Rc::new(open), 0).unwrap();
            let watch = Event { ident: fd.into(), filter: -4, flags: 0x21, fflags: mask,
                data: 0, udata: fd.into(), ext: [0; 2] };
            m.put(0x2000, &watch.encode(true))?;
            assert_eq!(m.kevent_records(q, 0x2000, 1, 0, 0, 0, true)?, (0, false));
        }
        assert_eq!(m.deliver_events(q, 0x2100, 1)?, 0);
        m.pack.write_node(&file, 0, b"on")?;
        let written = file.borrow().times.unwrap();
        assert_eq!(written[1], initial_times[1] + 1);
        assert_eq!(written[3], initial_times[3]);
        assert_eq!(m.deliver_events(q, 0x2100, 1)?, 1);
        assert_eq!(Event::decode(&m.read(0x2100, 48)?).fflags, 6);
        assert_eq!(m.deliver_events(q, 0x2100, 1)?, 0);
        m.pack.unlink("/prefs/settings", false).unwrap();
        let mut delivered = Vec::new();
        while m.deliver_events(q, 0x2100, 1)? != 0 {
            delivered.push(Event::decode(&m.read(0x2100, 48)?).fflags);
            assert!(delivered.len() <= 2);
        }
        delivered.sort_unstable();
        assert_eq!(delivered, [1, 2]);
        Ok(())
    }
    #[test]
    fn an_exec_before_the_watch_is_visible_in_the_process_record() -> Result<()> {
        // SpringBoard's order: register NOTE_EXEC, read KERN_PROC_PID, wait only without P_EXEC.
        let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        let base = m.allocate(4096, 3)?;
        let pid = 77;
        m.world.records.borrow_mut().insert(pid, (m.process.clone(), "/Applications/MobilePhone.app/MobilePhone".into()));
        let flags = |m: &mut Machine| -> Result<u32> {
            m.put(base, &[1u32, 14, 1, pid].map(u32::to_le_bytes).concat())?;
            m.put(base + 64, &492u32.to_le_bytes())?;
            assert_eq!(m.sysctl([base, 4, base + 128, base + 64, 0, 0])?, 0);
            m.u32(base + 128 + 16)
        };
        assert_eq!(flags(&mut m)? & 0x4000, 0, "forked, not yet executed");
        m.world.proc_events.borrow_mut().entry(pid).or_default().execs += 1;
        assert_eq!(flags(&mut m)? & 0x4000, 0x4000);
        Ok(())
    }

    #[test]
    fn process_watch_reports_exec_exit_status_and_reap_in_order() -> Result<()> {
        let mut m=Machine::empty(Pack::empty(),&Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),"/probe",false)?;
        map(&mut m.vm.cpu,0x2000,4096,3)?;
        let q=m.files.insert(Rc::new(OpenFile::new("kqueue",0)),0).unwrap();
        let pid=123u32;
        m.world.parents.borrow_mut().insert(pid,m.process.pid);
        let mut record=[0;20];record[0..4].copy_from_slice(&pid.to_le_bytes());
        record[4..6].copy_from_slice(&(-5i16).to_le_bytes());record[6]=1;
        record[8..12].copy_from_slice(&(NOTE_EXEC|NOTE_EXIT|NOTE_REAP|NOTE_EXITSTATUS).to_le_bytes());
        m.put(0x2000,&record)?;
        assert_eq!(m.kevent(q,0x2000,1,0,0,0)?,(0,false));
        m.world.proc_events.borrow_mut().entry(pid).or_default().execs+=1;
        assert_eq!(m.deliver_events(q,0x2100,1)?,1);
        assert_eq!(m.u32(0x2108)?,NOTE_EXEC);
        m.world.exits.borrow_mut().insert(pid,7 << 8);
        m.world.proc_events.borrow_mut().get_mut(&pid).unwrap().exited=true;
        assert_eq!(m.deliver_events(q,0x2100,1)?,1);
        assert_eq!(m.u32(0x2108)?,NOTE_EXIT|NOTE_EXITSTATUS);
        assert_eq!(m.u32(0x210c)?,7<<8);
        m.world.proc_events.borrow_mut().get_mut(&pid).unwrap().reaped=true;
        assert_eq!(m.deliver_events(q,0x2100,1)?,1);
        assert_eq!(m.u32(0x2108)?,NOTE_REAP);
        assert_eq!(m.deliver_events(q,0x2100,1)?,0);
        Ok(())
    }
}
