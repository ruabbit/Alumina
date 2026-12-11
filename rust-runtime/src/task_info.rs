use crate::machine::Machine;
use icicle_vm::cpu::mem::MemoryMapping;
use std::{collections::BTreeMap, time::Duration};

#[derive(Default)]
pub struct CpuUsage {
    // A slice can switch threads during a syscall. Split its measured guest CPU
    // duration in proportion to the instructions each thread actually retired.
    slice: Vec<(u32, u64)>,
    by_thread: BTreeMap<u32, u64>,
    retired: u64,
    pub bsd_calls: u32,
    pub mach_calls: u32,
    pub sent: u32,
    pub received: u32,
    pub switches: u32,
    retiring: Vec<u32>,
    pub(crate) children: ResourceUsage,
    peak_resident: u64,
}
impl CpuUsage {
    pub fn record(&mut self, tid: u32, instructions: u64) {
        if instructions == 0 {
            return;
        }
        if let Some((last, count)) = self.slice.last_mut()
            && *last == tid
        {
            *count += instructions;
        } else {
            self.slice.push((tid, instructions));
        }
    }
    pub fn retire(&mut self, tid: u32) {
        self.retiring.push(tid);
    }
    pub fn thread_nanos(&self, tid: u32) -> u64 {
        self.by_thread.get(&tid).copied().unwrap_or(0)
    }
    pub fn exec(&mut self, survivor: u32) {
        self.retiring.extend(
            self.by_thread
                .keys()
                .chain(self.slice.iter().map(|(t, _)| t))
                .filter(|&&t| t != survivor)
                .copied(),
        );
    }
    pub fn finish(&mut self, mut instructions: u64, duration: Duration) {
        let mut nanos = duration.as_nanos() as u64;
        for (tid, count) in self.slice.drain(..) {
            let share = if count == instructions {
                nanos
            } else {
                (u128::from(nanos) * u128::from(count) / u128::from(instructions)) as u64
            };
            *self.by_thread.entry(tid).or_default() += share;
            nanos -= share;
            instructions -= count;
        }
        for tid in self.retiring.drain(..) {
            self.retired += self.by_thread.remove(&tid).unwrap_or(0);
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ResourceUsage {
    user_nanos: u64,
    resident_bytes: u64,
    sent: u32,
    received: u32,
    switches: u32,
}

impl ResourceUsage {
    pub(crate) fn add(&mut self, other: Self) {
        self.user_nanos = self.user_nanos.saturating_add(other.user_nanos);
        self.resident_bytes = self.resident_bytes.max(other.resident_bytes);
        self.sent = self.sent.saturating_add(other.sent);
        self.received = self.received.saturating_add(other.received);
        self.switches = self.switches.saturating_add(other.switches);
    }

    pub(crate) fn bytes(self) -> [u8; 72] {
        let mut fields = [0u32; 18];
        fields[..2].copy_from_slice(&timeval(self.user_nanos));
        fields[4] = self.resident_bytes.min(i32::MAX as u64) as u32;
        fields[13] = self.sent;
        fields[14] = self.received;
        fields[17] = self.switches;
        let mut bytes = [0; 72];
        for (field, dest) in fields.iter().zip(bytes.chunks_exact_mut(4)) {
            dest.copy_from_slice(&field.to_le_bytes());
        }
        bytes
    }
}

pub type ProcessInfoResult = std::rc::Rc<std::cell::RefCell<Option<Result<Vec<u8>, u32>>>>;

pub enum TaskQuery {
    ProcessInfo { target: u32, caller_uid: u32, flavor: u32, result: ProcessInfoResult },
    Info { target: u32, reply: u32, flavor: u32, capacity: u32 },
    ShutdownSockets { target: u32, level: u32, result: std::rc::Rc<std::cell::Cell<Option<u32>>> },
}
fn timeval(ns: u64) -> [u32; 2] {
    [
        (ns / 1_000_000_000) as u32,
        (ns % 1_000_000_000 / 1_000) as u32,
    ]
}
impl Machine {
    pub(crate) fn resource_usage(&mut self) -> ResourceUsage {
        self.usage.peak_resident = self.usage.peak_resident.max(self.memory_sizes().1);
        ResourceUsage {
            user_nanos: self.usage.retired + self.usage.by_thread.values().sum::<u64>(),
            resident_bytes: self.usage.peak_resident,
            sent: self.usage.sent,
            received: self.usage.received,
            switches: self.usage.switches,
        }
    }

    fn memory_sizes(&self) -> (u64, u64) {
        let (mut mapped, mut resident) = (0u64, 0u64);
        for (lo, hi, mapping) in self.vm.cpu.mem.mapping.iter() {
            let len = hi - lo + 1;
            mapped += len;
            if matches!(mapping, MemoryMapping::Physical(_)) {
                resident += len;
            }
        }
        (mapped, resident)
    }
    pub fn process_info(&self, flavor: u32) -> Vec<u8> {
        let mut data = Vec::with_capacity(if flavor == 2 {232} else {96});
        let p = &self.process;
        if flavor == 2 {
            let flags = u32::from(p.traced) * 2 | u32::from(p.pid == p.session) * 0x20
                | u32::from(p.image_version > 1) * 0x4000 | u32::from(p.background.get()) * 0x8000;
            for v in [flags, if p.suspended() {4} else {2}, 0, p.pid, p.parent,
                p.uid, p.gid, p.real_uid, p.real_gid, p.saved_uid, p.saved_gid, 0] {
                data.extend(v.to_le_bytes());
            }
            let name = self.program.rsplit('/').next().unwrap_or("").as_bytes();
            for width in [16, 32] {
                let n = name.len().min(width - 1);
                data.extend_from_slice(&name[..n]);
                data.resize(data.len() + width - n, 0);
            }
            for v in [self.files.open.len() as u32, p.group, 0, 0, 0, p.nice.get() as u32] {
                data.extend(v.to_le_bytes());
            }
            let start = self.world.clock.calendar() - self.world.clock.elapsed().saturating_sub(p.born);
            let start = start.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            data.extend(start.as_secs().to_le_bytes());
            data.extend(u64::from(start.subsec_micros()).to_le_bytes());
        }
        let (mapped, resident) = self.memory_sizes();
        let live: u64 = self.usage.by_thread.values().sum();
        for v in [mapped, resident, live + self.usage.retired, 0, live, 0] { data.extend(v.to_le_bytes()); }
        let (threads, running) = self.thread_counts();
        let priority = (31 - p.nice.get()).clamp(0, 63) as u32;
        for v in [1, 0, 0, 0, self.usage.sent, self.usage.received, self.usage.mach_calls,
            self.usage.bsd_calls, self.usage.switches, threads, running, priority] { data.extend(v.to_le_bytes()); }
        data
    }
    fn task_info_words(&self, flavor: u32, capacity: u32) -> Result<Vec<u32>, u32> {
        match flavor {
            13 if capacity >= 2 => Ok(vec![self.process.uid, self.process.gid]),
            15 if capacity >= 8 => Ok(self.process.audit_token().to_vec()),
            3 if capacity >= 4 => {
                let [s, us] = timeval(self.usage.by_thread.values().sum());
                Ok(vec![s, us, 0, 0])
            }
            4 | 18 if capacity >= if flavor == 18 { 10 } else { 8 } => {
                let (mapped, resident) = self.memory_sizes();
                let mut data = vec![0, mapped as u32];
                if flavor == 18 {
                    data.push((mapped >> 32) as u32);
                }
                data.push(resident as u32);
                if flavor == 18 {
                    data.push((resident >> 32) as u32);
                }
                data.extend(timeval(self.usage.retired));
                data.extend([0, 0, 1]); // No guest kernel thread runs in this userspace runtime. POLICY_TIMESHARE.
                Ok(data)
            }
            _ => Err(4),
        }
    }
    pub fn answer_task_queries(&self, others: &std::collections::VecDeque<Box<Machine>>) {
        let mut queries = self.world.task_queries.borrow_mut();
        for query in queries.drain(..) {
            let pid = match &query {
                TaskQuery::ProcessInfo {target,..} | TaskQuery::Info {target,..} | TaskQuery::ShutdownSockets {target,..} => *target,
            };
            let target = if pid == self.process.pid {
                Some(self)
            } else {
                others.iter().map(Box::as_ref).find(|m| m.process.pid == pid)
            }.filter(|m| m.exit_code.is_none());
            let (reply, flavor, capacity) = match query {
                TaskQuery::ProcessInfo {caller_uid, flavor, result, ..} => {
                    *result.borrow_mut() = Some(match target {
                        Some(m) if caller_uid == 0 || caller_uid == m.process.uid => Ok(m.process_info(flavor)),
                        Some(_) => Err(1),
                        None => Err(3),
                    });
                    continue;
                }
                TaskQuery::ShutdownSockets { level, result, .. } => {
                    result.set(Some(match target {
                        Some(m) => { m.files.shutdown_sockets(level); 0 }
                        None => 1,
                    }));
                    continue;
                }
                TaskQuery::Info {reply, flavor, capacity, ..} => (reply, flavor, capacity),
            };
            let result = target
                .ok_or(37u32)
                .and_then(|m| m.task_info_words(flavor, capacity));
            let mut words = vec![0, 0, 0, reply, 0, 3505, 0, 1];
            match result {
                Ok(data) => {
                    words.extend([0, data.len() as u32]);
                    words.extend(data);
                }
                Err(status) => words.push(status),
            }
            words[1] = 4 * words.len() as u32;
            self.rights.enqueue_kernel(reply, words);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{macho::map, pack::Pack};
    use anyhow::Result;
    use std::path::Path;

    #[test]
    fn getrusage_accounts_for_children_only_after_a_successful_wait() -> Result<()> {
        use crate::machine::{reg, set};
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/rusage", false)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        let invoke = |m: &mut Machine, who, dest| -> Result<u32> {
            set(&mut m.vm.cpu, 0, who);
            set(&mut m.vm.cpu, 1, dest);
            m.syscall(117)?;
            Ok(reg(&m.vm.cpu, 0))
        };
        m.usage.retired = 1_500_000_000;
        m.usage.sent = 7;
        assert_eq!(invoke(&mut m, 0, 0x2000)?, 0);
        assert_eq!(m.u32(0x2000)?, 1);
        assert_eq!(m.u32(0x2004)?, 500000);
        assert_eq!(m.u32(0x2034)?, 7);
        assert_eq!(invoke(&mut m, 2, 0x2000)?, 22);
        assert_eq!(invoke(&mut m, 0, 0)?, 14);
        let child = m.fork_process()?;
        let usage = m.resource_usage();
        m.world.zombies.borrow_mut().insert(child, (m.process.pid, 0, usage));
        assert_eq!(m.poll_wait(&crate::threads::Wait::Child(child, 0, 0, 1))?, Some((14, true)));
        assert_eq!(invoke(&mut m, u32::MAX, 0x2100)?, 0);
        assert_eq!(m.read(0x2100, 72)?, [0; 72]);
        assert_eq!(m.poll_wait(&crate::threads::Wait::Child(child, 0, 0, 0x2200))?, Some((child, false)));
        assert_eq!(invoke(&mut m, u32::MAX, 0x2100)?, 0);
        assert_eq!(m.read(0x2100, 72)?, m.read(0x2200, 72)?);
        assert_eq!(m.u32(0x2134)?, 7);
        Ok(())
    }
    #[test]
    fn default_audit_session_has_no_join_port_and_honors_copyout_length() -> Result<()> {
        use crate::machine::{reg, set};
        let mut guest = Machine::empty(Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/audit", false)?;
        map(&mut guest.vm.cpu, 0x2000, 4096, 3)?;
        let invoke = |m: &mut Machine, id, a, b| -> Result<u32> {
            set(&mut m.vm.cpu, 0, a);
            set(&mut m.vm.cpu, 1, b);
            m.syscall(id)?;
            Ok(reg(&m.vm.cpu, 0))
        };
        for uid in [0, 501] {
            guest.process.uid = uid;
            guest.put(0x2000, &[0x55; 52])?;
            assert_eq!(invoke(&mut guest, 357, 0x2000, 8)?, 0);
            assert_eq!(guest.u32(0x2008)?, 0x55555555);
            assert_eq!(invoke(&mut guest, 357, 0x2000, 52)?, 0);
            assert_eq!(guest.u32(0x2000)?, u32::MAX);
            assert_eq!(guest.u32(0x2004)?, if uid == 0 { 0 } else { u32::MAX });
            assert_eq!(guest.u32(0x2010)?, 4);
            assert_eq!(guest.u32(0x2024)?, guest.process.audit_token()[6]);
            assert_eq!(guest.u32(0x2030)?, 0x55555555);
            assert_eq!(invoke(&mut guest, 357, 0, 1)?, 14);
            assert_eq!(invoke(&mut guest, 357, 0, 0)?, 0);
            assert_eq!(invoke(&mut guest, 428, 0, 0)?, 22);
            for session in [0, u32::MAX] {
                assert_eq!(invoke(&mut guest, 432, session, 0x2030)?, 22);
            }
            assert_eq!(invoke(&mut guest, 432, 1, 0x2030)?, if uid == 0 { 22 } else { 1 });
            assert_eq!(guest.u32(0x2030)?, 0x55555555);
        }
        Ok(())
    }
    #[test]
    fn proc_pidinfo_returns_the_requested_tasks_arm_record() -> Result<()> {
        use crate::machine::{reg, set};
        let mut caller = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/proc-probe", false)?;
        map(&mut caller.vm.cpu, 0x2000, 4096, 3)?;
        caller.process.executable = Some(caller.pack.create("/proc-probe","f",0o755).unwrap());
        let pid = caller.fork_process()?;
        let mut child = caller.siblings.pop().unwrap();
        child.process.nice.set(4);
        child.process.real_uid = 77;
        let mut others = std::collections::VecDeque::from([child]);
        let call = |m: &mut Machine, target, flavor, out, cap, tasks: &_| -> Result<u32> {
            for (n, value) in [2, target, flavor, 0, 0, out, cap].into_iter().enumerate() { set(&mut m.vm.cpu, n, value); }
            m.syscall(336)?;
            if let Some(wait) = m.threads.wait.take() {
                m.answer_task_queries(tasks);
                return Ok(m.poll_wait(&wait)?.unwrap().0);
            }
            Ok(reg(&m.vm.cpu, 0))
        };
        let me = caller.process.pid;
        assert_eq!(call(&mut caller,pid,11,0x2000,1023,&others)?,12);
        assert_eq!(call(&mut caller,pid,11,0x2000,4097,&others)?,84);
        assert_eq!(call(&mut caller,999,11,0x2000,4096,&others)?,3);
        assert_eq!(call(&mut caller,pid,11,0,4096,&others)?,14);
        assert_eq!(call(&mut caller,pid,11,0x2000,4096,&others)?,0);
        assert_eq!(caller.string(0x2000)?,"/proc-probe");
        caller.pack.rename("/proc-probe","/renamed").unwrap();
        assert_eq!(call(&mut caller,me,11,0x2000,1024,&others)?,0);
        assert_eq!(caller.string(0x2000)?,"/renamed");
        caller.put(0x2000, &[0x55; 240])?;
        assert_eq!(call(&mut caller, me, 2, 0x2000, 231, &others)?, 12);
        assert_eq!(call(&mut caller, me, 2, 0x2000, 232, &others)?, 232);
        assert_eq!(caller.u32(0x2000+12)?, me);
        assert_eq!(caller.u32(0x2000+228)?, 31);
        assert_eq!(caller.u32(0x2000+232)?, 0x55555555);
        assert_eq!(call(&mut caller, pid, 2, 0x2000, 240, &others)?, 232);
        assert_eq!(caller.u32(0x2000+12)?, pid);
        assert_eq!(caller.u32(0x2000+28)?, 77);
        assert_eq!(caller.u32(0x2000+228)?, 27);
        assert_eq!(call(&mut caller, me, 4, 0, 96, &others)?, 14);
        assert_eq!(call(&mut caller, 999, 4, 0x2000, 96, &others)?, 3);
        others[0].process.uid = 0;
        assert_eq!(call(&mut caller, pid, 4, 0x2000, 96, &others)?, 1);
        Ok(())
    }
    #[test]
    fn shutdown_sockets_applies_the_level_to_the_targets_open_descriptors() -> Result<()> {
        use crate::{files::OpenFile, machine::{reg,set}};
        use std::rc::Rc;
        let mut caller=Machine::empty(Pack::empty(),&Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),"/probe",false)?;
        map(&mut caller.vm.cpu,0x2000,4096,3)?;
        let pid=caller.fork_process()?;
        let mut child=caller.siblings.pop().unwrap();
        caller.world.records.borrow_mut().insert(pid,(child.process.clone(),child.program.clone()));
        let (fd,peer)=child.files.pair(true).unwrap();
        let local=child.files.open[&fd].clone();
        let internet=Rc::new(OpenFile{socket_family:2,socket_type:1,..OpenFile::new("socket",2)});
        child.files.insert(internet.clone(),0).unwrap();
        let mut others=std::collections::VecDeque::from([child]);
        let invoke=|caller:&mut Machine,target:u32,level:u32,others:&std::collections::VecDeque<Box<Machine>>|->Result<u32>{
            set(&mut caller.vm.cpu,0,target);set(&mut caller.vm.cpu,1,level);caller.syscall(436)?;
            if let Some(wait)=caller.threads.wait.take() {
                caller.answer_task_queries(others);
                return Ok(caller.poll_wait(&wait)?.unwrap().0);
            }
            Ok(reg(&caller.vm.cpu,0))
        };
        assert_eq!(invoke(&mut caller,pid,3,&others)?,22);
        assert_eq!(invoke(&mut caller,999,2,&others)?,1);
        assert_eq!(invoke(&mut caller,pid,1,&others)?,0);
        assert!(!local.defunct.get() && !internet.defunct.get());
        let child=&mut others[0];child.put(0x2000,&1u32.to_le_bytes())?;
        assert_eq!(child.socket_call(105,[fd,0xffff,0x1100,0x2000,4,0])?,Some((0,false)));
        assert_eq!(invoke(&mut caller,pid,1,&others)?,0);
        assert!(local.defunct.get() && !internet.defunct.get());
        assert!(others[0].files.open[&peer].endpoint.get().unwrap().closed());
        assert_eq!(others[0].socket_call(133,[fd,0x2000,4,0,0,0])?,Some((32,true)));
        assert_eq!(others[0].socket_call(29,[fd,0x2000,4,0,0,0])?,Some((57,true)));
        let child=&mut others[0];child.put(0x2008,&4u32.to_le_bytes())?;
        for expected in [9,0] {
            assert_eq!(child.socket_call(118,[fd,0xffff,0x1007,0x2000,0x2008,0])?,Some((0,false)));
            assert_eq!(child.u32(0x2000)?,expected);
        }
        assert_eq!(invoke(&mut caller,pid,2,&others)?,0);
        assert!(internet.defunct.get());
        Ok(())
    }
    #[test]
    fn task_info_counts_mappings_and_charges_threads_at_exit() -> Result<()> {
        let mut m = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            false,
        )?;
        map(&mut m.vm.cpu, 0x2000, 8192, 3)?;
        m.put(0x2000, b"x")?;
        m.usage.record(1, 20);
        m.usage.record(2, 60);
        m.usage.retire(1);
        m.usage.finish(80, Duration::from_secs(4));
        let basic = m.task_info_words(18, 10).unwrap();
        assert_eq!(basic, [0, 8192, 0, 4096, 0, 1, 0, 0, 0, 1]);
        assert_eq!(m.task_info_words(3, 4), Ok(vec![3, 0, 0, 0]));
        assert_eq!(m.task_info_words(18, 9), Err(4));
        Ok(())
    }
}
