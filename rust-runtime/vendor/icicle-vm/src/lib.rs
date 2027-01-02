mod builder;
mod shared_lifts;
pub mod boot_profile {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static ENV_ENABLED: OnceLock<bool> = OnceLock::new();
    static RUNTIME_ENABLED: AtomicBool = AtomicBool::new(false);
    pub static LIFT_NS: AtomicU64 = AtomicU64::new(0);
    pub static RESTORE_NS: AtomicU64 = AtomicU64::new(0);
    pub static JIT_COMPILE_NS: AtomicU64 = AtomicU64::new(0);
    pub static JIT_LINK_NS: AtomicU64 = AtomicU64::new(0);
    /// Host time spent translating (lift + synchronous JIT compile), always
    /// counted: a real-time guest clock excludes it, since real hardware has
    /// no such pause.
    pub static STALL_NS: AtomicU64 = AtomicU64::new(0);

    #[inline]
    pub fn env_enabled() -> bool {
        *ENV_ENABLED.get_or_init(|| std::env::var_os("ALUMINA_BOOT_PROFILE").is_some())
    }

    #[inline]
    pub fn set_runtime_enabled(enabled: bool) {
        RUNTIME_ENABLED.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn enabled() -> bool {
        RUNTIME_ENABLED.load(Ordering::Relaxed) || env_enabled()
    }

    pub fn snapshot() -> (u64, u64, u64, u64) {
        (
            LIFT_NS.load(Ordering::Relaxed),
            RESTORE_NS.load(Ordering::Relaxed),
            JIT_COMPILE_NS.load(Ordering::Relaxed),
            JIT_LINK_NS.load(Ordering::Relaxed),
        )
    }
}

pub mod diag_hotspots {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use icicle_cpu::lifter::{BlockExit, BlockKey, Target};

    static OUT_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    static RECORDING: AtomicBool = AtomicBool::new(false);

    thread_local! {
        static COUNTS: RefCell<HashMap<BlockKey, u64>> = RefCell::new(HashMap::new());
        static TOTAL_DISPATCHES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static START_ICOUNT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    pub fn enabled() -> bool {
        OUT_PATH
            .get_or_init(|| std::env::var_os("ALUMINA_DIAG_HOTSPOTS").map(PathBuf::from))
            .is_some()
    }

    #[inline(always)]
    pub fn recording() -> bool {
        RECORDING.load(Ordering::Relaxed)
    }

    pub fn start_recording(icount: u64) {
        if enabled() {
            START_ICOUNT.with(|c| c.set(icount));
            RECORDING.store(true, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn record(key: BlockKey) {
        TOTAL_DISPATCHES.with(|c| c.set(c.get() + 1));
        COUNTS.with(|m| *m.borrow_mut().entry(key).or_insert(0) += 1);
    }

    fn classify_aarch64(bytes: &[u8]) -> (u64, u64, u64) {
        let mut insns = 0u64;
        let mut mem = 0u64;
        let mut stack = 0u64;
        for chunk in bytes.chunks_exact(4) {
            let w = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if w == 0 {
                continue;
            }
            insns += 1;
            if ((w >> 25) & 0x5) == 0x4 {
                mem += 1;
                // Exclude LDR (literal) which has no base register Rn.
                if (w & 0x3b00_0000) != 0x1800_0000 {
                    let rn = (w >> 5) & 31;
                    if rn == 31 || rn == 29 {
                        stack += 1;
                    }
                }
            }
        }
        (insns, mem, stack)
    }

    pub fn dump(cpu: &icicle_cpu::Cpu, lifts: &crate::SharedLifts, total_icount: u64) {
        let Some(path) = OUT_PATH
            .get_or_init(|| std::env::var_os("ALUMINA_DIAG_HOTSPOTS").map(PathBuf::from))
            .as_ref()
        else {
            return;
        };
        RECORDING.store(false, Ordering::Relaxed);
        let start_ic = START_ICOUNT.with(|c| c.get());
        let icount = total_icount.saturating_sub(start_ic);
        let total_dispatches = TOTAL_DISPATCHES.with(|c| c.get());
        let mut entries: Vec<(BlockKey, u64)> =
            COUNTS.with(|m| m.borrow().iter().map(|(&k, &v)| (k, v)).collect());
        entries.sort_unstable_by(|a, b| b.1.cmp(&a.1));

        let mut cum = 0u64;
        let mut cov_50 = 0usize;
        let mut cov_80 = 0usize;
        let mut cov_90 = 0usize;
        let mut cov_95 = 0usize;
        let mut cov_99 = 0usize;
        for (i, &(_, c)) in entries.iter().enumerate() {
            cum += c;
            let pct = cum as f64 / total_dispatches.max(1) as f64;
            if cov_50 == 0 && pct >= 0.50 { cov_50 = i + 1; }
            if cov_80 == 0 && pct >= 0.80 { cov_80 = i + 1; }
            if cov_90 == 0 && pct >= 0.90 { cov_90 = i + 1; }
            if cov_95 == 0 && pct >= 0.95 { cov_95 = i + 1; }
            if cov_99 == 0 && pct >= 0.99 { cov_99 = i + 1; }
        }

        // Classify dynamic exits and gather Top-2000 materialized block groups from SharedLifts.
        let mut exit_jump_same_page = 0u64;
        let mut exit_jump_cross_page = 0u64;
        let mut exit_jump_indirect = 0u64;
        let mut exit_branch_same_page = 0u64;
        let mut exit_branch_cross_page = 0u64;
        let mut exit_call = 0u64;
        let mut exit_ret = 0u64;
        let mut exit_other = 0u64;
        let mut matched_dispatches = 0u64;
        let mut weighted_guest_insns = 0u64;
        let mut top_groups: Vec<(BlockKey, u64, Vec<icicle_cpu::lifter::Block>)> = Vec::new();

        for &(key, count) in &entries {
            let Some(&ctx) = cpu.arch.isa_mode_context.get(key.isa_mode as usize) else {
                continue;
            };
            let Some(blocks) = lifts.lookup_full_blocks(key.vaddr, ctx) else {
                continue;
            };
            matched_dispatches += count;
            let group_insns: u64 = blocks.iter().map(|b| u64::from(b.num_instructions)).sum();
            weighted_guest_insns += count * group_insns;
            let page = key.vaddr >> 12;
            // Classify exits of blocks in the group (external exits).
            let mut classified = false;
            for b in &blocks {
                match b.exit {
                    BlockExit::Jump { target: Target::External(pcode::Value::Const(t, _)) } => {
                        if (t >> 12) == page { exit_jump_same_page += count; } else { exit_jump_cross_page += count; }
                        classified = true;
                        break;
                    }
                    BlockExit::Jump { target: Target::External(_) } => {
                        exit_jump_indirect += count;
                        classified = true;
                        break;
                    }
                    BlockExit::Branch { target, fallthrough, .. } => {
                        let same = |t: Target| match t {
                            Target::External(pcode::Value::Const(a, _)) => (a >> 12) == page,
                            Target::Internal(_) => true,
                            _ => false,
                        };
                        if matches!(target, Target::External(_)) || matches!(fallthrough, Target::External(_)) {
                            if same(target) && same(fallthrough) {
                                exit_branch_same_page += count;
                            } else {
                                exit_branch_cross_page += count;
                            }
                            classified = true;
                            break;
                        }
                    }
                    BlockExit::Call { .. } => {
                        exit_call += count;
                        classified = true;
                        break;
                    }
                    BlockExit::Return { .. } => {
                        exit_ret += count;
                        classified = true;
                        break;
                    }
                    _ => {}
                }
            }
            if !classified {
                exit_other += count;
            }
            if top_groups.len() < 2000 {
                top_groups.push((key, count, blocks));
            }
        }

        let mut report = String::new();
        use std::fmt::Write;
        let _ = writeln!(report, "=== DYNAMIC DISPATCH & HOTSPOT PROFILE ===");
        let _ = writeln!(
            report,
            "interactive_icount={icount} total_dispatches={total_dispatches} avg_guest_insns_per_dispatch={:.2} unique_blocks={}",
            icount as f64 / total_dispatches.max(1) as f64,
            entries.len()
        );
        let _ = writeln!(
            report,
            "coverage_blocks: 50%={cov_50} 80%={cov_80} 90%={cov_90} 95%={cov_95} 99%={cov_99}"
        );
        let md = matched_dispatches.max(1) as f64;
        let _ = writeln!(
            report,
            "matched_shared_dispatches={matched_dispatches} ({:.1}%) avg_group_insns_weighted={:.2}",
            matched_dispatches as f64 * 100.0 / total_dispatches.max(1) as f64,
            weighted_guest_insns as f64 / md
        );
        let _ = writeln!(
            report,
            "dynamic_exits: jump_same_page={:.1}% jump_cross_page={:.1}% jump_indirect={:.1}% branch_same_page={:.1}% branch_cross_page={:.1}% call={:.1}% ret={:.1}% other={:.1}%",
            exit_jump_same_page as f64 * 100.0 / md,
            exit_jump_cross_page as f64 * 100.0 / md,
            exit_jump_indirect as f64 * 100.0 / md,
            exit_branch_same_page as f64 * 100.0 / md,
            exit_branch_cross_page as f64 * 100.0 / md,
            exit_call as f64 * 100.0 / md,
            exit_ret as f64 * 100.0 / md,
            exit_other as f64 * 100.0 / md,
        );

        let top_dispatches: u64 = top_groups.iter().map(|(_, c, _)| *c).sum();
        let top_guest_insns: u64 = top_groups
            .iter()
            .map(|(_, c, bs)| *c * bs.iter().map(|b| u64::from(b.num_instructions)).sum::<u64>())
            .sum();
        let _ = writeln!(
            report,
            "\n=== TOP-{} HOT BLOCKS CRANELIFT OPT MATRIX (covers {:.1}% dispatches) ===",
            top_groups.len(),
            top_dispatches as f64 * 100.0 / total_dispatches.max(1) as f64
        );
        let configs = [
            ("none+single_pass", "none", "single_pass", true),
            ("speed+single_pass", "speed", "single_pass", true),
            ("none+backtracking", "none", "backtracking", true),
            ("speed+backtracking", "speed", "backtracking", true),
            ("speed_and_size+backtracking", "speed_and_size", "backtracking", true),
        ];
        for (label, opt, alloc, egraphs) in configs {
            let mut jit = icicle_jit::JIT::new_with_options(cpu, opt, alloc, egraphs, false);
            let t0 = std::time::Instant::now();
            let mut total_bytes = 0u64;
            let mut w_insns = 0u128;
            let mut w_mem = 0u128;
            let mut w_stack = 0u128;
            let mut ok = 0usize;
            for (_, count, blocks) in &top_groups {
                if let Ok(code) = jit.prepare_code(blocks) {
                    ok += 1;
                    total_bytes += code.bytes().len() as u64;
                    let (insns, mem, stack) = classify_aarch64(code.bytes());
                    w_insns += u128::from(*count) * u128::from(insns);
                    w_mem += u128::from(*count) * u128::from(mem);
                    w_stack += u128::from(*count) * u128::from(stack);
                }
            }
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            unsafe { jit.free() };
            let td = top_dispatches.max(1) as f64;
            let tg = top_guest_insns.max(1) as f64;
            let _ = writeln!(
                report,
                "{label:28} | ok={ok:4} | compile={elapsed_ms:7.1}ms ({:.2}ms/blk) | size={:7.1}KB | w_host_insns/blk={:6.1} | w_host/guest={:5.2} | w_mem={:4.1}% | w_sp_x29={:4.1}%",
                elapsed_ms / ok.max(1) as f64,
                total_bytes as f64 / 1024.0,
                w_insns as f64 / td,
                w_insns as f64 / tg,
                w_mem as f64 * 100.0 / w_insns.max(1) as f64,
                w_stack as f64 * 100.0 / w_insns.max(1) as f64,
            );
        }

        let _ = writeln!(report, "\n=== TOP-25 HOTTEST BLOCKS ===");
        for (i, (key, count, blocks)) in top_groups.iter().take(25).enumerate() {
            let gi: u32 = blocks.iter().map(|b| b.num_instructions).sum();
            let _ = writeln!(
                report,
                "#{:02} pc={:#010x} thumb={} dispatches={:8} ({:5.2}%) guest_insns={:2} blks={}",
                i + 1,
                key.vaddr,
                key.isa_mode,
                count,
                *count as f64 * 100.0 / total_dispatches.max(1) as f64,
                gi,
                blocks.len()
            );
        }

        let _ = std::fs::write(path, &report);
        eprintln!("{report}");
    }
}

pub use shared_lifts::{AsyncLinkStats,CompiledCacheEntry,LiftArchive,PcodeMemoryStats,PreparedLift,SharedLifts};
pub mod debug;
pub mod elf_dump;
pub mod env;
pub mod hw;
pub mod injector;
pub mod msp430;

#[cfg(test)]
mod tests;

pub use icicle_cpu as cpu;
pub use icicle_cpu::VmExit;
pub use icicle_linux as linux;

pub use crate::{
    builder::{BuildError, VmTemplate, build, build_with_path, sleigh_init, x86},
    injector::{CodeInjector, InjectorRef},
};
pub use icicle_cpu::lifter::BlockTable;

use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use icicle_cpu::{
    Cpu, CpuSnapshot, Environment, Exception, ExceptionCode, InternalError, ValueSource,
    lifter::{self, BlockKey, DecodeError, Target, count_instructions},
    mem,
};
use pcode::PcodeDisplay;

use crate::{cpu::EnvironmentAny, injector::CodeInjectorAny};

const TRACE_EXEC: bool = false;
static NEXT_VM_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn tier1_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ALUMINA_DISABLE_TIER1").is_none())
}

pub fn superblock_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("ALUMINA_ENABLE_SUPERBLOCK")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    })
}

struct SharedGroupEntry {
    cached: Rc<shared_lifts::CachedGroup>,
    pcode_deferred: bool,
}

pub struct Vm {
    vm_id: u64,
    code_generation: u64,
    tier1_cursor: usize,
    superblock_queued: HashSet<BlockKey>,
    superblock_count: usize,
    pub cpu: Box<Cpu>,
    pub env: Box<dyn EnvironmentAny>,
    pub lifter: lifter::BlockLifter,
    pub icount_limit: u64,
    pub next_timer: u64,
    pub interrupt_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub code: BlockTable,
    pub jit: icicle_jit::JIT,
    pub enable_jit: bool,
    pub enable_recompilation: bool,
    prev_isa_mode: u8,
    invalid_blocks: std::collections::HashSet<usize>,
    /// Interpret a cold block this many times before paying for native compilation.
    pub jit_warmup: u8,
    block_visits: Vec<u8>,
    /// Ranges of text that other VMs map at the same addresses, and the cache they share. Use
    /// [Vm::share_text] to add a range.
    pub shared_text: Option<(Vec<std::ops::Range<u64>>, SharedLifts)>,
    /// See [Self::disable_shared_lifts].
    shared_lifts_disabled: bool,
    /// The cached group behind each block group (keyed by first block id) that was restored
    /// from, or saved to, the shared cache. Lets the JIT reuse native code across VMs.
    shared_groups: std::collections::BTreeMap<usize, SharedGroupEntry>,
    /// Number of block groups taken from the shared cache instead of being lifted.
    pub shared_lift_reuses: u64,
    /// Number of block groups that reused native code compiled by another VM.
    pub shared_jit_reuses: u64,

    /// The number of new blocks that have been compiled since the last full recompilation step.
    pub compiled_blocks: u64,

    injectors: Vec<Box<dyn CodeInjectorAny>>,

    /// The last time the JIT was recompiled.
    last_recompile: std::time::Instant,

    /// The offset to recompile from for block chaining.
    recompile_offset: usize,

    /// Snapshots at different icounts for reverse execution.
    snapshots: BTreeMap<u64, Rc<Snapshot>>,
}

impl Drop for Vm {
    fn drop(&mut self) {
        if let Some((_, lifts)) = &self.shared_text {
            lifts.drop_vm_superblocks(self.vm_id);
        }
        // Safety: After the Vm instance is destroyed there is no way to access the JIT code.
        unsafe { self.jit.reset() }
    }
}

impl Vm {
    pub fn new(cpu: Box<Cpu>, lifter: lifter::BlockLifter) -> Self {
        let jit = icicle_jit::JIT::new(&cpu);
        Self {
            vm_id: NEXT_VM_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            code_generation: 0,
            tier1_cursor: 0,
            superblock_queued: HashSet::new(),
            superblock_count: 0,
            cpu,
            env: Box::new(()),
            lifter,
            injectors: Vec::new(),
            icount_limit: u64::MAX,
            next_timer: 0,
            interrupt_flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            code: BlockTable::default(),
            jit,
            enable_jit: true,
            enable_recompilation: true,
            prev_isa_mode: u8::MAX,
            invalid_blocks: Default::default(),
            jit_warmup: 0,
            block_visits: Vec::new(),
            shared_text: None,
            shared_lifts_disabled: false,
            shared_groups: Default::default(),
            shared_lift_reuses: 0,
            shared_jit_reuses: 0,

            compiled_blocks: 0,
            last_recompile: std::time::Instant::now(),
            recompile_offset: 0,
            snapshots: BTreeMap::new(),
        }
    }

    /// Replace this VM's local JIT backend with an optimizing Cranelift configuration
    /// (`speed` + `backtracking`, without redundant pre-memory register flushes),
    /// intended for offline precompilation workers.
    pub fn use_optimizing_jit(&mut self) {
        let mut new_jit = icicle_jit::JIT::new_with_translator_options(
            &self.cpu,
            "speed",
            "backtracking",
            true,
            false,
            false,
        );
        std::mem::swap(&mut self.jit, &mut new_jit);
        unsafe { new_jit.free() };
    }

    /// Marks `range` as text that other VMs using `lifts` map at the same addresses, so lifted
    /// blocks and native code for it can be reused between them. Reuse is always validated
    /// against the bytes currently in guest memory, so this is a performance hint only.
    /// Lifts this VM's text privately: shared lifts restore blocks with native
    /// code that the JIT enters through its fast lookup, past the breakpoint
    /// check of the compile path, so traced programs must not use them.
    pub fn disable_shared_lifts(&mut self) {
        self.shared_lifts_disabled = true;
    }
    pub fn share_text(&mut self, range: std::ops::Range<u64>, lifts: &SharedLifts) {
        match &mut self.shared_text {
            Some((ranges, _)) => {
                if !ranges.contains(&range) {
                    ranges.push(range);
                }
            }
            None => self.shared_text = Some((vec![range], lifts.clone())),
        }
    }

    /// Set the current execution environment for the VM.
    pub fn set_env(&mut self, env: impl Environment + 'static) {
        self.env = Box::new(env)
    }

    /// Gets a reference to the execution environment managed by the VM.
    pub fn env_ref<T: Environment + 'static>(&self) -> Option<&T> {
        self.env.as_any().downcast_ref::<T>()
    }

    /// Gets a mutable reference to the execution environment managed by the VM.
    pub fn env_mut<T: Environment + 'static>(&mut self) -> Option<&mut T> {
        self.env.as_mut_any().downcast_mut::<T>()
    }

    /// Registers a [CodeInjector] in the VM which is invoked whenever the emulator lifts a new
    /// block of code.
    ///
    /// Returns a reference that can be later used to obtain mutable access to the injector using
    /// `get_injector_mut`.
    ///
    /// Note: the injector is only executed on newly lifted blocks.
    pub fn add_injector<C>(&mut self, injector: C) -> InjectorRef
    where
        C: CodeInjector + 'static,
    {
        // @todo: consider running the injector over all current blocks.
        let injector_id = self.injectors.len();
        self.injectors.push(Box::new(injector));
        injector_id
    }

    /// Gets a mutable reference previously registered injector using `id`.
    ///
    /// Note: Be wary of changing the behavior of the injector, sine it will _not_ re-executed on
    /// existing blocks.
    pub fn get_injector_mut<C>(&mut self, id: InjectorRef) -> Option<&mut C>
    where
        C: CodeInjector + 'static,
    {
        self.injectors[id].as_mut_any().downcast_mut::<C>()
    }

    /// Registers a function `hook` to called before the instruction at `addr` is executed.
    pub fn hook_address(&mut self, addr: u64, hook: impl FnMut(&mut Cpu, u64) + 'static) {
        let hook_id = self.cpu.add_hook(hook);
        injector::register_instruction_hook_injector(self, vec![addr], hook_id);
    }

    /// Registers a function `hook` that called whenever any of the addresses in `addrs` are about
    /// to be executed.
    pub fn hook_many_addresses(
        &mut self,
        addrs: &[u64],
        hook: impl FnMut(&mut Cpu, u64) + 'static,
    ) {
        let hook_id = self.cpu.add_hook(hook);
        injector::register_instruction_hook_injector(self, addrs.into(), hook_id);
    }

    /// Registers an injector that is called whenever the p-code operation `name` is translated.
    pub fn add_op_injector(
        &mut self,
        name: &str,
        injector: impl lifter::PcodeOpInjector + Sized + 'static,
    ) -> bool {
        let idx = match self.cpu.arch.sleigh.get_userop(name) {
            Some(idx) => idx,
            None => return false,
        };
        self.lifter.op_injectors.insert(idx, Box::new(injector));
        true
    }

    /// Runs the VM until it encounters an exit condition.
    pub fn run(&mut self) -> VmExit {
        if self.should_recompile() && self.enable_recompilation {
            self.recompile();
        }

        self.update_timer();
        loop {
            if let Some(exception) = self.cpu.pending_exception.take() {
                self.cpu.exception = exception;
                match self.handle_exception() {
                    VmExit::Running => {}
                    exit => return exit,
                }
            }

            // If the current block is invalid, try to resolve the block from the current PC to an
            // already translated block. This lets us bypass the interpreter and directly enter the
            // JIT in cases where an exception wrote to the PC and the block is already translated.
            //
            // If no block is found, the interpreter path will raise the required exception to
            // translate the block.
            if !self.cpu.mem.changed_code_ranges.is_empty() { self.invalidate_changed_code(); }
            if !self.invalid_blocks.is_empty() && self.invalid_blocks.contains(&(self.cpu.block_id as usize)) {
                self.cpu.block_id=u64::MAX; self.cpu.block_offset=0;
            }
            if self.cpu.block_id == u64::MAX {
                if let Some(block) = self.get_block_from_pc() {
                    self.cpu.block_id = block;
                    self.cpu.block_offset = 0;
                }
            }

            // Executed-page unmap/reprotect/write already records `changed_code_ranges` and
            // calls `invalidate_changed_code()` -> `self.jit.clear()` above; whole-address-space
            // restores (`Vm::restore`, `Vm::reset`) clear JIT state explicitly. Clearing
            // `mapping_changed` here preserves the mid-block interpreter hook check without
            // flushing the 65,536-entry fast lookup cache on every data mmap/munmap/vm_protect.
            self.cpu.mem.mapping_changed = false;

            let instructions_to_exec = self.next_timer.saturating_sub(self.cpu.icount);
            // If we stopped part way through an instruction (e.g., after a fault), then the
            // instruction has already been counted, so we always allow it to run to completion
            // (stopping at the next instruction marker) even if we are at the icount limit.
            if instructions_to_exec > 0 || self.is_mid_instruction() {
                self.cpu.update_fuel(instructions_to_exec);

                self.run_block_jit();

                // At the beginning of a block we might decide that we need to switch to the
                // interpreter. This happens if there is not enough fuel, or a breakpoint is set
                // inside the block.
                if self.cpu.exception == Exception::SWITCH_TO_INTERPRETER {
                    self.run_block_interpreter();
                }

                // Clear fuel so `icount` is correct.
                self.cpu.update_fuel(0);
            }
            else {
                self.cpu.exception =
                    Exception::new(ExceptionCode::InstructionLimit, self.cpu.read_pc());
            }

            match self.handle_exception() {
                VmExit::Running => {}
                exit => return exit,
            }
        }
    }

    pub(crate) fn get_block_key(&self, vaddr: u64) -> BlockKey {
        self.cpu.get_block_key(vaddr)
    }

    fn handle_exception(&mut self) -> VmExit {
        if self.interrupt_flag.load(std::sync::atomic::Ordering::Relaxed) {
            return VmExit::Interrupted;
        }

        if let Some(exit) = self.env.handle_exception(&mut self.cpu) {
            return exit;
        }
        // The environment may have changed when it next needs to run (e.g., env arming a timer).
        self.update_timer();

        let code = ExceptionCode::from_u32(self.cpu.exception.code);
        tracing::trace!("{code:?}: icount={}, next_timer={}", self.cpu.icount, self.next_timer);
        match code {
            ExceptionCode::None | ExceptionCode::InstructionLimit => {
                if self.cpu.icount >= self.icount_limit {
                    return VmExit::InstructionLimit;
                }
                if self.code.breakpoints.contains(&self.cpu.read_pc()) {
                    return VmExit::Breakpoint;
                }
                VmExit::Running
            }
            ExceptionCode::SelfModifyingCode if self.cpu.mem.allow_code_updates => {
                // The failing store already reached its instruction marker. Replay its remaining
                // p-code with zero fuel so execution stops before the next guest instruction.
                self.cpu.mem.replaying_code_store=true;
                self.cpu.update_fuel(0);
                self.run_block_interpreter();
                self.cpu.update_fuel(0);
                self.cpu.mem.replaying_code_store=false;
                if !self.cpu.mem.changed_code_ranges.is_empty(){self.invalidate_changed_code();}
                if self.cpu.exception.code == ExceptionCode::SelfModifyingCode as u32 {
                    return VmExit::UnhandledException((code,self.cpu.exception.value));
                }
                self.handle_exception()
            }
            ExceptionCode::SoftwareBreakpoint => VmExit::Breakpoint,

            ExceptionCode::ExternalAddr => self.handle_external_address(self.cpu.exception.value),
            ExceptionCode::CodeNotTranslated => self.handle_code_not_translated(),
            ExceptionCode::UnimplementedOp => self.handle_unimplemented_op(),
            ExceptionCode::ShadowStackInvalid | ExceptionCode::ShadowStackOverflow => {
                // The block offset is wrong on shadow stack errors so fix it here.
                self.ensure_block_pcode(self.cpu.block_id as usize);
                self.cpu.block_offset =
                    self.code.blocks[self.cpu.block_id as usize].pcode.instructions.len() as u64;
                VmExit::UnhandledException((code, self.cpu.exception.value))
            }
            ExceptionCode::Halt | ExceptionCode::Sleep => VmExit::Halt,
            ExceptionCode::Shutdown => VmExit::Shutdown,
            ExceptionCode::OutOfMemory => VmExit::OutOfMemory,
            code => VmExit::UnhandledException((code, self.cpu.exception.value)),
        }
    }

    fn handle_external_address(&mut self, addr: u64) -> VmExit {
        self.cpu.write_pc(addr);

        let key = self.get_block_key(addr);
        match self.code.map.get(&key) {
            Some(group) => {
                self.cpu.block_id = group.blocks.0 as u64;
                self.cpu.block_offset = 0;
                VmExit::Running
            }
            None => self.handle_code_not_translated(),
        }
    }

    #[cold]
    fn handle_code_not_translated(&mut self) -> VmExit {
        let pc = self.cpu.read_pc();
        // Check for internal errors (e.g. if code map is invalid).
        let key = self.get_block_key(pc);
        if self.code.map.contains_key(&key) {
            tracing::error!(
                "Internal error: `self.code.map` is invalid, \
                        expected block at {key:x?} to be missing",
            );
            return VmExit::UnhandledException((
                ExceptionCode::InternalError,
                InternalError::CorruptedBlockMap as u64,
            ));
        }

        let mut lifted = self.lift(pc);
        if matches!(lifted, Err(DecodeError::DisassemblyChanged)) && self.cpu.mem.allow_code_updates {
            // This fault occurred during translation. There is no guest store to replay.
            // Invalidate overlapping blocks, including JIT chains, and decode once more.
            self.cpu.mem.changed_code_ranges.push((pc, pc.saturating_add(1)));
            self.invalidate_changed_code();
            self.code.disasm.remove(&key);
            lifted = self.lift(pc);
            if matches!(lifted, Err(DecodeError::DisassemblyChanged)) {
                return VmExit::UnhandledException((ExceptionCode::SelfModifyingCode, pc));
            }
        }
        match lifted {
            Ok(group) => {
                self.cpu.block_id = group.blocks.0 as u64;
                self.cpu.block_offset = 0;
                VmExit::Running
            }
            Err(e) => {
                tracing::trace!("DecodeError at {key}: {e:?}");
                self.cpu.exception = cpu::Exception::new(ExceptionCode::from(e), pc);
                self.cpu.block_id = u64::MAX;
                if self.cpu.icount >= self.icount_limit {
                    return VmExit::InstructionLimit;
                }
                self.handle_exception()
            }
        }
    }

    /// Handles the case where we encounter an unhandled user-defined pcode operation or unsupported
    /// pcode operation during execution.
    ///
    /// Note: Handlers for many of the commonly used operations are mapped in
    /// icicle-cpu/src/exec/helpers.rs.
    #[cold]
    fn handle_unimplemented_op(&mut self) -> VmExit {
        self.ensure_block_pcode(self.cpu.block_id as usize);
        if let Some(stmt) = self
            .code
            .blocks
            .get(self.cpu.block_id as usize)
            .and_then(|block| block.pcode.instructions.get(self.cpu.block_offset as usize))
        {
            tracing::error!(
                "[{:#0x}] unknown pcode operation: {}",
                self.cpu.read_pc(),
                stmt.display(&self.cpu.arch.sleigh)
            );

            if let Some(value) = debug::unimplemented_op_info(self) {
                return value;
            }
        }
        VmExit::UnhandledException((ExceptionCode::UnimplementedOp, self.cpu.exception.value))
    }

    #[cold]
    #[inline(never)]
    fn corrupted_block_map(&mut self, id: u64) {
        self.cpu.exception = Exception::internal_error(InternalError::CorruptedBlockMap);
        let pc = self.cpu.read_pc();
        eprintln!(
            "Block map corrupted at: pc={pc:#x} id={id}\n{}",
            std::backtrace::Backtrace::force_capture()
        );
    }

    fn update_timer(&mut self) {
        /// The number of instructions to wait before checking `vm.interrupt_flag`. Should be set
        /// quite high since it causes a full VM exit to check.
        #[cfg(debug_assertions)]
        const CHECK_FOR_INTERRUPT_FLAG_TIMER: u64 = 0x1_0000;
        #[cfg(not(debug_assertions))]
        const CHECK_FOR_INTERRUPT_FLAG_TIMER: u64 = 0x10_0000;

        let user_exit = self.icount_limit;
        let env_exit = self.env.next_timer();
        self.next_timer =
            user_exit.min(env_exit).min(CHECK_FOR_INTERRUPT_FLAG_TIMER + self.cpu.icount);
    }

    #[cold]
    fn run_block_interpreter(&mut self) {
        self.cpu.exception.clear();

        let (mut block_id, mut offset) = match self.get_current_block() {
            Some(value) => value,
            None => {
                self.cpu.exception.code = ExceptionCode::CodeNotTranslated as u32;
                self.cpu.exception.value = self.cpu.read_pc();
                return;
            }
        };
        if TRACE_EXEC {
            print_interpreter_enter(self, block_id, offset);
        }
        self.cpu.block_offset = 0;
        if self.code.blocks.get(block_id as usize).is_some_and(|b| b.pcode.instructions.is_empty())
            && !self.ensure_block_pcode(block_id as usize)
        {
            self.corrupted_block_map(block_id);
            return;
        }
        let Some(mut block) = self.code.blocks.get(block_id as usize)
        else {
            self.corrupted_block_map(block_id);
            return;
        };

        loop {
            if block.has_breakpoint() {
                // Determine how many steps to execute before we hit the first breakpoint in this
                // block.
                for (i, inst) in block.pcode.instructions[offset as usize..]
                    .iter()
                    .filter(|inst| matches!(inst.op, pcode::Op::InstructionMarker))
                    .enumerate()
                {
                    if self.code.breakpoints.contains(&inst.inputs.first().as_u64()) {
                        self.cpu.update_fuel(self.cpu.fuel.remaining.clamp(0, i as i64) as u64);
                        break;
                    }
                }
            }

            // Safety: we validate each block as part of `lift`.
            unsafe {
                if let Some(offset) =
                    self.cpu.interpret_block_unchecked(&block.pcode, offset as usize)
                {
                    // We exited early due to an exception, so keep track of the offset where the
                    // CPU exited from.
                    self.cpu.block_id = block_id;
                    self.cpu.block_offset = offset as u64;
                    break;
                }
            }

            // If an exception was triggered inside of the interpreter, then we should break in the
            // if statement above.
            debug_assert_eq!(self.cpu.exception.code, ExceptionCode::None as u32);

            // On the block exit path we assume the code cache is valid. This may not be true if the
            // underlying memory mapping changed during the code we executed above.
            //
            // This should never be done without triggering an exception exit. However it is
            // possible that the mapping was changed as part of a poorly written hook.
            //
            // By assuming this doesn't happen, it simplifies the logic in the JIT and improves
            // performance, so we just generate an internal error exception here to catch
            // possible errors.
            if self.cpu.mem.mapping_changed {
                self.cpu.exception =
                    Exception::internal_error(InternalError::UnexpectedMemoryMapChanged);
                break;
            }

            match self.cpu.block_exit(block.exit) {
                Target::Internal(id) => {
                    block_id = id as u64;
                    offset = 0;
                }
                Target::External(addr) => {
                    let addr: u64 = self.cpu.read_dynamic(addr).zxt();
                    self.cpu.write_pc(addr);

                    match self.code.map.get(&self.get_block_key(addr)) {
                        Some(group) => {
                            self.cpu.block_id = group.blocks.0 as u64;
                            self.cpu.block_offset = 0;

                            if self.enable_jit {
                                // We are now at the start of a new block, break out of the
                                // interpreter and try and re-enter the JIT.
                                break;
                            }
                            else {
                                block_id = group.blocks.0 as u64;
                                offset = 0;
                            }
                        }
                        None => {
                            self.cpu.block_id = block_id;
                            self.cpu.exception.code = ExceptionCode::CodeNotTranslated as u32;
                            self.cpu.exception.value = addr;
                            break;
                        }
                    }
                }
                Target::Invalid(e, addr) => {
                    tracing::debug!(
                        "End of block has invalid target\n{}\n{e:?} @ {addr:#x}, PC: {:#x}",
                        debug::debug_addr(self, block.start).unwrap(),
                        self.cpu.read_pc()
                    );

                    // Synchronize the RIP (this is necessary if an invalid instruction occurs in
                    // the middle of a block).
                    self.cpu.write_pc(addr);

                    // Since the invalid instruction does not have a marker, we need to check if we
                    // ran out of fuel and raise the appropriate exception first. The next step will
                    // raise the actual exception related to the DecodeError.
                    let code = match self.cpu.fuel.remaining == 0 {
                        true => ExceptionCode::InstructionLimit,
                        false => ExceptionCode::from(e),
                    };
                    self.cpu.exception = Exception::new(code, addr);
                    break;
                }
            }

            if self.code.blocks.get(block_id as usize).is_some_and(|b| b.pcode.instructions.is_empty())
                && !self.ensure_block_pcode(block_id as usize)
            {
                return self.corrupted_block_map(block_id);
            }
            block = match self.code.blocks.get(block_id as usize) {
                Some(block) => block,
                None => return self.corrupted_block_map(block_id),
            };
        }

        if TRACE_EXEC {
            print_interpreter_exit(self);
        }
    }

    #[inline]
    fn can_enter_jit(&self) -> bool {
        // Avoid entering the JIT if: the jit is disabled, we are in the middle of a block, or we
        // are at the start of an internal block.
        self.cpu.block_offset == 0
            && self.code.blocks.get(self.cpu.block_id as usize).is_some_and(|x| x.entry.is_some())
            && self.enable_jit
    }

    fn run_block_jit(&mut self) {
        if !self.can_enter_jit() {
            self.cpu.exception = Exception::SWITCH_TO_INTERPRETER;
            return;
        }

        self.cpu.exception.clear();

        self.cpu.update_jit_context();

        self.apply_async_tiers();

        let mut next_addr = self.cpu.read_pc();
        if TRACE_EXEC {
            print_jit_enter(self, next_addr);
        }
        let record_hot = diag_hotspots::recording();
        // Hoist the constant isa_mode register offset check out of the per-block dispatch loop.
        let isa_mode_offset: Option<isize> = self.cpu.arch.reg_isa_mode.and_then(|var| {
            (var.size == 1 && icicle_cpu::Regs::check_bounds(var, 1))
                .then(|| icicle_cpu::Regs::var_offset(var))
        });
        let mut local_hits = 0u64;
        while self.cpu.exception.code == ExceptionCode::None as u32 {
            let isa_mode = match isa_mode_offset {
                // Safety: `isa_mode_offset` was validated once via `Regs::check_bounds(var, 1)`.
                Some(off) => u64::from(unsafe { self.cpu.regs.read_at::<1>(off)[0] }),
                None => 0,
            };
            let key = BlockKey { vaddr: next_addr, isa_mode };
            if record_hot {
                diag_hotspots::record(key);
            }
            let (jit_func, block_base) =
                match self.jit.lookup_fast(key) {
                    Some((func, base, promote)) => {
                        local_hits += 1;
                        if promote != 0 {
                            self.promote_hot_block(key, promote);
                        }
                        (func, base)
                    }
                    None => self.get_or_compile_jit_block(key),
                };

            // Safety: the JIT must generate code that is safe to execute.
            unsafe {
                next_addr = jit_func(self.cpu.as_mut(), next_addr, block_base);
            }
        }
        self.jit.jit_hit += local_hits;

        if self.cpu.block_offset != 0 {
            self.jit_exit_before_end_of_block();
        }

        if TRACE_EXEC {
            print_jit_exit(self, next_addr);
        }
    }

    fn apply_async_tiers(&mut self) {
        if !self.injectors.is_empty() || !self.code.breakpoints.is_empty() || self.shared_lifts_disabled {
            return;
        }
        let Some((_, lifts)) = self.shared_text.clone() else {
            return;
        };
        let next_tier = if superblock_enabled() { 1 } else { 2 };
        lifts.drain_tier1_updates(&mut self.tier1_cursor, |key, cached, func| {
            if let Some(group) = self.code.map.get(&key)
                && let Some(local_entry) = self.shared_groups.get(&group.blocks.0)
                && Rc::ptr_eq(&local_entry.cached, cached)
                && let Ok(base) = u32::try_from(group.blocks.0)
            {
                self.jit.upgrade_shared_entry(key, func, base, next_tier);
            }
        });
        let superblocks: Vec<_> = lifts
            .take_superblocks(self.vm_id)
            .into_iter()
            .filter(|sb| sb.code_gen == self.code_generation)
            .collect();
        if !superblocks.is_empty() {
            let mut codes = Vec::with_capacity(superblocks.len());
            let mut metas = Vec::with_capacity(superblocks.len());
            for sb in superblocks {
                codes.push(sb.code);
                metas.push((sb.entries, sb.block_ids));
            }
            let funcs = self.jit.link_prepared_batch(codes);
            for ((entries, block_ids), maybe_func) in metas.into_iter().zip(funcs) {
                if let Some(func) = maybe_func {
                    self.jit.install_superblock(&entries, &block_ids, func);
                }
            }
        }
    }

    #[cold]
    fn promote_hot_block(&mut self, key: BlockKey, target_tier: u8) {
        if !self.injectors.is_empty() || !self.code.breakpoints.is_empty() || self.shared_lifts_disabled {
            return;
        }
        if target_tier == 1 && tier1_enabled() {
            let Some((_, lifts)) = self.shared_text.as_ref() else {
                return;
            };
            let Some(group) = self.code.map.get(&key) else {
                return;
            };
            let Some(entry) = self.shared_groups.get(&group.blocks.0) else {
                return;
            };
            let Some(&ctx) = self.cpu.arch.isa_mode_context.get(key.isa_mode as usize) else {
                return;
            };
            if entry.cached.is_tier1() {
                if let Some(func) = entry.cached.native(
                    &self.cpu,
                    &self.code.blocks[group.range()],
                    group.blocks.0,
                    false,
                    true,
                    entry.pcode_deferred,
                )
                    && let Ok(base) = u32::try_from(group.blocks.0)
                {
                    let next_tier = if superblock_enabled() { 1 } else { 2 };
                    self.jit.upgrade_shared_entry(key, func, base, next_tier);
                }
            } else {
                lifts.enqueue_tier1(key, ctx, &entry.cached);
            }
        } else if target_tier == 2 && superblock_enabled() {
            self.enqueue_superblock_for(key);
        }
    }

    #[cold]
    fn enqueue_superblock_for(&mut self, root_key: BlockKey) {
        const MAX_SUPERBLOCK_GROUPS: usize = 12;
        const MAX_SUPERBLOCK_BLOCKS: usize = 40;
        const MAX_VM_SUPERBLOCKS: usize = 2048;

        if self.superblock_count >= MAX_VM_SUPERBLOCKS || self.superblock_queued.contains(&root_key) {
            return;
        }
        let Some((_, lifts)) = self.shared_text.clone() else {
            return;
        };
        if lifts.native_override(root_key).is_some() {
            return;
        }
        let Some(&root_group) = self.code.map.get(&root_key) else {
            return;
        };
        let Some(root_block) = self.code.blocks.get(root_group.blocks.0) else {
            return;
        };
        let root_ctx = root_block.context;
        let page = root_key.vaddr >> 12;

        let mut visited: HashSet<BlockKey> = HashSet::new();
        let mut queue: std::collections::VecDeque<BlockKey> = std::collections::VecDeque::new();
        let mut ordered_groups: Vec<(BlockKey, lifter::BlockGroup)> = Vec::new();
        let mut total_blocks = 0usize;
        let mut has_cycle = false;

        visited.insert(root_key);
        queue.push_back(root_key);

        while let Some(cur_key) = queue.pop_front() {
            if ordered_groups.len() >= MAX_SUPERBLOCK_GROUPS {
                break;
            }
            if lifts.native_override(cur_key).is_some() {
                continue;
            }
            let Some(&group) = self.code.map.get(&cur_key) else {
                continue;
            };
            let group_len = group.blocks.1.saturating_sub(group.blocks.0);
            if group_len == 0 || total_blocks + group_len > MAX_SUPERBLOCK_BLOCKS {
                continue;
            }
            let Some(first_block) = self.code.blocks.get(group.blocks.0) else {
                continue;
            };
            if first_block.entry != Some(cur_key) || first_block.context != root_ctx {
                continue;
            }
            if self.code.blocks[group.range()].iter().any(|b| b.breakpoints > 0) {
                continue;
            }
            ordered_groups.push((cur_key, group));
            total_blocks += group_len;

            for block in &self.code.blocks[group.range()] {
                let mut push_ext = |t: &lifter::Target| {
                    if let &Target::External(pcode::Value::Const(vaddr, _)) = t {
                        if (vaddr >> 12) == page {
                            let next_key = BlockKey { vaddr, isa_mode: root_key.isa_mode };
                            if visited.insert(next_key) {
                                queue.push_back(next_key);
                            } else {
                                has_cycle = true;
                            }
                        }
                    }
                };
                match &block.exit {
                    lifter::BlockExit::Jump { target } => push_ext(target),
                    lifter::BlockExit::Branch { target, fallthrough, .. } => {
                        push_ext(target);
                        push_ext(fallthrough);
                    }
                    _ => {}
                }
            }
        }

        let allow_acyclic = std::env::var_os("ALUMINA_SB_ACYCLIC").is_some();
        if ordered_groups.len() < 2 || (!has_cycle && !allow_acyclic) {
            return;
        }

        let mut entries = Vec::with_capacity(ordered_groups.len());
        let mut block_ids = Vec::with_capacity(total_blocks);
        let mut blocks = Vec::with_capacity(total_blocks);
        for (entry_key, group) in &ordered_groups {
            entries.push(*entry_key);
            for id in group.range() {
                if !self.ensure_block_pcode(id) {
                    return;
                }
                block_ids.push(id);
                blocks.push((id, self.code.blocks[id].clone()));
            }
        }

        if lifts.enqueue_superblock(
            self.vm_id,
            self.code_generation,
            entries.clone(),
            block_ids,
            blocks,
        ) {
            self.superblock_count += 1;
            for entry in entries {
                self.superblock_queued.insert(entry);
            }
        }
    }

    #[cold]
    pub fn ensure_block_pcode(&mut self, block_id: usize) -> bool {
        if self.code.blocks.get(block_id).is_none() {
            return false;
        }
        if let Some((&first, entry)) = self.shared_groups.range_mut(..=block_id).next_back() {
            if block_id < first + entry.cached.block_count() && entry.pcode_deferred {
                if !entry.cached.materialize_into(&mut self.code, first) {
                    return false;
                }
                entry.pcode_deferred = false;
            }
        }
        true
    }

    #[cold]
    fn ensure_pcode_overlapping_addr(&mut self, addr: u64) {
        let ids: Vec<usize> = self
            .code
            .blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.start <= addr && addr < b.end && b.pcode.instructions.is_empty())
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            self.ensure_block_pcode(id);
        }
    }

    #[cold]
    fn jit_exit_before_end_of_block(&mut self) {
        // Since we exited before we reached the end of a block, we need to check how many
        // instructions we executed in the block to adjust the consumed fuel.
        if !self.ensure_block_pcode(self.cpu.block_id as usize) {
            return self.corrupted_block_map(self.cpu.block_id);
        }
        let block = match self.code.blocks.get(self.cpu.block_id as usize) {
            Some(block) if (self.cpu.block_offset as usize) <= block.pcode.instructions.len() => block,
            _ => return self.corrupted_block_map(self.cpu.block_id),
        };
        let executed_instructions =
            count_instructions(&block.pcode.instructions[..self.cpu.block_offset as usize]);
        self.cpu.fuel.remaining -= executed_instructions as i64;
    }

    /// Return the currently active block and offset. If no block is active, retrieve the next block
    /// based on the current program counter.
    pub fn get_current_block(&self) -> Option<(u64, u64)> {
        match self.cpu.block_id != u64::MAX {
            true => Some((self.cpu.block_id, self.cpu.block_offset)),
            false => Some((self.get_block_from_pc()?, 0)),
        }
    }

    /// Finds an existing block in the code cache that starts at the current program counter.
    /// Returns the block ID if found.
    pub fn get_block_from_pc(&self) -> Option<u64> {
        let key = self.get_block_key(self.cpu.read_pc());
        self.code.map.get(&key).map(|group| group.blocks.0 as u64)
    }

    fn invalidate_changed_code(&mut self) {
        let changes=std::mem::take(&mut self.cpu.mem.changed_code_ranges);
        let overlaps=|g: &lifter::BlockGroup| changes.iter().any(|&(start,end)|g.start<end && start<g.end);
        self.code.map.retain(|_,group| {
            if !overlaps(group) {return true;}
            self.invalid_blocks.extend(group.range());
            self.shared_groups.remove(&group.blocks.0);
            for block in &self.code.blocks[group.range()] {
                for (addr,_) in block.instructions() {
                    if let Some(entry)=self.code.blocks[group.blocks.0].entry {
                        self.code.disasm.remove(&entry.with_vaddr(addr));
                    }
                }
            }
            false
        });
        // A compiled group may chain to another group on the same page. Clear
        // local native entries and keep ids unique for suspended CPU snapshots.
        self.jit.clear();
        self.code_generation = self.code_generation.wrapping_add(1);
        self.superblock_queued.clear();
        self.superblock_count = 0;
    }

    pub fn reset(&mut self) {
        self.cpu.reset();
        self.cpu.mem.clear();
        self.code.flush_code();
        self.invalid_blocks.clear();
        self.block_visits.clear();
        // Entries can still point to shared code when interpretation is temporarily enabled.
        self.jit.clear();
        self.shared_groups.clear();
        self.prev_isa_mode = u8::MAX;
        self.code_generation = self.code_generation.wrapping_add(1);
        self.superblock_queued.clear();
        self.superblock_count = 0;
    }

    pub fn get_block_info(&self, addr: u64) -> Option<cpu::lifter::BlockInfoRef<'_>> {
        let key = self.get_block_key(addr);
        self.code.get_info(key)
    }

    pub fn lift(&mut self, addr: u64) -> Result<lifter::BlockGroup, DecodeError> {
        let context = self.update_context(addr);
        let key = self.get_block_key(addr);
        // (end of the shared range containing `addr`, cache, decoder context)
        let shared = self
            .shared_text
            .as_ref()
            .filter(|_| !self.shared_lifts_disabled)
            .and_then(|(ranges, cache)| {
                ranges.iter().find(|range| range.contains(&addr)).map(|range| (range.end, cache))
            })
            .zip(context);
        let lazy_pcode =
            self.enable_jit && self.injectors.is_empty() && self.code.breakpoints.is_empty();
        let old_blocks_len = self.code.blocks.len();
        let prof = boot_profile::enabled();
        let t_restore = prof.then(std::time::Instant::now);
        let restored = shared.and_then(|((_, cache), ctx)| {
            cache.restore(&mut self.cpu, &mut self.code, addr, ctx, lazy_pcode)
        });
        if let Some(t) = t_restore {
            boot_profile::RESTORE_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        let from_shared_cache = restored.is_some();
        let (group, shared_group) = match restored {
            Some((group, cached, pcode_deferred)) => {
                self.shared_lift_reuses += 1;
                (group, Some((cached, pcode_deferred)))
            }
            None => {
                let t_lift = Some(std::time::Instant::now());
                let mut ctx = lifter::Context::new(&mut *self.cpu, &mut self.code, key);
                let group = self.lifter.lift_block(&mut ctx)?;
                let saved = shared.and_then(|((region_end, cache), context)| {
                    cache
                        .save(&mut self.cpu, &self.code, key, context, group, region_end)
                        .map(|c| (c, false))
                });
                if let Some(t) = t_lift {
                    let ns = t.elapsed().as_nanos() as u64;
                    boot_profile::STALL_NS.fetch_add(ns, std::sync::atomic::Ordering::Relaxed);
                    if prof { boot_profile::LIFT_NS.fetch_add(ns, std::sync::atomic::Ordering::Relaxed); }
                }
                (group, saved)
            }
        };
        // Injectors may rewrite the group below, after which it no longer is the cached one.
        if let Some((cached, pcode_deferred)) = shared_group.filter(|_| self.injectors.is_empty()) {
            self.shared_groups.insert(
                group.blocks.0,
                SharedGroupEntry {
                    cached,
                    pcode_deferred,
                },
            );
        }

        // Add breakpoints to the lifted code.
        if !self.code.breakpoints.is_empty() {
            for block in &mut self.code.blocks[group.range()] {
                let breakpoints_in_block = block
                    .instructions()
                    .filter(|(addr, _)| self.code.breakpoints.contains(&addr))
                    .count();
                block.breakpoints = breakpoints_in_block as u32;
            }
        }

        for injector in &mut self.injectors {
            injector.inject(&mut self.cpu, &group, &mut self.code);
        }

        // Cached shared groups were already validated when lifted/archived, and freshly appended
        // block ids have never been compiled into this VM's JIT.
        if !(from_shared_cache && self.injectors.is_empty() && group.blocks.0 == old_blocks_len) {
            self.code.modified.extend(group.range());
        }

        // Validate that all modified code is valid, and invalidate any jitted code that is now
        // modified.
        if !self.code.modified.is_empty() {
            for id in self.code.modified.drain() {
                let block = &mut self.code.blocks[id];
                for inst in &block.pcode.instructions {
                    if !self.cpu.validate(inst) {
                        panic!(
                            "block {:#x} contains invalid instruction {} ({:?})",
                            block.start,
                            inst.display(&self.cpu.arch.sleigh),
                            inst,
                        );
                    }
                }
                self.jit.invalidate(id);
            }
        }

        self.code.map.insert(key, group);

        tracing::trace!(
            "lifted {key} => {}",
            group.to_string(&self.code.blocks, &self.cpu.arch.sleigh, false).unwrap()
        );

        Ok(group)
    }

    fn update_context(&mut self, addr: u64) -> Option<u64> {
        // A cached ARM callee may return to a new Thumb address without lifting
        // any ARM instructions. The mode of the last lifted block is then stale.
        // Only carry the IT state across sequential execution in the same mode.
        if matches!(self.cpu.arch.triple.architecture, target_lexicon::Architecture::Arm(_)) {
            let mode = self.cpu.isa_mode();
            let Some(&base) = self.cpu.arch.isa_mode_context.get(usize::from(mode)) else {
                self.invalid_isa_mode();
                return None;
            };
            let context = self.code.blocks.get(self.cpu.block_id as usize)
                .filter(|b| b.end == addr && (b.context & (1 << 63)) == (base & (1 << 63)))
                .map_or(base, |b| b.context);
            self.lifter.set_context(context);
            self.prev_isa_mode = mode;
            return Some(context);
        }
        // Use the context from the last block.
        if let Some(block) = self.code.blocks.get(self.cpu.block_id as usize) {
            self.lifter.set_context(block.context);
        }

        // Check for ISA mode changes.
        let isa_mode = self.cpu.isa_mode();
        if self.prev_isa_mode != isa_mode {
            tracing::debug!(
                "icount={} ISA mode change {} -> {isa_mode}",
                self.cpu.icount,
                self.prev_isa_mode
            );
            self.prev_isa_mode = isa_mode;
            match self.cpu.arch.isa_mode_context.get(isa_mode as usize) {
                Some(ctx) => self.lifter.set_context(*ctx),
                None => self.invalid_isa_mode(),
            }
        }
        None
    }

    #[inline(never)]
    #[cold]
    fn invalid_isa_mode(&mut self) {
        tracing::error!("Unknown or unsupported ISA mode: {}", self.prev_isa_mode);
        self.cpu.exception = Exception::internal_error(InternalError::UnsupportedIsaMode);
    }

    #[inline(never)]
    #[cold]
    fn get_or_compile_jit_block(&mut self, key: BlockKey) -> (icicle_jit::JitFunction, u64) {
        // Fast path: reload an already-compiled block from the consolidated JIT entry map in a
        // single HashMap lookup without re-probing `code.map`, breakpoints, or `native_override`.
        if self.code.breakpoints.is_empty()
            && let Some(compiled) = self.jit.reload_fast_lookup(key)
        {
            if self.prev_isa_mode != key.isa_mode as u8 {
                self.prev_isa_mode = key.isa_mode as u8;
                if let Some(ctx) = self.cpu.arch.isa_mode_context.get(key.isa_mode as usize) {
                    self.lifter.set_context(*ctx);
                }
            }
            self.jit.jit_miss += 1;
            return (compiled.entry, u64::from(compiled.base));
        }

        // Runtime stubs never report a block id, so they take no block-id base.
        let stub = |func: icicle_jit::JitFunction| (func, 0_u64);

        // Try to find the block corresponding to the target address.
        let group = match self.code.map.get(&key) {
            Some(group) => *group,
            None => return stub(icicle_jit::runtime::address_not_translated),
        };

        if self.prev_isa_mode != key.isa_mode as u8 {
            self.prev_isa_mode = key.isa_mode as u8;
            if let Some(ctx) = self.cpu.arch.isa_mode_context.get(key.isa_mode as usize) {
                self.lifter.set_context(*ctx);
            }
        }

        self.cpu.block_id = group.blocks.0 as u64;
        self.jit.jit_miss += 1;

        // Check if there is a breakpoint set on any of the blocks in the group.
        if !self.code.breakpoints.is_empty() {
            for block in &self.code.blocks[group.range()] {
                if block.breakpoints > 0 {
                    return stub(icicle_jit::runtime::switch_to_interpreter);
                }
            }
        }

        if let Some((_, lifts)) = &self.shared_text
            && let Some(func) = lifts.native_override(key)
            && let Ok(base) = u32::try_from(group.blocks.0)
        {
            unsafe { self.jit.install_shared(key, func, base, group.range()) };
            return (func, u64::from(base));
        }

        // See if we already have compiled the block, but it was inactive (e.g. breakpoints active).
        if let Some(compiled) = self.jit.reload_fast_lookup(key) {
            return (compiled.entry, u64::from(compiled.base));
        }

        // Another VM may already have compiled this exact group; there is nothing to warm up.
        if let Some(found) = self.shared_native(key, group, false) {
            return found;
        }

        let id = group.blocks.0;
        if self.jit_warmup != 0 {
            if self.block_visits.len() <= id { self.block_visits.resize(id+1,0); }
            let hits=&mut self.block_visits[id];
            if *hits < self.jit_warmup {
                *hits += 1;
                // Enqueue early so hot blocks spend less time in the interpreter;
                // retry periodically in case the bounded pool queue was full.
                if *hits == 3 || *hits % 16 == 0 {
                    self.enqueue_shared_async(key, group);
                }
                return stub(icicle_jit::runtime::switch_to_interpreter);
            }
        }
        // The block needs to be compiled
        self.compiled_blocks += 1;
        tracing::trace!("compile_block: key={key:x?} ({} new)", self.compiled_blocks);

        let prof = boot_profile::enabled();
        // Compile shared text once for every VM that maps it.
        if let Some((_, lifts)) = &self.shared_text {
            lifts.collect_async_compiled();
        }
        let prev_sync = self.shared_text.as_ref().map_or(0, |(_, l)| l.stats().3);
        let t_jit = Some(std::time::Instant::now());
        if let Some(found) = self.shared_native(key, group, true) {
            if let Some(t) = t_jit {
                let now_sync = self.shared_text.as_ref().map_or(0, |(_, l)| l.stats().3);
                if now_sync > prev_sync {
                    boot_profile::STALL_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
                }
            }
            if let Some(t) = t_jit.filter(|_| prof) {
                let elapsed = t.elapsed().as_nanos() as u64;
                let now_sync = self.shared_text.as_ref().map_or(0, |(_, l)| l.stats().3);
                if now_sync > prev_sync {
                    boot_profile::JIT_COMPILE_NS.fetch_add(elapsed, std::sync::atomic::Ordering::Relaxed);
                } else {
                    boot_profile::JIT_LINK_NS.fetch_add(elapsed, std::sync::atomic::Ordering::Relaxed);
                }
            }
            return found;
        }

        if !group.range().all(|id| self.ensure_block_pcode(id)) {
            return stub(icicle_jit::runtime::jit_compilation_error);
        }
        let blocks = group.range().collect::<Vec<_>>();
        let target = icicle_jit::CompilationTarget::new(&self.code.blocks, &blocks);
        if let Err(e) = self.jit.compile(&target) {
            tracing::error!("JIT compilation failed: {:?}", e);
            return stub(icicle_jit::runtime::jit_compilation_error);
        }
        if let Some(t) = t_jit {
            boot_profile::STALL_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(t) = t_jit.filter(|_| prof) {
            boot_profile::JIT_COMPILE_NS.fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        }

        let fn_ptr = self.jit.entry_points[&key];
        self.jit.add_fast_lookup(key, fn_ptr);

        (fn_ptr, 0)
    }

    /// Installs native code shared with other VMs for `group`, if the group came from the shared
    /// lift cache and is still identical to the cached blocks. With `compile` unset, only code
    /// that some VM has already compiled is used.
    ///
    /// Returns the function and the block-id base it must be called with.
    fn shared_native(
        &mut self,
        key: BlockKey,
        group: lifter::BlockGroup,
        compile: bool,
    ) -> Option<(icicle_jit::JitFunction, u64)> {
        let first = group.blocks.0;
        let base = u32::try_from(first).ok()?;
        let (cached, pcode_deferred) = {
            let entry = self.shared_groups.get(&first)?;
            (entry.cached.clone(), entry.pcode_deferred)
        };
        let blocks = self.code.blocks.get(group.range())?;
        let func = cached.native(
            &self.cpu,
            blocks,
            first,
            compile,
            self.injectors.is_empty(),
            pcode_deferred,
        )?;
        if !compile {
            self.shared_jit_reuses += 1;
        }
        let tier = if cached.is_tier1() {
            if superblock_enabled() { 1 } else { 2 }
        } else if tier1_enabled() {
            0
        } else if superblock_enabled() {
            1
        } else {
            2
        };
        // `shared_groups` retains the code owner until the local JIT entries are cleared.
        unsafe { self.jit.install_shared_tiered(key, func, base, group.range(), tier) };
        // Only release local `pcode.instructions` once an executable native entry is installed,
        // the shared group holds complete recoverable P-code, no injectors/breakpoints exist, and
        // `cached.native(..., pcode_deferred=false)` already verified exact instruction-by-instruction
        // equivalence via `cached.matches()`.
        if !pcode_deferred
            && self.enable_jit
            && self.injectors.is_empty()
            && self.code.breakpoints.is_empty()
            && cached.can_defer_pcode()
        {
            let mut cap_bytes = 0u64;
            for b in &mut self.code.blocks[group.range()] {
                cap_bytes = cap_bytes.saturating_add(
                    (b.pcode.instructions.capacity() * std::mem::size_of::<pcode::Instruction>())
                        as u64,
                );
                b.pcode.instructions = Vec::new();
            }
            if let Some(entry) = self.shared_groups.get_mut(&first) {
                entry.pcode_deferred = true;
            }
            cached.record_local_pcode_release(cap_bytes);
        }
        Some((func, u64::from(base)))
    }

    fn enqueue_shared_async(&self, key: BlockKey, group: lifter::BlockGroup) {
        let Some((_, lifts)) = &self.shared_text else {
            return;
        };
        let Some(entry) = self.shared_groups.get(&group.blocks.0) else {
            return;
        };
        let Some(&ctx) = self.cpu.arch.isa_mode_context.get(key.isa_mode as usize) else {
            return;
        };
        lifts.enqueue_async(key, ctx, &entry.cached);
    }

    pub fn should_recompile(&self) -> bool {
        self.compiled_blocks > 10 && self.last_recompile.elapsed().as_secs() > 60
    }

    /// Attempt to recompile all code in the code-cache, potentially improving performance by
    /// increasing cache locality, and allowing for block-chaining.
    #[inline(never)]
    #[cold]
    pub fn recompile(&mut self) {
        let start = std::time::Instant::now();

        if self.jit.should_purge() {
            // Safety: The only way functions from the JIT can be executed is through the Vm struct
            // which we have a unique reference to.
            unsafe { self.jit.reset() }
            self.recompile_offset = 0;
        }

        let mut visited: HashSet<usize> = HashSet::new();

        // Attempt to group blocks that share direct jumps.
        //
        // @fixme: currently the group is done based on the order the blocks were first hit, this is
        // not optimal.
        let mut stack: Vec<usize> = vec![];
        let mut compilation_group = vec![];

        let block_size = icicle_cpu::mem::physical::PAGE_SIZE as u64;

        for i in self.recompile_offset..self.code.blocks.len() {
            let entry = match self.code.blocks[i].entry {
                Some(entry) => entry,
                // Internal blocks are only accessible from another block that has a valid entry
                // address. We can skip them here, since they will be compiled with the entry block.
                None => continue,
            };

            stack.push(i);
            while let Some(id) = stack.pop() {
                // Avoid compiling blocks that are compiled as part of other block groups.
                if !visited.insert(id) || id < self.recompile_offset {
                    continue;
                }
                // Don't chain breakpointed blocks into superblocks.
                if self.code.blocks[id].breakpoints > 0 {
                    continue;
                }
                compilation_group.push(id);
                let exit = self.code.blocks[id].exit;

                let mut add_target = |target: &lifter::Target| match target {
                    Target::Internal(id) => stack.push(*id),
                    &Target::External(pcode::Value::Const(vaddr, _)) => {
                        if !entry.is_same_mem_block(vaddr, block_size) {
                            // Currently we only allow direct chaining within a single block since
                            // we can't lookup the physical address of inactive address spaces. So
                            // if this jump leads to a new physical block, drop it from the current
                            // compilation group.
                            return;
                        }
                        let key = BlockKey { vaddr, ..entry };
                        if let Some(group) = self.code.map.get(&key) {
                            stack.push(group.blocks.0);
                        }
                    }
                    _ => {}
                };

                match exit {
                    lifter::BlockExit::Jump { target } => add_target(&target),
                    lifter::BlockExit::Branch { target, fallthrough, .. } => {
                        add_target(&target);
                        add_target(&fallthrough);
                    }
                    lifter::BlockExit::Call { .. } | lifter::BlockExit::Return { .. } => {}
                }
            }

            if !compilation_group.is_empty() {
                tracing::trace!("[{entry}] compiled: {compilation_group:?}");
                if !compilation_group.iter().all(|&id| self.ensure_block_pcode(id)) {
                    tracing::error!("JIT recompilation skipped: failed to materialize deferred pcode");
                    compilation_group.clear();
                    continue;
                }
                let target =
                    icicle_jit::CompilationTarget::new(&self.code.blocks, &compilation_group);
                if let Err(e) = self.jit.compile(&target) {
                    tracing::error!("JIT compilation failed: {:?}", e);
                }
                compilation_group.clear();
            }
        }

        // Need to clear the fast lookup path, because `jit.compile` eagerly inserts into the fast
        // lookup table, which is is only valid if everything had the same context (which may not
        // be the case).
        self.jit.clear_fast_lookup();

        tracing::info!(
            "Recompiled {} blocks in {:?} ({} entrypoints now dead)",
            self.code.blocks.len() - self.recompile_offset,
            start.elapsed(),
            self.jit.dead,
        );

        self.compiled_blocks = 0;
        self.recompile_offset = self.code.blocks.len();
        self.last_recompile = std::time::Instant::now();
    }

    pub fn has_breakpoint(&self, pc: u64) -> bool {
        self.code.breakpoints.contains(&pc)
    }

    /// Returns whether the CPU is stopped part way through an instruction (e.g., resuming after a
    /// fault).
    ///
    /// Fuel is consumed at the `InstructionMarker` at the start of each instruction, so a
    /// partially executed instruction has already been included in `icount`.
    pub fn is_mid_instruction(&self) -> bool {
        let Some(block) = self.code.blocks.get(self.cpu.block_id as usize)
        else {
            return false;
        };
        let offset = self.cpu.block_offset as usize;

        if offset == 0 || block.pcode.address_of(offset).is_none() {
            // The offset is _before_ the first instruction in the block (this should only occur as
            // a result of pcode injection). In this case we should not consider the current state
            // to be mid instruction since the executed pcode is not related to any instruction.
            return false;
        }

        // Otherwise check if we are stopped at an instruction marker.
        block
            .pcode
            .instructions
            .get(offset)
            .is_some_and(|inst| !matches!(inst.op, pcode::Op::InstructionMarker))
    }
}

#[inline(never)]
fn print_interpreter_enter(vm: &mut Vm, block_id: u64, offset: u64) {
    let block = &vm.code.blocks[block_id as usize];
    let addr = block.pcode.address_of(offset as usize).unwrap_or(0);
    eprintln!(
        "interpreter_enter: next_addr={addr:#x}, block.id={block_id}, block.offset={offset}, icount={}, fuel={}, can_enter_jit={}\n{}",
        vm.cpu.icount(),
        vm.cpu.fuel.remaining,
        vm.can_enter_jit(),
        block.pcode.display(&vm.cpu.arch.sleigh)
    );
}

fn print_interpreter_exit(vm: &mut Vm) {
    eprintln!(
        "interpreter_exit: (code={:?}, value={:x}), block={}, offset={}, fuel={}, icount={}",
        ExceptionCode::from_u32(vm.cpu.exception.code),
        vm.cpu.exception.value,
        vm.cpu.block_id,
        vm.cpu.block_offset,
        vm.cpu.fuel.remaining,
        vm.cpu.icount(),
    );
}

#[inline(never)]
fn print_jit_enter(vm: &mut Vm, next_addr: u64) {
    eprintln!(
        "jit_enter: next_addr={next_addr:#x}, fuel={}, icount={}",
        vm.cpu.fuel.remaining,
        vm.cpu.icount()
    );
}

#[inline(never)]
fn print_jit_exit(vm: &mut Vm, next_addr: u64) {
    eprintln!(
        "jit_exit: (code={:?}, value={:x}), block={}, offset={}, next_addr={next_addr:#x}, fuel.start={}, fuel.remaining={}, icount={}",
        ExceptionCode::from_u32(vm.cpu.exception.code),
        vm.cpu.exception.value,
        vm.cpu.block_id,
        vm.cpu.block_offset,
        vm.cpu.fuel.start,
        vm.cpu.fuel.remaining,
        vm.cpu.icount,
    );
}

// Helper functions
impl Vm {
    /// Execute until `steps` instruction boundaries have been reached.
    ///
    /// Note: if previously execution stopped midway through an instruction then the first step will
    /// 'complete' the current instruction.
    pub fn step(&mut self, mut steps: u64) -> VmExit {
        let old_limit = self.icount_limit;

        if self.is_mid_instruction() {
            steps = steps.saturating_sub(1);
        }
        self.icount_limit = self.cpu.icount.saturating_add(steps);
        let exit = self.run();

        self.icount_limit = old_limit;
        exit
    }

    /// Step backward `count` instructions by first restoring a nearby snapshot then continuing
    /// execution until reaching correct address
    pub fn step_back(&mut self, count: u64) -> Option<VmExit> {
        match self.cpu.icount().checked_sub(count) {
            Some(target) => self.goto_icount(target),
            None => None,
        }
    }

    /// Go to a specific icount, stepping either backwards or forwards as required.
    pub fn goto_icount(&mut self, target: u64) -> Option<VmExit> {
        let old_limit = self.icount_limit;
        // Avoid any breakpoints by disabling them here.
        let old_breakpoints = std::mem::take(&mut self.code.breakpoints);

        // Check if we need to restore a snapshot
        if self.cpu.icount() > target {
            // Find and restore a snapshot that was created before or at the target offset
            match self.snapshots.range(..=target).next_back() {
                Some((_, snapshot)) => self.restore(&snapshot.clone()),
                None => return None,
            }
            tracing::debug!("Restored snapshot icount={} and stepping forward", self.cpu.icount());
        }

        let steps = target - self.cpu.icount();

        // If the snapshot was far away, create a new snapshot closer to improve performance if we
        // need to step back again.
        if steps > 500 {
            self.icount_limit = target - 100;
            tracing::debug!("Creating nearby snapshot at icount={}", self.icount_limit);
            match self.run() {
                VmExit::InstructionLimit => {}
                other => {
                    tracing::warn!("Hit unexpected exit when stepping backwards: {other:?}");
                    self.code.breakpoints = old_breakpoints;
                    return Some(other);
                }
            }
            self.save_snapshot();
        }

        // Execute forward until we reach the target address
        self.icount_limit = target;
        let exit = self.run();

        self.icount_limit = old_limit;
        self.code.breakpoints = old_breakpoints;

        Some(exit)
    }

    pub fn run_until(&mut self, addr: u64) -> VmExit {
        let added_bp = self.add_breakpoint(addr);
        let exit = self.run();
        if added_bp {
            self.remove_breakpoint(addr);
        }
        exit
    }

    pub fn breakpoints(&self) -> Vec<u64> {
        self.code.breakpoints.iter().copied().collect()
    }

    /// Adds a breakpoint at `addr`.
    ///
    /// Returns a boolean representing whether a new breakpoint was added.
    pub fn add_breakpoint(&mut self, addr: u64) -> bool {
        if !self.code.breakpoints.insert(addr) {
            // There is already a breakpoint at the target address.
            return false;
        }

        self.ensure_pcode_overlapping_addr(addr);
        for (id, block) in self.code.blocks_with_instruction(addr) {
            block.breakpoints += 1;
            // Invalidate the entire compilation group so that superblocks containing this block are
            // removed from entry_points (not just the fast lookup).
            self.jit.invalidate(id);
        }

        true
    }

    /// Removes the breakpoint at `addr`.
    ///
    /// Returns a boolean representing whether a breakpoint was remove.
    pub fn remove_breakpoint(&mut self, addr: u64) -> bool {
        if !self.code.breakpoints.remove(&addr) {
            // The breakpoint we are trying to remove does not exist.
            return false;
        }

        self.ensure_pcode_overlapping_addr(addr);
        for (_, block) in self.code.blocks_with_instruction(addr) {
            block.breakpoints -= 1;
        }

        true
    }

    pub fn toggle_breakpoint(&mut self, addr: u64) -> bool {
        if self.add_breakpoint(addr) {
            return true;
        }
        self.remove_breakpoint(addr);
        false
    }

    pub fn get_callstack(&self) -> Vec<u64> {
        let pc = self.cpu.read_pc();
        self.cpu.shadow_stack.as_slice().iter().map(|entry| entry.addr).chain(Some(pc)).collect()
    }

    /// Like `get_callstack` returns callstack based on heuristics or debug info if shadow stack is
    /// not available.
    pub fn get_debug_callstack(&mut self) -> Vec<u64> {
        if self.cpu.shadow_stack_state != icicle_cpu::cpu::ShadowStackState::Disabled {
            return self.get_callstack();
        }

        // Use experimental backtrace collector using debug info or frame pointer.
        // @fixme: we should prefer frame pointer base backtrace if available.
        debug::callstack_from_debug_info(self)
            .or_else(|| debug::callstack_from_frame_pointer(self))
            .unwrap_or_else(|| vec![self.cpu.read_pc()])
    }

    pub fn save_snapshot(&mut self) {
        let snapshot = Rc::new(self.snapshot());
        self.snapshots.insert(self.cpu.icount(), snapshot);
    }

    pub fn snapshot(&mut self) -> Snapshot {
        Snapshot {
            cpu: self.cpu.snapshot(),
            mem: self.cpu.mem.snapshot(),
            env: self.env.snapshot(),
        }
    }

    pub fn restore(&mut self, snapshot: &Snapshot) {
        self.cpu.restore(&snapshot.cpu);
        self.cpu.mem.restore(snapshot.mem.clone());
        if self.enable_jit {
            self.jit.clear_fast_lookup();
        }
        self.env.restore(&snapshot.env);
        self.update_context(0);

        tracing::trace!(
            "VM state restored: pc = {:#x}, block.id={}, block.offset={}",
            self.cpu.read_pc(),
            self.cpu.block_id,
            self.cpu.block_offset
        );
    }

    /// Get the disassembly for a particular virtual address (assuming the current address mapping
    /// is valid).
    pub fn get_disasm(&mut self, vaddr: u64) -> Option<&str> {
        let key = self.cpu.get_block_key(vaddr);
        Some(self.code.disasm.get(&key)?.as_str())
    }
}

pub struct Snapshot {
    pub cpu: Box<CpuSnapshot>,
    pub mem: mem::Snapshot,
    pub env: Box<dyn std::any::Any>,
}

pub use icicle_jit::{JIT as NativeCompiler, JitFunction, NativeImage};
