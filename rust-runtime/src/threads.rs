use crate::machine::{Machine, set};
use anyhow::{Context, Result, ensure};
use icicle_vm::cpu::{CpuSnapshot, ValueSource};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
#[derive(Clone,Debug)]
pub enum Wait {
    ProcessInfo(u32, crate::task_info::ProcessInfoResult),
    TaskResult(std::rc::Rc<std::cell::Cell<Option<u32>>>),
    RwLock(std::rc::Rc<std::cell::Cell<Option<u32>>>),
    Input(u32, u32),
    InputWake(Instant),
    Mutex(u32, u32),
    Condition(
        u32,
        std::rc::Rc<std::cell::Cell<Option<u32>>>,
        Option<Instant>,
    ),
    NamedSemaphore(std::rc::Rc<crate::files::NamedSemaphore>),
    Signal,
    Sleep(Instant),
    ThreadSwitch(Instant),
    MachSemaphore(u32, Option<Instant>),
    WorkIdle(Instant),
    Lock(u32, u32),
    RecordLock(u32, crate::record_locks::RecordLock),
    Socket(i32, [u32; 6]),
    Child(u32, u32, u32, u32),
    Read(u32, u32, u32),
    Select {
        n: u32,
        sets: [u32; 3],
        deadline: Option<Instant>,
    },
    Poll {
        fds: u32,
        nfds: u32,
        deadline: Option<Instant>,
    },
    Events(u32, u32, u32, Option<Instant>),
    Semaphore(u32, Option<Instant>),
    Mach(u32, u32, u32, u32, Option<Instant>),
}
pub struct Thread {
    pub tid: u32,
    pub port: u32,
    state: Box<CpuSnapshot>,
    tls: u32,
    sigmask: u32,
    identity: Option<(u32, u32)>,
    result: Option<(u32, bool)>,
}
#[derive(Default)]
pub struct Threads {
    pub touch_delivery: crate::input::TouchDelivery,
    pub names: std::collections::BTreeMap<u32, Vec<u8>>,
    pub background: std::collections::BTreeSet<u32>,
    suspended:std::collections::BTreeMap<u32,u32>,
    pub psynch: crate::psynch::Psynch,
    pub work: Option<WorkQueue>,
    pub workers: std::collections::BTreeMap<u32, (u32, u32)>,
    pub terminating: bool,
    pub next: u32,
    pub tid: u32,
    pub port: u32,
    pub suspend_masks: std::collections::BTreeMap<u32, u32>,
    pub signal_cursors: std::collections::BTreeMap<(u32, u32), crate::signals::ResumeCursor>,
    pub signal_disabled: std::collections::BTreeSet<u32>,
    pub cancel_disabled: std::collections::BTreeSet<u32>,
    pub pending_cancel: std::collections::BTreeSet<u32>,
    ready: VecDeque<Thread>,
    pub yield_now: bool,
    depressed: std::collections::BTreeMap<u32, Option<Instant>>,
    pub wait: Option<Wait>,
    pub sigmask: u32,
    pub identity: Option<(u32, u32)>,
    blocked: VecDeque<(Thread, Wait)>,
    pub idle: bool,
    pub idle_seen_epoch: u64,
    pub idle_seen_mach_epoch: u64,
    pub idle_poll_at: Option<Instant>,
    /// Guest time at which an idle process must be polled even if nothing woke it.
    pub idle_due_guest_ns: u64,
}
const MACH_WAKE_RING: usize = 64;
struct MachWakeLog {
    epoch: u64,
    ring: [u32; MACH_WAKE_RING],
}
thread_local! {
    static WAKE_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static MACH_WAKE: std::cell::RefCell<MachWakeLog> = const {
        std::cell::RefCell::new(MachWakeLog { epoch: 0, ring: [0; MACH_WAKE_RING] })
    };
}
#[inline]
pub fn bump_wake_epoch() {
    WAKE_EPOCH.with(|e| e.set(e.get().wrapping_add(1)));
}
#[inline]
pub fn wake_epoch() -> u64 {
    WAKE_EPOCH.with(|e| e.get())
}
#[inline]
pub fn record_mach_wake(port: u32) {
    MACH_WAKE.with(|m| {
        let mut log = m.borrow_mut();
        let idx = (log.epoch as usize) & (MACH_WAKE_RING - 1);
        log.ring[idx] = port;
        log.epoch = log.epoch.wrapping_add(1);
    });
}
#[inline]
pub fn mach_wake_epoch() -> u64 {
    MACH_WAKE.with(|m| m.borrow().epoch)
}
/// Returns true if any Mach port woken since `since_epoch` is owned by `owns`,
/// or if more than `MACH_WAKE_RING` messages occurred since then.
#[inline]
pub fn mach_woke_any(since_epoch: u64, owns: &std::collections::BTreeSet<u32>) -> bool {
    MACH_WAKE.with(|m| {
        let log = m.borrow();
        let diff = log.epoch.wrapping_sub(since_epoch);
        if diff == 0 {
            return false;
        }
        if diff as usize > MACH_WAKE_RING {
            return true;
        }
        for i in 0..diff {
            let idx = (since_epoch.wrapping_add(i) as usize) & (MACH_WAKE_RING - 1);
            if owns.contains(&log.ring[idx]) {
                return true;
            }
        }
        false
    })
}
pub struct WorkQueue {
    pub limits: [u32; 4],
    pub jobs: Vec<WorkRequest>,
}
pub struct WorkRequest {
    pub item: Option<u32>,
    pub priority: u32,
    pub count: u32,
}
impl Machine {
    pub fn thread_ready_count(&self) -> usize { self.threads.ready.len() }
    pub fn thread_blocked_count(&self) -> usize { self.threads.blocked.len() }
    pub fn worker_count(&self) -> usize { self.threads.workers.len() }
    /// One-line thread summary for the periodic locationd sample.
    pub fn sample_summary(&self) -> (usize, usize, Vec<String>) {
        (
            self.threads.ready.len(),
            self.threads.blocked.len(),
            self.threads.blocked.iter().map(|(_, w)| format!("{w:?}")).take(4).collect(),
        )
    }
    pub fn report_threads(&mut self) {
        let pc=self.vm.cpu.arch.sleigh.get_varnode("pc").unwrap();
        eprintln!("pid={} program={} tid={} pc={:08x} idle={} instructions={} queued={}",self.process.pid,self.program,self.threads.tid,self.vm.cpu.read_pc(),self.threads.idle,self.vm.cpu.icount,self.rights.queues.borrow().values().map(|q|q.len()).sum::<usize>());
        eprintln!("  suspend_count={}",self.process.suspend_count.get());
        self.rights.trace_queues();
        let trace_startup = ["/backboardd", "/installd", "/lsd", "/CommCenter"].iter().any(|suffix| self.program.ends_with(suffix));
        if trace_startup || self.program.ends_with("configd") || self.program.ends_with("lockdownd")||self.program.ends_with("SpringBoard") || self.process.pid==1 {
            for (fd,f) in &self.files.open{if f.socket_family!=0{eprintln!("  fd={fd} socket={} local={} peer={} backlog={:?} pending={} bytes={:?}",f.socket_family,f.bound.borrow(),f.peer_name.borrow(),f.backlog.get(),f.pending.borrow().len(),f.endpoint.get().map(|e|e.available()));}}
            for ((owner,i,filter),ev) in &self.events.queue{let Some((&q,_)) = self.files.open.iter().find(|(_,f)| std::rc::Rc::as_ptr(f) as usize == *owner) else {continue;}; eprintln!("  kevent q={q} id={i} filter={filter} flags={:x} fflags={:x}",ev.flags,ev.fflags);}
        }
        for (t,w) in &self.threads.blocked {eprintln!("  tid={} pc={:08x} wait={w:?}",t.tid,t.state.read_var::<u32>(pc));}
        if trace_startup || self.program.ends_with("configd") || self.program.ends_with("SpringBoard") || self.process.pid >= 118 {
            for (t,_) in &self.threads.blocked {
                let reg=|n|t.state.read_var::<u32>(self.vm.cpu.arch.sleigh.get_varnode(n).unwrap());
                let mut fp=reg("r7");let mut callers=vec![reg("lr")];
                for _ in 0..14 {let Ok(data)=self.vm.cpu.mem.read::<8>(u64::from(fp),icicle_vm::cpu::mem::perm::READ) else {break;}; let next=u32::from_le_bytes(data[..4].try_into().unwrap());callers.push(u32::from_le_bytes(data[4..].try_into().unwrap()));if next<=fp || next-fp>0x10000{break;}fp=next;}
                eprintln!("  stack tid={} {:x?}",t.tid,callers);
            }
        }
        for t in &self.threads.ready {eprintln!("  tid={} pc={:08x} ready",t.tid,t.state.read_var::<u32>(pc));}
    }
    pub fn task_threads(&mut self)->Vec<u32>{
        let mut ports=Vec::new();
        if !self.threads.idle { if self.threads.port==0 {self.threads.port=self.rights.alloc("thread");} ports.push(self.threads.port); }
        for t in self.threads.ready.iter_mut().chain(self.threads.blocked.iter_mut().map(|(t,_)|t)) {
            if t.port==0 {t.port=self.rights.alloc("thread");} ports.push(t.port);
        }
        ports
    }
    pub fn change_suspend(&mut self, port:u32,suspend:bool)->u32 {
        let Some(tid)=self.thread_for_port(port) else{return 37;};
        if suspend {let count=self.threads.suspended.entry(tid).or_default();*count=count.saturating_add(1);
            if !self.threads.idle && tid==self.threads.tid {self.threads.yield_now=true;} }
        else if let Some(n)=self.threads.suspended.get_mut(&tid){*n-=1;if *n==0{self.threads.suspended.remove(&tid);}}
        else {return 5;}
        0
    }
    pub fn thread_state(&self,port:u32,flavor:u32)->Option<Vec<u32>>{
        fn state(cpu:&icicle_vm::cpu::Cpu, regs:&impl ValueSource,flavor:u32)->Option<Vec<u32>>{
            let var=|name:&str|cpu.arch.sleigh.get_varnode(name).unwrap();
            let mut words=Vec::new();
            match flavor {
                1=>{for name in ["r0","r1","r2","r3","r4","r5","r6","r7","r8","r9","r10","r11","r12","sp","lr","pc"]{words.push(regs.read_var::<u32>(var(name)));}
                    let mut cpsr=0x10;for (name,bit) in [("NG",31),("ZR",30),("CY",29),("OV",28),("Q",27),("GE1",16),("GE2",17),("GE3",18),("GE4",19),("TB",5)]{cpsr|=u32::from(regs.read_var::<u8>(var(name))!=0)<<bit;} words.push(cpsr);}
                2=>{for i in 0..32 {let v=regs.read_var::<u64>(var(&format!("d{i}")));words.push(v as u32);words.push((v>>32)as u32);}words.push(regs.read_var::<u32>(var("fpscr")));}
                _=>return None,
            }
            Some(words)
        }
        if !self.threads.idle && port==self.threads.port{return state(&self.vm.cpu,&*self.vm.cpu,flavor);}
        let th=self.threads.ready.iter().chain(self.threads.blocked.iter().map(|(t,_)|t)).find(|t|t.port==port)?;
        state(&self.vm.cpu,&*th.state,flavor)
    }
    pub fn thread_counts(&self) -> (u32, u32) {
        let threads = &self.threads;
        let active = !threads.idle && !threads.terminating;
        let total = usize::from(active) + threads.ready.len() + threads.blocked.len();
        let running = usize::from(active && threads.wait.is_none() && !threads.suspended.contains_key(&threads.tid))
            + threads.ready.iter().filter(|t| !threads.suspended.contains_key(&t.tid)).count();
        (total as u32, if self.process.suspended() { 0 } else { running as u32 })
    }
    pub fn basic_thread_info(&self, port: u32, policy: u32) -> Option<[u32; 10]> {
        let tid = self.thread_for_port(port)?;
        let suspended = self.threads.suspended.get(&tid).copied().unwrap_or(0);
        let current = tid == self.threads.tid;
        let state = if current && self.threads.terminating { 5 }
            else if suspended != 0 { 2 }
            else if current && self.threads.wait.is_some()
                || self.threads.blocked.iter().any(|(snapshot, _)| snapshot.tid == tid) { 3 }
            else { 1 };
        let nanos = self.usage.thread_nanos(tid);
        let ticks = self.world.clock.elapsed().as_nanos().max(1);
        let utilization = (u128::from(nanos) * 1000 / ticks).min(1000) as u32;
        Some([(nanos / 1_000_000_000) as u32, (nanos / 1000 % 1_000_000) as u32,
            0, 0, utilization, policy, state, 0, suspended, 0])
    }
    pub fn thread_for_port(&self, port: u32) -> Option<u32> {
        if self.threads.port == port {
            return Some(self.threads.tid);
        }
        self.threads
            .ready
            .iter()
            .chain(self.threads.blocked.iter().map(|(t, _)| t))
            .find(|t| t.port == port)
            .map(|t| t.tid)
    }
    pub fn terminate_thread(&mut self, port: u32) -> bool {
        let Some(tid) = self.thread_for_port(port) else {
            return false;
        };
        self.threads.names.remove(&tid);
        self.threads.workers.remove(&tid);
        self.threads.signal_cursors.retain(|(owner, _), _| *owner != tid);
        if tid != self.threads.tid { self.usage.retire(tid); }
        if tid == self.threads.tid {
            self.threads.terminating = true;
            self.threads.yield_now = true;
        } else {
            self.threads.ready.retain(|t| t.tid != tid);
            self.threads.blocked.retain(|(t, _)| t.tid != tid);
        }
        true
    }
    pub fn cancel_thread(&mut self, tid: u32) {
        self.threads.pending_cancel.insert(tid);
        if self.threads.cancel_disabled.contains(&tid) {
            return;
        }
        if let Some(i) = self.threads.blocked.iter().position(|(t, w)| {
            t.tid == tid
                && matches!(
                    w,
                    Wait::Input(..) | Wait::InputWake(..)
                        | Wait::Read(..)
                        | Wait::Socket(..)
                        | Wait::Select { .. }
                        | Wait::Child(..)
                        | Wait::NamedSemaphore(_) | Wait::Semaphore(..)
                )
        }) {
            let (mut th, _) = self.threads.blocked.remove(i).unwrap();
            th.result = Some((4, true));
            self.threads.ready.push_back(th);
        }
    }
    pub fn wake_semaphore_all(&mut self, semaphore: u32) {
        let mut remaining = VecDeque::with_capacity(self.threads.blocked.len());
        while let Some((mut th, wait)) = self.threads.blocked.pop_front() {
            if matches!(wait, Wait::MachSemaphore(p, _) | Wait::Semaphore(p, _) if p == semaphore) {
                th.result = Some((0, false));
                self.threads.ready.push_back(th);
            } else {
                remaining.push_back((th, wait));
            }
        }
        self.threads.blocked = remaining;
    }
    pub fn wake_semaphore_thread(&mut self, semaphore: u32, thread_port: u32) -> u32 {
        if thread_port != 0 && self.threads.port != thread_port && self.thread_for_port(thread_port).is_none() {
            return 4;
        }
        if let Some(i) = self.threads.blocked.iter().position(|(t, w)| {
            matches!(w, Wait::MachSemaphore(p, _) | Wait::Semaphore(p, _) if *p == semaphore)
                && (thread_port == 0 || t.port == thread_port)
        }) {
            let (mut th, _) = self.threads.blocked.remove(i).unwrap();
            th.result = Some((0, false));
            self.threads.ready.push_back(th);
            0
        } else {
            39
        }
    }
    pub fn create_thread(
        &mut self,
        func: u32,
        arg: u32,
        stack: u32,
        mut pthread: u32,
        flags: u32,
    ) -> Result<u32> {
        let (start, _, meta) = self
            .thread_registration
            .context("bsdthread_register required")?;
        ensure!(meta <= 0x100000, "invalid thread record");
        let mut top = stack;
        if flags & 0x01000000 == 0 {
            ensure!(stack > 0 && stack <= 0x4000000, "invalid guest stack");
            let len = stack.next_multiple_of(4096);
            let base = self.allocate(4096 + len + meta.next_multiple_of(4096), 3)?;
            self.vm
                .cpu
                .mem
                .update_perm(base.into(), 4096, icicle_vm::cpu::mem::perm::INIT)
                .map_err(|e| anyhow::anyhow!("thread guard page: {e:?}"))?;
            top = base + 4096 + len;
            pthread = top;
        }
        ensure!(pthread != 0 && top != 0, "invalid guest thread stack");
        let port = self.rights.alloc("thread");
        let cpu = &mut self.vm.cpu;
        let original = cpu.snapshot();
        (cpu.arch.on_boot)(cpu, start as u64);
        for (i, v) in [pthread, port, func, arg, stack, flags]
            .into_iter()
            .enumerate()
        {
            set(cpu, i, v)
        }
        set(cpu, 13, top & !15);
        let tid = 1001 + self.threads.next;
        self.threads.next += 1;
        self.threads.ready.push_back(Thread {
            tid,
            port,
            state: cpu.snapshot(),
            tls: 0,
            sigmask: self.threads.sigmask,
            identity: self.threads.identity,
            result: None,
        });
        cpu.restore(&original);
        Ok(pthread)
    }
    pub fn block_io(&mut self, wait: Wait) {
        self.threads.wait = Some(wait)
    }
    pub fn dispatch_work(&mut self) -> Result<()> {
        let Some((_, entry, _)) = self.thread_registration else {
            return Ok(());
        };
        let Some(mut q) = self.threads.work.take() else {
            return Ok(());
        };
        q.jobs.sort_by_key(|job| job.priority & 3);
        for job in &mut q.jobs {
          let priority = job.priority;
          let level = (priority & 3) as usize;
          while job.count != 0 {
            let active = self.threads.workers.iter().filter(|(tid, (_, p))| {
                !self.threads.blocked.iter().any(|(t, _)| t.tid == **tid)
                    && p & 0x10000 == 0 && (p & 3) <= level as u32
            }).count();
            if priority & 0x10000 == 0 && active >= q.limits[level] as usize {
                if self.program.ends_with("/locationd") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
                    eprintln!("loc-work guest_ms={} LIMIT level={level} active={active} limit={} idle={} workers={} ready={} blocked={} item={:?}",
                        self.world.clock.elapsed().as_millis(), q.limits[level],
                        self.threads.blocked.iter().filter(|(_, w)| matches!(w, Wait::WorkIdle(_))).count(),
                        self.threads.workers.len(), self.threads.ready.len(), self.threads.blocked.len(), job.item);
                }
                break;
            }
            let idle = self.threads.blocked.iter().position(|(_, w)| matches!(w, Wait::WorkIdle(_)));
            if idle.is_none() && self.threads.workers.len() >= 512 {break;}
            if self.program.ends_with("/locationd") && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
                eprintln!("loc-work guest_ms={} SERVE level={level} item={:?} idle_reuse={} workers={} ready={}",
                    self.world.clock.elapsed().as_millis(), job.item, idle.is_some(), self.threads.workers.len(), self.threads.ready.len());
            }
            let (mut th, pthread, reuse) = if let Some(i) = idle {
                let (t, _) = self.threads.blocked.remove(i).unwrap();
                let p = self.threads.workers[&t.tid].0;
                (t, p, true)
            } else {
                let p = self.create_thread(0, 0, 0x80000, 0, 0)?;
                (self.threads.ready.pop_back().unwrap(), p, false)
            };
            let cpu = &mut self.vm.cpu;
            let prev = cpu.snapshot();
            (cpu.arch.on_boot)(cpu, entry.into());
            for (i, v) in [
                pthread,
                th.port,
                pthread - 0x80000,
                job.item.unwrap_or(0),
                if job.item.is_none() { 0x40000 | (u32::from(reuse) << 17) | priority } else { u32::from(reuse) },
                if job.item.is_none() { 0 } else { priority },
            ]
            .into_iter()
            .enumerate()
            {
                set(cpu, i, v)
            }
            set(cpu, 13, pthread & !15);
            th.state = cpu.snapshot();
            th.result = None;
            th.identity = None;
            cpu.restore(&prev);
            self.threads.workers.insert(th.tid, (pthread, priority));
            self.threads.ready.push_back(th);
            job.count -= 1;
          }
        }
        q.jobs.retain(|job| job.count != 0);
        self.threads.work = Some(q);
        Ok(())
    }
    fn poll_blocked(&mut self) -> Result<()> {
        for _ in 0..self.threads.blocked.len() {
            let (mut th, wait) = self.threads.blocked.pop_front().unwrap();
            let pending = self.pending_signal(th.tid, th.sigmask);
            if let Some((index, signal)) = pending && self.default_job_stop(signal) {
                self.world.signals.borrow_mut().get_mut(&self.process.pid).unwrap().remove(index);
                self.stop_for_signal(signal);
                self.threads.blocked.push_front((th, wait));
                return Ok(());
            }
            let interrupt = pending.is_some_and(|(_, s)| self.signal_caught(s) || s == 9);
            let result = if matches!(&wait, Wait::Mach(_,_,port,_,_) if !self.rights.can_receive(*port)) {
                Some((0x10004009, false))
            } else if interrupt {
                Some(if matches!(wait, Wait::ThreadSwitch(_)) {
                    (0, false)
                } else if matches!(wait, Wait::Mach(..)) {
                    (0x10004005, false)
                } else {
                    (4, true)
                })
            } else {
                #[cfg(target_os="macos")]
                let result = {
                    let delayed = match &wait {
                        Wait::Select {deadline,..} | Wait::Poll {deadline,..} | Wait::Events(_,_,_,deadline) =>
                            !expired(*deadline, self.world.clock.now()),
                        Wait::Socket(..) => true,
                        _ => false,
                    };
                    if delayed { crate::host_net::retry_blocked(|| self.poll_wait(&wait)) }
                    else { self.poll_wait(&wait) }
                };
                #[cfg(not(target_os="macos"))]
                let result = self.poll_wait(&wait);
                result.with_context(|| format!("thread {} waiting on {wait:?}", th.tid))?
            };
            if let Some(result) = result {
                if matches!(wait, Wait::WorkIdle(_)) {
                    self.threads.workers.remove(&th.tid);
                }
                th.result = Some(result);
                self.threads.ready.push_back(th)
            } else {
                self.threads.blocked.push_back((th, wait))
            }
        }
        Ok(())
    }
    pub fn thread_switch(&mut self, hint: u32, option: u32, millis: u32) -> u32 {
        if option > 2 { return 4; }
        let deadline = self.world.clock.now() + Duration::from_millis(u64::from(millis));
        match option {
            1 => { self.threads.depressed.insert(self.threads.tid, (millis != 0).then_some(deadline)); }
            2 => self.block_io(Wait::ThreadSwitch(deadline)),
            _ => {}
        }
        if hint != 0 && let Some(index) = self.threads.ready.iter().position(|t| t.port == hint && !self.threads.suspended.contains_key(&t.tid)) {
            let target = self.threads.ready.remove(index).unwrap();
            self.threads.ready.push_front(target);
        }
        self.threads.yield_now = true;
        0
    }
    pub fn switch_thread(&mut self) -> Result<()> {
        self.threads.yield_now = false;
        self.poll_timers();
        self.dispatch_work()?;
        if !self.threads.blocked.is_empty() {
            self.poll_blocked()?;
        }
        if self.process.job.stopped() { return Ok(()); }
        if !self.threads.terminating
            && !self.threads.idle
            && self.threads.wait.is_none()
            && !self.threads.suspended.contains_key(&self.threads.tid)
            && self.threads.ready.is_empty()
        {
            self.threads.depressed.remove(&self.threads.tid);
            return Ok(());
        }
        self.clear_reservation();
        let cpu = &mut self.vm.cpu;
        if self.threads.terminating {
            self.usage.retire(self.threads.tid);
            self.threads.signal_cursors.retain(|(owner, _), _| *owner != self.threads.tid);
        }
        if !self.threads.idle && !std::mem::take(&mut self.threads.terminating) {
            let current = Thread {
                tid: self.threads.tid,
                port: self.threads.port,
                state: cpu.snapshot(),
                tls: self.tls,
                sigmask: self.threads.sigmask,
                identity: self.threads.identity,
                result: None,
            };
            if let Some(wait) = self.threads.wait.take() {
                self.threads.blocked.push_back((current, wait))
            } else {
                self.threads.ready.push_back(current)
            }
        }
        let eligible = |t: &Thread| !self.threads.suspended.contains_key(&t.tid);
        let active = if self.threads.depressed.is_empty() {
            self.threads.ready.iter().position(eligible)
        } else {
            let now = self.world.clock.now();
            self.threads.depressed.retain(|_, end| end.is_none_or(|t| now < t));
            self.threads.ready.iter().position(|t| eligible(t) && !self.threads.depressed.contains_key(&t.tid))
                .or_else(|| self.threads.ready.iter().position(eligible))
        };
        let Some(next) = active.and_then(|i|self.threads.ready.remove(i)) else {
            self.threads.idle = true;
            self.threads.idle_seen_epoch = wake_epoch().wrapping_add(crate::input::input_epoch());
            self.threads.idle_seen_mach_epoch = mach_wake_epoch();
            self.threads.idle_poll_at = Some(Instant::now());
            self.threads.idle_due_guest_ns = self.idle_due_ns();
            return Ok(());
        };
        if self.threads.idle || self.threads.tid != next.tid {
            self.usage.switches = self.usage.switches.wrapping_add(1);
        }
        self.threads.idle = false;
        let count = cpu.icount;
        cpu.restore(&next.state);
        cpu.icount = count;
        self.threads.depressed.remove(&next.tid);
        self.threads.tid = next.tid;
        self.threads.port = next.port;
        self.tls = next.tls;
        self.threads.sigmask = next.sigmask;
        self.threads.identity = next.identity;
        let var = cpu.arch.sleigh.get_varnode("cr13").unwrap();
        cpu.write_var(var, self.tls);
        if let Some((value, error)) = next.result {
            self.bsd_return(value, error)
        }
        Ok(())
    }
    /// When an idle process next needs a poll: its nearest guest deadline, or a
    /// bounded interval for conditions that nothing announces through a wake epoch.
    fn idle_due_ns(&self) -> u64 {
        const UNANNOUNCED: u64 = 500_000;
        const HOST_IO_RECHECK: u64 = 8_000_000;
        const RECHECK: u64 = 16_000_000;
        let elapsed = self.world.clock.elapsed().as_nanos() as u64;
        let now = self.world.clock.now();
        let mut wait = RECHECK;
        let mut has_io_wait = false;
        for (_, blocked) in &self.threads.blocked {
            let deadline = match blocked {
                Wait::Condition(_, _, t) | Wait::MachSemaphore(_, t) | Wait::Semaphore(_, t)
                    | Wait::Mach(_, _, _, _, t) => *t,
                Wait::Events(_, _, _, t) => {
                    has_io_wait = true;
                    *t
                }
                Wait::Sleep(t) | Wait::ThreadSwitch(t) | Wait::WorkIdle(t) => Some(*t),
                Wait::Select { deadline, .. } | Wait::Poll { deadline, .. } => {
                    has_io_wait = true;
                    *deadline
                }
                Wait::Socket(..) => {
                    has_io_wait = true;
                    wait = wait.min(HOST_IO_RECHECK);
                    None
                }
                Wait::Input(..) | Wait::InputWake(_) => {
                    // Empty input queues wake immediately via `input_epoch()`;
                    // only poll rapidly while a queued packet is waiting on pacing.
                    if !self.world.input.lock().unwrap().is_empty() {
                        wait = wait.min(UNANNOUNCED);
                    }
                    None
                }
                Wait::Lock(..) | Wait::RecordLock(..) => {
                    wait = wait.min(UNANNOUNCED);
                    None
                }
                _ => None,
            };
            if let Some(t) = deadline {
                wait = wait.min(t.saturating_duration_since(now).as_nanos() as u64);
            }
        }
        #[cfg(target_os = "macos")]
        if has_io_wait
            && (self.files.open.values().any(|file| file.host.borrow().is_some())
                || !self.world.port_forwards.borrow().is_empty())
        {
            wait = wait.min(HOST_IO_RECHECK);
        }
        if self.rights.devices.needs_frequent_poll() {
            wait = wait.min(UNANNOUNCED);
        }
        let display_on = !self.world.display.borrow().is_asleep();
        let due = [
            self.rights.next_timer_ns(),
            self.events.next_timer_ns(),
            self.rights.devices.next_vblank_ns(elapsed, display_on).map(|left| elapsed + left),
        ];
        due.into_iter().flatten().fold(elapsed + wait, u64::min)
    }
    pub fn deadline(&mut self, ptr: u32, micros: bool) -> Result<Option<Instant>> {
        if ptr == 0 {
            return Ok(None);
        }
        let seconds = self.u32(ptr)?;
        let frac = self.u32(ptr + 4)?;
        let ns = if micros {
            frac.checked_mul(1000)
        } else {
            Some(frac)
        };
        ensure!(
            seconds <= i32::MAX as u32 && ns.is_some_and(|n| n < 1_000_000_000),
            "invalid timeout"
        );
        Ok(Some(
            self.world.clock.now() + Duration::new(seconds as u64, ns.unwrap()),
        ))
    }
    pub fn poll_wait(&mut self, wait: &Wait) -> Result<Option<(u32, bool)>> {
        let result = match *wait {
            Wait::ProcessInfo(addr, ref result) => return Ok(result.borrow_mut().take().map(|value| match value {
                Ok(bytes) if self.put(addr, &bytes).is_ok() => (bytes.len() as u32, false),
                Ok(_) => (14, true),
                Err(errno) => (errno, true),
            })),
            Wait::TaskResult(ref result) => return Ok(result.get().map(|errno| (errno, errno != 0))),
            Wait::InputWake(deadline) => {
                if !self.threads.touch_delivery.wake_delivered(&self.rights,self.process.pid)
                    && self.world.clock.now()<deadline {return Ok(None);}
                (0,false)
            }
            Wait::Input(a, capacity) => {
                let input = self.world.input.clone();
                let mut queue = input.lock().unwrap();
                let Some(packet) = queue.front() else {
                    return Ok(None);
                };
                let now=self.world.clock.elapsed();
                if !self.threads.touch_delivery.ready(packet,now,&self.rights,self.process.pid) {return Ok(None);}
                let mut packet = *packet;
                crate::input::clamp_to_screen(&mut packet, self.screen_size());
                let packet = &packet;
                let size = crate::input::packet_size(packet);
                if size > capacity { return Ok(Some((22, true))); }
                if self.put(a, &packet[..size as usize]).is_err() {
                    (14, true)
                } else {
                    self.threads.touch_delivery.sampled(packet,now);
                    let kind = u32::from_le_bytes(packet[..4].try_into().unwrap());
                    let x = f32::from_le_bytes(packet[4..8].try_into().unwrap());
                    let y = f32::from_le_bytes(packet[8..12].try_into().unwrap());
                    if let Some(t)=crate::display::trace_time() {
                        eprintln!("input-read {t:.6} {kind} {x:.1} {}",queue.len());
                    }
                    if crate::perf_trace::active() && (1..=10).contains(&kind) {
                        crate::perf_trace::record_input("read", "inputd", kind, x, y, queue.len());
                    }
                    queue.pop_front();
                    (size, false)
                }
            }
            Wait::RwLock(ref g) => return Ok(g.get().map(|v| (v, false))),
            Wait::Signal => return Ok(None),
            Wait::Mutex(addr, generation) => {
                return Ok(self.threads.psynch.take_mutex(addr, generation));
            }
            Wait::Condition(addr, ref grant, deadline) => {
                return Ok(self.threads.psynch.poll_condition(addr, grant, deadline,self.world.clock.now()));
            }
            Wait::Sleep(t) | Wait::ThreadSwitch(t) => {
                if self.world.clock.now() < t {
                    return Ok(None);
                }
                (0, false)
            }
            Wait::MachSemaphore(p, t) => {
                if !self.rights.is_semaphore(p){(37,false)}else if self.rights.take_semaphore(p) {
                    (0, false)
                } else if expired(t,self.world.clock.now()) {
                    (49, false)
                } else {
                    return Ok(None);
                }
            }
            Wait::WorkIdle(deadline) => {
                if self.world.clock.now() < deadline {
                    return Ok(None);
                }
                (0, false)
            }
            Wait::RecordLock(fd, request) => {
                let Some(file) = self.files.open.get(&fd) else { return Ok(Some((9,true))); };
                if !request.try_acquire(file) {return Ok(None);}
                (0,false)
            }
            Wait::Lock(fd, mode) => {
                let Some(file) = self.files.open.get(&fd) else {
                    return Ok(Some((9, true)));
                };
                let Some(node) = &file.node else {
                    return Ok(Some((45, true)));
                };
                let mut v = node.borrow_mut();
                v.locks.retain(|w| {
                    w.upgrade()
                        .is_some_and(|f| f.lock.get() != 0 && !std::rc::Rc::ptr_eq(file, &f))
                });
                if v.locks
                    .iter()
                    .any(|p| p.upgrade().is_some_and(|f| mode == 2 || f.lock.get() == 2))
                {
                    return Ok(None);
                }
                file.lock.set(mode);
                v.locks.push(std::rc::Rc::downgrade(file));
                (0, false)
            }
            Wait::Socket(id, args) => {
                if matches!(id, 30 | 404) {
                    self.world.poll_port_forwards();
                }
                return self.socket_call(id, args);
            }
            Wait::Child(target, status, flags, usage) => {
                let pid = self.process.pid;
                let matches = |id: u32| match target as i32 {
                    -1 => true,
                    0 => self
                        .world
                        .records
                        .borrow()
                        .get(&id)
                        .is_some_and(|(p, _)| p.group == self.process.group),
                    n if n < 0 => self
                        .world
                        .records
                        .borrow()
                        .get(&id)
                        .is_some_and(|(p, _)| p.group == n.unsigned_abs()),
                    _ => id == target,
                };
                let child = self
                    .world
                    .zombies
                    .borrow()
                    .iter()
                    .find(|(id, (parent, _, _))| *parent == pid && matches(**id))
                    .map(|(&id, &(_, code, usage))| (id, code, usage));
                if let Some((id, wait_status, resources)) = child {
                    if status != 0 && self.put(status, &wait_status.to_le_bytes()).is_err() { return Ok(Some((14, true))); }
                    if usage != 0 && self.put(usage, &resources.bytes()).is_err() { return Ok(Some((14, true))); }
                    self.usage.children.add(resources);
                    self.world.zombies.borrow_mut().remove(&id);
                    self.world.proc_events.borrow_mut().entry(id).or_default().reaped = true;
                    bump_wake_epoch();
                    self.world.parents.borrow_mut().remove(&id);
                    (id, false)
                } else if let Some((id, job, signal)) = {
                    let records = self.world.records.borrow();
                    self.world.parents.borrow().iter().filter(|(id,parent)| **parent == pid && matches(**id))
                        .find_map(|(&id,_)| {
                            let p = &records.get(&id)?.0;
                            Some((id, p.job.clone(), p.job.wait_signal(flags, p.traced)?))
                        })
                } {
                    if status != 0 && self.put(status, &((signal << 8) | 0x7f).to_le_bytes()).is_err() {
                        return Ok(Some((14, true)));
                    }
                    job.acknowledge(signal);
                    (id, false)
                } else if !self
                    .world
                    .parents
                    .borrow()
                    .iter()
                    .any(|(&id, &parent)| parent == pid && matches(id))
                {
                    (10, true)
                } else if flags & 1 != 0 {
                    (0, false)
                } else {
                    return Ok(None);
                }
            }
            Wait::Read(fd, addr, len) => {
                let Some(file) = self.files.open.get(&fd).cloned() else {
                    return Ok(Some((9, true)));
                };
                if file.defunct.get() { return Ok(Some((57, true))); }
                if let Some(pty) = &file.pty {
                    let Some(bytes) = pty.read(len as usize) else {
                        return Ok(None);
                    };
                    self.put(addr, &bytes)?;
                    return Ok(Some((bytes.len() as u32, false)));
                }
                let Some(ep) = file.endpoint.get() else {
                    return Ok(Some((9, true)));
                };
                if ep.available() == 0 && !ep.closed() {
                    return Ok(None);
                }
                let bytes = ep.peek(len as usize);
                self.put(addr, &bytes)?;
                ep.consume(bytes.len());
                (bytes.len() as u32, false)
            }
            Wait::Select { n, sets, deadline } => {
                self.world.poll_port_forwards();
                if n > 65536 {
                    return Ok(Some((22, true)));
                }
                let len = n.div_ceil(32) as usize * 4;
                let mut masks: [Vec<u8>; 3] = Default::default();
                let mut total = 0;
                for (i, &ptr) in sets.iter().enumerate() {
                    if ptr == 0 {
                        continue;
                    }
                    let Ok(mut bits) = self.read(ptr, len) else { return Ok(Some((14, true))); };
                    for fd in 0..n {
                        let byte = &mut bits[(fd / 8) as usize];
                        let mask = 1 << (fd % 8);
                        if *byte & mask == 0 {
                            continue;
                        }
                        let Some(file) = self.files.open.get(&fd) else {
                            return Ok(Some((9, true)));
                        };
                        let ready = match i {
                            0 | 1 if file.defunct.get() => true,
                            0 if file.name == "/dev/tlinput" => {
                                self.readable_input_bytes()!=0
                            }
                            #[cfg(target_os="macos")]
                            0|1 if file.host.borrow().is_some()=>file.host.borrow().as_ref().unwrap().ready(i==1).is_some(),
                            0 if file.pty.is_some() => file.pty.as_ref().unwrap().readable(),
                            1 if file.pty.is_some() => true,
                            0 if file.backlog.get().is_some() => !file.pending.borrow().is_empty(),
                            0 if file.name == "kqueue" => self.ready_event(fd).is_some(),
                            0 => file
                                .endpoint
                                .get()
                                .map_or(file.name.starts_with('/'), |ep| {
                                    ep.readable && (ep.closed() || ep.available() != 0)
                                }),
                            1 => file
                                .endpoint
                                .get()
                                .map_or(file.name != "kqueue", |ep| ep.writable),
                            _ => false,
                        };
                        if ready { total += 1 } else { *byte &= !mask }
                    }
                    masks[i] = bits;
                }
                if total == 0 && !expired(deadline,self.world.clock.now()) {
                    return Ok(None);
                }
                for (i, &ptr) in sets.iter().enumerate() {
                    if ptr != 0 {
                        self.put(ptr, &masks[i])?
                    }
                }
                (total, false)
            }
            Wait::Poll { fds, nfds, deadline } => {
                self.world.poll_port_forwards();
                if nfds > 65536 {
                    return Ok(Some((22, true)));
                }
                let Ok(mut raw) = self.read(fds, nfds as usize * 8) else {
                    return Ok(Some((14, true)));
                };
                let mut total = 0u32;
                for slot in raw.chunks_exact_mut(8) {
                    let fd = i32::from_le_bytes(slot[0..4].try_into().unwrap());
                    let events = i16::from_le_bytes(slot[4..6].try_into().unwrap());
                    let revents: i16 = if fd < 0 {
                        0
                    } else if let Some(file) = self.files.open.get(&(fd as u32)) {
                        if file.defunct.get() {
                            0x0010 // POLLHUP
                        } else if file.name == "/dev/tlinput" {
                            if events & 0x0001 != 0 && self.readable_input_bytes() != 0 { 0x0001 } else { 0 }
                        } else if cfg!(target_os = "macos") && file.host.borrow().is_some() {
                            #[cfg(target_os = "macos")]
                            { file.host.borrow().as_ref().unwrap().poll_revents(events) }
                            #[cfg(not(target_os = "macos"))]
                            { 0 }
                        } else if let Some(pty) = &file.pty {
                            let mut r = 0i16;
                            if events & 0x0001 != 0 && pty.available() > 0 {
                                r |= 0x0001;
                            }
                            if pty.peer_closed() {
                                r |= 0x0010;
                                if events & 0x0001 != 0 {
                                    r |= 0x0001;
                                }
                            }
                            if events & 0x0004 != 0 {
                                r |= 0x0004;
                            }
                            r
                        } else if file.backlog.get().is_some() {
                            if events & 0x0001 != 0 && !file.pending.borrow().is_empty() { 0x0001 } else { 0 }
                        } else if file.name == "kqueue" {
                            if events & 0x0001 != 0 && self.ready_event(fd as u32).is_some() { 0x0001 } else { 0 }
                        } else if let Some(ep) = file.endpoint.get() {
                            let mut r = 0i16;
                            if events & 0x0001 != 0 && ep.readable && (ep.available() != 0 || ep.closed()) {
                                r |= 0x0001;
                            }
                            if ep.closed() {
                                r |= 0x0010;
                            }
                            if events & 0x0004 != 0 && ep.writable {
                                r |= 0x0004;
                            }
                            r
                        } else {
                            let mut r = 0i16;
                            if events & 0x0001 != 0 && file.name.starts_with('/') {
                                r |= 0x0001;
                            }
                            if events & 0x0004 != 0 {
                                r |= 0x0004;
                            }
                            r
                        }
                    } else {
                        0x0020 // POLLNVAL
                    };
                    slot[6..8].copy_from_slice(&revents.to_le_bytes());
                    if revents != 0 {
                        total += 1;
                    }
                }
                if total == 0 && !expired(deadline, self.world.clock.now()) {
                    return Ok(None);
                }
                if nfds > 0 && self.put(fds, &raw).is_err() {
                    return Ok(Some((14, true)));
                }
                (total, false)
            }
            Wait::Events(fd, out, capacity, deadline) => {
                self.world.poll_port_forwards();
                let n = self.deliver_events(fd, out, capacity)?;
                if n == 0 && !expired(deadline,self.world.clock.now()) {
                    return Ok(None);
                }
                (n, false)
            }
            Wait::NamedSemaphore(ref sem) => {if sem.take() {(0,false)} else {return Ok(None);}}
            Wait::Semaphore(port, deadline) => {
                if self.rights.take_semaphore(port) {
                    (0, false)
                } else if expired(deadline,self.world.clock.now()) {
                    (60, true)
                } else {
                    return Ok(None);
                }
            }
            Wait::Mach(addr, cap, port, opts, deadline) => {
                if let Some(code) = self.receive_msg(addr, cap, port, opts)? {
                    (code, false)
                } else if expired(deadline,self.world.clock.now()) {
                    (0x10004003, false)
                } else {
                    return Ok(None);
                }
            }
        };
        Ok(Some(result))
    }
}
fn expired(t: Option<Instant>, now:Instant) -> bool {
    t.is_some_and(|v| now >= v)
}

#[cfg(test)]
#[test]
fn mach_thread_switch_wait_observes_the_guest_deadline() -> Result<()> {
    let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
    assert_eq!(m.trap(-61, 0, 3, 1, 0, 0)?, 4);
    assert!(m.threads.wait.is_none());
    assert_eq!(m.trap(-61, 0, 2, 5, 0, 0)?, 0);
    let wait = m.threads.wait.take().unwrap();
    m.world.clock.advance(Duration::from_millis(4));
    assert!(m.poll_wait(&wait)?.is_none());
    m.world.clock.advance(Duration::from_millis(1));
    assert_eq!(m.poll_wait(&wait)?, Some((0, false)));
    Ok(())
}

#[cfg(test)]
#[test]
fn an_idle_process_is_polled_at_its_nearest_deadline() -> Result<()> {
    let mut m = Machine::empty(crate::pack::Pack::empty(), &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
    let due = |m: &Machine| m.idle_due_ns() - m.world.clock.elapsed().as_nanos() as u64;
    // Nothing to wait for: only the periodic recheck remains.
    assert_eq!(due(&m), 16_000_000);

    // A sleep, then an earlier Mach timer, each pull the poll forward.
    m.block_io(Wait::Sleep(m.world.clock.now() + Duration::from_millis(3)));
    m.switch_thread()?;
    assert!(m.threads.idle);
    assert_eq!(due(&m), 3_000_000);
    assert_eq!(m.threads.idle_due_guest_ns, m.idle_due_ns());
    m.world.clock.advance(Duration::from_millis(1));
    assert_eq!(due(&m), 2_000_000);

    // A passed deadline is due at once, never in the past by wrapping.
    m.world.clock.advance(Duration::from_millis(5));
    assert_eq!(due(&m), 0);
    m.switch_thread()?;
    assert!(!m.threads.idle, "the expired sleep must run again");

    // Host sockets poll at the 8 ms sub-frame cadence; locks / pending input keep 500 us.
    m.block_io(Wait::Socket(0, [0; 6]));
    let wait = m.threads.wait.take().unwrap();
    let thread = Thread { tid: 99, port: 0, state: m.vm.cpu.snapshot(), tls: 0, sigmask: 0, identity: None, result: None };
    m.threads.blocked.push_back((thread, wait));
    assert_eq!(due(&m), 8_000_000);
    m.threads.blocked.clear();
    m.block_io(Wait::Lock(3, 1));
    let wait = m.threads.wait.take().unwrap();
    let thread = Thread { tid: 100, port: 0, state: m.vm.cpu.snapshot(), tls: 0, sigmask: 0, identity: None, result: None };
    m.threads.blocked.push_back((thread, wait));
    assert_eq!(due(&m), 500_000);
    Ok(())
}
