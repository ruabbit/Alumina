use crate::{
    machine::{Machine, reg, set},
    macho::word,
};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::{cell::RefCell, collections::VecDeque, rc::Rc};
#[derive(Clone,Copy)]
struct PortWatch { notify: u32, send_possible: bool, armed: bool }
#[derive(Default)]
struct SendState { references: u64, make_count: u32, notify: Option<u32>, status_flags: u32, importance_owner: Option<u32> }

#[derive(Default)]
struct SendRights {
    ports: BTreeMap<u32, SendState>,
    notifications: Vec<(u32, u32)>,
}

impl SendRights {
    fn add(&mut self, name: u32, count: u32, make: bool) {
        if let Some(port) = self.ports.get_mut(&name) {
            port.references += u64::from(count);
            if make { port.make_count = port.make_count.wrapping_add(1); }
        }
    }
    fn remove(&mut self, name: u32, count: u32) {
        if let Some(port) = self.ports.get_mut(&name) {
            let before = port.references;
            port.references = before.saturating_sub(count.into());
            if before > 0 && port.references == 0 && let Some(dest) = port.notify.take() {
                self.notifications.push((dest, port.make_count));
            }
        }
    }
    fn request(&mut self, name: u32, dest: u32, sync: u32) -> Option<u32> {
        let port = self.ports.get_mut(&name)?;
        let previous = port.notify.take();
        if dest != 0 {
            if port.references == 0 && port.make_count >= sync {
                self.notifications.push((dest, port.make_count));
            } else { port.notify = Some(dest); }
        }
        previous
    }
}

// An undelivered message holds its send rights even after the sending task exits.
struct MessageSends { ledger: Rc<RefCell<SendRights>>, names: Vec<u32> }
impl Drop for MessageSends {
    fn drop(&mut self) {
        let mut ledger = self.ledger.borrow_mut();
        for name in &self.names { ledger.remove(*name, 1); }
    }
}

#[derive(Clone)]
pub(crate) enum PortObject {
    File(Rc<crate::files::OpenFile>),
    Surface(crate::display::Surface),
}

impl PortObject {
    fn kind(&self) -> &'static str {
        match self { Self::File(_) => "fileport", Self::Surface(_) => "surfacePort" }
    }
}

#[derive(Default, Clone)]
pub struct Ports {
    pub(crate) memory_entries: Rc<RefCell<BTreeMap<u32,crate::remap::MemoryEntry>>>,
    policies: BTreeMap<(u32, u32), Vec<u32>>,
    pub devices: crate::io_service::Devices,
    pub(crate) port_objects: BTreeMap<u32, PortObject>,
    catalog: Rc<RefCell<BTreeMap<u32, &'static str>>>,
    owns: std::collections::BTreeSet<u32>,
    owns_bloom: [u64; 4],
    // The most recent receive port allocated in this task (Ports is per
    // task; the pid is recorded so a reader can prove the port belongs to
    // the caller) and still owned, with the thread that allocated it so a
    // reader can tell a same-task allocation made on another thread apart.
    // iOS 5's IOKit listens for interest notifications on the port
    // IONotificationPortCreate makes right before registering, and does not
    // name it in the request.
    last_receive_port: std::collections::BTreeMap<(u32, u32), (u64, u32)>,
    receive_alloc_seq: u64,
    // The receive port IONotificationPortCreate made on each thread: the
    // mach_port_allocate whose saved caller return address is the one
    // inside IONotificationPortCreate (9B206: 0x33e8a253, i.e. the LR pushed
    // by mach_port_allocate's five-register prologue). iOS 5 listens for
    // interest notifications on this port (or the port set it joins) and
    // does not name it in the registration request.
    ionotification_port: std::collections::BTreeMap<(u32, u32), (u64, u32)>,
    pub(crate) owner_pid: std::cell::Cell<u32>,
    owner_tid: std::cell::Cell<u32>,
    pointer_hint: Rc<std::cell::Cell<Option<PointerHint>>>,
    rpc_boost: Rc<std::cell::Cell<[(u32, Option<std::time::Instant>); 4]>>,
    touch_target: Rc<std::cell::Cell<Option<(u32, u32)>>>,
    touch_consumed: Rc<std::cell::Cell<Option<(u32, u32, std::time::Duration)>>>,
    notify: BTreeMap<(u32, u32), u32>,
    backups: Rc<RefCell<BTreeMap<u32, u32>>>,
    dead_credits: Rc<RefCell<BTreeMap<(u32,u32),u32>>>,
    death_watchers: Rc<RefCell<BTreeMap<(u32,u32),PortWatch>>>,
    timers: BTreeMap<u32, (u64, bool)>,
    destroyed: Rc<RefCell<std::collections::BTreeSet<u32>>>,
    refs: BTreeMap<u32, u32>,
    send_rights: Rc<RefCell<SendRights>>,
    task_pids: Rc<RefCell<BTreeMap<u32, u32>>>,
    // A task-self name is local to its IPC space. Its transferable object is unique.
    self_name: Option<u32>,
    self_object: Option<u32>,
    once: BTreeMap<u32, u32>,
    pub(crate) registry: BTreeMap<u32, usize>,
    pub registered: [u32; 3],
    pub bootstrap: Option<u32>,
    pub queues: Rc<RefCell<BTreeMap<u32, PortQueue>>>,
    semaphore_owner: BTreeMap<u32, u32>,
    counts: Rc<RefCell<BTreeMap<u32, u32>>>,
    seq: BTreeMap<u32, u32>,
    names: BTreeMap<u32, &'static str>,
    next: Rc<std::cell::Cell<u32>>,
    contexts: Rc<RefCell<BTreeMap<u32, u64>>>,
    limits: Rc<RefCell<BTreeMap<u32, u32>>>,
    members: BTreeMap<(u32, u32), u64>,
}
// A port set dequeues ready members in FIFO order, moving a selected member
// to the back. The same receive right can belong to multiple independent sets.
fn ready_order() -> u64 {
    thread_local! { static ORDER: std::cell::Cell<u64> = const {std::cell::Cell::new(0)}; }
    ORDER.with(|n| { let next=n.get()+1; n.set(next); next })
}
const POINTER_BOOST_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);
// UIKit handles a received pointer on a later run-loop turn and runs bounce-back
// / scroll animations across multiple frames. Keep foreground UI scheduled through
// that animation window, subject to the original safety deadline.
const POINTER_BOOST_GRACE: std::time::Duration = std::time::Duration::from_millis(2000);
// Short Mach priority-inheritance window when a boosted UI process sends a
// synchronous RPC (or message carrying a reply/port right) to a helper daemon.
const RPC_BOOST_TTL: std::time::Duration = std::time::Duration::from_millis(50);
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PointerHint {
    dest: u32,
    forwarded: Option<u32>,
    pid: u32,
    since: std::time::Instant,
    grace_until: Option<std::time::Instant>,
}
#[derive(Clone, Copy)]
pub(crate) struct ActiveBoostTargets {
    hint_pid: u32,
    ports: [u32; 6],
    len: usize,
}
impl Ports {
    #[inline(always)]
    fn owns_bloom_bits(port: u32) -> (usize, u64, usize, u64) {
        let h1 = (port.wrapping_mul(0x9e37_79b1) >> 24) as usize;
        let h2 = (port.wrapping_mul(0x85eb_ca77) >> 24) as usize;
        (h1 >> 6, 1u64 << (h1 & 63), h2 >> 6, 1u64 << (h2 & 63))
    }
    #[inline]
    fn insert_owned(&mut self, port: u32) -> bool {
        let inserted = self.owns.insert(port);
        if inserted {
            let (w1, m1, w2, m2) = Self::owns_bloom_bits(port);
            self.owns_bloom[w1] |= m1;
            self.owns_bloom[w2] |= m2;
        }
        inserted
    }
    fn remove_owned(&mut self, port: u32) -> bool {
        if !self.owns.remove(&port) {
            return false;
        }
        let mut bloom = [0u64; 4];
        for &p in &self.owns {
            let (w1, m1, w2, m2) = Self::owns_bloom_bits(p);
            bloom[w1] |= m1;
            bloom[w2] |= m2;
        }
        self.owns_bloom = bloom;
        true
    }
    #[inline(always)]
    pub(crate) fn owns_port(&self, port: u32) -> bool {
        let (w1, m1, w2, m2) = Self::owns_bloom_bits(port);
        if (self.owns_bloom[w1] & m1) == 0 || (self.owns_bloom[w2] & m2) == 0 {
            return false;
        }
        self.owns.contains(&port)
    }
    #[inline]
    pub(crate) fn active_boost_targets(
        &self,
        hint: &PointerHint,
        now: std::time::Instant,
    ) -> ActiveBoostTargets {
        let mut ports = [0u32; 6];
        ports[0] = hint.dest;
        let mut len = 1usize;
        if let Some(fwd) = hint.forwarded
            && fwd != hint.dest
        {
            ports[len] = fwd;
            len += 1;
        }
        for (port, until) in self.rpc_boost.get() {
            if until.is_some_and(|u| now < u) && !ports[..len].contains(&port) {
                ports[len] = port;
                len += 1;
            }
        }
        ActiveBoostTargets {
            hint_pid: hint.pid,
            ports,
            len,
        }
    }
    #[inline]
    pub(crate) fn owns_boost_targets(&self, targets: &ActiveBoostTargets, pid: u32) -> bool {
        if pid != 0 && pid == targets.hint_pid {
            return true;
        }
        for &port in &targets.ports[..targets.len] {
            if self.owns_port(port) {
                return true;
            }
        }
        false
    }
    #[inline]
    pub(crate) fn arm_touch_target(&self, port: u32, sender_pid: u32) {
        self.touch_target.set(Some((port, sender_pid)));
        self.touch_consumed.set(None);
    }
    #[inline]
    pub(crate) fn is_touch_target(&self, port: u32, sender_pid: u32) -> bool {
        self.touch_target.get() == Some((port, sender_pid))
    }
    #[inline]
    pub(crate) fn record_touch_consumed(&self, port: u32, sender_pid: u32, at: std::time::Duration) {
        if self.touch_target.get() == Some((port, sender_pid)) {
            self.touch_consumed.set(Some((port, sender_pid, at)));
        }
    }
    #[inline]
    pub(crate) fn touch_consumed_at(&self, port: u32, sender_pid: u32) -> Option<std::time::Duration> {
        match self.touch_consumed.get() {
            Some((p, pid, at)) if p == port && pid == sender_pid => Some(at),
            _ => None,
        }
    }
    #[inline]
    pub(crate) fn peek_pointer_hint(&self) -> Option<PointerHint> {
        self.pointer_hint.get()
    }
    pub(crate) fn active_pointer_hint(&self) -> Option<PointerHint> {
        let mut hint = self.pointer_hint.get()?;
        let now = std::time::Instant::now();
        let destroyed = self.destroyed.borrow();
        if now.saturating_duration_since(hint.since) >= POINTER_BOOST_WINDOW
            || destroyed.contains(&hint.dest)
        {
            drop(destroyed);
            self.pointer_hint.set(None);
            return None;
        }
        if hint.forwarded.is_some_and(|fwd| destroyed.contains(&fwd)) {
            hint.forwarded = None;
            self.pointer_hint.set(Some(hint));
        }
        drop(destroyed);
        let queues = self.queues.borrow();
        let queued_primary = queues.get(&hint.dest).is_some_and(|queue| {
            queue.iter().any(|env| crate::input::TouchDelivery::is_device_event(env, hint.pid))
        });
        let queued_forwarded = hint.forwarded.is_some_and(|fwd| {
            queues.get(&fwd).is_some_and(|queue| {
                queue.iter().any(|env| env.bytes.get(20..24) == Some(&123u32.to_le_bytes()))
            })
        });
        drop(queues);
        if queued_primary || queued_forwarded {
            if hint.grace_until.is_some() {
                hint.grace_until = None;
                self.pointer_hint.set(Some(hint));
            }
            return Some(hint);
        }
        if let Some(deadline) = hint.grace_until {
            if now >= deadline {
                self.pointer_hint.set(None);
                return None;
            }
        } else {
            hint.grace_until = Some((now + POINTER_BOOST_GRACE).min(hint.since + POINTER_BOOST_WINDOW));
            self.pointer_hint.set(Some(hint));
        }
        Some(hint)
    }
    pub(crate) fn owns_pointer_target(&self, hint: &PointerHint, pid: u32, now: std::time::Instant) -> bool {
        let targets = self.active_boost_targets(hint, now);
        self.owns_boost_targets(&targets, pid)
    }
    pub(crate) fn is_pointer_boosted(&self, pid: u32) -> bool {
        let Some(hint) = self.active_pointer_hint() else {
            return false;
        };
        self.owns_pointer_target(&hint, pid, std::time::Instant::now())
    }
    pub(crate) fn grant_rpc_boost(&self, dest: u32, now: std::time::Instant) {
        let deadline = now + RPC_BOOST_TTL;
        let mut slots = self.rpc_boost.get();
        if let Some(slot) = slots.iter_mut().find(|(p, _)| *p == dest) {
            slot.1 = Some(deadline);
        } else if let Some(slot) = slots.iter_mut().find(|(_, u)| u.is_none_or(|t| now >= t)) {
            *slot = (dest, Some(deadline));
        } else {
            slots.rotate_left(1);
            slots[slots.len() - 1] = (dest, Some(deadline));
        }
        self.rpc_boost.set(slots);
    }
    #[cfg(test)]
    pub(crate) fn defer_for_pointer_event(&self) -> bool {
        let Some(hint) = self.active_pointer_hint() else {
            return false;
        };
        !self.owns_pointer_target(&hint, self.owner_pid.get(), std::time::Instant::now())
    }
}
#[derive(Default)]
pub struct PortQueue { messages: VecDeque<Envelope>, posted: u64 }
impl PortQueue {
    fn push_back(&mut self, message: Envelope) {
        if self.messages.is_empty() { self.posted=ready_order(); }
        self.messages.push_back(message);
    }
    fn pop_front(&mut self) -> Option<Envelope> { self.messages.pop_front() }
}
impl std::ops::Deref for PortQueue {
    type Target=VecDeque<Envelope>;
    fn deref(&self)->&Self::Target { &self.messages }
}
#[derive(Clone)]
pub struct Envelope {
    timer_expiration: bool,
    _sends: Option<Rc<MessageSends>>,
    // MOVE_RECEIVE descriptors belong to the message until successful copyout.
    receive_rights: Box<[u32]>,
    port_objects: BTreeMap<u32, PortObject>,
    pub bytes: Vec<u8>,
    pub(crate) regions: Vec<(usize, crate::ool::Transfer)>,
    pub audit: [u32; 8],
}
impl Ports {
    pub(crate) fn enqueue_kernel(&self, port: u32, words_: Vec<u32>) {
        self.enqueue_kernel_with_rights(port, words_, Box::default());
    }
    pub(crate) fn enqueue_location_sim(&self, port: u32, msg: crate::location_sim::SimMigMessage) -> bool {
        if self.destroyed.borrow().contains(&port) {
            return false;
        }
        self.queues.borrow_mut().entry(port).or_default().push_back(Envelope {
            timer_expiration: false,
            _sends: None,
            receive_rights: Box::default(),
            port_objects: Default::default(),
            bytes: msg.bytes,
            regions: msg.regions,
            audit: msg.audit,
        });
        crate::threads::record_mach_wake(port);
        true
    }
    fn enqueue_kernel_with_rights(&self, port: u32, words_: Vec<u32>, receive_rights: Box<[u32]>) {
        if !self.destroyed.borrow().contains(&port) {
            self.queues.borrow_mut().entry(port).or_default().push_back(Envelope {
                timer_expiration: false,
                _sends: None,
                receive_rights,
                port_objects: Default::default(), bytes: words(&words_), regions: vec![], audit: [0; 8],
            });
            crate::threads::record_mach_wake(port);
        }
    }
    fn relinquish_receive(&mut self, name: u32) {
        if !self.remove_owned(name) {return;}
        self.members.retain(|&(_, member), _| member != name);
        self.dispose_receive_rights(vec![name]);
    }
    fn notify_writable(&self, name: u32) {
        let limit = self.limits.borrow().get(&name).copied().unwrap_or(5) as usize;
        if self.queues.borrow().get(&name).is_some_and(|messages| messages.len() >= limit) {return;}
        let mut ready = Vec::new();
        self.death_watchers.borrow_mut().retain(|&(watched,_),watch| {
            if watched == name && watch.send_possible && watch.armed {ready.push(watch.notify); false} else {true}
        });
        for dest in ready {self.enqueue_kernel(dest,vec![18<<8,36,0,dest,0,66,0,1,name]);}
    }
    fn port_died(&mut self, name: u32) {
        let mut pending = Vec::new();
        self.destroy_port(name, &mut pending);
        self.dispose_receive_rights(pending);
    }
    fn dispose_receive_rights(&mut self, mut pending: Vec<u32>) {
        while let Some(name) = pending.pop() {
            let backup = self.backups.borrow_mut().remove(&name);
            if let Some(port) = backup.filter(|p| *p != name && !self.destroyed.borrow().contains(p)) {
                self.enqueue_kernel_with_rights(port, vec![0x80001200, 40, 0, port, 0, 69, 1, name, 0, 16 << 16], Box::new([name]));
            } else {
                self.destroy_port(name, &mut pending);
            }
        }
    }
    fn destroy_port(&mut self, name: u32, pending: &mut Vec<u32>) {
        if !self.destroyed.borrow_mut().insert(name) {return;}
        self.contexts.borrow_mut().remove(&name);
        let abandoned = self.send_rights.borrow_mut().ports.remove(&name).and_then(|port| port.notify);
        if let Some(dest) = abandoned { self.enqueue_kernel(dest, vec![18 << 8,24,0,dest,0,71]); }
        if let Some(queue) = self.queues.borrow_mut().remove(&name) {
            for message in queue.messages {
                pending.extend(message.receive_rights.into_vec());
            }
        }
        let mut destinations = Vec::new();
        self.death_watchers.borrow_mut().retain(|&(watched,pid), notify| {
            if watched == name {destinations.push((pid,notify.notify)); false} else {true}
        });
        for (pid,dest) in destinations {
            *self.dead_credits.borrow_mut().entry((name,pid)).or_default() += 1;
            self.enqueue_kernel(dest, vec![18 << 8,36,0,dest,0,72,0,1,name]);
        }
    }
    pub(crate) fn release_receive_rights(&mut self, pid: u32) {
        for port in self.send_rights.borrow_mut().ports.values_mut() {
            if port.importance_owner == Some(pid) {
                port.importance_owner = None;
                port.status_flags &= !0x20;
            }
        }
        self.death_watchers.borrow_mut().retain(|&(_,owner),_| owner != pid);
        self.dead_credits.borrow_mut().retain(|&(_,owner),_| owner != pid);
        let task = self.task_pids.borrow().iter().find_map(|(&port,&owner)| (owner == pid).then_some(port));
        if let Some(port) = task {self.port_died(port);}

        for (&name, &count) in &self.refs { self.send_rights.borrow_mut().remove(name, count); }
        for alias in self.once.keys().copied().collect::<Vec<_>>() { self.release_once(alias); }
        let owned: Vec<_> = self.owns.iter().copied().collect();
        for name in owned { self.relinquish_receive(name); }
    }
    pub fn discard_fileport(&mut self, name: u32) {
        self.names.remove(&name);
        self.refs.remove(&name);
        self.catalog.borrow_mut().remove(&name);
    }
    pub fn kind(&self, name: u32) -> Option<&'static str> {
        self.names.get(&name).copied()
    }
    pub(crate) fn can_receive(&self, name: u32) -> bool {
        self.kind(name)==Some("set") || self.owns.contains(&name)
    }
    /// The receive port this task (pid) allocated most recently and still owns,
    /// whichever thread made the allocation.
    pub(crate) fn last_receive_port(&self, pid: u32) -> Option<u32> {
        self.last_receive_port
            .iter()
            .filter(|((owner, _), _)| *owner == pid)
            .max_by_key(|(_, (seq, _))| *seq)
            .and_then(|(_, (_, port))| self.owns.contains(port).then_some(*port))
    }
    /// The receive port this task (pid) allocated most recently on the given
    /// thread and still owns. Allocations made on other threads of the same
    /// task do not count.
    pub(crate) fn last_receive_port_in_thread(&self, pid: u32, tid: u32) -> Option<u32> {
        self.last_receive_port
            .get(&(pid, tid))
            .and_then(|(_, port)| self.owns.contains(port).then_some(*port))
    }
    /// Records which thread the next receive allocation belongs to.
    pub(crate) fn set_owner_tid(&self, tid: u32) {
        self.owner_tid.set(tid);
    }
    /// The port IONotificationPortCreate allocated on the given thread of
    /// the given task, if it is still owned.
    pub(crate) fn ionotification_port(&self, pid: u32, tid: u32) -> Option<u32> {
        self.ionotification_port
            .get(&(pid, tid))
            .and_then(|(_, port)| self.owns.contains(port).then_some(*port))
    }
    /// The task's most recent IONotificationPortCreate port on any thread, if
    /// it is still owned (for registrations made from a thread that did not
    /// create its own port).
    pub(crate) fn ionotification_port_for_task(&self, pid: u32) -> Option<u32> {
        self.ionotification_port
            .iter()
            .filter(|((owner, _), _)| *owner == pid)
            .filter(|(_, (_, port))| self.owns.contains(port))
            .max_by_key(|(_, (seq, _))| *seq)
            .map(|(_, (_, port))| *port)
    }
    /// Marks the most recent receive allocation as IONotificationPortCreate's.
    pub(crate) fn mark_ionotification_port(&mut self) {
        let key = (self.owner_pid.get(), self.owner_tid.get());
        let Some((_, port)) = self.last_receive_port.get(&key) else { return };
        let seq = self.receive_alloc_seq;
        self.ionotification_port.insert(key, (seq, *port));
    }
    pub fn forked(&self, pid:u32) -> Self {
        let mut child = Self {
            catalog: self.catalog.clone(),
            contexts: self.contexts.clone(),
            backups: self.backups.clone(),
            dead_credits: self.dead_credits.clone(),
            death_watchers: self.death_watchers.clone(),
            destroyed: self.destroyed.clone(),
            queues: self.queues.clone(),
            pointer_hint: self.pointer_hint.clone(),
            rpc_boost: self.rpc_boost.clone(),
            touch_target: self.touch_target.clone(),
            touch_consumed: self.touch_consumed.clone(),
            next: self.next.clone(),
            limits: self.limits.clone(),
            send_rights: self.send_rights.clone(),
            task_pids: self.task_pids.clone(),
            memory_entries: self.memory_entries.clone(),
            counts: self.counts.clone(),
            bootstrap: self.bootstrap,
            registered: self.registered,
            ..Default::default()
        };
        child.owner_pid.set(pid);
        if self.self_name.is_some() {
            let local=child.next_name();
            child.self_name=Some(local);
            child.ensure_self_object(pid);
            child.names.insert(local,"task");
            child.refs.insert(local,1);
            // Existing cached task-self names still denote this task after fork.
            // A port sent to another space always carries the canonical object.
            for (&name, &kind) in &self.names {
                if kind=="task" {child.names.insert(name,"task");child.refs.insert(name,1);}
            }
        }
        for (&n, &kind) in &self.names {
            if kind == "host"
                || kind == "bootstrap"
                || Some(n) == self.bootstrap
                || self.registered.contains(&n)
            {
                child.names.insert(n, kind);
                if kind == "receive" && self.refs.get(&n).copied().unwrap_or(0) != 0 {
                    child.refs.insert(n, 1);
                    self.send_rights.borrow_mut().add(n,1,false);
                }
            }
        }
        child
    }
    pub fn trace_queues(&self) {
        for (&p, q) in self
            .queues
            .borrow()
            .iter()
            .filter(|(p, q)| !q.is_empty() && self.owns.contains(p))
        {
            eprintln!(
                "  port={p:x} queued={} first_id={:?} member_of={:x?}",
                q.len(),
                word(&q[0].bytes, 20).ok(),
                self.members
                    .keys()
                    .filter(|(_, member)| *member == p)
                    .map(|(s, _)| *s)
                    .collect::<Vec<_>>()
            );
        }
    }
    pub fn is_semaphore(&self, p: u32) -> bool {
        self.kind(p)==Some("semaphore") && self.counts.borrow().contains_key(&p)
    }
    pub fn take_semaphore(&mut self, p: u32) -> bool {
        if self.kind(p)!=Some("semaphore"){return false;}
        if let Some(v) = self.counts.borrow_mut().get_mut(&p) {
            if *v > 0 {
                *v -= 1;
                return true;
            }
        }
        false
    }
    /// Guest time of the nearest armed Mach timer of this process.
    pub fn next_timer_ns(&self) -> Option<u64> {
        self.timers.values().filter(|(_, armed)| *armed).map(|(at, _)| *at).min()
    }
    pub fn signal_semaphore(&mut self, p: u32) {
        if self.kind(p)!=Some("semaphore"){return;}
        if let Some(v) = self.counts.borrow_mut().get_mut(&p) {
            *v = v.saturating_add(1);
            crate::threads::bump_wake_epoch();
        }
    }
    pub fn readable(&self, port: u32) -> Option<u32> {
        let queues = self.queues.borrow();
        let (&min_q, _) = queues.first_key_value()?;
        if queues.get(&port).is_some_and(|q| !q.is_empty()) {
            return Some(port);
        }
        if self.members.is_empty() {
            return None;
        }
        let (&max_q, _) = queues.last_key_value()?;
        if min_q == max_q {
            return (self.members.contains_key(&(port, min_q))
                && queues.get(&min_q).is_some_and(|q| !q.is_empty()))
            .then_some(min_q);
        }
        // Stateless bounded range probing: narrow `self.members` to the active
        // queued port ID span `[min_q, max_q]` and scan at most `queues.len()`
        // in-range members. Small sets (90%+ of boot/interactive calls, avg ~3
        // members) finish immediately against the sparse L1-hot `queues` tree;
        // large sets with more in-range members than queued ports switch to
        // probing only the remaining `queues.range(next_member..=max_q)` keys,
        // giving O(min(M_in_range, Q)) work with zero extra state.
        let budget = queues.len();
        let mut best: Option<(u64, u32)> = None;
        let mut iter = self.members.range((port, min_q)..=(port, max_q));
        let mut probed = 0usize;
        for (&(_, member), &rotated) in &mut iter {
            if let Some(queue) = queues.get(&member) {
                if !queue.is_empty() {
                    let cand = (rotated.max(queue.posted), member);
                    if best.is_none_or(|b| cand < b) {
                        best = Some(cand);
                    }
                }
            }
            probed += 1;
            if probed >= budget {
                if let Some((&(_, next_member), _)) = iter.next() {
                    for (&q_member, queue) in queues.range(next_member..=max_q) {
                        if queue.is_empty() {
                            continue;
                        }
                        if let Some(&q_rotated) = self.members.get(&(port, q_member)) {
                            let cand = (q_rotated.max(queue.posted), q_member);
                            if best.is_none_or(|b| cand < b) {
                                best = Some(cand);
                            }
                        }
                    }
                }
                break;
            }
        }
        best.map(|(_, member)| member)
    }
    fn next_name(&self) -> u32 {
        let next = self.next.get() + 1;
        self.next.set(next);
        next * 256 + 3
    }
    fn ensure_self_object(&mut self, pid:u32) -> u32 {
        if let Some(object)=self.self_object {return object;}
        let existing=self.task_pids.borrow().iter().find_map(|(&name,&owner)|(owner==pid).then_some(name));
        let object=existing.unwrap_or_else(||self.next_name());
        self.self_object=Some(object);
        self.task_pids.borrow_mut().insert(object,pid);
        self.catalog.borrow_mut().insert(object,"remoteTask");
        object
    }
    fn wire_name(&self,name:u32)->u32 {
        if self.kind(name)==Some("task") { self.self_object.unwrap_or(name) } else { name }
    }
    fn local_name(&self,object:u32)->u32 {
        if Some(object)==self.self_object { self.self_name.unwrap_or(object) } else { object }
    }
    fn send_target(&self, name: u32, disposition: u8, moved: &mut std::collections::BTreeSet<u32>) -> Option<u32> {
        match (name, disposition) {
            (0 | u32::MAX, _) => Some(name),
            (_, 18) if moved.insert(name) => self.once.get(&name).copied(),
            (_, 21) if self.owns.contains(&name) => Some(name),
            (_, 18 | 21) => None,
            _ => Some(self.wire_name(name)),
        }
    }
    fn move_send(&mut self, name: u32) {
        if let Some(count) = self.refs.get_mut(&name) && *count != 0 {
            *count -= 1;
            self.send_rights.borrow_mut().remove(name,1);
            if *count == 0 && !self.owns.contains(&name) {
                self.names.remove(&name);
                self.port_objects.remove(&name);
            }
        }
    }
    fn release_once(&mut self, name: u32) {
        if let Some(target) = self.once.remove(&name) {
            if !self.destroyed.borrow().contains(&target) {
                self.enqueue_kernel(target, vec![18 << 8, 24, 0, target, 0, 71]);
            }
            self.names.remove(&name);
            self.catalog.borrow_mut().remove(&name);
        }
    }
    pub(crate) fn set_watchport_owner(&mut self, name: u32, pid: u32) {
        if let Some(port) = self.send_rights.borrow_mut().ports.get_mut(&name)
            && port.status_flags & 1 != 0 {
            port.importance_owner = Some(pid);
            port.status_flags |= 0x20;
        }
    }
    pub(crate) fn has_send(&self, pid: u32, name: u32) -> bool {
        self.port_refs(pid, name, 0).is_ok_and(|n| n != 0)
    }
    fn port_refs(&self, pid: u32, name: u32, right: u32) -> Result<u32, u32> {
        if right >= 6 {
            return Err(18);
        }
        if name == 0 || name == u32::MAX {
            return if matches!(right, 0 | 2) { Ok(1) } else { Err(15) };
        }
        let kind = self.names.get(&name).ok_or(15u32)?;
        let refs = self.refs.get(&name).copied().unwrap_or(0);
        if *kind == "dead" || self.destroyed.borrow().contains(&name) {
            let notification_refs = self.dead_credits.borrow().get(&(name, pid)).copied().unwrap_or(0);
            return Ok(if right == 4 { refs.saturating_add(notification_refs) } else { 0 });
        }
        Ok(match right {
            0 if !self.once.contains_key(&name) => refs,
            1 => u32::from(self.owns.contains(&name)),
            2 => u32::from(self.once.contains_key(&name)),
            3 => u32::from(*kind == "set"),
            _ => 0,
        })
    }
    pub(crate) fn retain_io_notification_right(&mut self, port: u32) { *self.refs.entry(port).or_default() += 1; }
    pub(crate) fn copy_returned_right(&mut self, port: u32) {
        *self.refs.entry(port).or_default() += 1;
    }
    pub(crate) fn send_right_count(&self, port: u32) -> u32 {
        self.refs.get(&port).copied().unwrap_or(0)
    }
    pub(crate) fn holds_io_notification(&self, port: u32) -> bool { self.refs.get(&port).copied().unwrap_or(0) != 0 }
    pub fn alloc(&mut self, kind: &'static str) -> u32 {
        let name = self.next_name();
        self.names.insert(name, kind);
        if !matches!(kind, "receive" | "set") {
            self.refs.insert(name, 1);
        }
        // Transferred kernel objects carry their type in the message. In particular,
        // transient IOSurface names need no permanent entry in the shared catalog.
        if !matches!(kind, "fileport" | "surfacePort") {self.catalog.borrow_mut().insert(name, kind);}
        if kind == "receive" {
            self.insert_owned(name);
            self.receive_alloc_seq += 1;
            self.last_receive_port.insert((self.owner_pid.get(), self.owner_tid.get()), (self.receive_alloc_seq, name));
            self.send_rights.borrow_mut().ports.insert(name,SendState::default());
        }
        name
    }
    /// Each successful self trap copies a send right into the caller's namespace.
    fn copy_special_send(&mut self, kind: &'static str) -> u32 {
        if let Some((&name, _)) = self.names.iter().find(|(_, k)| **k == kind) {
            let refs = self.refs.entry(name).or_default();
            *refs = refs.saturating_add(1);
            name
        } else {
            self.alloc(kind)
        }
    }
    pub fn special(&mut self, k: &'static str) -> u32 {
        if let Some((&n, _)) = self.names.iter().find(|(_, v)| **v == k) {
            n
        } else {
            self.alloc(k)
        }
    }
}
fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|v| v.to_le_bytes()).collect()
}
impl Machine {
    fn task_port(&mut self, pid: u32) -> u32 {
        let name = if self.process.pid == pid {
            let local=self.rights.self_name.unwrap_or_else(||self.rights.next_name());
            self.rights.self_name=Some(local);
            self.rights.ensure_self_object(pid);
            self.rights.names.insert(local,"task");
            local
        } else {
            let found=self.rights.task_pids.borrow().iter().find_map(|(&n,&p)|(p==pid).then_some(n));
            let object=found.unwrap_or_else(||self.rights.next_name());
            self.rights.task_pids.borrow_mut().insert(object,pid);
            self.rights.catalog.borrow_mut().insert(object,"remoteTask");
            self.rights.names.insert(object,"remoteTask");
            object
        };
        let refs=self.rights.refs.entry(name).or_default(); *refs=refs.saturating_add(1);
        name
    }
    pub fn trap(&mut self, id: i32, a: u32, b: u32, c: u32, d: u32, _e: u32) -> Result<u32> {
        if self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() && id != -3 && id != -90 {
            let armed = crate::modem_usb::trap_trace_window();
            if armed > 0 {
                crate::modem_usb::set_trap_trace_window(armed - 1);
                eprintln!("bb-trap id={id} a={a:#x} b={b:#x} c={c:#x} d={d:#x} tid={} pc={:#x}", self.threads.tid, self.vm.cpu.read_pc());
            }
        }
        Ok(match id {
            -3 => {
                let n = self.world.clock.elapsed().as_nanos() as u64;
                set(&mut self.vm.cpu, 1, (n >> 32) as u32);
                n as u32
            }
            -28 => self.task_port(self.process.pid),
            -27 => {
                if self.threads.port == 0 {
                    self.threads.port = self.rights.special("thread")
                }
                self.threads.port
            }
            -29 => self.rights.copy_special_send("host"),
            -26 => {
                self.rights.set_owner_tid(self.threads.tid);
                self.rights.alloc("receive")
            },
            // sys_dcache_flush: guest writes are already visible in backing memory.
            i32::MIN if d == 1 => 0,
            i32::MIN if d != 2 => 46,
            i32::MIN => {
                self.tls = a;
                let var = self.vm.cpu.arch.sleigh.get_varnode("cr13").unwrap();
                use icicle_vm::cpu::ValueSource;
                self.vm.cpu.write_var(var, a);
                0
            }
            -16 => {
                if Some(&"task") != self.rights.names.get(&a) {
                    4
                } else {
                    let k = match b {
                        1 => "receive",
                        3 => "set",
                        4 => "dead",
                        _ => return Ok(4),
                    };
                    self.rights.set_owner_tid(self.threads.tid);
                    let port = self.rights.alloc(k);
                    if k == "receive" && matches!(self.pack.build, "9A334" | "9B206") {
                        // mach_port_allocate pushed {r4,r5,r6,r7,lr}: the saved LR at
                        // [sp+16] is its caller's return address in IONotificationPortCreate
                        // (9A334: 0x34c834d7, 9B206: 0x33e8a253).
                        let expected_lr = match self.pack.build {
                            "9A334" => 0x34c834d7,
                            _ => 0x33e8a253,
                        };
                        let sp = crate::machine::reg(&self.vm.cpu, 13);
                        if self.u32(sp + 16).ok() == Some(expected_lr) {
                            self.rights.mark_ionotification_port();
                        }
                    }
                    if k == "receive" && std::env::var_os("ALUMINA_TRACE_INTEREST").is_some() && self.program.ends_with("/CommCenter") {
                        let sp = crate::machine::reg(&self.vm.cpu, 13);
                        let stack = (0..6).map(|i| self.u32(sp + 4 * i).unwrap_or(0)).collect::<Vec<_>>();
                        eprintln!("io-port-alloc pid={} tid={} receive port={port:#x} lr={:#x} trap=-16 sp={sp:#x} stack=[{}]", self.process.pid, self.threads.tid, crate::machine::reg(&self.vm.cpu, 14), stack.iter().map(|w| format!("{w:#x}")).collect::<Vec<_>>().join(" "));
                    }
                    self.put(c, &port.to_le_bytes())?;
                    0
                }
            }
            -17 | -18 | -19 | -21 => {
                if self.rights.names.get(&a) != Some(&"task") || !self.rights.names.contains_key(&b)
                {
                    return Ok(15);
                }
                if id == -19 && std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                    eprintln!(
                        "bb-modrefs pid={} name={} right={} delta={} refs_before={} lr={:#x}",
                        self.process.pid,
                        b,
                        c,
                        d as i32,
                        self.rights.refs.get(&b).copied().unwrap_or(0),
                        crate::machine::reg(&self.vm.cpu, 14)
                    );
                }
                if let Some(extra) = self.rights.dead_credits.borrow_mut().remove(&(b,self.process.pid)) {
                    let count=self.rights.refs.entry(b).or_default(); *count=count.saturating_add(extra);
                }
                if self.rights.kind(b) == Some("set") && id != -21 {
                    match (id,c,d as i32) {
                        (-17,_,_) | (-19,3,-1) => {
                            self.rights.members.retain(|&(set,_),_|set!=b);
                            self.rights.names.remove(&b);
                            self.rights.catalog.borrow_mut().remove(&b);
                            0
                        }
                        (-19,3,0) => 0,
                        (-19,3,_) => 18,
                        _ => 17,
                    }
                } else if id == -21 {
                    let make_send = d == 20 && self.rights.owns.contains(&b);
                    let copy_send = d == 19 && self.rights.port_refs(self.process.pid, b, 0).is_ok_and(|refs| refs > 0);
                    if c != b || !(make_send || copy_send) {
                        return Ok(17);
                    }
                    let refs = self.rights.refs.entry(b).or_default();
                    if *refs >= u16::MAX as u32 { return Ok(19); }
                    *refs += 1;
                    self.rights.send_rights.borrow_mut().add(b, 1, make_send);
                    0
                } else if id == -17
                    || id == -19 && c == 1 && d == u32::MAX
                    || self.rights.once.contains_key(&b)
                {
                    let drop_receive_only = id == -19 && c == 1 && d == u32::MAX;
                    if drop_receive_only && !self.rights.owns.contains(&b) {return Ok(17);}
                    if self.rights.owns.contains(&b) {
                        self.rights.relinquish_receive(b);
                        self.world.calendar_notifications.borrow_mut().remove(&b);
                        self.rights
                            .members
                            .retain(|&(set, member), _| member != b && set != b);
                    }
                    if drop_receive_only && self.rights.refs.get(&b).copied().unwrap_or(0)>0 {return Ok(0);}
                    self.rights.names.remove(&b);
                    self.rights.port_objects.remove(&b);
                    self.rights.release_once(b);
                    self.rights.timers.remove(&b);
                    if let Some(count) = self.rights.refs.remove(&b) { self.rights.send_rights.borrow_mut().remove(b,count); }
                    0
                } else if id == -19 && (c == 0 && self.rights.port_refs(self.process.pid, b, 0).unwrap_or(0) == 0
                    || c != 0 && !(c == 4 && self.rights.destroyed.borrow().contains(&b))) {
                    17
                } else {
                    let delta = if id == -18 { -1 } else { d as i32 };
                    let count = self.rights.refs.entry(b).or_default();
                    if let Some(new) = count.checked_add_signed(delta) {
                        if new > *count {self.rights.send_rights.borrow_mut().add(b,new-*count,false);}
                        else {self.rights.send_rights.borrow_mut().remove(b,*count-new);}
                        *count = new;
                        if new == 0 && !self.rights.owns.contains(&b) {
                            self.rights.port_objects.remove(&b);
                            if self.rights.destroyed.borrow().contains(&b) || self.rights.kind(b)==Some("receive") || matches!(self.rights.kind(b),Some("fileport" | "surfacePort")) {
                                self.rights.names.remove(&b);
                                if let Some(watch)=self.rights.death_watchers.borrow_mut().remove(&(b,self.process.pid)) {
                                    self.rights.enqueue_kernel(watch.notify,vec![18<<8,36,0,watch.notify,0,65,0,1,b]);
                                }
                            }
                        }
                        0
                    } else {
                        19
                    }
                }
            }
            -44 | -45 => {
                if b != self.process.pid && !self.world.records.borrow().contains_key(&b)
                    || self.world.zombies.borrow().contains_key(&b)
                {
                    5
                } else {
                    let name = self.task_port(b);
                    self.put(c, &name.to_le_bytes())?;
                    0
                }
            }
            -46 => {
                let target = if self.rights.names.get(&a) == Some(&"task") {
                    Some(self.process.pid)
                } else if self.rights.kind(a)==Some("remoteTask") {
                    self.rights.task_pids.borrow().get(&a).copied()
                } else {None};
                if let Some(pid) = target {
                    self.put(b, &pid.to_le_bytes())?;
                    0
                } else {
                    4
                }
            }
            -10 | -11 => {
                let wide = id == -10;
                if self.rights.names.get(&a) != Some(&"task") {
                    4
                } else if c > 0x4000000 || (wide && d != 0) {
                    3
                } else {
                    let flags = if wide { _e } else { d };
                    let addr = if flags & 1 != 0 {
                        self.allocate(c, 3)?
                    } else {
                        let at = self.u32(b)?;
                        if at % 4096 != 0 {
                            return Ok(4);
                        }
                        if c != 0
                            && crate::macho::map(
                                &mut self.vm.cpu,
                                at,
                                (c as u64).next_multiple_of(4096),
                                3,
                            )
                            .is_err()
                        {
                            return Ok(3);
                        }
                        self.regions.record(at.into(), u64::from(c).next_multiple_of(4096), 0, 7, 1, false);
                        at
                    };
                    if flags & 2 != 0 { self.purgeable.add(addr, c); }
                    if wide {
                        self.put(b, &u64::from(addr).to_le_bytes())?
                    } else {
                        self.put(b, &addr.to_le_bytes())?
                    }
                    0
                }
            }
            -12 | -13 | -14 | -15 => {
                let wide = id == -12 || id == -14;
                if self.rights.names.get(&a) != Some(&"task") {
                    4
                } else if wide && (c != 0 || _e != 0) {
                    1
                } else {
                    let size = if wide { d } else { c };
                    let base = b & !4095;
                    let len = (u64::from(b - base) + u64::from(size)).next_multiple_of(4096);
                    if size == 0 {
                        0
                    } else if id >= -13 {
                        if self.vm.cpu.mem.unmap_memory_len(base.into(), len) {
                            self.purgeable.remove(base.into(),len);
                            0
                        } else {
                            1
                        }
                    } else {
                        let p = if wide { reg(&self.vm.cpu, 6) } else { _e };
                        let set_max = if wide { reg(&self.vm.cpu,5) } else { d };
                        self.protect_pages(base.into(),len,p,set_max!=0).err().unwrap_or(0)
                    }
                }
            }
            -20 | -22 | -23 => {
                if self.rights.names.get(&a) != Some(&"task")
                    || self.rights.names.get(&b) != Some(&"receive")
                {
                    4
                } else if (id != -20 || c != 0) && self.rights.names.get(&c) != Some(&"set") {
                    17
                } else {
                    if !self.rights.owns.contains(&b) {
                        return Ok(17);
                    }
                    if id == -23 {
                        if self.rights.members.remove(&(c,b)).is_none() {
                            return Ok(12);
                        }
                    } else {
                        if id == -22 && self.rights.members.contains_key(&(c,b)) { return Ok(11); }
                        if id == -20 {
                            self.rights.members.retain(|&(_, member), _| member != b);
                        }
                        if c != 0 {
                            self.rights.members.entry((c,b)).or_insert_with(ready_order);
                        }
                    }
                    if std::env::var_os("ALUMINA_TRACE_INTEREST").is_some() && self.program.ends_with("/CommCenter") {
                        eprintln!("io-port-member pid={} tid={} trap={id} member={b:#x} set={c:#x}", self.process.pid, self.threads.tid);
                    }
                    0
                }
            }
            -59 => {
                self.threads.yield_now = true;
                0
            }
            -60 => {
                self.threads.yield_now = true;
                0
            }
            -61 => self.thread_switch(a, b, c),
            -89 => {
                self.put(a, &words(&[1, 1]))?;
                0
            }
            -31 => self.mach_msg(a, b, c, d, _e, reg(&self.vm.cpu, 5))?,
            -32 => {
                // Darwin ARM's trap veneer passes arguments 5..8 in r4,r5,r6,r8.
                let dest = reg(&self.vm.cpu, 8);
                self.mach_msg_buffers(a, if dest == 0 {a} else {dest}, b, c, d, _e, reg(&self.vm.cpu, 5))?
            }
            -36 | -37 | -38 | -39 => {
                if !self.rights.is_semaphore(a) {
                    return Ok(4);
                }
                let combined = matches!(id, -37 | -39);
                if combined {
                    if !self.rights.is_semaphore(b) {
                        return Ok(4);
                    }
                    self.rights.signal_semaphore(b);
                }
                let deadline = if matches!(id, -38 | -39) {
                    let (sec, ns) = if combined { (c, d) } else { (b, c) };
                    if ns >= 1_000_000_000 {
                        return Ok(4);
                    }
                    Some(self.world.clock.now() + std::time::Duration::new(sec as u64, ns))
                } else {
                    None
                };
                let wait = crate::threads::Wait::MachSemaphore(a, deadline);
                if let Some((v, _)) = self.poll_wait(&wait)? {
                    v
                } else {
                    self.block_io(wait);
                    0
                }
            }
            -91 => {
                let p = self.rights.alloc("receive");
                self.rights.timers.insert(p, (0, false));
                self.rights.send_rights.borrow_mut().add(p,1,false);
                p
            }
            -92 | -93 | -94 => {
                let Some(timer) = self.rights.timers.get_mut(&a) else {
                    return Ok(4);
                };
                match id {
                    -92 => {
                        let task=self.rights.special("task");
                        return self.trap(-17,task,a,0,0,0);
                    }
                    -93 => {
                        *timer = (u64::from(b) | (u64::from(c) << 32), true);
                    }
                    _ => {
                        let n = if timer.1 { timer.0 } else { 0 };
                        timer.1 = false;
                        if b != 0 {
                            self.put(b, &n.to_le_bytes())?
                        }
                    }
                }
                0
            }
            -90 => {
                let t = u64::from(a) | (u64::from(b) << 32);
                if let Some(deadline) = self.world.clock.origin.checked_add(std::time::Duration::from_nanos(t)) {
                    if self.world.clock.now() < deadline {
                        self.block_io(crate::threads::Wait::Sleep(deadline))
                    }
                }
                0
            }
            -33 => {
                if !self.rights.is_semaphore(a) {
                    4
                } else {
                    self.rights.signal_semaphore(a);
                    0
                }
            }
            -34 => {
                if !self.rights.is_semaphore(a) {
                    4
                } else {
                    self.wake_semaphore_thread(a, b)
                }
            }
            -35 => {
                if !self.rights.is_semaphore(a) {
                    4
                } else {
                    self.wake_semaphore_all(a);
                    0
                }
            }
            _ => bail!("unimplemented Mach trap {id}"),
        })
    }
    pub fn poll_timers(&mut self) {
        self.deliver_modem_matches();
        let notifications = std::mem::take(&mut self.rights.send_rights.borrow_mut().notifications);
        for (dest,count) in notifications { self.rights.enqueue_kernel(dest,vec![18 << 8,36,0,dest,0,70,0,1,count]); }

        if let Some(check) = &self.world.radio_check && self.process.pid == 1 {
            check.borrow_mut().poll(self);
        }
        let now = self.world.clock.elapsed().as_nanos() as u64;
        self.rights.devices.update_audio(now);
        {
            let display_on = !self.world.display.borrow().is_asleep();
            let ports = &mut self.rights;
            ports.devices.refresh(now, display_on, |port| {
                !ports.destroyed.borrow().contains(&port) && ports.queues.borrow().get(&port).map_or(0,|q|q.len()) < ports.limits.borrow().get(&port).copied().unwrap_or(5) as usize
            }, |port, bytes| {
                if ports.destroyed.borrow().contains(&port) {
                    return;
                }
                let limit = ports.limits.borrow().get(&port).copied().unwrap_or(5) as usize;
                let mut queues = ports.queues.borrow_mut();
                if queues.get(&port).map_or(0, |q| q.len()) < limit {
                    queues.entry(port).or_default().push_back(Envelope {
                        timer_expiration: false,
                        _sends: None,
                        receive_rights: Box::default(),
                        port_objects: Default::default(),
                        bytes,
                        regions: vec![],
                        audit: [0; 8],
                    });
                    crate::threads::record_mach_wake(port);
                }
            });
        }
        for (&p, (at, armed)) in &mut self.rights.timers {
            if *armed && *at <= now {
                *armed = false;
                // XNU reserves one kernel message buffer per timer port. A second
                // expiration while that buffer is queued does not create another wakeup.
                let mut queues=self.rights.queues.borrow_mut();
                let queue=queues.entry(p).or_default();
                if !queue.iter().any(|msg|msg.timer_expiration) {
                    queue.push_back(Envelope {
                        timer_expiration:true, _sends:None, receive_rights:Box::default(), port_objects:Default::default(),
                        bytes:words(&[17<<8,48,0,p,0,0,0,0,0,0,0,0]),regions:vec![],audit:[0;8],
                    });
                    crate::threads::record_mach_wake(p);
                }
            }
        }
    }
    pub fn receive_msg(
        &mut self,
        addr: u32,
        cap: u32,
        port: u32,
        opts: u32,
    ) -> Result<Option<u32>> {
        if !self.rights.can_receive(port) {
            return Ok(Some(0x10004002));
        }
        let Some(source) = self.rights.readable(port) else {
            return Ok(None);
        };
        if let Some(position) = self.rights.members.get_mut(&(port,source)) { *position=ready_order(); }
        let env = self.rights.queues.borrow()[&source][0].clone();
        if env.bytes.get(20..24)==Some(&123u32.to_le_bytes()) && let Some(t)=crate::display::trace_time() {
            let words:Vec<_>=env.bytes.chunks_exact(4).skip(6).take(12)
                .map(|b|u32::from_le_bytes(b.try_into().unwrap())).collect();
            eprintln!("input-ipc {t:.6} from={} to={} receiver={} words={words:x?}",env.audit[5],self.process.pid,self.program);
        }
        let mut bytes = env.bytes;
        if self.rights.names.get(&source) == Some(&"receive") && !self.rights.owns.contains(&source)
        {
            return Ok(Some(0x10004002));
        }
        let len = bytes.len().next_multiple_of(4);
        let trailer = [8, 12, 20, 52, 60][((opts >> 24) & 15).min(4) as usize];
        if len + trailer > cap as usize {
            if opts & 4 != 0 && cap >= 8 {
                self.put(addr + 4, &(bytes.len() as u32).to_le_bytes())?;
            } else if opts & 4 == 0 {
                let (discarded, consumed_sender) = {
                    let mut queues = self.rights.queues.borrow_mut();
                    let queue = queues.get_mut(&source).unwrap();
                    let msg = queue.pop_front().unwrap();
                    let sender = msg.audit[5];
                    let drained_sender = self.rights.is_touch_target(source, sender)
                        && crate::input::TouchDelivery::is_graphics_event(&msg, sender)
                        && !queue.iter().any(|m| crate::input::TouchDelivery::is_graphics_event(m, sender));
                    if queue.is_empty() {
                        queues.remove(&source);
                    }
                    (msg, drained_sender.then_some(sender))
                };
                if let Some(sender) = consumed_sender {
                    self.rights.record_touch_consumed(source, sender, self.world.clock.elapsed());
                }
                self.rights.dispose_receive_rights(discarded.receive_rights.into_vec());
                self.rights.notify_writable(source);
            }
            return Ok(Some(0x10004004));
        }
        let mut imports = Vec::new();
        let mut aliases = Vec::new();
        let mut import = |rights: &Ports, slot: &mut [u8], disposition| {
            let name = u32::from_le_bytes(slot.try_into().unwrap());
            if name == 0 || name == u32::MAX { return; }
            if disposition == 18 {
                let alias = rights.next_name();
                aliases.push((alias, name));
                slot.copy_from_slice(&alias.to_le_bytes());
            } else {
                let local=rights.local_name(name);
                if local!=name {slot.copy_from_slice(&local.to_le_bytes());}
                imports.push((name, disposition));
            }
        };
        let reply_disposition = bytes[0];
        import(&self.rights, &mut bytes[8..12], reply_disposition);
        let mut allocations = Vec::new();
        for (off, mut data) in env.regions {
            if bytes[off + 11] == 2 && let crate::ool::Transfer::Bytes(names) = &mut data {
                for port in Rc::make_mut(names).chunks_exact_mut(4) {
                    import(&self.rights, port, bytes[off + 10]);
                }
            }
            let Ok(dst) = data.copy_out(self) else {
                self.rollback_ool(&allocations);
                return Ok(Some(0x1000400c | 0x1000)); // MACH_RCV_BODY_ERROR | MACH_MSG_VM_SPACE
            };
            if dst != 0 { allocations.push((dst, data.len())); }
            bytes[off..off + 4].copy_from_slice(&dst.to_le_bytes());
        }
        if word(&bytes, 0)? >> 31 != 0 {
            let n = word(&bytes, 24)? as usize;
            for at in (28..28 + n * 12).step_by(12) {
                if bytes[at + 11] == 0 {
                    let disposition = bytes[at+10];
                    import(&self.rights, &mut bytes[at..at+4], disposition);
                }
            }
        }
        bytes.resize(len + trailer, 0);
        bytes[len + 4..len + 8].copy_from_slice(&(trailer as u32).to_le_bytes());
        let sequence = self.rights.seq.get(&source).copied().unwrap_or(0);
        if trailer >= 12 {
            bytes[len + 8..len + 12].copy_from_slice(&sequence.to_le_bytes())
        }
        if trailer >= 20 {
            let security = if env.audit[5] == 0 { [0, 1] } else { [env.audit[1], env.audit[2]] };
            bytes[len + 12..len + 20].copy_from_slice(&words(&security));
        }
        if trailer >= 52 {
            bytes[len + 20..len + 52].copy_from_slice(&words(&env.audit));
        }
        if trailer >= 60 {
            bytes[len + 52..len + 60].copy_from_slice(
                &self
                    .rights
                    .contexts.borrow()
                    .get(&source)
                    .copied()
                    .unwrap_or(0)
                    .to_le_bytes(),
            )
        }
        if self.put(addr, &bytes).is_err() {
            self.rollback_ool(&allocations);
            return Ok(Some(0x10004008)); // MACH_RCV_INVALID_DATA
        }
        for (alias,target) in aliases {
            self.rights.names.insert(alias,"sendonce");
            self.rights.catalog.borrow_mut().insert(alias,"sendonce");
            self.rights.once.insert(alias,target);
        }
        self.rights.port_objects.extend(env.port_objects);
        for (name, disposition) in imports {
            if let Some(kind) = self.rights.port_objects.get(&name).map(PortObject::kind)
                .or_else(|| self.rights.catalog.borrow().get(&name).copied()) {
                let kind = match self.rights.task_pids.borrow().get(&name) {
                    Some(pid) if *pid == self.process.pid => "task",
                    Some(_) => "remoteTask",
                    None => kind,
                };
                let name=self.rights.local_name(name);
                self.rights.names.insert(name, kind);
                match disposition {
                    16 => {
                        self.rights.insert_owned(name);
                        if let Some(state) = self.rights.send_rights.borrow_mut().ports.get_mut(&name) {
                            state.status_flags &= !(1 | 0x20); // new receiver takes ownership
                            state.importance_owner = None;
                        }
                    }
                    // A message from another guest task carries a new user reference,
                    // even if this port already has a name in the receiver. Kernel RPC
                    // replies use names created directly in the receiving task above.
                    17 if env.audit[5] != 0 => {
                        let count = self.rights.refs.entry(name).or_default();
                        *count = count.saturating_add(1);
                        self.rights.send_rights.borrow_mut().add(name,1,false);
                    }
                    _ => {}
                }
            }
        }
        self.rights.seq.insert(source, sequence.wrapping_add(1));
        let consumed_sender = {
            let mut queues = self.rights.queues.borrow_mut();
            let mut empty = false;
            let mut consumed = None;
            if let Some(queue) = queues.get_mut(&source) {
                if let Some(msg) = queue.pop_front() {
                    let sender = msg.audit[5];
                    if self.rights.is_touch_target(source, sender)
                        && crate::input::TouchDelivery::is_graphics_event(&msg, sender)
                        && !queue.iter().any(|m| crate::input::TouchDelivery::is_graphics_event(m, sender))
                    {
                        consumed = Some(sender);
                    }
                }
                empty = queue.is_empty();
            }
            if empty {
                queues.remove(&source);
            }
            consumed
        };
        if let Some(sender) = consumed_sender {
            self.rights.record_touch_consumed(source, sender, self.world.clock.elapsed());
        }
        self.rights.notify_writable(source);
        self.usage.received = self.usage.received.wrapping_add(1);
        Ok(Some(0))
    }
    fn rollback_ool(&mut self, regions: &[(u32, u32)]) {
        for &(addr, size) in regions {
            self.vm.cpu.mem.unmap_memory_len(addr.into(), u64::from(size).next_multiple_of(4096));
        }
    }
    fn mach_msg(
        &mut self,
        addr: u32,
        opts: u32,
        send: u32,
        recv: u32,
        port: u32,
        timeout: u32,
    ) -> Result<u32> {
        self.mach_msg_buffers(addr, addr, opts, send, recv, port, timeout)
    }
    fn mach_msg_buffers(&mut self, addr: u32, receive_addr: u32, opts: u32, send: u32, recv: u32,
        port: u32, timeout: u32) -> Result<u32> {
        if opts & 1 != 0 {
            if !(24..=1 << 20).contains(&send) {
                return Ok(0x10000008);
            }
            let Ok(req) = self.read(addr, send as usize) else { return Ok(0x10000002); }; // MACH_SEND_INVALID_DATA
            let remote = word(&req, 8)?;
            if self.program.ends_with("/CommCenter") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() && req.len() >= 24 && (word(&req, 20)? == 0xb1c || word(&req, 20)? == 2844 || word(&req, 20)? == 0x1513) {
                eprintln!("bb-mig2844 msgh_id={:#x} remote={remote:#x}({:?}) local={:#x} size={} bytes={:02x?}", word(&req, 20)?, self.rights.names.get(&remote), word(&req, 12)?, req.len(), &req[..req.len().min(64)]);
            }
                            if word(&req, 0)? >> 31 == 0 {
                crate::netinfo_trace::ipc(
                    &self.program,
                    self.process.pid,
                    word(&req, 20)?,
                    self.world.clock.elapsed().as_millis(),
                    &req[24..],
                );
            }
            if std::env::var_os("ARMV7_TRACE_IPC").is_some() {
                eprintln!(
                    "pid={} send id={} to={remote:#x} kind={:?} bytes={:02x?}",
                    self.process.pid,
                    word(&req, 20)?,
                    self.rights.names.get(&remote),
                    &req[..req.len().min(80)]
                );
            }

            let local = word(&req, 12)?;
            let original = remote;
            let is_once = self.rights.once.contains_key(&original);
            let remote = self.rights.once.get(&original).copied().unwrap_or(original);
            if self.rights.destroyed.borrow().contains(&remote) {
                return Ok(0x10000003);
            }
            let Some(kind) = (if is_once {
                Some("receive")
            } else {
                self.rights.names.get(&remote).copied()
            }) else {
                return Ok(0x10000003);
            };
            if kind=="receive" && !is_once && opts&0x10!=0 && timeout==0 {
                let limit=self.rights.limits.borrow().get(&remote).copied().unwrap_or(5) as usize;
                if self.rights.queues.borrow().get(&remote).is_some_and(|q|q.len()>=limit) {
                    if opts&0x80!=0 && let Some(watch)=self.rights.death_watchers.borrow_mut().get_mut(&(remote,self.process.pid)) && watch.send_possible { watch.armed=true; }
                    return Ok(0x10000004);
                }
            }
            if self.rights.catalog.borrow().get(&remote) == Some(&"locationSimReply") {
                if is_once {
                    self.rights.once.remove(&original);
                    self.rights.names.remove(&original);
                    self.rights.catalog.borrow_mut().remove(&original);
                }
                let msgh_id = word(&req, 20)?;
                let ret_code = if req.len() >= 36 { word(&req, 32)? as i32 } else { 0 };
                self.world.location_sim.borrow_mut().record_mig_reply(msgh_id, ret_code);
            } else if matches!(kind, "remoteTask" | "task") && word(&req, 20)? == 3405 && req.len() == 40 {
                if self.rights.names.get(&local) != Some(&"receive") { return Ok(0x10000009); }
                let target = if kind == "task" { self.process.pid } else {
                    let Some(&pid) = self.rights.task_pids.borrow().get(&remote) else { return Ok(0x10000003); };
                    pid
                };
                self.world.task_queries.borrow_mut().push(crate::task_info::TaskQuery::Info {
                    target, reply: local, flavor: word(&req, 32)?, capacity: word(&req, 36)?,
                });
            } else if matches!(kind, "task" | "remoteTask") && matches!(word(&req,20)?, 3814 | 4813)
                && req.len() >= 40 && (kind == "remoteTask" || self.rights.kind(word(&req,28)?) == Some("remoteTask")) {
                if self.rights.kind(local) != Some("receive") {return Ok(0x10000009);}
                let source_port = word(&req,28)?;
                let owners = self.rights.task_pids.borrow();
                let source = self.rights.kind(source_port).filter(|kind| matches!(*kind,"task"|"remoteTask")).and_then(|_|owners.get(&self.rights.wire_name(source_port)).copied());
                let dest = owners.get(&self.rights.wire_name(remote)).copied();
                self.world.remaps.borrow_mut().push(crate::remap::RemoteRequest {
                    source, dest, reply: local, request: req,
                });
            } else {
                let (dest, env) = if kind == "receive" {
                    let mut req = req;
                    let bits = word(&req, 0)?;
                    if local != 0 && !self.rights.names.contains_key(&local) {
                        return Ok(0x10000009);
                    }
                    let mut regions = vec![];
                    let mut port_objects = BTreeMap::new();
                    if let Some(f) = self.rights.port_objects.get(&local) {
                        port_objects.insert(local, f.clone());
                    }
                    let mut deallocate = Vec::new();
                    let mut moved_receivers = std::collections::BTreeSet::new();
                    let mut moved_once = std::collections::BTreeSet::new();
                    let Some(reply_target) = self.rights.send_target(local,(bits >> 8) as u8,&mut moved_once) else { return Ok(0x10000009); };
                    let mut transfers = vec![(local,(bits >> 8) as u8)];
                    if is_once && moved_once.contains(&original) { return Ok(0x10000009); }
                    let failed = (|| -> Result<Option<u32>> {
                        if bits >> 31 == 0 { return Ok(None); }
                        if req.len() < 28 { return Ok(Some(0x1000000f)); }
                        let n = word(&req, 24)? as usize;
                        if n > (req.len() - 28) / 12 {
                            return Ok(Some(0x1000000f));
                        }
                        for at in (28..28 + n * 12).step_by(12) {
                            match req[at + 11] {
                                0 => {
                                    let name = word(&req, at)?;
                                    let disposition = req[at + 10];
                                    if !matches!(disposition, 16..=21) {
                                        return Ok(Some(0x1000000a));
                                    }
                                    // Null and dead names travel as values; neither owns a right.
                                    if !matches!(name, 0 | u32::MAX) {
                                        if !self.rights.names.contains_key(&name)
                                            || (disposition == 16 && (!self.rights.owns.contains(&name)
                                                || !moved_receivers.insert(name))) {
                                            return Ok(Some(0x1000000a));
                                        }
                                        let Some(target) = self.rights.send_target(name, disposition, &mut moved_once) else {
                                            return Ok(Some(0x1000000a));
                                        };
                                        if let Some(f) = self.rights.port_objects.get(&name) {
                                            port_objects.insert(name, f.clone());
                                        }
                                        transfers.push((name, disposition));
                                        req[at..at + 4].copy_from_slice(&target.to_le_bytes());
                                    }
                                    req[at + 10] = match req[at + 10] {
                                        16 => 16,
                                        18 | 21 => 18,
                                        _ => 17,
                                    };
                                }
                                1 | 2 => {
                                    let src = word(&req, at)?;
                                    let count = word(&req, at + 4)?;
                                    let Some(size) =
                                        count.checked_mul(if req[at + 11] == 2 { 4 } else { 1 })
                                    else {
                                        return Ok(Some(0x1000000e));
                                    };
                                    if size != 0 && (u64::from(src) + u64::from(size) > 1 << 32 || self.vm.cpu.mem.mapping.get(u64::from(src)).is_none()) {
                                        return Ok(Some(0x1000000c));
                                    }
                                    if size > 128 << 20 {
                                        return Ok(Some(0x1000000e));
                                    }
                                    let data = if req[at + 11] == 2 {
                                        let Ok(mut data)=self.read(src,size as usize) else{return Ok(Some(0x1000000c));};
                                        let disp = req[at + 10];
                                        if !matches!(disp, 16..=21) {
                                            return Ok(Some(0x1000000a));
                                        }
                                        for port in data.chunks_exact_mut(4) {
                                            let name = u32::from_le_bytes(port.try_into()?);
                                            if matches!(name, 0 | u32::MAX) {
                                                continue;
                                            }
                                            if !self.rights.names.contains_key(&name)
                                                || (disp == 16
                                                    && (!self.rights.owns.contains(&name)
                                                        || !moved_receivers.insert(name)))
                                            {
                                                return Ok(Some(0x1000000a));
                                            }
                                            let Some(target) = self.rights.send_target(name,disp,&mut moved_once) else {return Ok(Some(0x1000000a));};
                                            transfers.push((name,disp));
                                            port.copy_from_slice(&target.to_le_bytes());
                                            if let Some(f) = self.rights.port_objects.get(&name) {
                                                port_objects.insert(name, f.clone());
                                            }
                                        }
                                        req[at + 10] = match disp {
                                            16 => 16,
                                            18 | 21 => 18,
                                            _ => 17,
                                        };
                                        crate::ool::Transfer::Bytes(data.into())
                                    } else {
                                        let Ok(data)=crate::ool::Transfer::capture(self,src,size) else{return Ok(Some(0x1000000c));};
                                        data
                                    };
                                    if let crate::ool::Transfer::Bytes(bytes) = &data {
                                        crate::netinfo_trace::ipc(
                                            &self.program,
                                            self.process.pid,
                                            word(&req, 20)?,
                                            self.world.clock.elapsed().as_millis(),
                                            bytes,
                                        );
                                    }
                                    if req[at+8]!=0 && size!=0 {deallocate.push((src,size));}
                                    req[at+8]=u8::from(size!=0);
                                    regions.push((at, data));
                                }
                                _ => return Ok(Some(0x1000000f)),
                            }
                        }
                        if is_once && moved_once.contains(&original) {return Ok(Some(0x1000000a));}
                        Ok(None)
                    })()?;
                    if let Some(code) = failed {
                        // Header copyin has completed. Discard its send-once rights so an
                        // RPC client observes the failed reply instead of waiting forever.
                        if is_once { self.rights.release_once(original); }
                        match (bits >> 8) as u8 {
                            18 => self.rights.release_once(local),
                            21 if local != 0 => self.rights.enqueue_kernel(reply_target, vec![18 << 8, 24, 0, reply_target, 0, 71]),
                            _ => {}
                        }
                        return Ok(code);
                    }
                    let mut held = Vec::new();
                    for (name, disposition) in transfers {
                        if matches!(disposition,17|19|20) && self.rights.send_rights.borrow().ports.contains_key(&name) {
                            self.rights.send_rights.borrow_mut().add(name,1,disposition==20);
                            held.push(name);
                            if disposition == 17 { self.rights.move_send(name); }
                        } else if disposition == 17 && self.rights.port_objects.contains_key(&name) {
                            self.rights.move_send(name);
                        }
                    }
                    if bits as u8 == 17 { self.rights.move_send(original); }
                    for alias in moved_once {
                        self.rights.once.remove(&alias);
                        self.rights.names.remove(&alias);
                        self.rights.catalog.borrow_mut().remove(&alias);
                    }
                    for (src,size) in deallocate {
                        let base=u64::from(src & !4095);let len=(u64::from(src & 4095)+u64::from(size)).next_multiple_of(4096);
                        self.vm.cpu.mem.unmap_memory_len(base,len);self.purgeable.remove(base,len);
                    }
                    for &name in &moved_receivers {
                        self.rights.remove_owned(name);
                        if let Some(state) = self.rights.send_rights.borrow_mut().ports.get_mut(&name) {state.make_count=0;}
                        self.rights.seq.remove(&name);
                        self.rights.members.retain(|&(_, member), _| member != name);
                    }
                    let disp = |d| if matches!(d, 18 | 21) { 18 } else { 17 };
                    let header = (bits & 0x80000000)
                        | (disp(bits & 255) << 8)
                        | if local != 0 { disp(bits >> 8 & 255) } else { 0 };
                    req[..16].copy_from_slice(&words(&[header, send, reply_target, remote]));
                    (
                        remote,
                        Envelope {
                            timer_expiration: false,
                            _sends: (!held.is_empty()).then(|| Rc::new(MessageSends { ledger:self.rights.send_rights.clone(), names:held })),
                            receive_rights: moved_receivers.into_iter().collect(),
                            port_objects,
                            bytes: req,
                            regions,
                            audit: self.process.audit_token(),
                        },
                    )
                } else {
                    if self.rights.names.get(&local) != Some(&"receive") {
                        return Ok(0x10000009);
                    }
                    (
                        local,
                        Envelope {
                            timer_expiration: false,
                            _sends: None,
                            receive_rights: Box::default(),
                            port_objects: Default::default(),
                            bytes: self.rpc(req)?,
                            regions: vec![],
                            audit: [0; 8],
                        },
                    )
                };
                if is_once {
                    self.rights.once.remove(&original);
                    self.rights.names.remove(&original);
                }
                if self.program.ends_with("/locationd") && local != 0 {
                    let reply_wire = u32::from_le_bytes(env.bytes[8..12].try_into().unwrap_or([0; 4]));
                    self.world.location_sim.borrow_mut().observe_locationd_send(
                        self.process.pid,
                        reply_wire,
                        &env.bytes,
                    );
                } else if self.process.pid == 1 && !env.receive_rights.is_empty() {
                    self.world
                        .location_sim
                        .borrow_mut()
                        .observe_launchd_reply(dest, &env.receive_rights);
                }
                let pointer_event =
                    self.threads.touch_delivery.sent_device_event(&env, self.process.pid);
                if self.threads.touch_delivery.sent(dest,&env,self.process.pid) {
                    self.rights.arm_touch_target(dest, self.process.pid);
                }
                let is_gsevent_forward = !pointer_event
                    && env.bytes.get(20..24) == Some(&123u32.to_le_bytes())
                    && env.bytes.get(24..28).is_some_and(|b| {
                        matches!(
                            u32::from_le_bytes(b.try_into().unwrap()),
                            0x20bb9 | 3001 | 10 | 11 | 1000 | 1001 | 1010 | 1011
                        )
                    });
                let has_rpc_reply = opts & 2 != 0 || local != 0 || env._sends.is_some();
                let mut queues = self.rights.queues.borrow_mut();
                let queue = queues.entry(dest).or_default();
                let _had_pointer = pointer_event
                    && queue
                        .iter()
                        .any(|queued| crate::input::TouchDelivery::is_device_event(queued, self.process.pid));
                queue.push_back(env);
                crate::threads::record_mach_wake(dest);
                drop(queues);
                let dest_destroyed = self.rights.destroyed.borrow().contains(&dest);
                if pointer_event {
                    if dest_destroyed {
                        if matches!(self.rights.pointer_hint.get(), Some(hint) if hint.dest == dest)
                        {
                            self.rights.pointer_hint.set(None);
                        }
                    } else {
                        // Preserve the forwarded foreground app port across consecutive touches
                        // to the same router port (backboardd on iOS 6) and refresh the burst clock.
                        let prev_forwarded = self.rights.pointer_hint.get().and_then(|prev| {
                            (prev.dest == dest)
                                .then_some(prev.forwarded)
                                .flatten()
                                .filter(|fwd| !self.rights.destroyed.borrow().contains(fwd))
                        });
                        self.rights.pointer_hint.set(Some(PointerHint {
                            dest,
                            forwarded: prev_forwarded,
                            pid: self.process.pid,
                            since: std::time::Instant::now(),
                            grace_until: None,
                        }));
                    }
                } else if !dest_destroyed && !self.rights.owns.contains(&dest) {
                    if let Some(mut hint) = self.rights.pointer_hint.get() {
                        if is_gsevent_forward && self.rights.owns.contains(&hint.dest) && dest != hint.dest {
                            hint.forwarded = Some(dest);
                            hint.grace_until = None;
                            self.rights.pointer_hint.set(Some(hint));
                        } else if has_rpc_reply && self.is_pointer_boosted_task() {
                            self.rights.grant_rpc_boost(dest, std::time::Instant::now());
                        }
                    }
                }
            }
            self.usage.sent = self.usage.sent.wrapping_add(1);
        }
        if opts & 2 == 0 {
            return Ok(0);
        }
        if std::env::var_os("ALUMINA_TRACE_INTEREST").is_some() && self.program.ends_with("/CommCenter") {
            eprintln!("io-port-recv pid={} tid={} recv_port={port:#x} name={:?} opts={opts:#x}", self.process.pid, self.threads.tid, self.rights.names.get(&port));
        }
        let wait = crate::threads::Wait::Mach(
            receive_addr,
            recv,
            port,
            opts,
            (opts & 0x100 != 0).then(|| {
                self.world.clock.now() + std::time::Duration::from_millis(timeout as u64)
            }),
        );
        if let Some((v, _)) = self.poll_wait(&wait)? {
            return Ok(v);
        }
        self.block_io(wait);
        Ok(0)
    }
    fn copy_vm_range(&mut self, source: u32, length: u32, destination: u32) -> u32 {
        use icicle_vm::cpu::mem::{MemoryMapping, perm};
        if length == 0 {
            return 0;
        }
        if length > 256 << 20 {
            return 3;
        }
        for (start, permission) in [(source, perm::READ), (destination, perm::WRITE)] {
            let Some(last) = start.checked_add(length - 1) else {
                return 1;
            };
            let mut at = u64::from(start);
            while at <= u64::from(last) {
                let Some((_, end, mapping)) = self.vm.cpu.mem.mapping.get_with_range(at) else {
                    return 1;
                };
                let end = end.min(u64::from(last)).min(at | 4095);
                let flags = match mapping {
                    MemoryMapping::Io(index) => {
                        let Some(region) = self.shared_maps.get(*index) else {
                            return 1;
                        };
                        let Some(offset) = (end as usize)
                            .checked_sub(region.base as usize)
                            .and_then(|v| v.checked_add(region.offset))
                        else {
                            return 1;
                        };
                        if offset >= region.data.len() {
                            return 1;
                        }
                        (region.prot as u8 & 7) << 1
                    }
                    _ => self.vm.cpu.mem.get_perm(at),
                };
                if flags & permission == 0 {
                    return 2;
                }
                at = end + 1;
            }
        }
        match self
            .read(source, length as usize)
            .and_then(|data| self.put(destination, &data))
        {
            Ok(()) => 0,
            Err(_) => 1,
        }
    }
    fn rpc(&mut self, req: Vec<u8>) -> Result<Vec<u8>> {
        let get = |i| word(&req, i);
        let id = get(20)?;
        let remote = get(8)?;
        let local = get(12)?;
        let kind = self.rights.names.get(&remote).copied();
        let mut complex = false;
        let mut port = None;
        let mut disposition = 17;
        let mut data = Vec::new();
        let mut status = 0;
        let mut include_status = true;
        let mut port_status = false;
        if let Some(reply) = self.device_rpc(kind, id, remote, &req)? {
            port = reply.port;
            status = reply.status;
            data = reply.payload;
            complex = reply.complex;
            include_status = !complex;
            port_status = reply.extra_status;
        } else {
            match (kind, id) {
                (Some("task"), 3812|3826|4811) => match self.map_request(&req) {
                    Ok(address) => {data=words(&[address]);if id==4811 {data.extend(0u32.to_le_bytes());}},
                    Err(code) => status=code,
                },
                (Some("task"), 3825) => match self.make_memory_entry(&req) {
                    Ok((name, size)) => {
                        data=words(&[1,name,0,17<<16,0,1,size,0]);
                        complex=true;
                        include_status=false;
                    }
                    Err(code)=>status=code,
                },
                (Some("task"), 3804) => {
                    status=if req.len()!=44 {(-304i32) as u32} else {
                        self.set_inheritance(get(32)?,get(36)?,get(40)?).err().unwrap_or(0)
                    };
                }
                (Some("task"), 4800) if matches!(req.len(), 44 | 52) => {
                    let wide = req.len() == 52;
                    let at = get(32)?;
                    let at_hi = if wide { get(36)? } else { 0 };
                    let size = get(if wide { 40 } else { 36 })?;
                    let size_hi = if wide { get(44)? } else { 0 };
                    let flags = get(if wide { 48 } else { 40 })?;
                    if size > 0x4000000 || size_hi != 0 {
                        status = 3;
                    } else if flags & 1 != 0 {
                        let addr = self.allocate(size, 3)?;
                        if flags & 2 != 0 { self.purgeable.add(addr, size); }
                        data = if wide { words(&[addr, 0]) } else { words(&[addr]) };
                    } else if at_hi != 0 || at % 4096 != 0 {
                        status = 4;
                    } else if size != 0
                        && crate::macho::map(
                            &mut self.vm.cpu,
                            at,
                            u64::from(size).next_multiple_of(4096),
                            3,
                        )
                        .is_err()
                    {
                        status = 3;
                    } else {
                        self.regions.record(at.into(), u64::from(size).next_multiple_of(4096), 0, 7, 1, false);
                        if flags & 2 != 0 { self.purgeable.add(at, size); }
                        data = if wide { words(&[at, 0]) } else { words(&[at]) };
                    }
                }
                (Some("task"), 4801) if matches!(req.len(), 40 | 48) => {
                    let wide = req.len() == 48;
                    let addr = get(32)?;
                    let addr_hi = if wide { get(36)? } else { 0 };
                    let size = get(if wide { 40 } else { 36 })?;
                    let size_hi = if wide { get(44)? } else { 0 };
                    status = if addr_hi != 0 || size_hi != 0 {
                        1
                    } else {
                        self.trap(-13, remote, addr, size, 0, 0)?
                    };
                }
                (Some("task"), 4802) if matches!(req.len(), 48 | 56) => {
                    let wide = req.len() == 56;
                    let addr = get(32)?;
                    let addr_hi = if wide { get(36)? } else { 0 };
                    let size = get(if wide { 40 } else { 36 })?;
                    let size_hi = if wide { get(44)? } else { 0 };
                    let set_max = get(if wide { 48 } else { 40 })?;
                    let prot = get(if wide { 52 } else { 44 })?;
                    status = if addr_hi != 0 || size_hi != 0 {
                        1
                    } else {
                        self.trap(-15, remote, addr, size, set_max, prot)?
                    };
                }
                (Some("task"), 3800 | 3824 | 4816) => {
                    match self.region_reply(&req, id) {
                        Ok(body) => {data = words(&body); complex = true; include_status = false;}
                        Err(code) => status = code,
                    }
                }
                (Some("task"), 3814 | 4813) => {
                    match self.remap_request(&req,id==4813) {Ok(reply)=>data=words(&reply),Err(e)=>status=e}
                }
                (Some("task"), 3830) => {
                    if req.len()!=44 {status=(-304i32) as u32;} else {
                        match self.purge_control(get(32)?,get(36)?,get(40)?) {
                            Ok(previous)=>data=words(&[previous]), Err(e)=>status=e,
                        }
                    }
                }
                (Some("task"), 4818) if matches!(req.len(), 44 | 48) => {
                    let wide = req.len() == 48;
                    let addr = get(32)?;
                    let addr_hi = if wide { get(36)? } else { 0 };
                    let control = get(if wide { 40 } else { 36 })?;
                    let state = get(if wide { 44 } else { 40 })?;
                    if addr_hi != 0 {
                        status = 1;
                    } else {
                        match self.purge_control(addr, control, state) {
                            Ok(previous) => data = words(&[previous]),
                            Err(e) => status = e,
                        }
                    }
                }
                (Some("task"), 3805 | 4804) => {
                    let wide = id == 4804;
                    if req.len() != if wide { 48 } else { 40 } {
                        status = (-304i32) as u32;
                    } else {
                        let size = get(if wide { 40 } else { 36 })?;
                        if wide && get(36)? != 0 {
                            status = 1; // Address is outside the 32-bit task.
                        } else if (wide && get(44)? != 0) || size > 256 << 20 {
                            status = 3;
                        } else if let Ok(bytes) = self.read(get(32)?, size as usize) {
                            let destination = if size == 0 {
                                Some(0)
                            } else {
                                self.allocate(size, 3).ok()
                            };
                            if let Some(address) = destination {
                                self.put(address, &bytes)?;
                                data = words(&[1, address, size, 0x01000101, 0, 1, size]);
                                complex = true;
                                include_status = false;
                            } else {
                                status = 3;
                            }
                        } else {
                            status = 1;
                        }
                    }
                }
                (Some("task"), 3808) => {
                    status = if req.len() == 44 {
                        self.copy_vm_range(get(32)?, get(36)?, get(40)?)
                    } else {
                        (-304i32) as u32
                    };
                }
                (Some("task"), 4807) if matches!(req.len(), 44 | 56) => {
                    let wide = req.len() == 56;
                    let src = get(32)?;
                    let src_hi = if wide { get(36)? } else { 0 };
                    let size = get(if wide { 40 } else { 36 })?;
                    let size_hi = if wide { get(44)? } else { 0 };
                    let dst = get(if wide { 48 } else { 40 })?;
                    let dst_hi = if wide { get(52)? } else { 0 };
                    status = if src_hi != 0 || size_hi != 0 || dst_hi != 0 {
                        1
                    } else {
                        self.copy_vm_range(src, size, dst)
                    };
                }
                (Some("task"), 3402) if req.len() == 24 => {
                    let ports = self.task_threads();
                    let n = ports.len() as u32;
                    let addr = if n == 0 {
                        0
                    } else {
                        let p = self.allocate(n * 4, 3)?;
                        self.put(p, &words(&ports))?;
                        p
                    };
                    data = words(&[1, addr, n, 0x02110101, 0, 1, n]);
                    complex = true;
                    include_status = false;
                }
                (Some("thread"), 3612) if req.len() == 40 => {
                    let fixed = self.rights.policies.contains_key(&(remote, 2))
                        || self.rights.policies.get(&(remote, 1)).is_some_and(|p| p.first() == Some(&0));
                    if get(32)? != 3 || get(36)? < 10 {
                        status = 4;
                    } else if let Some(info) = self.basic_thread_info(remote, if fixed { 2 } else { 1 }) {
                        data = words(&[10]);
                        data.extend(words(&info));
                    } else {
                        status = 37;
                    }
                }
                (Some("thread"), 3603) if req.len() == 40 => {
                    if let Some(values) = self.thread_state(remote, get(32)?) {
                        if values.len() <= get(36)? as usize {
                            data = words(&[values.len() as u32]);
                            data.extend(words(&values));
                        } else {
                            status = 4;
                        }
                    } else {
                        status = 4;
                    }
                }
                (Some("thread"), 3605 | 3606) if req.len() == 24 => {
                    status = self.change_suspend(remote, id == 3605);
                }
                (Some("task"), 3409) if get(32)? == 4 => {
                    if std::env::var_os("ALUMINA_TRACE_BOOTSTRAP").is_some() {
                        eprintln!("bootstrap get pid={} cached={:?} kind={:?}", self.process.pid, self.rights.bootstrap, self.rights.bootstrap.and_then(|p| self.rights.kind(p)));
                    }
                    port = Some(match self.rights.bootstrap {
                        Some(0) => 0,
                        Some(p) if self.rights.destroyed.borrow().contains(&p) => u32::MAX,
                        Some(p) => {
                            let kind = self.rights.catalog.borrow().get(&p).copied().context("bootstrap port missing from kernel catalog")?;
                            self.rights.names.insert(p, kind);
                            let refs = self.rights.refs.entry(p).or_default();
                            *refs = refs.saturating_add(1);
                            self.rights.send_rights.borrow_mut().add(p, 1, false);
                            p
                        }
                        None => self.rights.copy_special_send("bootstrap"),
                    })
                }
                (Some("task"), 3418) => {
                    let init = get(36)?;
                    if req.len() != 40 || get(32)? > 1 || init > i32::MAX as u32 {
                        status = 4
                    } else {
                        let p = self.rights.alloc("semaphore");
                        self.rights.counts.borrow_mut().insert(p, init);
                        self.rights.semaphore_owner.insert(p, remote);
                        port = Some(p);
                    }
                }
                (Some("task"), 3419) => {
                    if req.len() != 40 || get(24)? != 1 || req[39] != 0 {
                        status = (-304i32) as u32;
                    } else {
                        let p = get(28)?;
                        if self.rights.semaphore_owner.get(&p) != Some(&remote) {
                            status = 4;
                        } else {
                            self.rights.semaphore_owner.remove(&p);
                            self.rights.counts.borrow_mut().remove(&p);
                            self.rights.destroyed.borrow_mut().insert(p);
                            self.world.calendar_notifications.borrow_mut().remove(&p);
                            if req[38] == 17 {
                                let refs = self.rights.refs.entry(p).or_default();
                                *refs = refs.saturating_sub(1);
                                if *refs == 0 {
                                    self.rights.names.remove(&p);
                                }
                            }
                        }
                    }
                }
                (Some("host"), 205) => port = Some(self.rights.special("ioMaster")),
                (Some("ioMaster"), 2809) => {
                    if let Some((path, _)) = crate::iokit::mig_string(&req, 32) {
                        if let Some(idx) = self.pack.tree.find(&path) {
                            let existing = self
                                .rights
                                .registry
                                .iter()
                                .find_map(|(&p, &i)| (i == idx).then_some(p));
                            let p = match existing {
                                Some(p) => {
                                    self.rights.copy_returned_right(p);
                                    p
                                }
                                None => self.rights.alloc("registry"),
                            };
                            self.rights.registry.insert(p, idx);
                            port = Some(p)
                        } else {
                            port = Some(0)
                        }
                    } else {
                        status = 0xe00002c2
                    }
                }
                (Some("task"), 3201) => {
                    let name = get(32)?;
                    if let Some(kind) = self.rights.names.get(&name) {
                        if *kind == "dead" || self.rights.destroyed.borrow().contains(&name) {data=words(&[0x100000]);} else {
                        let mask = if *kind == "set" { 0x80000 } else { 0 }
                            | if self.rights.owns.contains(&name) {
                                0x20000
                            } else {
                                0
                            }
                            | if self.rights.once.contains_key(&name) {
                                0x40000
                            } else {
                                0
                            }
                            | if self.rights.refs.get(&name).copied().unwrap_or(0) > 0 {
                                0x10000
                            } else {
                                0
                            };
                        let requested=self.rights.death_watchers.borrow().contains_key(&(name,self.process.pid));
                        data = words(&[mask | if requested {0x80000000} else {0}]);
                        }
                    } else {
                        status = 15
                    }
                }
                (Some("task"), 3204) if req.len() == 36 => {
                    match get(32)? {
                        1 => {
                            self.rights.set_owner_tid(self.threads.tid);
                            let port = self.rights.alloc("receive");
                            if std::env::var_os("ALUMINA_TRACE_INTEREST").is_some() && self.program.ends_with("/CommCenter") {
                                eprintln!("io-port-alloc pid={} tid={} receive port={port:#x} lr={:#x} mig=3204", self.process.pid, self.threads.tid, crate::machine::reg(&self.vm.cpu, 14));
                            }
                            data = words(&[port]);
                        }
                        3 => data = words(&[self.rights.alloc("set")]),
                        4 => data = words(&[self.rights.alloc("dead")]),
                        _ => status = 4,
                    }
                }
                (Some("task"), 3205) if req.len() == 36 => {
                    status = self.trap(-17, remote, get(32)?, 0, 0, 0)?;
                }
                (Some("task"), 3206) if req.len() == 36 => {
                    status = self.trap(-18, remote, get(32)?, 0, 0, 0)?;
                }
                (Some("task"), 3207) if req.len() == 40 => {
                    match self.rights.port_refs(self.process.pid, get(32)?, get(36)?) {
                        Ok(refs) => data = words(&[refs]),
                        Err(error) => status = error,
                    }
                }
                (Some("task"), 3208) => {
                    if req.len() != 44 {
                        status = (-304i32) as u32;
                    } else {
                        let name = get(32)?;
                        let right = get(36)?;
                        let delta = get(40)? as i32;
                        let pid = self.process.pid;
                        if let Some(kind) = self.rights.names.get(&name).copied() {
                        let destroyed = self.rights.destroyed.borrow().contains(&name);
                        match right {
                            // MACH_PORT_RIGHT_SEND
                            0 => {
                            let has_send = self.rights.refs.get(&name).copied().unwrap_or(0) != 0
                                && !self.rights.once.contains_key(&name)
                                && kind != "dead"
                                && !destroyed
                                && (!self.rights.owns.contains(&name)
                                    || self
                                        .rights
                                        .send_rights
                                        .borrow()
                                        .ports
                                        .get(&name)
                                        .is_some_and(|port| port.references != 0));
                            if !has_send {
                                status = 17;
                            } else {
                                let refs = self.rights.refs.entry(name).or_default();
                                let updated = if delta >= 0 {
                                    refs.checked_add(delta as u32)
                                } else {
                                    refs.checked_sub(delta.unsigned_abs())
                                };
                                match updated {
                                    Some(updated) if updated <= u16::MAX as u32 => {
                                        if updated > *refs {
                                            self.rights
                                                .send_rights
                                                .borrow_mut()
                                                .add(name, updated - *refs, false);
                                        } else {
                                            self.rights
                                                .send_rights
                                                .borrow_mut()
                                                .remove(name, *refs - updated);
                                        }
                                        *refs = updated;
                                        if updated == 0 && !self.rights.owns.contains(&name) {
                                            self.rights.names.remove(&name);
                                            self.rights.catalog.borrow_mut().remove(&name);
                                            self.rights.port_objects.remove(&name);
                                            self.rights.registry.remove(&name);
                                            if let Some(watch) = self
                                                .rights
                                                .death_watchers
                                                .borrow_mut()
                                                .remove(&(name, pid))
                                            {
                                                self.rights.enqueue_kernel(
                                                    watch.notify,
                                                    vec![18 << 8, 36, 0, watch.notify, 0, 65, 0, 1, name],
                                                );
                                            }
                                        }
                                    }
                                    Some(_) => status = 19,
                                    None => status = 18,
                                }
                            }
                            }
                            // MACH_PORT_RIGHT_RECEIVE
                            1 => {
                            if !self.rights.owns.contains(&name) {
                                status = 17;
                            } else if delta == 0 {
                                status = 0;
                            } else if delta != -1 {
                                status = 18;
                            } else {
                                self.rights.relinquish_receive(name);
                                self.world.calendar_notifications.borrow_mut().remove(&name);
                                self.rights
                                    .members
                                    .retain(|&(set, member), _| member != name && set != name);
                            }
                            }
                            // MACH_PORT_RIGHT_SEND_ONCE
                            2 => {
                            if !self.rights.once.contains_key(&name) {
                                status = 17;
                            } else if delta == 0 {
                                status = 0;
                            } else if delta != -1 {
                                status = 18;
                            } else {
                                self.rights.release_once(name);
                                self.rights.names.remove(&name);
                                self.rights.catalog.borrow_mut().remove(&name);
                            }
                            }
                            // MACH_PORT_RIGHT_PORT_SET
                            3 => {
                            if kind != "set" {
                                status = 17;
                            } else if delta == 0 {
                                status = 0;
                            } else if delta != -1 {
                                status = 18;
                            } else {
                                self.rights.members.retain(|&(set, _), _| set != name);
                                self.rights.names.remove(&name);
                                self.rights.catalog.borrow_mut().remove(&name);
                            }
                            }
                            // MACH_PORT_RIGHT_DEAD_NAME
                            4 => {
                            if kind != "dead" && !destroyed {
                                status = 17;
                            } else {
                                if let Some(extra) = self
                                    .rights
                                    .dead_credits
                                    .borrow_mut()
                                    .remove(&(name, pid))
                                {
                                    let refs = self.rights.refs.entry(name).or_default();
                                    *refs = refs.saturating_add(extra);
                                }
                                let refs = self.rights.refs.entry(name).or_default();
                                let updated = if delta >= 0 {
                                    refs.checked_add(delta as u32)
                                } else {
                                    refs.checked_sub(delta.unsigned_abs())
                                };
                                match updated {
                                    Some(updated) if updated <= u16::MAX as u32 => {
                                        *refs = updated;
                                        if updated == 0 {
                                            self.rights.names.remove(&name);
                                            self.rights.catalog.borrow_mut().remove(&name);
                                        }
                                    }
                                    Some(_) => status = 19,
                                    None => status = 18,
                                }
                            }
                            }
                            _ => status = 17,
                        }
                        if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                            eprintln!(
                                "bb-modrefs pid={} name={} right={} delta={} status={}",
                                pid, name, right, delta, status
                            );
                        }
                        } else {
                            status = 15;
                        }
                    }
                }
                (Some("task"), 3211) if req.len() == 36 => {
                    let set = get(32)?;
                    if self.rights.names.get(&set) != Some(&"set") {
                        status = 17
                    } else {
                        let ports: Vec<u32> = self
                            .rights
                            .members
                            .range((set,0)..=(set,u32::MAX))
                            .map(|(&(_,member), _)| member)
                            .collect();
                        let length = (ports.len() * 4) as u32;
                        let addr = if length != 0 {
                            let addr = self.allocate(length, 3)?;
                            self.put(addr, &words(&ports))?;
                            addr
                        } else {
                            0
                        };
                        data = words(&[1, addr, length, 0x01000101, 0, 1, ports.len() as u32]);
                        complex = true;
                        include_status = false;
                    }
                }
                (Some("task"), 3212) if req.len() == 40 => {
                    status = self.trap(-20, remote, get(32)?, get(36)?, 0, 0)?;
                }
                (Some("task"), 3214) if req.len() == 52 => {
                    let poly = get(28)?;
                    let disp = (get(36)? >> 16) & 0xff;
                    let name = get(48)?;
                    status = self.trap(-21, remote, name, poly, disp, 0)?;
                }
                (Some("task"), 3226) if req.len() == 40 => {
                    status = self.trap(-22, remote, get(32)?, get(36)?, 0, 0)?;
                }
                (Some("task"), 3227) if req.len() == 40 => {
                    status = self.trap(-23, remote, get(32)?, get(36)?, 0, 0)?;
                }
                (Some("task"), 3215) if req.len() == 40 => {
                    let name = get(32)?;
                    let requested = get(36)?;
                    if self.rights.kind(name).is_none() {status = 15;}
                    else if self.rights.destroyed.borrow().contains(&name) {status = 17;}
                    else {match requested {
                        16 if self.rights.owns.contains(&name) => {
                            self.rights.members.retain(|&(_,member), _| member != name);
                            port = Some(name); disposition = 16;
                        }
                        17 if self.rights.refs.get(&name).copied().unwrap_or(0) > 0 => port = Some(name),
                        18 if self.rights.once.contains_key(&name) => {
                            port = self.rights.once.remove(&name);
                            self.rights.names.remove(&name);
                            self.rights.catalog.borrow_mut().remove(&name);
                            disposition = 18;
                        }
                        19 | 20 if requested == 19 && self.rights.refs.get(&name).copied().unwrap_or(0) > 0 || requested == 20 && self.rights.owns.contains(&name) => {
                            let refs = self.rights.refs.entry(name).or_default();
                            *refs = refs.saturating_add(1); self.rights.send_rights.borrow_mut().add(name,1,requested==20); port = Some(name);
                        }
                        21 if self.rights.owns.contains(&name) => {
                            port = Some(name); disposition = 18;
                        }
                        16..=21 => status = 17,
                        _ => status = 4,
                    }}
                }
                (Some("task"), 3217) => {
                    let p = get(32)?;
                    if self.rights.names.get(&p) != Some(&"receive") {
                        status = 15
                    } else if !self.rights.owns.contains(&p) {
                        status = 17;
                    } else {
                        let lim = self.rights.limits.borrow().get(&p).copied().unwrap_or(5);
                        match get(36)? {
                            1 => data = words(&[1, lim]),
                            2 => {
                                let rights = self.rights.send_rights.borrow();
                                let state = rights.ports.get(&p);
                                let info = [
                                    self.rights
                                        .members
                                        .keys()
                                        .filter(|(_, member)| *member == p)
                                        .count() as u32,
                                    self.rights.seq.get(&p).copied().unwrap_or(0),
                                    state.map_or(0, |s| s.make_count),
                                    lim,
                                    self.rights
                                        .queues
                                        .borrow()
                                        .get(&p)
                                        .map_or(0, |q| q.len() as u32),
                                    0,
                                    u32::from(state.is_some_and(|s| s.references != 0)),
                                    u32::from(self.rights.backups.borrow().contains_key(&p)),
                                    u32::from(state.is_some_and(|s| s.notify.is_some())),
                                    state.map_or(0, |s| s.status_flags),
                                ];
                                let n = (get(40)? as usize).min(info.len());
                                data = words(&[n as u32]);
                                data.extend(words(&info[..n]));
                            }
                            _ => status = 4,
                        }
                    }
                }
                (Some("host"), 206) if req.len() == 36 => match get(32)? {
                    0 => port = Some(self.rights.special("monotonicClock")),
                    1 => port = Some(self.rights.special("calendarClock")),
                    _ => status = 4,
                },
                (Some("host"), 413) if req.len() == 52 => {
                    let name = get(28)?;
                    let slot = get(48)?;
                    if self.process.uid != 0 || !(8..=20).contains(&slot) { status = 4; }
                    else if get(24)? != 1 || req[39] != 0 || req[38] != 19 { status = (-300i32) as u32; }
                    else if name == 0 { self.world.host_ports.borrow_mut().remove(&slot); }
                    else if self.rights.kind(name).is_none() || self.rights.destroyed.borrow().contains(&name) { status = 20; }
                    else { self.world.host_ports.borrow_mut().insert(slot, name); }
                }
                (Some("host"), 412) if req.len() == 40 => {
                    let slot = get(36)?;
                    if self.process.uid != 0 || !(1..=20).contains(&slot) { status = 4; }
                    else {
                        let name = match slot {
                            1 | 2 => self.rights.copy_special_send("host"),
                            3 => self.rights.copy_special_send("ioMaster"),
                            _ => self.world.host_ports.borrow().get(&slot).copied().unwrap_or(0),
                        };
                        if self.rights.destroyed.borrow().contains(&name) { port = Some(u32::MAX); }
                        else {
                            if slot > 3 && let Some(&kind) = self.rights.catalog.borrow().get(&name) {
                                self.rights.names.insert(name, kind);
                                *self.rights.refs.entry(name).or_default() += 1;
                                self.rights.send_rights.borrow_mut().add(name,1,false);
                            }
                            port = Some(name);
                        }
                    }
                }
                (Some("host"), 217) if req.len() == 52 => {
                    let port = get(28)?;
                    let flavor = get(48)?;
                    if get(24)? != 1 || req[39] != 0 || req[38] != 21 { status = (-300i32) as u32; }
                    else if flavor != 0 { status = 4; }
                    else if self.rights.kind(port) != Some("receive") || !self.rights.owns.contains(&port) { status = 20; }
                    else {
                        use std::collections::btree_map::Entry;
                        match self.world.calendar_notifications.borrow_mut().entry(port) {
                            Entry::Vacant(slot) => { slot.insert(flavor); }
                            Entry::Occupied(_) => status = 5,
                        }
                    }
                }
                (Some("host"), 216) if req.len() == 40 => {
                    if get(32)? == 3 && get(36)? >= 4 {
                        data = words(&[4]);
                        data.extend(words(&self.world.clock.cpu_load()));
                    } else { status = 4; }
                }
                (Some("host"), 200) if req.len() == 40 => {
                    let flavor = get(32)?;
                    let cap = get(36)? as usize;
                    let info: &[u32] = match flavor {
                        1 => &[2, 2, 512 << 20, 12, 9, 0, 2, 2, 2, 2, 512 << 20, 0],
                        3 => &[10, 1],
                        5 => &[31, 31, 31, 31, 0, 63, 31, 31],
                        _ => &[],
                    };
                    if info.is_empty() || cap < if flavor == 1 { 5 } else { info.len() } {
                        status = 4;
                    } else {
                        let n = cap.min(info.len());
                        data = words(&[n as u32]);
                        data.extend(words(&info[..n]));
                    }
                }
                (Some("thread"), 3600) if req.len() == 24 => {
                    if !self.terminate_thread(remote) {
                        status = 4
                    }
                }
                (Some("thread"), 3616 | 3617 | 3618) => {
                    let flavor = get(32)?;
                    let count = get(36)? as usize;
                    let initial = match flavor {
                        1 => vec![1],
                        2 => vec![0, 0, 0, 1],
                        3..=5 => vec![0],
                        _ => vec![],
                    };
                    if initial.is_empty() {
                        status = 4;
                    } else if id == 3616 {
                        if !matches!(flavor, 1 | 2 | 4)
                            || count != if flavor == 2 { 2 } else { 1 }
                            || req.len() != 44 + 4 * count
                            || get(40)? > 127
                        {
                            status = 4;
                        } else {
                            self.base_priority = Some(get(40)?);
                        }
                    } else if id == 3617 {
                        if req.len() != 40 + 4 * count || count != initial.len() {
                            status = 4;
                        } else {
                            self.rights.policies.insert(
                                (remote, flavor),
                                (0..count)
                                    .map(|i| get(40 + i * 4))
                                    .collect::<Result<Vec<_>>>()?,
                            );
                        }
                    } else if req.len() != 44 || count < initial.len() {
                        status = 4;
                    } else {
                        let use_default = get(40)? != 0;
                        let v = if use_default {
                            &initial
                        } else {
                            self.rights
                                .policies
                                .get(&(remote, flavor))
                                .unwrap_or(&initial)
                        };
                        data = words(&[v.len() as u32]);
                        data.extend(words(v));
                        data.extend(words(&[use_default as u32]));
                    }
                }
                (Some("monotonicClock"), 1000) => {
                    let dur = self.world.clock.elapsed();
                    data = words(&[dur.as_secs() as u32, dur.subsec_nanos()]);
                }
                (Some("calendarClock"), 1000) => {
                    let dur = self.world.clock.calendar().duration_since(std::time::UNIX_EPOCH)?;
                    data = words(&[dur.as_secs() as u32, dur.subsec_nanos()]);
                }
                (Some("task"), 3410) if req.len() == 52 => {
                    let p = get(28)?;
                    if get(48)? != 4 || p != 0 && !self.rights.names.contains_key(&p) {
                        status = 4
                    } else {
                        if std::env::var_os("ALUMINA_TRACE_BOOTSTRAP").is_some() {
                            eprintln!("bootstrap SET pid={} port={p:#x} kind={:?}", self.process.pid, self.rights.kind(p));
                        }
                        self.rights.bootstrap = Some(p);
                    }
                }
                (Some("task"), 3403) if req.len() == 52 => {
                    let n = get(32)?;
                    if n > 3 || req[39] != 2 {
                        status = 4
                    } else {
                        let mut ports = [0; 3];
                        for i in 0..n {
                            let p = self.u32(get(28)? + i * 4)?;
                            if p != 0 && !self.rights.names.contains_key(&p) {
                                status = 15;
                                break;
                            }
                            ports[i as usize] = p;
                        }
                        if status == 0 {
                            self.rights.registered = ports;
                        }
                    }
                }
                (Some("bootstrap"), 417) if req.len() >= 48 => {
                    let n = get(44)? as usize;
                    if n == 0 || 48 + n.next_multiple_of(4) != req.len() || req[47 + n] != 0 {
                        status = (-304i32) as u32
                    } else {
                        self.stdout.extend_from_slice(&req[48..47 + n]);
                        self.stdout.push(b'\n');
                    }
                }
                (Some("task"), 3404) => {
                    let p = self.allocate(12, 3)?;
                    self.put(p, &words(&self.rights.registered))?;
                    data = words(&[1, p, 3, 0x02110101, 0, 1, 3]);
                    complex = true;
                    include_status = false;
                }
                (Some("task"), 3414) => {
                    complex = true;
                    include_status = false;
                    data = words(&[32]);
                    for _ in 0..32 {
                        data.extend(words(&[0, 0, 17 << 16]))
                    }
                    data.extend(words(&[0, 1, 0]));
                }
                (Some("task"), 3228 | 3229) => {
                    let name = get(32)?;
                    let wide = self.pack.ios6();
                    let size = if id == 3228 { 36 } else if wide { 44 } else { 40 };
                    if req.len() != size { status = (-304i32) as u32; }
                    else if self.rights.kind(name).is_none() {status = 15;}
                    else if !self.rights.owns.contains(&name) {status = 17;}
                    else if id == 3228 {
                        let context = self.rights.contexts.borrow().get(&name).copied().unwrap_or(0);
                        data = words(&[context as u32]);
                        if wide {data.extend(((context >> 32) as u32).to_le_bytes());}
                    } else {
                        let high = if wide { get(40)? } else { 0 };
                        self.rights.contexts.borrow_mut().insert(name, u64::from(get(36)?) | (u64::from(high) << 32));
                    }
                }
                (Some("task"), 3218) => {
                    // mig supplies an inline array of count words. Some attribute
                    // flavors take no data, so inspect the flavor before the array.
                    if req.len() < 44 || (req.len() - 44) != get(40)? as usize * 4 {
                        status = (-304i32) as u32; // MIG_BAD_ARGUMENTS
                    } else {
                        let name = get(32)?;
                        if !self.rights.names.contains_key(&name) { status = 15; }
                        else if !self.rights.owns.contains(&name) { status = 17; }
                        else if get(36)? == 1 && get(40)? >= 1 && get(44)? <= 1024 {
                            self.rights.limits.borrow_mut().insert(name, get(44)?);
                        } else if matches!(get(36)?, 4 | 5) && get(40)? == 0 {
                            let mut ledger = self.rights.send_rights.borrow_mut();
                            if let Some(port) = ledger.ports.get_mut(&name) {
                                port.status_flags |= if get(36)? == 4 { 0x09 } else { 0x08 };
                            } else { status = 17; }
                        } else { status = 4; }
                    }
                }
                (Some("task"), 3213) if req.len() == 60 => {
                    let name = get(48)?;
                    let ty = get(52)?;
                    let notify = get(28)?;
                    if !self.rights.names.contains_key(&name) {
                        status = 15
                    } else if !matches!(ty, 65 | 66 | 69..=72) {
                        status = 4
                    } else {

                        let prev = if ty == 69 {
                            if !self.rights.owns.contains(&name) {status = 17; None}
                            else if notify == 0 {self.rights.backups.borrow_mut().remove(&name)}
                            else {self.rights.backups.borrow_mut().insert(name, notify)}
                        } else if ty == 70 {
                            if !self.rights.owns.contains(&name) {status=17; None}
                            else {self.rights.send_rights.borrow_mut().request(name, notify, get(56)?)}
                        } else if ty == 66 || ty == 72 {
                            let key = (name,self.process.pid);
                            let immediate = get(56)? != 0;
                            let previous=self.rights.death_watchers.borrow_mut().remove(&key);
                            if self.rights.destroyed.borrow().contains(&name) {
                                if notify == 0 || !immediate && ty == 72 {status=4;}
                                else { *self.rights.refs.entry(name).or_default() += 1; self.rights.enqueue_kernel(notify,vec![18<<8,36,0,notify,0,72,0,1,name]);}
                            } else if notify != 0 {
                                self.rights.death_watchers.borrow_mut().insert(key,PortWatch{notify,send_possible:ty==66,armed:immediate});
                                if ty == 66 && immediate {self.rights.notify_writable(name);}
                            }
                            previous.map(|watch|watch.notify)
                        } else if notify == 0 {
                            self.rights.notify.remove(&(name, ty))
                        } else {
                            self.rights.notify.insert((name, ty), notify)
                        };
                        if status == 0 {port = Some(prev.unwrap_or(0)); disposition = 18;}
                    }
                }
                (Some("bootstrap"), 404) => {
                    if std::env::var_os("ALUMINA_TRACE_BOOTSTRAP").is_some() {
                        let n = get(32)?.min(256) as usize;
                        let name = String::from_utf8_lossy(&req[36..(36 + n).min(req.len())]).into_owned();
                        eprintln!("bootstrap LOOKUP SHORT-CIRCUIT pid={} id=404 name={name:?} -> 1102", self.process.pid);
                    }
                    status = 1102;
                }
                (Some("bootstrap"), 416) => data = words(&[0, 0]),
                _ => {
                    status = (-303i32) as u32;
                    if std::env::var_os("ARMV7_TRACE").is_some()
                        || std::env::var_os("ARMV7_TRACE_RPC_ERRORS").is_some()
                    {
                        eprintln!("unimplemented Mach RPC {id} to {kind:?}")
                    }
                }
            }
        }
        if let Some(p) = port {
            complex = true;
            include_status = false;
            data = words(&[1, p, 0, disposition << 16]);
            if port_status {
                data.extend(words(&[0, 1, status]));
            }
        }
        if include_status {
            let mut body = words(&[0, 1, status]);
            body.append(&mut data);
            data = body;
        }
        let len = 24 + data.len();

        let mut msg = words(&[
            if complex { 1 << 31 } else { 0 },
            len as u32,
            0,
            local,
            0,
            id + 100,
        ]);
        msg.extend(data);
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn port_refcounts_follow_the_requested_right_in_the_local_space() {
        let mut rights = super::Ports::default();
        let port = rights.alloc("receive");
        let set = rights.alloc("set");
        let dead = rights.alloc("dead");
        let pid = 501;
        rights.refs.insert(port, 3);
        assert_eq!(rights.port_refs(pid, port, 0), Ok(3));
        assert_eq!(rights.port_refs(pid, port, 1), Ok(1));
        assert_eq!(rights.port_refs(pid, port, 2), Ok(0));
        assert_eq!(rights.port_refs(pid, set, 3), Ok(1));
        assert_eq!(rights.port_refs(pid, dead, 4), Ok(1));
        rights.destroyed.borrow_mut().insert(port);
        rights.dead_credits.borrow_mut().insert((port, pid), 1);
        assert_eq!(rights.port_refs(pid, port, 0), Ok(0));
        assert_eq!(rights.port_refs(pid, port, 4), Ok(4));
        assert_eq!(rights.port_refs(pid + 1, port, 4), Ok(3));
        for invalid in [0, u32::MAX] {
            assert_eq!(rights.port_refs(pid, invalid, 0), Ok(1));
            assert_eq!(rights.port_refs(pid, invalid, 2), Ok(1));
            assert_eq!(rights.port_refs(pid, invalid, 3), Err(15));
        }
        assert_eq!(rights.port_refs(pid, 12345, 0), Err(15));
        assert_eq!(rights.port_refs(pid, port, 6), Err(18));
    }
    #[test]
    fn mach_port_mod_refs_tracks_send_rights_and_rejects_invalid_deltas() -> Result<()> {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        let task = m.trap(-28, 0, 0, 0, 0, 0)?;
        let request = |id, args: &[u32]| {
            let mut words_ = vec![0, 32 + 4 * args.len() as u32, task, 123, 0, id, 0, 1];
            words_.extend(args);
            words(&words_)
        };
        let status = |reply: &[u8]| word(reply, 32).unwrap();

        let service = m.rights.alloc("ioService");
        assert_eq!(status(&m.rpc(request(3208, &[service, 0, 1]))?), 0);
        assert_eq!(status(&m.rpc(request(3208, &[service, 0, 1]))?), 0);
        assert_eq!(word(&m.rpc(request(3207, &[service, 0]))?, 36)?, 3);
        assert_eq!(status(&m.rpc(request(3208, &[service, 0, u32::MAX]))?), 0);
        assert_eq!(word(&m.rpc(request(3207, &[service, 0]))?, 36)?, 2);
        assert_eq!(status(&m.rpc(request(3208, &[service, 0, (-3i32) as u32]))?), 18);
        assert_eq!(word(&m.rpc(request(3207, &[service, 0]))?, 36)?, 2);
        assert_eq!(status(&m.rpc(request(3208, &[service, 1, 1]))?), 17);
        assert_eq!(status(&m.rpc(request(3208, &[service, 5, 1]))?), 17);
        assert_eq!(status(&m.rpc(request(3208, &[service, 0, u32::MAX]))?), 0);
        assert_eq!(status(&m.rpc(request(3208, &[service, 0, u32::MAX]))?), 0);
        assert!(!m.rights.names.contains_key(&service));
        assert_eq!(status(&m.rpc(request(3208, &[service, 0, u32::MAX]))?), 15);

        let receive = m.rights.alloc("receive");
        assert_eq!(m.trap(-21, task, receive, receive, 20, 0)?, 0);
        assert_eq!(status(&m.rpc(request(3208, &[receive, 0, 1]))?), 0);
        assert_eq!(word(&m.rpc(request(3207, &[receive, 0]))?, 36)?, 2);
        assert_eq!(status(&m.rpc(request(3208, &[receive, 1, 1]))?), 18);
        assert_eq!(status(&m.rpc(request(3208, &[receive, 0, (-2i32) as u32]))?), 0);
        assert!(m.rights.owns.contains(&receive));
        assert_eq!(word(&m.rpc(request(3207, &[receive, 0]))?, 36)?, 0);

        let dead = m.rights.alloc("ioService");
        m.rights.destroyed.borrow_mut().insert(dead);
        assert_eq!(status(&m.rpc(request(3208, &[dead, 0, 1]))?), 17);
        assert_eq!(status(&m.rpc(request(3208, &[dead, 4, 1]))?), 0);
        assert_eq!(status(&m.rpc(request(3208, &[dead, 4, (-2i32) as u32]))?), 0);
        assert!(!m.rights.names.contains_key(&dead));

        let full = m.rights.alloc("ioService");
        m.rights.refs.insert(full, u16::MAX as u32);
        assert_eq!(status(&m.rpc(request(3208, &[full, 0, 1]))?), 19);
        assert_eq!(status(&m.rpc(request(3208, &[full, 0]))?), (-304i32) as u32);
        Ok(())
    }
    use super::*;
    use crate::{macho::map, pack::Pack};
    use std::path::Path;

    #[test]
    fn inserting_a_copy_of_a_send_right_preserves_its_make_count() -> Result<()> {
        let spec = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(Pack::empty(), &spec, "/probe", false)?;
        let task = m.trap(-28, 0, 0, 0, 0, 0)?;
        let port = m.rights.alloc("receive");
        assert_eq!(m.trap(-21, task, port, port, 19, 0)?, 17);
        assert_eq!(m.trap(-21, task, port, port, 20, 0)?, 0);
        assert_eq!(m.trap(-21, task, port, port, 19, 0)?, 0);
        assert_eq!(m.trap(-21, task, port, port, 19, 0)?, 0);
        assert_eq!(m.rights.port_refs(m.process.pid, port, 0), Ok(3));
        assert_eq!(m.rights.send_rights.borrow().ports[&port].make_count, 1);
        Ok(())
    }

    #[test]
    fn separate_tasks_transfer_self_rights_and_resolve_their_owners() -> Result<()> {
        let mut parent=Machine::empty(Pack::empty(),&Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),"/probe",false)?;
        map(&mut parent.vm.cpu,0x2000,4096,3)?;
        let parent_self=parent.trap(-28,0,0,0,0,0)?;
        parent.fork_process()?;
        let mut child=parent.siblings.pop().unwrap();
        let child_self=child.trap(-28,0,0,0,0,0)?;
        assert_ne!(parent_self,child_self);
        fn send_task(from:&mut Machine,to:&mut Machine,task:u32) -> Result<u32> {
            let channel=to.rights.alloc("receive");
            from.rights.names.insert(channel,"receive");
            from.put(0x2000,&words(&[0x80000013,40,channel,0,0,125,1,task,0,19<<16]))?;
            assert_eq!(from.mach_msg(0x2000,1,40,0,0,0)?,0);
            assert_eq!(to.receive_msg(0x2000,128,channel,0)?,Some(0));
            to.u32(0x201c)
        }
        let remote_parent=send_task(&mut parent,&mut child,parent_self)?;
        let remote_child=send_task(&mut child,&mut parent,parent_self)?; // cached pre-fork self
        assert_eq!(child.trap(-46,remote_parent,0x2100,0,0,0)?,0);
        assert_eq!(child.u32(0x2100)?,parent.process.pid);
        assert_eq!(parent.trap(-46,remote_child,0x2100,0,0,0)?,0);
        assert_eq!(parent.u32(0x2100)?,child.process.pid);
        assert_eq!(send_task(&mut child,&mut parent,remote_parent)?,parent_self);
        Ok(())
    }
    #[test]
    fn destroying_a_set_wakes_its_receiver_and_preserves_other_sets() -> Result<()> {
        let mut m=Machine::empty(Pack::empty(),&Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),"/probe",false)?;
        map(&mut m.vm.cpu,0x2000,4096,3)?;
        let task=m.trap(-28,0,0,0,0,0)?;
        let port=m.rights.alloc("receive");
        let set=m.rights.alloc("set");
        let other=m.rights.alloc("set");
        for s in [set,other] {assert_eq!(m.trap(-22,task,port,s,0,0)?,0);}
        assert_eq!(m.trap(-22,task,port,set,0,0)?,11);
        let q=m.files.insert(Rc::new(crate::files::OpenFile::new("kqueue",0)),0).unwrap();
        m.put(0x2000,&words(&[set,0x1fff8,0,0,0]))?;
        assert_eq!(m.kevent(q,0x2000,1,0,0,0)?,(0,false));
        assert_eq!(m.mach_msg(0x2000,2,0,128,set,0)?,0);
        m.switch_thread()?;
        assert!(m.threads.idle);
        assert_eq!(m.trap(-19,task,set,3,u32::MAX,0)?,0);
        m.switch_thread()?;
        assert!(!m.threads.idle);
        assert_eq!(reg(&m.vm.cpu,0),0x10004009);
        assert_eq!(m.deliver_events(q,0x2000,1)?,1);
        assert_eq!(m.u32(0x2004)?>>16 & 0x8010,0x8010);
        assert_eq!(m.deliver_events(q,0x2000,1)?,0);
        m.rights.enqueue_kernel(port,vec![0,24,0,port,0,78]);
        assert_eq!(m.receive_msg(0x2000,128,set,0)?,Some(0x10004002));
        assert_eq!(m.receive_msg(0x2000,128,other,0)?,Some(0));
        Ok(())
    }
    #[test]
    fn timer_port_has_one_outstanding_expiration_and_can_rearm() -> Result<()> {
        let mut m=Machine::empty(Pack::empty(),&Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),"/probe",false)?;
        map(&mut m.vm.cpu,0x2000,4096,3)?;
        let port=m.trap(-91,0,0,0,0,0)?;
        for _ in 0..3 {m.trap(-93,port,0,0,0,0)?;m.poll_timers();}
        assert_eq!(m.receive_msg(0x2000,128,port,0)?,Some(0));
        assert_eq!(m.u32(0x2004)?,48);
        assert_eq!(m.receive_msg(0x2000,128,port,0)?,None);
        m.trap(-93,port,0,0,0,0)?;m.poll_timers();
        assert_eq!(m.receive_msg(0x2000,128,port,0)?,Some(0));
        assert_eq!(m.trap(-92,port,0,0,0,0)?,0);
        assert!(!m.rights.owns.contains(&port));
        Ok(())
    }
    #[test]
    fn port_set_rotates_ready_members_independently_of_port_names() -> Result<()> {
        let mut machine = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        map(&mut machine.vm.cpu,0x2000,4096,3)?;
        let low=machine.rights.alloc("receive"); let high=machine.rights.alloc("receive");
        let set=machine.rights.alloc("set");
        for port in [low,high] {machine.rights.members.insert((set,port),ready_order());}
        for (port,id) in [(high,1),(high,3),(low,2)] {machine.rights.enqueue_kernel(port,vec![0,24,0,port,0,id]);}
        for expected in [1,2,3] {
            assert_eq!(machine.receive_msg(0x2000,128,set,0)?,Some(0));
            assert_eq!(machine.u32(0x2014)?,expected);
        }
        Ok(())
    }
    #[test]
    fn sparse_queues_and_fast_readable_match_full_port_set_scan() -> Result<()> {
        fn oracle_readable(rights: &Ports, port: u32) -> Option<u32> {
            let queues = rights.queues.borrow();
            if queues.get(&port).is_some_and(|q| !q.is_empty()) {
                return Some(port);
            }
            rights
                .members
                .range((port, 0)..=(port, u32::MAX))
                .filter_map(|(&(_, member), &rotated)| {
                    let queue = queues.get(&member)?;
                    (!queue.is_empty()).then_some((rotated.max(queue.posted), member))
                })
                .min()
                .map(|(_, member)| member)
        }
        let assert_eq_oracle = |rights: &Ports, ports: &[u32], label: &str| {
            for &p in ports {
                assert_eq!(
                    rights.readable(p),
                    oracle_readable(rights, p),
                    "readable mismatch for port {p:#x} ({label})"
                );
            }
        };

        let mut machine = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            false,
        )?;
        map(&mut machine.vm.cpu, 0x2000, 4096, 3)?;

        let empty_set = machine.rights.alloc("set");
        let small_set = machine.rights.alloc("set");
        let big_set = machine.rights.alloc("set");
        let other_set = machine.rights.alloc("set");

        let mut small_members = Vec::new();
        for _ in 0..3 {
            let p = machine.rights.alloc("receive");
            machine.rights.members.insert((small_set, p), ready_order());
            small_members.push(p);
        }
        let mut big_members = Vec::new();
        for _ in 0..80 {
            let p = machine.rights.alloc("receive");
            machine.rights.members.insert((big_set, p), ready_order());
            big_members.push(p);
        }
        let shared = big_members[40];
        machine.rights.members.insert((other_set, shared), ready_order());

        let mut unrelated = Vec::new();
        for _ in 0..12 {
            unrelated.push(machine.rights.alloc("receive"));
        }
        let all_sets = [empty_set, small_set, big_set, other_set, unrelated[0]];

        // 1. Empty queues & empty set -> None, matches oracle.
        assert!(machine.rights.queues.borrow().is_empty());
        assert_eq_oracle(&machine.rights, &all_sets, "empty queues");

        // 2. Single non-empty queue (min_q == max_q fast path) + wake epoch.
        let seen_before = crate::threads::mach_wake_epoch();
        machine.rights.enqueue_kernel(unrelated[0], vec![0, 24, 0, unrelated[0], 0, 10]);
        assert!(crate::threads::mach_woke_any(seen_before, |p| machine.rights.owns_port(p)));
        assert_eq_oracle(&machine.rights, &all_sets, "single unrelated queue");
        assert_eq!(machine.rights.readable(empty_set), None);
        assert_eq!(machine.rights.readable(small_set), None);
        assert_eq!(machine.rights.readable(big_set), None);
        assert_eq!(machine.rights.readable(unrelated[0]), Some(unrelated[0]));

        // 3. Small set (M=3 < Q=12, boot-like regime) and exact M==Q boundary.
        for (idx, &u) in unrelated.iter().skip(1).enumerate() {
            machine.rights.enqueue_kernel(u, vec![0, 24, 0, u, 0, 20 + idx as u32]);
        }
        machine.rights.enqueue_kernel(small_members[2], vec![0, 24, 0, small_members[2], 0, 31]);
        machine.rights.enqueue_kernel(small_members[0], vec![0, 24, 0, small_members[0], 0, 32]);
        assert_eq_oracle(&machine.rights, &all_sets, "small set M < Q");
        assert_eq!(machine.rights.readable(small_set), Some(small_members[2]));

        // Remove member from small_set, verify excluded, then re-insert and verify FIFO order.
        machine.rights.members.remove(&(small_set, small_members[2]));
        assert_eq_oracle(&machine.rights, &all_sets, "after member removal");
        assert_eq!(machine.rights.readable(small_set), Some(small_members[0]));
        machine.rights.members.insert((small_set, small_members[2]), ready_order());
        assert_eq_oracle(&machine.rights, &all_sets, "after member re-insertion");
        assert_eq!(machine.rights.readable(small_set), Some(small_members[0]));

        // Drain small_set & unrelated ports and verify sparse pruning.
        assert_eq!(machine.receive_msg(0x2000, 128, small_set, 0)?, Some(0));
        assert_eq!(machine.u32(0x2014)?, 32);
        assert!(!machine.rights.queues.borrow().contains_key(&small_members[0]));
        assert_eq!(machine.receive_msg(0x2000, 128, small_set, 0)?, Some(0));
        assert_eq!(machine.u32(0x2014)?, 31);
        assert!(!machine.rights.queues.borrow().contains_key(&small_members[2]));
        for &u in &unrelated {
            assert_eq!(machine.receive_msg(0x2000, 128, u, 0)?, Some(0));
        }
        assert!(machine.rights.queues.borrow().is_empty());

        // 4. Big set (M=80 > Q=3, triggers bounded probe -> queues.range switch):
        // queued members span low, mid (shared), and high indices to exercise both sides of `next_member`.
        machine.rights.enqueue_kernel(big_members[75], vec![0, 24, 0, big_members[75], 0, 51]);
        machine.rights.enqueue_kernel(shared, vec![0, 24, 0, shared, 0, 52]);
        machine.rights.enqueue_kernel(big_members[1], vec![0, 24, 0, big_members[1], 0, 53]);
        machine.rights.enqueue_kernel(big_members[75], vec![0, 24, 0, big_members[75], 0, 54]);
        assert_eq_oracle(&machine.rights, &all_sets, "big set M=80 > Q=3");

        // 5. TOO_LARGE preserve (opts & 4 != 0 / MACH_RCV_LARGE) keeps queue intact;
        //    TOO_LARGE discard (opts & 4 == 0) drops message and prunes empty queue.
        assert_eq!(machine.receive_msg(0x2000, 8, other_set, 4)?, Some(0x10004004));
        assert!(machine.rights.queues.borrow().contains_key(&shared));
        assert_eq!(machine.rights.readable(other_set), Some(shared));
        assert_eq!(machine.receive_msg(0x2000, 8, other_set, 0)?, Some(0x10004004));
        assert!(!machine.rights.queues.borrow().contains_key(&shared));
        assert_eq!(machine.rights.readable(other_set), None);

        // Remaining FIFO rotation on big_set: 51 (75), 53 (1), 54 (75).
        for expected in [51u32, 53, 54] {
            assert_eq_oracle(&machine.rights, &all_sets, "big set FIFO drain");
            assert_eq!(machine.receive_msg(0x2000, 128, big_set, 0)?, Some(0));
            assert_eq!(machine.u32(0x2014)?, expected);
        }
        assert!(machine.rights.queues.borrow().is_empty());

        // 6. Send-possible wakeup (notify_writable) fires when draining a full port.
        let full_port = small_members[1];
        let watcher_notify = machine.rights.alloc("receive");
        machine.rights.limits.borrow_mut().insert(full_port, 1);
        machine.rights.enqueue_kernel(full_port, vec![0, 24, 0, full_port, 0, 77]);
        machine.rights.death_watchers.borrow_mut().insert(
            (full_port, machine.process.pid),
            PortWatch { notify: watcher_notify, send_possible: true, armed: true },
        );
        let wake_before = crate::threads::mach_wake_epoch();
        assert_eq!(machine.receive_msg(0x2000, 128, full_port, 0)?, Some(0));
        assert!(!machine.rights.queues.borrow().contains_key(&full_port));
        assert!(crate::threads::mach_woke_any(wake_before, |p| machine.rights.owns_port(p)));
        assert_eq!(machine.rights.readable(watcher_notify), Some(watcher_notify));
        assert_eq!(machine.receive_msg(0x2000, 128, watcher_notify, 0)?, Some(0));
        assert_eq!(machine.u32(0x2014)?, 66);
        assert!(machine.rights.queues.borrow().is_empty());

        // 7. Large queue set (> 32 non-empty ports) matches oracle throughout full drain.
        for (idx, &p) in big_members.iter().take(40).enumerate() {
            machine.rights.enqueue_kernel(p, vec![0, 24, 0, p, 0, 100 + idx as u32]);
        }
        assert!(machine.rights.queues.borrow().len() > 32);
        for expected in 0..40 {
            assert_eq_oracle(&machine.rights, &all_sets, "large queue drain");
            assert_eq!(machine.receive_msg(0x2000, 128, big_set, 0)?, Some(0));
            assert_eq!(machine.u32(0x2014)?, 100 + expected as u32);
        }
        assert!(machine.rights.queues.borrow().is_empty());
        Ok(())
    }
    #[test]
    fn no_senders_waits_for_queued_and_received_rights() -> Result<()> {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut owner = Machine::empty(Pack::empty(), &resources, "/probe", false)?;
        map(&mut owner.vm.cpu, 0x2000, 4096, 3)?;
        owner.fork_process()?;
        let mut receiver = owner.siblings.pop().unwrap();
        let dest = receiver.rights.alloc("receive");
        let watched = owner.rights.alloc("receive");
        let notify = owner.rights.alloc("receive");
        owner.rights.names.insert(dest, "receive");
        owner.rights.send_rights.borrow_mut().request(watched, notify, 1);
        let message = words(&[0x80000013,40,dest,0,0,42,1,watched,0,20 << 16]);
        owner.put(0x2000, &message)?;
        assert_eq!(owner.mach_msg(0x2000,1,40,0,0,0)?,0);
        owner.poll_timers();
        assert_eq!(owner.receive_msg(0x2000,128,notify,0)?,None);
        assert_eq!(receiver.receive_msg(0x2000,128,dest,0)?,Some(0));
        let task = receiver.trap(-28,0,0,0,0,0)?;
        assert_eq!(receiver.trap(-19,task,watched,0,1,0)?,0);
        assert_eq!(receiver.trap(-18,task,watched,0,0,0)?,0);
        owner.poll_timers();
        assert_eq!(owner.receive_msg(0x2000,128,notify,0)?,None);
        assert_eq!(receiver.trap(-18,task,watched,0,0,0)?,0);
        owner.poll_timers();
        assert_eq!(owner.receive_msg(0x2000,128,notify,0)?,Some(0));
        assert_eq!(owner.u32(0x2014)?,70);
        assert_eq!(owner.u32(0x2020)?,1);
        assert_eq!(owner.receive_msg(0x2000,128,notify,0)?,None);
        Ok(())
    }
    #[test]
    fn transferred_send_once_can_reply_or_notify_its_original_receiver() -> Result<()> {
        let mut sender = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        map(&mut sender.vm.cpu,0x2000,4096,3)?;
        sender.fork_process()?;
        let mut child=sender.siblings.pop().unwrap();
        let chan=child.rights.alloc("receive");
        sender.rights.names.insert(chan,"receive");
        let reply=sender.rights.alloc("receive");
        for action in 0..3 {
            sender.put(0x2000,&words(&[0x80000013,40,chan,0,0,42,1,reply,0,21<<16]))?;
            assert_eq!(sender.mach_msg(0x2000,1,40,0,0,0)?,0);
            assert_eq!(child.receive_msg(0x2000,128,chan,0)?,Some(0));
            let alias=child.u32(0x201c)?;
            assert_ne!(alias,reply);
            assert!(!child.rights.owns.contains(&reply));
            if action == 2 {
                // Body copyin fails after consuming the reply destination.
                child.put(0x2000,&words(&[0x80000012,40,alias,0,0,123,1,0,0x10000000,0x01000101]))?;
                assert_eq!(child.mach_msg(0x2000,1,40,0,0,0)?,0x1000000c);
                assert_ne!(child.mach_msg(0x2000,1,40,0,0,0)?,0);
            } else if action == 1 {
                let task=child.trap(-28,0,0,0,0,0)?;
                assert_eq!(child.trap(-18,task,alias,0,0,0)?,0);
            } else {
                child.put(0x2000,&words(&[18,24,alias,0,0,123]))?;
                assert_eq!(child.mach_msg(0x2000,1,24,0,0,0)?,0);
                assert_ne!(child.mach_msg(0x2000,1,24,0,0,0)?,0);
            }
            assert_eq!(sender.receive_msg(0x2000,128,reply,0)?,Some(0));
            assert_eq!(sender.u32(0x2014)?, if action == 0 {123} else {71});
        }
        Ok(())
    }
    #[test]

    #[test]
    fn ionotification_port_is_the_marked_allocation_not_a_later_one() -> Result<()> {
        // The trap path marks the allocation whose caller return address is
        // IONotificationPortCreate's; later receive allocations on the same
        // thread (the CFRunLoop port) must not replace it.
        let mut rights = Ports::default();
        rights.owner_pid.set(121);
        rights.set_owner_tid(1006);
        let _older = rights.alloc("receive");
        let p = rights.alloc("receive");
        rights.mark_ionotification_port();
        let cf = rights.alloc("receive");
        assert_eq!(rights.ionotification_port(121, 1006), Some(p));
        assert_eq!(rights.last_receive_port_in_thread(121, 1006), Some(cf), "the plain latest-receive lookup would pick the CFRunLoop port");
        rights.set_owner_tid(1007);
        let _other = rights.alloc("receive");
        assert_eq!(rights.ionotification_port(121, 1006), Some(p), "another thread does not disturb the mark");
        assert_eq!(rights.ionotification_port(121, 1007), None, "an unmarked thread has no IONotificationPortCreate port");
        rights.remove_owned(p);
        assert_eq!(rights.ionotification_port(121, 1006), None, "a released port is no longer a candidate");
        Ok(())
    }

    #[test]
    fn receive_port_lookup_tells_another_threads_allocation_apart() -> Result<()> {
        // iOS 5 CommCenter names no wake port in its interest registration, so
        // the handler takes the task's latest live receive port. The thread-aware
        // lookup must ignore a same-task allocation made on another thread after
        // P; the per-task lookup does not, which is what the dump has to rule out.
        let mut rights = Ports::default();
        rights.owner_pid.set(77);
        rights.set_owner_tid(1000);
        let _older = rights.alloc("receive");
        let notification = rights.alloc("receive");
        assert_eq!(rights.last_receive_port(77), Some(notification));
        assert_eq!(rights.last_receive_port_in_thread(77, 1000), Some(notification));
        rights.set_owner_tid(1007);
        let other_thread = rights.alloc("receive");
        assert_eq!(rights.last_receive_port(77), Some(other_thread), "the per-task lookup is misled by another thread");
        assert_eq!(rights.last_receive_port_in_thread(77, 1000), Some(notification), "the thread-aware lookup still names P");
        assert_eq!(rights.last_receive_port_in_thread(77, 1007), Some(other_thread));
        assert_eq!(rights.last_receive_port_in_thread(78, 1000), None, "another task's allocations never count");
        rights.owns.remove(&notification);
        assert_eq!(rights.last_receive_port_in_thread(77, 1000), None, "a released port is no longer a candidate");
        Ok(())
    }

    fn received_send_rights_and_host_self_can_each_be_deallocated() -> Result<()> {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        let task = m.rights.special("task");
        let host = m.trap(-29, 0, 0, 0, 0, 0)?;
        assert_eq!(m.trap(-29, 0, 0, 0, 0, 0)?, host);
        let receive = m.rights.alloc("receive");
        let msg = words(&[0x80000000, 40, 0, receive, 0, 42, 1, host, 0, 17 << 16]);
        m.rights.queues.borrow_mut().entry(receive).or_default().push_back(Envelope {
            timer_expiration: false,
            _sends: None,
            receive_rights: Box::default(),
            port_objects: Default::default(), bytes: msg, regions: vec![], audit: [u32::MAX,501,20,501,20,42,0,1],
        });
        assert_eq!(m.receive_msg(0x2000, 256, receive, 3 << 24)?, Some(0));
        assert_eq!(m.read(0x2000 + 40 + 12, 8)?, words(&[501, 20]));
        assert_eq!(m.read(0x2000 + 40 + 20, 32)?, words(&[u32::MAX,501,20,501,20,42,0,1]));
        for _ in 0..3 { assert_eq!(m.trap(-18, task, host, 0, 0, 0)?, 0); }
        assert_ne!(m.trap(-18, task, host, 0, 0, 0)?, 0);
        Ok(())
    }

    #[test]
    fn undelivered_service_receive_right_returns_to_backup_or_becomes_dead() -> Result<()> {
        let mut client = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        map(&mut client.vm.cpu, 0x2000, 4096, 3)?;
        client.fork_process()?;
        let mut daemon = client.siblings.pop().unwrap();
        let task = client.trap(-28, 0, 0, 0, 0, 0)?;
        for with_backup in [false, true] {
            let service = client.rights.alloc("receive");
            let queue = daemon.rights.alloc("receive");
            client.rights.names.insert(queue, "receive");
            let backup = client.rights.alloc("receive");
            if with_backup { client.rights.backups.borrow_mut().insert(service, backup); }
            assert_eq!(client.trap(-21, task, service, service, 20, 0)?, 0);
            client.put(0x2000, &words(&[0x80000013, 40, queue, 0, 0, 42, 1, service, 0, 16 << 16]))?;
            assert_eq!(client.mach_msg(0x2000, 1, 40, 0, 0, 0)?, 0);
            assert!(!client.rights.owns.contains(&service));
            daemon.rights.release_receive_rights(daemon.process.pid);
            if with_backup {
                assert_eq!(client.receive_msg(0x2000, 128, backup, 0)?, Some(0));
                assert_eq!(client.u32(0x2014)?, 69);
                assert_eq!(client.u32(0x201c)?, service);
                assert!(client.rights.owns.contains(&service));
            } else {
                assert_eq!(client.trap(-19, task, service, 0, 1, 0)?, 17);
                assert_eq!(client.rights.port_refs(client.process.pid, service, 4), Ok(1));
            }
        }
        Ok(())
    }
    #[test]
    fn cached_send_rights_cannot_revive_a_dead_service() -> Result<()> {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        let task = m.trap(-28,0,0,0,0,0)?;
        let port = m.rights.alloc("receive");
        assert_eq!(m.trap(-19,task,port,0,1,0)?,17);
        assert_eq!(m.trap(-21,task,port,port,20,0)?,0);
        assert_eq!(m.trap(-19,task,port,0,1,0)?,0);
        assert_eq!(m.trap(-19,task,port,1,u32::MAX,0)?,0);
        assert_eq!(m.trap(-19,task,port,0,1,0)?,17);
        assert_eq!(m.rights.port_refs(m.process.pid,port,4),Ok(2));
        Ok(())
    }
    #[test]
    fn complex_messages_transfer_sparse_memory_and_port_arrays_between_tasks() -> Result<()> {
        use crate::ool::Transfer;
        let mut sender = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        let mailbox = 0x2000;
        let region = 0x80000;
        let size: u32 = 20 << 20;
        map(&mut sender.vm.cpu, mailbox, 4096, 3)?;
        sender.fork_process()?;
        let mut receiver = sender.siblings.pop().unwrap();
        let channel = receiver.rights.alloc("receive");
        sender.rights.names.insert(channel, "receive");
        let make = |descriptors: &[[u32; 3]]| {
            let mut message = words(&[0x80000013, 28 + descriptors.len() as u32 * 12, channel, 0, 0, 325, descriptors.len() as u32]);
            for d in descriptors { message.extend(words(d)); }
            message
        };
        for deallocate in [0u32, 1] {
            let attached = sender.rights.alloc("receive");
            map(&mut sender.vm.cpu, region, u64::from(size) + 4096, 3)?;
            let start = region + 19;
            for off in [0, size / 2, size - 4] { sender.put(start + off, b"test")?; }
            sender.put(mailbox + 1024, &words(&[attached, 0, u32::MAX]))?;
            let descriptor = [start, size, 0x01000100 | deallocate];
            let invalid = make(&[descriptor, [0xdead0000, 4096, 0x01000100]]);
            sender.put(mailbox, &invalid)?;
            assert_eq!(sender.mach_msg(mailbox, 1, invalid.len() as u32, 0, 0, 0)?, 0x1000000c);
            assert_eq!(sender.read(start, 4)?, b"test");
            let missing = make(&[[0xabcdef, 0, 19 << 16]]);
            sender.put(mailbox, &missing)?;
            assert_eq!(sender.mach_msg(mailbox, 1, missing.len() as u32, 0, 0, 0)?, 0x1000000a);
            let valid = make(&[descriptor, [mailbox + 1024, 3, 0x02130000], [u32::MAX, 0, 0x01000101],
                [u32::MAX, 0, 19 << 16], [0, 0, 16 << 16], [attached, 0, 20 << 16]]);
            sender.put(mailbox, &valid)?;
            assert_eq!(sender.mach_msg(mailbox, 1, valid.len() as u32, 0, 0, 0)?, 0);
            if deallocate == 1 { assert!(sender.read(start, 1).is_err()); }
            else { sender.put(start, b"edit")?; }
            let maps_before = receiver.vm.cpu.mem.mapping.iter().count();
            assert_eq!(receiver.receive_msg(0, 256, channel, 0)?, Some(0x10004008));
            assert_eq!(receiver.vm.cpu.mem.mapping.iter().count(), maps_before);
            assert!(!receiver.rights.names.contains_key(&attached));
            assert_eq!(receiver.receive_msg(mailbox, 256, channel, 0)?, Some(0));
            let dest = receiver.u32(mailbox + 28)?;
            for off in [0, size / 2, size - 4] { assert_eq!(receiver.read(dest + off, 4)?, b"test"); }
            assert_eq!(receiver.read(dest + 65535, 32)?, vec![0; 32]);
            let names = receiver.u32(mailbox + 40)?;
            assert_eq!(receiver.read(names, 12)?, words(&[attached, 0, u32::MAX]));
            assert_eq!(receiver.read(mailbox + 64, 36)?, words(&[u32::MAX, 0, 17 << 16, 0, 0, 16 << 16, attached, 0, 17 << 16]));
            assert!(!receiver.rights.names.contains_key(&u32::MAX));
            assert_eq!(receiver.u32(mailbox + 52)?, 0);
            assert!(receiver.rights.names.contains_key(&attached));
            if deallocate == 0 { sender.vm.cpu.mem.unmap_memory_len(region.into(), u64::from(size) + 4096); }
        }
        assert!(Transfer::capture(&mut sender, u32::MAX, 2).is_err());
        map(&mut sender.vm.cpu, region, 32768, 0)?;
        assert!(Transfer::capture(&mut sender, region, 32768).is_err());
        Ok(())
    }

    #[test]
    fn vm_copy_and_read_use_the_calling_tasks_mappings() -> Result<()> {
        let mut m = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            false,
        )?;
        map(&mut m.vm.cpu, 0x2000, 8192, 3)?;
        m.put(0x2ff8, b"0123456789abcdef")?;
        let task = m.rights.special("task");
        let request = |id, args: &[u32]| {
            let mut w = vec![0, 32 + 4 * args.len() as u32, task, 123, 0, id, 0, 1];
            w.extend(args);
            words(&w)
        };
        let copy = m.rpc(request(3808, &[0x2ff8, 16, 0x2ffc]))?;
        assert_eq!(word(&copy, 32)?, 0);
        assert_eq!(m.read(0x2ffc, 16)?, b"0123456789abcdef");
        let read = m.rpc(request(3805, &[0x2ffc, 16]))?;
        assert_eq!(word(&read, 24)?, 1);
        assert_eq!(word(&read, 32)?, 16);
        assert_eq!(m.read(word(&read, 28)?, 16)?, b"0123456789abcdef");
        let wide = m.rpc(request(4804, &[0x2ffc, 0, 16, 0]))?;
        assert_eq!(word(&wide, 20)?, 4904);
        assert_eq!(word(&wide, 48)?, 16);
        assert_eq!(m.read(word(&wide, 28)?, 16)?, b"0123456789abcdef");
        assert_eq!(word(&m.rpc(request(4804, &[0x2ffc, 1, 16, 0]))?, 32)?, 1);
        assert_eq!(word(&m.rpc(request(4804, &[0x2ffc, 0, 16, 1]))?, 32)?, 3);
        m.put(0x3ffe, b"ok")?;
        assert_eq!(word(&m.rpc(request(3808, &[0x2ffc, 16, 0x3ffe]))?, 32)?, 1);
        assert_eq!(m.read(0x3ffe, 2)?, b"ok");
        Ok(())
    }
}

#[cfg(test)]
mod touch_tests {
    use crate::input::{enqueue, Input, TouchDelivery};
    use std::time::Duration;
    use super::*;

    #[test]
    fn device_input_preference_recognizes_the_four_button_edges_from_the_input_reader() {
        let rights = Ports::default();
        let port = 123;
        let mut reader = TouchDelivery::default();
        let mut button = [0; 12];
        button[0] = 4;
        for kind in [1000, 1001, 1010, 1011, 0x20bb9, 2000] {
            rights.enqueue_kernel(port, vec![0, 28, 0, port, 0, 123, kind]);
            let mut event = rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front().unwrap();
            event.audit[5] = 11;
            assert!(!TouchDelivery::default().sent_device_event(&event, 11));
            reader.sampled(&button, Duration::ZERO);
            assert!(!reader.sent_device_event(&event, 12));
            assert_eq!(reader.sent_device_event(&event, 11), kind != 2000);
        }
    }

    #[test]
    fn pointer_preference_is_guest_local_and_bounded_after_consumption() {
        let mut receiver = Ports::default();
        let port = receiver.alloc("receive");
        let peer = receiver.forked(12);
        let sender = 10;
        let now = std::time::Instant::now();
        let hint = PointerHint { dest: port, forwarded: None, pid: sender, since: now, grace_until: None };
        receiver.enqueue_kernel(port, vec![0, 28, 0, port, 0, 123, 0x20bb9]);
        assert!(!crate::input::TouchDelivery::is_device_event(&receiver.queues.borrow()[&port][0], sender));
        receiver.queues.borrow_mut().get_mut(&port).unwrap().messages[0].audit[5] = sender;
        assert!(crate::input::TouchDelivery::is_device_event(&receiver.queues.borrow()[&port][0], sender));
        peer.pointer_hint.set(Some(hint));
        assert!(!receiver.defer_for_pointer_event());
        assert!(peer.defer_for_pointer_event());
        assert!(!Ports::default().defer_for_pointer_event());
        peer.pointer_hint.set(Some(PointerHint { since: now - POINTER_BOOST_WINDOW, ..hint }));
        assert!(!peer.defer_for_pointer_event());
        peer.pointer_hint.set(Some(hint));
        receiver.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        assert!(peer.defer_for_pointer_event());
        assert!(!receiver.defer_for_pointer_event());
        let deadline = peer.pointer_hint.get().unwrap().grace_until.unwrap();
        assert!(peer.defer_for_pointer_event());
        assert_eq!(peer.pointer_hint.get().unwrap().grace_until, Some(deadline));
        peer.pointer_hint.set(Some(PointerHint { grace_until: Some(now), ..hint }));
        assert!(!peer.defer_for_pointer_event());
        peer.pointer_hint.set(Some(hint));
        receiver.port_died(port);
        assert!(!peer.defer_for_pointer_event());
        assert!(receiver.pointer_hint.get().is_none());
    }

    #[test]
    fn pointer_boost_includes_forwarded_ui_target_inputd_and_rpc_inheritance() {
        let mut router = Ports::default(); // backboardd on iOS 6
        let router_port = router.alloc("receive");
        let mut foreground = router.forked(131); // SpringBoard / foreground app
        let fg_port = foreground.alloc("receive");
        let mut helper = router.forked(140); // synchronous Mach RPC target
        let helper_port = helper.alloc("receive");
        let background = router.forked(143); // background daemon (e.g. MobileMail)
        let inputd = router.forked(120);
        let now = std::time::Instant::now();
        let hint = PointerHint {
            dest: router_port,
            forwarded: Some(fg_port),
            pid: 120,
            since: now,
            grace_until: None,
        };
        router.pointer_hint.set(Some(hint));
        assert!(router.is_pointer_boosted(107));
        assert!(foreground.is_pointer_boosted(131));
        assert!(inputd.is_pointer_boosted(120));
        assert!(!background.is_pointer_boosted(143));
        assert!(!helper.is_pointer_boosted(140));
        assert!(background.defer_for_pointer_event());
        assert!(!foreground.defer_for_pointer_event());
        assert!(!inputd.defer_for_pointer_event());
        // Synchronous RPC priority inheritance boosts helper for RPC_BOOST_TTL, then expires.
        foreground.grant_rpc_boost(helper_port, now);
        assert!(helper.is_pointer_boosted(140));
        assert!(!helper.defer_for_pointer_event());
        assert!(background.defer_for_pointer_event());
        foreground.grant_rpc_boost(helper_port, now - RPC_BOOST_TTL);
        assert!(!helper.is_pointer_boosted(140));
        assert!(helper.defer_for_pointer_event());
        // Destroying forwarded port clears only `forwarded`, keeping router boosted.
        foreground.port_died(fg_port);
        assert!(router.is_pointer_boosted(107));
        assert!(router.pointer_hint.get().unwrap().forwarded.is_none());
    }

    fn send_graphics_event(rights: &mut Ports, delivery: &mut TouchDelivery, port: u32, pid: u32) {
        rights.enqueue_kernel(port, vec![0, 24, 0, port, 0, 123]);
        let mut queues = rights.queues.borrow_mut();
        let msg = queues.get_mut(&port).unwrap().messages.back_mut().unwrap();
        msg.audit[5] = pid;
        delivery.sent(port, msg, pid);
    }

    #[test]
    fn touch_delivery_retains_order_and_releases_on_receive_timeout_or_port_death() {
        let input=Input::default();enqueue(&input,1,50.,430.);enqueue(&input,2,120.,430.);enqueue(&input,3,270.,430.);
        let mut queue=input.lock().unwrap();let mut rights=Ports::default();let port=rights.alloc("receive");
        let mut delivery=TouchDelivery::default();let now=Duration::ZERO;let step=Duration::from_millis(17);
        assert!(delivery.ready(queue.front().unwrap(),now,&rights,10));delivery.sampled(&queue.pop_front().unwrap(),now);
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        let next = queue.front().unwrap();
        assert!(!delivery.ready(next, step, &rights, 10));
        assert!(!delivery.ready(next, Duration::from_millis(250), &rights, 10));
        assert!(delivery.ready(next, Duration::from_secs(10), &rights, 10));
        assert!(!delivery.wake_delivered(&rights, 10));
        rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        assert!(delivery.wake_delivered(&rights, 10));
        assert!(!delivery.ready(next, step, &rights, 10));
        assert!(delivery.ready(next, step * 2, &rights, 10));
        delivery.sampled(&queue.pop_front().unwrap(), step * 2);
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        assert!(!delivery.wake_delivered(&rights, 10));
        assert!(!delivery.ready(queue.front().unwrap(), step * 3, &rights, 10));
        rights.port_died(port);
        assert!(delivery.wake_delivered(&rights, 10));
        assert!(!delivery.ready(queue.front().unwrap(), step * 3, &rights, 10));
        assert!(delivery.ready(queue.front().unwrap(), step * 4, &rights, 10));
    }

    #[test]
    fn touch_delivery_overlaps_send_and_post_consumption_intervals_when_drained_early() {
        let input = Input::default();
        enqueue(&input, 1, 50., 430.);
        enqueue(&input, 2, 120., 430.);
        enqueue(&input, 3, 270., 430.);
        let mut queue = input.lock().unwrap();
        let mut rights = Ports::default();
        let port = rights.alloc("receive");
        let mut delivery = TouchDelivery::default();
        let interval = Duration::from_micros(16_667);

        // Immediate drain observed at t=0: both 16,667 us intervals overlap completely.
        let p1 = queue.pop_front().unwrap();
        delivery.sampled(&p1, Duration::ZERO);
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        let p2 = *queue.front().unwrap();
        assert!(!delivery.ready(&p2, Duration::ZERO, &rights, 10));
        assert!(!delivery.ready(&p2, Duration::from_micros(16_666), &rights, 10));
        assert!(delivery.ready(&p2, interval, &rights, 10));

        // Early drain observed at t=last+5ms: ready at last+5ms+16,667us (not last+33,334us).
        let t2 = interval;
        delivery.sampled(&queue.pop_front().unwrap(), t2);
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        let p3 = *queue.front().unwrap();
        let observed = t2 + Duration::from_millis(5);
        assert!(!delivery.ready(&p3, observed, &rights, 10));
        assert!(!delivery.ready(&p3, t2 + interval, &rights, 10));
        assert!(!delivery.ready(&p3, observed + Duration::from_micros(16_666), &rights, 10));
        assert!(delivery.ready(&p3, observed + interval, &rights, 10));
    }

    #[test]
    fn touch_delivery_does_not_claim_empty_before_send_or_while_queued() {
        let input = Input::default();
        enqueue(&input, 1, 50., 430.);
        enqueue(&input, 2, 120., 430.);
        enqueue(&input, 3, 270., 430.);
        let mut queue = input.lock().unwrap();
        let mut rights = Ports::default();
        let port = rights.alloc("receive");
        let mut delivery = TouchDelivery::default();
        let interval = Duration::from_micros(16_667);

        // Establish destination port on sample 1 and drain it.
        delivery.sampled(&queue.pop_front().unwrap(), Duration::ZERO);
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        assert!(!delivery.ready(queue.front().unwrap(), Duration::ZERO, &rights, 10));
        assert!(delivery.ready(queue.front().unwrap(), interval, &rights, 10));

        // Sample 2: port is empty before sent(); early poll must NOT claim empty.
        let t2 = interval;
        delivery.sampled(&queue.pop_front().unwrap(), t2);
        let p3 = *queue.front().unwrap();
        assert!(!delivery.ready(&p3, t2 + Duration::from_millis(1), &rights, 10));

        // Now send the graphics message; polls while queued must preserve backpressure
        // and must NOT record consumed.
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        assert!(!delivery.wake_delivered(&rights, 10));
        assert!(!delivery.ready(&p3, t2 + Duration::from_millis(4), &rights, 10));
        assert!(!delivery.ready(&p3, t2 + interval, &rights, 10));
        assert!(!delivery.ready(&p3, t2 + Duration::from_secs(10) - Duration::from_micros(1), &rights, 10));
        assert!(delivery.ready(&p3, t2 + Duration::from_secs(10), &rights, 10));

        // Once actually drained at t2+10ms, full post-consumption interval applies from t2+10ms.
        rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        assert!(delivery.wake_delivered(&rights, 10));
        let drained_at = t2 + Duration::from_millis(10);
        assert!(!delivery.ready(&p3, drained_at, &rights, 10));
        assert!(!delivery.ready(&p3, t2 + interval, &rights, 10));
        assert!(!delivery.ready(&p3, drained_at + Duration::from_micros(16_666), &rights, 10));
        assert!(delivery.ready(&p3, drained_at + interval, &rights, 10));
    }

    #[test]
    fn touch_delivery_enforces_post_consumption_spacing_after_late_consumption() {
        let input = Input::default();
        enqueue(&input, 1, 50., 430.);
        enqueue(&input, 2, 120., 430.);
        let mut queue = input.lock().unwrap();
        let mut rights = Ports::default();
        let port = rights.alloc("receive");
        let mut delivery = TouchDelivery::default();
        let interval = Duration::from_micros(16_667);

        delivery.sampled(&queue.pop_front().unwrap(), Duration::ZERO);
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        let p2 = *queue.front().unwrap();
        // Queued well past the 16,667 us send interval.
        assert!(!delivery.ready(&p2, Duration::from_millis(10), &rights, 10));
        assert!(!delivery.ready(&p2, Duration::from_millis(50), &rights, 10));

        // Late consumption at 50ms must still space the next sample by 16,667 us from 50ms.
        rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        let consumed = Duration::from_millis(50);
        assert!(!delivery.ready(&p2, consumed, &rights, 10));
        assert!(!delivery.ready(&p2, consumed + Duration::from_micros(16_666), &rights, 10));
        assert!(delivery.ready(&p2, consumed + interval, &rights, 10));
    }

    #[test]
    fn touch_delivery_preserves_non_pointer_bypass_and_unsent_send_interval() {
        let input = Input::default();
        enqueue(&input, 1, 50., 430.);
        enqueue(&input, 4, 0., 0.);
        enqueue(&input, 2, 120., 430.);
        let mut queue = input.lock().unwrap();
        let mut rights = Ports::default();
        let port = rights.alloc("receive");
        let mut delivery = TouchDelivery::default();
        let interval = Duration::from_micros(16_667);

        let p_down = queue.pop_front().unwrap();
        let p_button = queue.pop_front().unwrap();
        let p_move = queue.pop_front().unwrap();

        // Non-pointer events remain immediately ready even while a graphics event is queued,
        // and sampling a non-pointer packet does not disturb pointer backpressure.
        delivery.sampled(&p_down, Duration::ZERO);
        send_graphics_event(&mut rights, &mut delivery, port, 10);
        assert!(delivery.ready(&p_button, Duration::from_millis(1), &rights, 10));
        delivery.sampled(&p_button, Duration::from_millis(1));
        assert!(!delivery.ready(&p_move, interval, &rights, 10));

        // Drain, then sample a pointer packet without sending any graphics message:
        // send interval (16,667 us) still applies without requiring a second wait.
        rights.queues.borrow_mut().get_mut(&port).unwrap().pop_front();
        assert!(!delivery.ready(&p_move, Duration::from_millis(2), &rights, 10));
        assert!(delivery.ready(&p_move, Duration::from_millis(2) + interval, &rights, 10));
        let t_unsent = Duration::from_millis(2) + interval;
        delivery.sampled(&p_move, t_unsent);
        assert!(!delivery.ready(&p_move, t_unsent + Duration::from_micros(16_666), &rights, 10));
        assert!(delivery.ready(&p_move, t_unsent + interval, &rights, 10));
    }

    #[test]
    fn owns_bloom_and_boost_targets_match_btreeset_oracle() {
        let parent = Ports::default();
        let mut child_a = parent.forked(101);
        let mut child_b = parent.forked(102);

        // Allocate across multiple port ID ranges and verify exact equivalence with BTreeSet.
        let mut a_ports = Vec::new();
        let mut b_ports = Vec::new();
        for _ in 0..80 {
            a_ports.push(child_a.alloc("receive"));
            b_ports.push(child_b.alloc("receive"));
        }
        let check_oracle = |ports: &Ports| {
            for p in 0u32..512 {
                assert_eq!(
                    ports.owns_port(p),
                    ports.owns.contains(&p),
                    "owns_port mismatch for port {p}"
                );
            }
            for &p in &ports.owns {
                assert!(ports.owns_port(p), "missing owned port {p} in bloom filter");
            }
        };
        check_oracle(&child_a);
        check_oracle(&child_b);

        // Partial removals must rebuild bloom cleanly without false negatives or stale hits.
        for &p in a_ports.iter().step_by(2) {
            assert!(child_a.remove_owned(p));
        }
        check_oracle(&child_a);

        // Verify ActiveBoostTargets matches reference hint.dest / forwarded / pid / rpc_boost semantics.
        let now = std::time::Instant::now();
        let dest = a_ports[1]; // owned by child_a
        let fwd = b_ports[3];  // owned by child_b
        let rpc_live = b_ports[5];
        let rpc_expired = a_ports[3];
        let hint = PointerHint {
            dest,
            forwarded: Some(fwd),
            pid: 999,
            since: now,
            grace_until: None,
        };
        child_a.grant_rpc_boost(rpc_live, now);
        // Set an already-expired RPC boost slot.
        let mut slots = child_a.rpc_boost.get();
        slots[1] = (rpc_expired, Some(now));
        child_a.rpc_boost.set(slots);

        let check_now = now + Duration::from_millis(1);
        let targets = child_a.active_boost_targets(&hint, check_now);
        assert!(child_a.owns_boost_targets(&targets, 101), "dest owner must match");
        assert!(child_b.owns_boost_targets(&targets, 102), "forwarded + rpc_live owner must match");
        assert!(parent.owns_boost_targets(&targets, 999), "hint.pid match must succeed");
        assert!(!parent.owns_boost_targets(&targets, 100), "unowned non-matching pid must not match");

        // After relinquishing dest, child_a must stop matching (rpc_expired is expired!).
        child_a.relinquish_receive(dest);
        check_oracle(&child_a);
        assert!(
            !child_a.owns_boost_targets(&targets, 101),
            "after relinquishing dest, expired rpc_boost must not falsely boost child_a"
        );
        assert_eq!(
            child_a.owns_pointer_target(&hint, 101, check_now),
            child_a.owns_boost_targets(&targets, 101)
        );
    }

    #[test]
    fn touch_delivery_uses_recorded_consumption_time_across_idle_and_forwarding() {
        let input = Input::default();
        enqueue(&input, 1, 50., 430.);
        enqueue(&input, 2, 120., 430.);
        enqueue(&input, 3, 270., 430.);
        enqueue(&input, 1, 140., 48.);
        let mut queue = input.lock().unwrap();

        let mut inputd = Ports::default();
        let mut backboardd = inputd.forked(107);
        let mut springboard = inputd.forked(131);
        let bb_port = backboardd.alloc("receive");
        let sb_port = springboard.alloc("receive");
        let mut delivery = TouchDelivery::default();
        let interval = Duration::from_micros(16_667);

        // 1. Touch consumed at t=3ms; forwarded backboardd->SpringBoard event at t=500ms must NOT overwrite
        //    inputd->backboardd consumption timestamp; new touch arriving after 2s idle is ready immediately!
        let p_down = queue.pop_front().unwrap();
        delivery.sampled(&p_down, Duration::ZERO);
        send_graphics_event(&mut inputd, &mut delivery, bb_port, 120);
        inputd.arm_touch_target(bb_port, 120);
        inputd.queues.borrow_mut().get_mut(&bb_port).unwrap().pop_front();
        backboardd.record_touch_consumed(bb_port, 120, Duration::from_millis(3));
        // Unrelated forwarded graphics event on SpringBoard's port must not disturb bb_port tracking.
        springboard.record_touch_consumed(sb_port, 107, Duration::from_millis(500));
        assert_eq!(inputd.touch_consumed_at(bb_port, 120), Some(Duration::from_millis(3)));

        let p_move = queue.pop_front().unwrap();
        // Before consumption + 16,667 us (t=19ms < 19.667ms), post-consumption spacing STILL holds!
        assert!(!delivery.ready(&p_move, Duration::from_millis(19), &inputd, 120));
        // At t=3ms + 16,667 us (19.667ms), both send and post-consumption intervals are satisfied.
        assert!(delivery.ready(&p_move, Duration::from_millis(3) + interval, &inputd, 120));

        // 2. Late consumption at t=80ms: post-consumption spacing still holds from 80ms -> 96.667ms!
        let t_move = Duration::from_millis(25);
        delivery.sampled(&p_move, t_move);
        send_graphics_event(&mut inputd, &mut delivery, bb_port, 120);
        inputd.arm_touch_target(bb_port, 120);
        let p_up = queue.pop_front().unwrap();
        assert!(!delivery.ready(&p_up, Duration::from_millis(70), &inputd, 120));
        inputd.queues.borrow_mut().get_mut(&bb_port).unwrap().pop_front();
        backboardd.record_touch_consumed(bb_port, 120, Duration::from_millis(80));
        assert!(!delivery.ready(&p_up, Duration::from_millis(96), &inputd, 120));
        assert!(delivery.ready(&p_up, Duration::from_millis(80) + interval, &inputd, 120));

        // 3. After finger-up consumed at t=105ms and a 10s idle gap, new tap at t=10_105ms is ready immediately!
        let t_up = Duration::from_millis(100);
        delivery.sampled(&p_up, t_up);
        send_graphics_event(&mut inputd, &mut delivery, bb_port, 120);
        inputd.arm_touch_target(bb_port, 120);
        inputd.queues.borrow_mut().get_mut(&bb_port).unwrap().pop_front();
        backboardd.record_touch_consumed(bb_port, 120, Duration::from_millis(105));
        let p_next_gesture = queue.pop_front().unwrap();
        assert!(
            delivery.ready(&p_next_gesture, Duration::from_millis(10_105), &inputd, 120),
            "new gesture after idle must not suffer spurious 16.667ms stall"
        );
    }

    #[test]
    fn receive_msg_records_touch_consumed_only_when_last_tracked_event_drains() -> anyhow::Result<()> {
        use crate::{macho::map, pack::Pack};
        use std::path::Path;

        let mut inputd = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/inputd",
            false,
        )?;
        map(&mut inputd.vm.cpu, 0x2000, 4096, 3)?;
        inputd.fork_process()?;
        let mut backboardd = inputd.siblings.pop().unwrap();
        let bb_port = backboardd.rights.alloc("receive");
        inputd.rights.names.insert(bb_port, "receive");

        // Sample pointer event on inputd, then send TWO msgh_id=123 graphics events to backboardd.
        let p_down = [1u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let t_sample = inputd.world.clock.elapsed();
        inputd.threads.touch_delivery.sampled(&p_down, t_sample);
        // Simple Mach message: bits=0x13 (COPY_SEND), size=24, remote=bb_port, local=0, reserved=0, id=123.
        inputd.put(0x2000, &words(&[0x13, 24, bb_port, 0, 0, 123]))?;
        assert_eq!(inputd.mach_msg(0x2000, 1, 24, 0, 0, 0)?, 0);
        assert_eq!(inputd.mach_msg(0x2000, 1, 24, 0, 0, 0)?, 0);
        assert!(inputd.rights.is_touch_target(bb_port, inputd.process.pid));
        assert_eq!(inputd.rights.touch_consumed_at(bb_port, inputd.process.pid), None);

        // First receive_msg drains only 1 of 2 events -> still NOT drained, touch_consumed stays None!
        assert_eq!(backboardd.receive_msg(0x2000, 128, bb_port, 0)?, Some(0));
        assert_eq!(inputd.rights.touch_consumed_at(bb_port, inputd.process.pid), None);

        // Second receive_msg drains the last tracked graphics event -> touch_consumed is recorded!
        assert_eq!(backboardd.receive_msg(0x2000, 128, bb_port, 0)?, Some(0));
        let recorded = inputd
            .rights
            .touch_consumed_at(bb_port, inputd.process.pid)
            .expect("last receive_msg must record touch_consumed timestamp");
        assert!(recorded >= t_sample);

        // After idle gap >= 16,667 us past recorded consumption, next pointer event is ready immediately!
        let p_next = [1u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(!inputd.threads.touch_delivery.ready(
            &p_next,
            recorded + Duration::from_micros(16_666),
            &inputd.rights,
            inputd.process.pid,
        ));
        assert!(inputd.threads.touch_delivery.ready(
            &p_next,
            recorded + Duration::from_secs(1),
            &inputd.rights,
            inputd.process.pid,
        ));
        Ok(())
    }
}

