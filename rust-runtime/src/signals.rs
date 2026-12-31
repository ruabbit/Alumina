use crate::{
    machine::{Machine, reg, set},
    macho::word,
};
use anyhow::{Result, ensure};
use icicle_vm::cpu::{ExceptionCode, ValueSource};
use std::cell::Cell;

const SIGSTOP: u32 = 17;
const SIGCONT: u32 = 19;
const SIGCHLD: u32 = 20;
const WUNTRACED: u32 = 2;
const WCONTINUED: u32 = 16;

#[derive(Default)]
pub struct JobControl {
    stop_signal: Cell<Option<u32>>,
    reported: Cell<bool>,
    continued: Cell<bool>,
}
impl JobControl {
    pub fn stopped(&self) -> bool {
        self.stop_signal.get().is_some()
    }
    fn stop(&self, signal: u32) -> bool {
        if self.stopped() { return false; }
        self.stop_signal.set(Some(signal));
        self.reported.set(false);
        self.continued.set(false);
        true
    }
    fn resume(&self) {
        if self.stop_signal.take().is_some() { self.continued.set(true); }
    }
    pub fn wait_signal(&self, flags: u32, traced: bool) -> Option<u32> {
        if let Some(signal) = self.stop_signal.get()
            && (flags & WUNTRACED != 0 || traced) && !self.reported.get() {
            return Some(signal);
        }
        (self.continued.get() && flags & WCONTINUED != 0).then_some(SIGCONT)
    }
    pub fn acknowledge(&self, signal: u32) {
        if signal == SIGCONT { self.continued.set(false); } else { self.reported.set(true); }
    }
}

fn stop_signal(signal: u32) -> bool { matches!(signal, 17 | 18 | 21 | 22) }

/// Position at an instruction boundary in this process's translation. The
/// condition on a Thumb IT instruction is part of the lifted operations.
pub struct ResumeCursor {
    pc: u64,
    mode: u8,
    block: u64,
    offset: u64,
}

impl ResumeCursor {
    fn capture(vm: &mut icicle_vm::Vm) -> Option<Self> {
        let block_id = vm.cpu.block_id;
        if block_id != u64::MAX {
            vm.ensure_block_pcode(block_id as usize);
        }
        let cpu = &vm.cpu;
        let inst = vm
            .code
            .blocks
            .get(cpu.block_id as usize)?
            .pcode
            .instructions
            .get(cpu.block_offset as usize)?;
        (inst.op == pcode::Op::InstructionMarker && inst.inputs.first().as_u64() == cpu.read_pc())
            .then(|| Self {
                pc: cpu.read_pc(),
                mode: cpu.isa_mode(),
                block: cpu.block_id,
                offset: cpu.block_offset,
            })
    }
}
impl Machine {
    fn notify_parent_of_stop(&self, parent: u32) {
        if parent == 0 { return; }
        let records = self.world.records.borrow();
        let process = if parent == self.process.pid { Some(&self.process) }
            else { records.get(&parent).map(|(p, _)| p) };
        if process.and_then(|p| p.actions.get(&SIGCHLD))
            .is_some_and(|action| word(action, 12).unwrap_or(0) & 8 != 0) { return; }
        let mut signals = self.world.signals.borrow_mut();
        let queue = signals.entry(parent).or_default();
        if !queue.contains(&(0, SIGCHLD)) { queue.push((0, SIGCHLD)); }
    }
    pub fn notify_parent_of_exit(&self, parent: u32) {
        if parent == 0 { return; }
        let mut signals = self.world.signals.borrow_mut();
        let queue = signals.entry(parent).or_default();
        if !queue.contains(&(0, SIGCHLD)) { queue.push((0, SIGCHLD)); }
    }
    pub fn post_signal(&self, pid: u32, tid: u32, signal: u32) {
        crate::threads::bump_wake_epoch();
        let mut pending = self.world.signals.borrow_mut();
        let queue = pending.entry(pid).or_default();
        if signal == SIGCONT || stop_signal(signal) {
            let records = self.world.records.borrow();
            let target = if pid == self.process.pid { Some(&self.process) }
                else { records.get(&pid).map(|(p, _)| p) };
            if signal == SIGCONT {
                queue.retain(|&(_, s)| !stop_signal(s));
                if let Some(p) = target { p.job.resume(); }
            } else {
                queue.retain(|&(_, s)| s != SIGCONT);
                if signal == SIGSTOP && let Some(p) = target {
                    let first = p.job.stop(signal);
                    let parent = p.parent;
                    drop(records);
                    drop(pending);
                    if first { self.notify_parent_of_stop(parent); }
                    return;
                }
            }
        }
        queue.push((tid, signal));
    }
    pub fn default_job_stop(&self, signal: u32) -> bool {
        if signal == SIGSTOP { return true; }
        if !stop_signal(signal) || self.process.actions.get(&signal)
            .is_some_and(|action| word(action, 0).unwrap_or(0) != 0) { return false; }
        // Terminal-generated stops are discarded for orphaned process groups.
        let records = self.world.records.borrow();
        let parents = self.world.parents.borrow();
        parents.iter().any(|(pid, parent)| {
            records.get(pid).zip(records.get(parent)).is_some_and(|((child,_),(p,_))|
                child.group == self.process.group && p.session == child.session && p.group != child.group)
        })
    }
    pub fn stop_for_signal(&self, signal: u32) {
        if self.process.job.stop(signal) { self.notify_parent_of_stop(self.process.parent); }
    }
    pub fn pending_signal(&self, tid: u32, mask: u32) -> Option<(usize, u32)> {
        let all = self.world.signals.borrow();
        let queue = all.get(&self.process.pid)?;
        queue
            .iter()
            .enumerate()
            .find(|(_, (target, sig))| {
                (*target == 0 || *target == tid)
                    && (mask & (1 << (*sig - 1)) == 0 || matches!(sig, 9 | 17))
            })
            .map(|(i, (_, s))| (i, *s))
    }
    pub fn signal_caught(&self, sig: u32) -> bool {
        self.process
            .actions
            .get(&sig)
            .is_some_and(|a| word(a, 0).unwrap_or(0) > 1)
    }
    pub fn handle_signals(&mut self) -> Result<()> {
        while let Some((idx, sig)) = self.pending_signal(self.threads.tid, self.threads.sigmask) {
            self.world
                .signals
                .borrow_mut()
                .get_mut(&self.process.pid)
                .unwrap()
                .remove(idx);
            if self.deliver_signal(sig, None)? {
                break;
            }
        }
        Ok(())
    }
    pub fn terminate_by_signal(&mut self, sig: u32) {
        self.termination_signal = Some(sig);
        self.exit_code = Some(128 + sig);
    }
    pub fn memory_fault(&self, kind: ExceptionCode, address: u64) -> Option<(u32, u32)> {
        use ExceptionCode::*;
        match kind {
            ReadUnmapped | WriteUnmapped => Some((11, 1)), // SIGSEGV, SEGV_MAPERR
            ExecViolation if self.vm.cpu.mem.get_mapping().get(address).is_none() => Some((11, 1)),
            ReadUnaligned | WriteUnaligned | ExecUnaligned => Some((10, 1)), // SIGBUS, BUS_ADRALN
            ReadPerm | WritePerm | ExecViolation => Some((10, 0)), // Darwin converts protection failures to SIGBUS
            _ => Option::None,
        }
    }
    pub fn deliver_signal(&mut self, sig: u32, fault: Option<(u32, u32)>) -> Result<bool> {
        let action = self
            .process
            .actions
            .get(&sig)
            .cloned()
            .unwrap_or_else(|| vec![0; 16]);
        let handler = word(&action, 0)?;
        if sig == SIGSTOP || handler == 0 && stop_signal(sig) {
            if self.default_job_stop(sig) { self.stop_for_signal(sig); }
            return Ok(self.process.job.stopped());
        }
        if fault.is_some() && (handler <= 1 || self.threads.sigmask & (1 << (sig - 1)) != 0) {
            self.terminate_by_signal(sig);
            return Ok(true);
        }
        if handler == 1 || handler == 0 && matches!(sig, 16 | 19 | 20 | 23 | 28 | 29) {
            return Ok(false);
        }
        if handler == 0 {
            self.terminate_by_signal(sig);
            return Ok(true);
        }
        let tramp = word(&action, 4)?;
        let flags = word(&action, 12)?;
        let sp = reg(&self.vm.cpu, 13).checked_sub(440).unwrap_or(0) & !15;
        let info = sp + 4;
        let uc = info + 64;
        let mc = uc + 32;
        let mut frame = vec![0; 440];
        let mut put = |at: u32, n: u32| {
            let off = (at - sp) as usize;
            frame[off..off + 4].copy_from_slice(&n.to_le_bytes())
        };
        put(sp, uc);
        put(info, sig);
        if let Some((reason, address)) = fault {
            put(info + 8, reason);
            put(info + 24, address);
            put(mc + 8, address); // ARM exception state, fault address register
        }
        let old_mask = self
            .threads
            .suspend_masks
            .remove(&self.threads.tid)
            .unwrap_or(self.threads.sigmask);
        put(uc + 4, old_mask);
        put(uc + 8, sp);
        put(uc + 24, 340);
        put(uc + 28, mc);
        for i in 0..16 {
            put(mc + 12 + i * 4, reg(&self.vm.cpu, i as usize));
        }
        let cpu = &self.vm.cpu;
        let mut psr = 0x10 | ((cpu.isa_mode() as u32) << 5);
        for (i, name) in ["OV", "CY", "ZR", "NG"].into_iter().enumerate() {
            psr |= (cpu.read_var::<u8>(cpu.arch.sleigh.get_varnode(name).unwrap()) as u32 & 1)
                << (28 + i);
        }
        put(mc + 76, psr);
        let fps = cpu.read_var::<u32>(cpu.arch.sleigh.get_varnode("fpscr").unwrap());
        put(mc + 336, fps);
        for i in 0..32 {
            if let Some(r) = cpu.arch.sleigh.get_varnode(&format!("d{i}")) {
                let off = (mc - sp) as usize + 80 + i * 8;
                frame[off..off + 8].copy_from_slice(&cpu.read_var::<u64>(r).to_le_bytes())
            }
        }
        if self.put(sp, &frame).is_err() {
            self.terminate_by_signal(11);
            return Ok(true);
        }
        let key = (self.threads.tid, uc);
        if let Some(cursor) = ResumeCursor::capture(&mut self.vm) {
            self.threads.signal_cursors.insert(key, cursor);
        } else {
            self.threads.signal_cursors.remove(&key);
        }
        if flags & 4 != 0 {
            self.process.actions.remove(&sig);
        }
        self.threads.sigmask = (self.threads.sigmask
            | word(&action, 8)?
            | if flags & 16 == 0 { 1 << (sig - 1) } else { 0 })
            & !0x10100;
        for (i, v) in [handler, if flags & 64 != 0 { 30 } else { 1 }, sig, info]
            .into_iter()
            .enumerate()
        {
            set(&mut self.vm.cpu, i, v)
        }
        set(&mut self.vm.cpu, 13, sp);
        self.vm.cpu.set_isa_mode((tramp & 1) as u8);
        self.vm.cpu.write_pc(u64::from(tramp & !1));
        Ok(true)
    }
    pub fn return_signal(&mut self, uc: u32) -> Result<()> {
        ensure!(self.u32(uc + 24)? == 340, "invalid signal context");
        let addr = self.u32(uc + 28)?;
        let bytes = self.read(addr, 340)?;
        self.threads.sigmask = self.u32(uc + 4)? & !0x10100;
        let cpu = &mut self.vm.cpu;
        for i in 0..15 {
            set(cpu, i, word(&bytes, 12 + i * 4)?)
        }
        let psr = word(&bytes, 76)?;
        for (i, name) in ["OV", "CY", "ZR", "NG"].into_iter().enumerate() {
            cpu.write_var(
                cpu.arch.sleigh.get_varnode(name).unwrap(),
                ((psr >> (28 + i)) & 1) as u8,
            );
        }
        for i in 0..32 {
            if let Some(r) = cpu.arch.sleigh.get_varnode(&format!("d{i}")) {
                cpu.write_var(
                    r,
                    u64::from_le_bytes(bytes[80 + i * 8..88 + i * 8].try_into()?),
                );
            }
        }
        cpu.write_var(
            cpu.arch.sleigh.get_varnode("fpscr").unwrap(),
            word(&bytes, 336)?,
        );
        cpu.set_isa_mode(((psr >> 5) & 1) as u8);
        cpu.write_pc(u64::from(word(&bytes, 72)? & !1));
        if let Some(cursor) = self.threads.signal_cursors.remove(&(self.threads.tid, uc))
            && cpu.read_pc() == cursor.pc
            && cpu.isa_mode() == cursor.mode
        {
            // Preserve handler edits to registers and flags. Only the execution
            // position comes from the suspended thread. Vm::run invalidates
            // a stale block before entry if its executable mapping changed.
            cpu.block_id = cursor.block;
            cpu.block_offset = cursor.offset;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{macho::map, pack::Pack};
    use icicle_vm::VmExit;
    use std::path::Path;

    fn fault_machine(jit: bool) -> Result<Box<Machine>> {
        let mut m = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/test",
            jit,
        )?;
        m.vm.jit_warmup = 0;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        set(&mut m.vm.cpu, 13, 0x3000);
        Ok(Box::new(m))
    }

    #[test]
    fn faulting_child_reports_signal_and_parent_completes_wait() -> Result<()> {
        for jit in [false, true] {
            for (child_code, expected) in [
                (vec![0xe5940000u32], 11),
                (vec![0xe3a0008b, 0xe3a0c001, 0xef000080], 139 << 8),
            ] {
                let mut m = fault_machine(jit)?;
                // Parent waits into guest RAM, then exits with status 37.
                let parent = [
                    0xe3e00000u32,
                    0xe3a01a02,
                    0xe3a02000,
                    0xe3a03000,
                    0xe3a0c007,
                    0xef000080,
                    0xe3a00025,
                    0xe3a0c001,
                    0xef000080,
                ];
                m.put(0x1000, &parent.map(u32::to_le_bytes).concat())?;
                m.put(
                    0x1100,
                    &child_code
                        .into_iter()
                        .flat_map(u32::to_le_bytes)
                        .collect::<Vec<_>>(),
                )?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000);
                let pid = m.fork_process()?;
                let child = m.siblings.last_mut().unwrap();
                child.vm.cpu.write_pc(0x1100);
                set(&mut child.vm.cpu, 4, 0x34403);
                let mut log = Vec::new();
                m.run(1000, &Default::default(), |line| log.push(line))?;
                assert_eq!(m.exit_code, Some(37));
                assert_eq!(m.u32(0x2000)?, expected);
                assert_eq!(m.world.exits.borrow().get(&pid), Some(&expected));
                if expected == 11 {
                    assert!(
                        log.iter()
                            .any(|line| line.contains("ReadUnmapped at 0x00034403"))
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn synchronous_signal_preserves_fault_address_and_retries_instruction() -> Result<()> {
        for jit in [false, true] {
            let mut m = fault_machine(jit)?;
            m.put(
                0x1000,
                &[0xe5940000u32, 0xe3a0c001, 0xef000080]
                    .map(u32::to_le_bytes)
                    .concat(),
            )?;
            m.put(0x1100, &0xeafffffeu32.to_le_bytes())?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000);
            set(&mut m.vm.cpu, 4, 0x7000);
            set(&mut m.vm.cpu, 13, 0x3000);
            m.process.actions.insert(
                11,
                [0x1100u32, 0x1100, 0, 64].map(u32::to_le_bytes).concat(),
            );
            let result = m.run(8, &Default::default(), |_| {});
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("instruction limit")
            );
            let info = reg(&m.vm.cpu, 3);
            let uc = m.u32(reg(&m.vm.cpu, 13))?;
            let mc = m.u32(uc + 28)?;
            assert_eq!(
                (m.u32(info)?, m.u32(info + 8)?, m.u32(info + 24)?),
                (11, 1, 0x7000)
            );
            assert_eq!((m.u32(mc + 8)?, m.u32(mc + 72)?), (0x7000, 0x1000));
            map(&mut m.vm.cpu, 0x7000, 4096, 3)?;
            m.put(0x7000, &37u32.to_le_bytes())?;
            m.return_signal(uc)?;
            m.run(50, &Default::default(), |_| {})?;
            assert_eq!(m.exit_code, Some(37));
        }
        Ok(())
    }

    #[test]
    fn signal_return_resumes_a_thumb_conditional_store() -> Result<()> {
        for jit in [false, true] {
            for destination in [0, 0x2000] {
                let mut m = Machine::empty(
                    Pack::empty(),
                    &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
                    "/probe",
                    jit,
                )?;
                m.vm.jit_warmup = 0;
                map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
                map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
                // cmp r4,#0; it ne; str.w r11,[r4]; b .
                m.put(
                    0x1000,
                    &[0x00, 0x2c, 0x18, 0xbf, 0xc4, 0xf8, 0x00, 0xb0, 0xfe, 0xe7],
                )?;
                m.put(0x1100, &[0xfe, 0xe7])?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
                set(&mut m.vm.cpu, 4, destination);
                set(&mut m.vm.cpu, 11, 37);
                set(&mut m.vm.cpu, 13, 0x3000);
                assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
                assert_eq!(m.vm.cpu.read_pc(), 0x1004);
                m.process
                    .actions
                    .insert(29, [0x1101u32, 0x1101, 0, 0].map(u32::to_le_bytes).concat());
                m.world
                    .signals
                    .borrow_mut()
                    .insert(m.process.pid, vec![(0, 29)]);
                m.handle_signals()?;
                let uc = m.u32(reg(&m.vm.cpu, 13))?;
                assert_eq!(m.vm.step(3), VmExit::InstructionLimit);
                m.return_signal(uc)?;
                assert_eq!(m.vm.step(2), VmExit::InstructionLimit);
                assert_eq!(m.u32(0x2000)?, if destination == 0 { 0 } else { 37 });
            }
        }
        Ok(())
    }

    #[test]
    fn resumed_instruction_observes_a_signal_handlers_edit_to_a_register() -> Result<()> {
        for jit in [false, true] {
            let mut m = fault_machine(jit)?;
            // mov r4, #1; add r0, r4, #1; b .
            let program = [0xe3a04001u32, 0xe2840001, 0xeafffffe];
            m.put(0x1000, &program.map(u32::to_le_bytes).concat())?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1000);
            set(&mut m.vm.cpu, 13, 0x3000);
            assert_eq!(m.vm.step(1), VmExit::InstructionLimit);

            let action = [0x1100u32, 0x1100, 0, 64].map(u32::to_le_bytes).concat();
            m.process.actions.insert(29, action);
            m.deliver_signal(29, None)?;
            let ucontext = m.u32(reg(&m.vm.cpu, 13))?;
            let mcontext = m.u32(ucontext + 28)?;
            let saved_r4 = mcontext + 12 + 4 * 4;
            m.put(saved_r4, &66u32.to_le_bytes())?;
            m.return_signal(ucontext)?;

            assert_eq!(m.vm.step(1), VmExit::InstructionLimit);
            assert_eq!(reg(&m.vm.cpu, 0), 67, "jit={jit}");
        }
        Ok(())
    }

    #[test]
    fn stopped_child_keeps_running_state_and_can_be_waited_again_after_continue() -> Result<()> {
        use crate::threads::Wait;
        for jit in [false, true] {
            let mut parent = fault_machine(jit)?;
            let child_program = [0xe3a00025u32, 0xe3a0c001, 0xef000080]; // _exit(37)
            parent.put(0x1100, &child_program.map(u32::to_le_bytes).concat())?;
            let pid = parent.fork_process()?;
            let mut child = parent.siblings.pop().unwrap();
            (child.vm.cpu.arch.on_boot)(&mut child.vm.cpu, 0x1100);
            child.threads.sigmask = u32::MAX;
            let wait = |flags| Wait::Child(pid, 0x2000, flags, 0);

            set(&mut parent.vm.cpu, 0, pid);
            set(&mut parent.vm.cpu, 1, SIGSTOP);
            parent.syscall(37)?;
            assert!(child.process.suspended());
            assert!(child.exit_code.is_none());
            assert_eq!(parent.poll_wait(&wait(1))?, Some((0, false)));
            assert_eq!(parent.poll_wait(&wait(WUNTRACED))?, Some((pid, false)));
            assert_eq!(parent.u32(0x2000)?, 0x117f);
            assert_eq!(parent.poll_wait(&wait(WUNTRACED | 1))?, Some((0, false)));
            assert!(parent.world.parents.borrow().contains_key(&pid));
            assert!(!parent.world.proc_events.borrow().get(&pid).is_some_and(|e| e.exited));

            // A Mach task suspension survives a BSD continue, including a blocked SIGCONT.
            child.process.suspend_count.set(1);
            set(&mut parent.vm.cpu, 0, pid);
            set(&mut parent.vm.cpu, 1, SIGCONT);
            parent.syscall(37)?;
            assert!(!child.process.job.stopped());
            assert!(child.process.suspended());
            assert_eq!(parent.poll_wait(&wait(WCONTINUED))?, Some((pid, false)));
            assert_eq!(parent.u32(0x2000)?, 0x137f);
            assert_eq!(parent.poll_wait(&wait(WCONTINUED | 1))?, Some((0, false)));
            child.process.suspend_count.set(0);
            child.run(20, &Default::default(), |_| {})?;
            assert_eq!(child.exit_code, Some(37));
        }
        Ok(())
    }
}
