use super::*;
mod archive;
pub use archive::LiftArchive;
use cpu::lifter::{Block, BlockExit, BlockGroup};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    path::Path,
    rc::Weak,
    sync::{Arc, Mutex, mpsc},
    thread,
};

/// Upper bound on the number of cached groups. A cold boot touches well over 30 000 distinct
/// groups of shared text, after which every further group used to be lifted again per process.
const MAX_GROUPS: usize = 1_500_000;

/// Per-batch limits for linking non-NAT2 async-compiled blocks on the main thread.
/// Keeps each `finalize_definitions()` pause short while still amortizing syscall overhead.
const MAX_ASYNC_LINK_BATCH: usize = 64;
const MAX_ASYNC_LINK_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AsyncLinkStats {
    pub batches: usize,
    pub linked: usize,
    pub consumed: usize,
    pub failed: usize,
    pub pending: usize,
    pub total_ns: u64,
    pub max_batch_ns: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PcodeMemoryStats {
    pub deferred_restores: u64,
    pub deferred_non_nat2_restores: u64,
    pub deferred_non_nat2_bytes: u64,
    pub released_groups: u64,
    pub released_cap_bytes: u64,
    pub rematerializations: u64,
}

/// Lifted block groups (and native code compiled from them) for text that several VMs map at
/// the same address.
///
/// Only share between VMs created from the same architecture and lifter configuration.
#[derive(Default, Clone)]
pub struct SharedLifts(Rc<Inner>);

#[derive(Default)]
struct Inner {
    groups: RefCell<HashMap<(u64, u64), Versions>>,
    resident: Cell<usize>,
    code: Rc<SharedCode>,
    archive: RefCell<Option<LiftArchive>>,
    fallback_archives: RefCell<Vec<(LiftArchive, Option<u16>)>>,
    recording: RefCell<Option<std::io::BufWriter<std::fs::File>>>,
    dirty_lifts: Cell<usize>,
    restore_hits: Cell<u64>,
    restore_misses: Cell<u64>,
    fallback_lookups: Cell<u64>,
    fallback_hits: Cell<u64>,
    native_overrides: RefCell<HashMap<BlockKey, icicle_jit::JitFunction>>,
    async_pool: RefCell<Option<AsyncCompilePool>>,
    pending_tier1: RefCell<Vec<(BlockKey, Rc<CachedGroup>, icicle_jit::PreparedCode)>>,
    last_tier1_link: Cell<Option<std::time::Instant>>,
    tier1_updates: RefCell<Vec<(BlockKey, Rc<CachedGroup>, icicle_jit::JitFunction)>>,
    superblock_results: RefCell<HashMap<u64, Vec<SuperblockCompiled>>>,
    tier1_compiled: Cell<usize>,
    superblocks_compiled: Cell<usize>,
}

pub(crate) struct SuperblockCompiled {
    pub code_gen: u64,
    pub entries: Vec<BlockKey>,
    pub block_ids: Vec<usize>,
    pub code: icicle_jit::PreparedCode,
}

enum CompileJob {
    SharedGroup {
        key: BlockKey,
        ctx: u64,
        source: Vec<u8>,
        blocks: Vec<Block>,
        is_tier1: bool,
    },
    Superblock {
        vm_id: u64,
        code_gen: u64,
        entries: Vec<BlockKey>,
        block_ids: Vec<usize>,
        blocks: Vec<(usize, Block)>,
    },
}

enum CompileResult {
    SharedGroup {
        key: BlockKey,
        ctx: u64,
        source: Vec<u8>,
        code: icicle_jit::PreparedCode,
        is_tier1: bool,
    },
    Superblock {
        vm_id: u64,
        code_gen: u64,
        entries: Vec<BlockKey>,
        block_ids: Vec<usize>,
        code: icicle_jit::PreparedCode,
    },
}

struct AsyncCompilePool {
    tx: Option<mpsc::SyncSender<CompileJob>>,
    rx: mpsc::Receiver<CompileResult>,
    workers: Vec<thread::JoinHandle<()>>,
}

static JIT_WORKER_LIMIT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl AsyncCompilePool {
    fn start(template: Arc<VmTemplate>, config: cpu::Config) -> Self {
        let default_n = thread::available_parallelism()
            .map_or(2, usize::from)
            .saturating_sub(2)
            .clamp(2, 12);
        let configured = JIT_WORKER_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
        let n = std::env::var("ALUMINA_JIT_WORKERS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|v| v.clamp(1, 12))
            .unwrap_or_else(|| {
                if configured > 0 {
                    configured.clamp(1, 12)
                } else {
                    default_n
                }
            });
        let flush_before_mem = std::env::var_os("ALUMINA_KEEP_FLUSH_BEFORE_MEM").is_some();
        let (tx, job_rx) = mpsc::sync_channel::<CompileJob>(8192);
        let (res_tx, rx) = mpsc::channel::<CompileResult>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let config = Arc::new(config);
        let mut workers = Vec::with_capacity(n);
        for i in 0..n {
            let template = template.clone();
            let config = config.clone();
            let job_rx = job_rx.clone();
            let res_tx = res_tx.clone();
            let handle = thread::Builder::new()
                .name(format!("JIT worker {i}"))
                .spawn(move || {
                    let Ok(vm) = template.instantiate(&config) else {
                        return;
                    };
                    let mut jit = icicle_jit::JIT::new_with_translator_options(
                        &vm.cpu,
                        "speed",
                        "backtracking",
                        true,
                        false,
                        flush_before_mem,
                    );
                    drop(vm);
                    loop {
                        let job = {
                            let Ok(guard) = job_rx.lock() else {
                                break;
                            };
                            guard.recv()
                        };
                        let Ok(job) = job else {
                            break;
                        };
                        let result = match job {
                            CompileJob::SharedGroup { key, ctx, source, blocks, is_tier1 } => {
                                jit.prepare_code(&blocks).ok().map(|code| CompileResult::SharedGroup {
                                    key,
                                    ctx,
                                    source,
                                    code,
                                    is_tier1,
                                })
                            }
                            CompileJob::Superblock { vm_id, code_gen, entries, block_ids, blocks } => {
                                jit.prepare_superblock(&blocks).ok().map(|code| CompileResult::Superblock {
                                    vm_id,
                                    code_gen,
                                    entries,
                                    block_ids,
                                    code,
                                })
                            }
                        };
                        if let Some(res) = result && res_tx.send(res).is_err() {
                            break;
                        }
                    }
                    unsafe { jit.free() };
                });
            if let Ok(worker) = handle {
                workers.push(worker);
            }
        }
        Self {
            tx: Some(tx),
            rx,
            workers,
        }
    }
}

impl Drop for AsyncCompilePool {
    fn drop(&mut self) {
        self.tx.take();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

struct Versions {
    first: Rc<CachedGroup>,
    others: Vec<Rc<CachedGroup>>,
}
impl Versions {
    fn new(first: Rc<CachedGroup>) -> Self { Self {first, others: Vec::new()} }
    fn iter(&self) -> impl Iterator<Item = &Rc<CachedGroup>> {
        std::iter::once(&self.first).chain(&self.others)
    }
    fn matching(&self, cpu: &mut Cpu, addr: u64, table: &BlockTable) -> Option<Rc<CachedGroup>> {
        let mut buf = [0; 512];
        let mut filled = 0;
        self.iter().find(|candidate| {
            let len = candidate.source.len();
            if len > filled {
                if cpu.mem.read_bytes(addr + filled as u64, &mut buf[filled..len], mem::perm::NONE).is_err() {
                    return false;
                }
                filled = len;
            }
            buf[..len] == candidate.source[..] && cpu.mem.ensure_executable(addr, len as u64) &&
                candidate.disassembly.iter().all(|(key, text)| table.disasm.get(key).is_none_or(|existing| existing == text))
        }).cloned()
    }
}
/// Owns the machine code compiled from cached groups. Every [CachedGroup] keeps it alive, and a
/// VM keeps the group alive for as long as it can call the group's code.
#[derive(Default)]
struct SharedCode {
    jit: RefCell<Option<icicle_jit::JIT>>,
    native_image: RefCell<Option<Arc<icicle_jit::NativeImage>>>,
    fallback_images: RefCell<Vec<Arc<icicle_jit::NativeImage>>>,
    persist: Cell<bool>,
    dirty_native: Cell<usize>,
    image_hits: Cell<usize>,
    fallback_native_hits: Cell<usize>,
    async_hits: Cell<usize>,
    sync_compiles: Cell<usize>,
    pending_async: RefCell<VecDeque<(Weak<CachedGroup>, icicle_jit::PreparedCode)>>,
    pending_async_bytes: Cell<usize>,
    async_batch_links: Cell<usize>,
    async_batch_linked: Cell<usize>,
    async_batch_consumed: Cell<usize>,
    async_batch_failed: Cell<usize>,
    async_batch_link_ns: Cell<u64>,
    async_batch_max_ns: Cell<u64>,
    pcode_deferred_restores: Cell<u64>,
    pcode_deferred_non_nat2_restores: Cell<u64>,
    pcode_deferred_non_nat2_bytes: Cell<u64>,
    pcode_released_groups: Cell<u64>,
    pcode_released_cap_bytes: Cell<u64>,
    pcode_rematerializations: Cell<u64>,
}

impl SharedCode {
    fn queue_pending_async(&self, group: &Rc<CachedGroup>, code: icicle_jit::PreparedCode) {
        let len = code.bytes().len();
        group.async_link_queued.set(true);
        self.pending_async
            .borrow_mut()
            .push_back((Rc::downgrade(group), code));
        self.pending_async_bytes
            .set(self.pending_async_bytes.get().saturating_add(len));
    }

    fn should_flush_pending_async(&self) -> bool {
        self.pending_async.borrow().len() >= MAX_ASYNC_LINK_BATCH
            || self.pending_async_bytes.get() >= MAX_ASYNC_LINK_BYTES
    }

    fn pending_dirty_native(&self) -> usize {
        if !self.persist.get() {
            return 0;
        }
        self.pending_async
            .borrow()
            .iter()
            .filter(|(w, _)| w.upgrade().is_some_and(|g| !g.native_persisted.get()))
            .count()
    }

    fn move_pending_async_to_prepared(&self, max_blocks: usize) {
        let persist = self.persist.get();
        let mut queue = self.pending_async.borrow_mut();
        let mut moved = 0usize;
        while moved < max_blocks {
            let Some((weak_g, code)) = queue.pop_front() else {
                break;
            };
            self.pending_async_bytes
                .set(self.pending_async_bytes.get().saturating_sub(code.bytes().len()));
            let Some(g) = weak_g.upgrade() else {
                continue;
            };
            g.async_link_queued.set(false);
            if g.native.get().is_none()
                && g.native_slot.is_none()
                && !g.compile_failed.get()
                && g.prepared.borrow().is_none()
            {
                g.prepared.replace(Some(code));
                if persist {
                    g.mark_dirty_native();
                }
                moved += 1;
            }
        }
        if queue.is_empty() {
            self.pending_async_bytes.set(0);
        }
    }

    fn take_async_batch_from<T>(
        queue: &mut VecDeque<(Weak<CachedGroup>, T)>,
        pending_bytes: &Cell<usize>,
        len_of: impl Fn(&T) -> usize,
        target: Option<*const CachedGroup>,
        max_blocks: usize,
        max_bytes: usize,
    ) -> Vec<(Rc<CachedGroup>, T)> {
        let max_blocks = max_blocks.max(1);
        let mut batch: Vec<(Rc<CachedGroup>, T)> = Vec::with_capacity(max_blocks.min(queue.len()));
        let mut batch_bytes = 0usize;

        // Take on-demand target first so its bytes are reserved before pulling queue-front blocks
        // (and an oversized target links alone with guaranteed forward progress).
        if let Some(tptr) = target
            && let Some(pos) = queue.iter().position(|(w, _)| std::ptr::eq(w.as_ptr(), tptr))
            && let Some((weak_g, code)) = queue.remove(pos)
        {
            let code_len = len_of(&code);
            pending_bytes.set(pending_bytes.get().saturating_sub(code_len));
            if let Some(g) = weak_g.upgrade() {
                if g.native.get().is_none()
                    && g.native_slot.is_none()
                    && !g.compile_failed.get()
                {
                    batch_bytes = code_len;
                    batch.push((g, code));
                } else {
                    g.async_link_queued.set(false);
                }
            }
        }

        while batch.len() < max_blocks {
            let Some((front_w, front_code)) = queue.front() else {
                break;
            };
            let Some(g) = front_w.upgrade() else {
                if let Some((_, code)) = queue.pop_front() {
                    pending_bytes.set(pending_bytes.get().saturating_sub(len_of(&code)));
                }
                continue;
            };
            if g.native.get().is_some() || g.native_slot.is_some() || g.compile_failed.get() {
                g.async_link_queued.set(false);
                if let Some((_, code)) = queue.pop_front() {
                    pending_bytes.set(pending_bytes.get().saturating_sub(len_of(&code)));
                }
                continue;
            }
            let code_len = len_of(front_code);
            if !batch.is_empty() && batch_bytes.saturating_add(code_len) > max_bytes {
                break;
            }
            let Some((_, code)) = queue.pop_front() else {
                break;
            };
            pending_bytes.set(pending_bytes.get().saturating_sub(code_len));
            batch_bytes = batch_bytes.saturating_add(code_len);
            batch.push((g, code));
        }

        if queue.is_empty() {
            pending_bytes.set(0);
        }
        batch
    }

    fn link_pending_async_with_jit(
        &self,
        jit: &mut icicle_jit::JIT,
        target: Option<*const CachedGroup>,
        max_blocks: usize,
        max_bytes: usize,
    ) -> bool {
        let batch = {
            let mut queue = self.pending_async.borrow_mut();
            Self::take_async_batch_from(
                &mut queue,
                &self.pending_async_bytes,
                |c| c.bytes().len(),
                target,
                max_blocks,
                max_bytes,
            )
        };
        if batch.is_empty() {
            return false;
        }
        let persist = self.persist.get();
        let mut codes = Vec::with_capacity(batch.len());
        let mut groups = Vec::with_capacity(batch.len());
        for (g, code) in batch {
            let saved_code = persist.then(|| code.clone());
            codes.push(code);
            groups.push((g, saved_code));
        }
        let t0 = boot_profile::enabled().then(std::time::Instant::now);
        let funcs = jit.link_prepared_batch(codes);
        self.async_batch_links.set(self.async_batch_links.get() + 1);
        if let Some(t) = t0 {
            let ns = t.elapsed().as_nanos() as u64;
            self.async_batch_link_ns
                .set(self.async_batch_link_ns.get().saturating_add(ns));
            if ns > self.async_batch_max_ns.get() {
                self.async_batch_max_ns.set(ns);
            }
        }
        self.apply_async_batch_results(groups, funcs, persist);
        true
    }

    fn apply_async_batch_results(
        &self,
        groups: Vec<(Rc<CachedGroup>, Option<icicle_jit::PreparedCode>)>,
        funcs: Vec<Option<icicle_jit::JitFunction>>,
        persist: bool,
    ) {
        let mut func_iter = funcs.into_iter();
        for (g, saved_code) in groups {
            g.async_link_queued.set(false);
            let maybe_func = func_iter.next().flatten();
            if let Some(func) = maybe_func {
                if g.native.get().is_none() && g.native_slot.is_none() && !g.compile_failed.get() {
                    g.native.set(Some(func));
                    g.tier1.set(true);
                    g.async_linked_unconsumed.set(true);
                    self.async_batch_linked
                        .set(self.async_batch_linked.get() + 1);
                    if persist && let Some(code) = saved_code {
                        *g.saved_native.borrow_mut() = Some(code);
                        g.mark_dirty_native();
                    }
                }
            } else {
                // Partial or whole-batch link failure: do NOT mark `compile_failed`; leave
                // `native` and `prepared` empty so `CachedGroup::native(compile=true)` falls
                // back cleanly to synchronous compilation.
                self.async_batch_failed
                    .set(self.async_batch_failed.get() + 1);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum NativeSlot {
    Primary(u32),
    Fallback { image: u16, slot: u32 },
}

impl Drop for SharedCode {
    fn drop(&mut self) {
        if let Some(jit) = self.jit.get_mut().take() {
            // Safety: the code is only reachable through a `CachedGroup`, all of which are gone.
            unsafe { jit.free() }
        }
    }
}

pub(crate) struct CachedGroup {
    native_slot: Option<NativeSlot>,
    source: Vec<u8>,
    /// The blocks of the group, with internal jump targets relative to the first block.
    /// When `lazy_record` is `Some`, `pcode.instructions` is empty until materialized on demand.
    blocks: Vec<Block>,
    lazy_record: Option<(Arc<[u8]>, usize, usize)>,
    materialized: RefCell<Option<Vec<Block>>>,
    disassembly: Vec<(BlockKey, String)>,
    code: Rc<SharedCode>,
    native: Cell<Option<icicle_jit::JitFunction>>,
    prepared: RefCell<Option<icicle_jit::PreparedCode>>,
    saved_native: RefCell<Option<icicle_jit::PreparedCode>>,
    async_queued: Cell<bool>,
    async_link_queued: Cell<bool>,
    async_linked_unconsumed: Cell<bool>,
    native_persisted: Cell<bool>,
    compile_failed: Cell<bool>,
    tier1: Cell<bool>,
    tier1_queued: Cell<bool>,
}

fn map_internal_targets(exit: &mut BlockExit, f: impl Fn(usize) -> usize) {
    let apply = |t: &mut Target| {
        if let Target::Internal(id) = t {
            *id = f(*id);
        }
    };
    match exit {
        BlockExit::Jump { target } => apply(target),
        BlockExit::Branch { target, fallthrough, .. } => {
            apply(target);
            apply(fallthrough);
        }
        _ => {}
    }
}

/// Whether `vm` (using block ids starting at `first`) is the same exit as the cached `shared`.
fn same_exit(vm: &BlockExit, shared: &BlockExit, first: usize) -> bool {
    let same = |a: &Target, b: &Target| match (a, b) {
        (Target::Internal(a), Target::Internal(b)) => b.checked_add(first) == Some(*a),
        (a, b) => a == b,
    };
    match (vm, shared) {
        (BlockExit::Jump { target: a }, BlockExit::Jump { target: b }) => same(a, b),
        (
            BlockExit::Branch { cond: c1, target: t1, fallthrough: f1 },
            BlockExit::Branch { cond: c2, target: t2, fallthrough: f2 },
        ) => c1 == c2 && same(t1, t2) && same(f1, f2),
        (
            BlockExit::Call { target: t1, fallthrough: f1 },
            BlockExit::Call { target: t2, fallthrough: f2 },
        ) => t1 == t2 && f1 == f2,
        (BlockExit::Return { target: a }, BlockExit::Return { target: b }) => a == b,
        _ => false,
    }
}

impl CachedGroup {
    /// Whether this cached group has a complete, recoverable shared P-code source
    /// (`lazy_record` archive bytes or non-empty `self.blocks`).
    pub(super) fn has_recoverable_pcode(&self) -> bool {
        self.lazy_record.is_some()
            || (!self.blocks.is_empty()
                && self.blocks.iter().all(|b| !b.pcode.instructions.is_empty()))
    }

    /// Whether this cached group already has an executable native entry (either from a
    /// precompiled NAT2 slot or an already-linked shared JIT function) AND a complete,
    /// recoverable shared P-code source.
    pub(super) fn can_defer_pcode(&self) -> bool {
        (self.native_slot.is_some() || self.native.get().is_some()) && self.has_recoverable_pcode()
    }

    pub(super) fn record_local_pcode_release(&self, cap_bytes: u64) {
        self.code
            .pcode_released_groups
            .set(self.code.pcode_released_groups.get() + 1);
        self.code
            .pcode_released_cap_bytes
            .set(self.code.pcode_released_cap_bytes.get().saturating_add(cap_bytes));
    }

    /// Materialize full P-code instructions into `table.blocks[first..first + len]` if
    /// this group was restored lazily without P-code instructions.
    ///
    /// Returns `true` iff materialization succeeded (note: legitimately empty blocks such as
    /// pure-jump `B.W` or empty internal join blocks may still have empty `pcode.instructions`
    /// even when the full source is valid).
    pub(super) fn materialize_into(&self, table: &mut BlockTable, first: usize) -> bool {
        let len = self.blocks.len();
        let Some(dst_blocks) = table.blocks.get_mut(first..first + len) else {
            return false;
        };
        let mut materialized_any = false;
        if let Some((ref raw, start, end)) = self.lazy_record {
            let mut cache = self.materialized.borrow_mut();
            let full = cache.get_or_insert_with(|| {
                archive::decode_full_blocks(&raw[start..end]).unwrap_or_default()
            });
            if full.len() != len {
                return false;
            }
            for (dst, src) in dst_blocks.iter_mut().zip(full.iter()) {
                if dst.pcode.instructions.is_empty() && !src.pcode.instructions.is_empty() {
                    dst.pcode = src.pcode.clone();
                    materialized_any = true;
                }
            }
        } else {
            if !self.has_recoverable_pcode() {
                return false;
            }
            for (dst, src) in dst_blocks.iter_mut().zip(self.blocks.iter()) {
                if dst.pcode.instructions.is_empty() && !src.pcode.instructions.is_empty() {
                    dst.pcode = src.pcode.clone();
                    materialized_any = true;
                }
            }
        }
        if materialized_any {
            self.code
                .pcode_rematerializations
                .set(self.code.pcode_rematerializations.get() + 1);
        }
        true
    }

    pub(super) fn materialize_full_blocks(&self) -> Vec<Block> {
        if let Some((ref raw, start, end)) = self.lazy_record {
            let mut cache = self.materialized.borrow_mut();
            let full = cache.get_or_insert_with(|| {
                archive::decode_full_blocks(&raw[start..end]).unwrap_or_default()
            });
            if full.len() == self.blocks.len() {
                return full.clone();
            }
        }
        self.blocks.clone()
    }

    pub(super) fn is_tier1(&self) -> bool {
        self.tier1.get()
    }

    pub(super) fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Whether `blocks`, a group in a VM whose first block has id `first`, would be translated to
    /// the same code as this group. This covers everything the JIT reads from a block, so native
    /// code is never reused for a group that was patched after it was lifted.
    ///
    /// For `lazy_record` groups whose metadata `self.blocks` have empty `pcode.instructions`, this
    /// decodes and compares against the full archived P-code instruction-by-instruction rather
    /// than skipping comparison.
    pub(super) fn matches(&self, blocks: &[Block], first: usize) -> bool {
        if blocks.len() != self.blocks.len() {
            return false;
        }
        let need_lazy = self.lazy_record.is_some()
            && self.blocks.iter().any(|b| b.pcode.instructions.is_empty());
        let mat_guard = if need_lazy {
            let (raw, start, end) = self.lazy_record.as_ref().unwrap();
            let mut cache = self.materialized.borrow_mut();
            cache.get_or_insert_with(|| {
                archive::decode_full_blocks(&raw[*start..*end]).unwrap_or_default()
            });
            drop(cache);
            Some(self.materialized.borrow())
        } else {
            None
        };
        let shared_blocks: &[Block] = if let Some(ref guard) = mat_guard {
            let Some(full) = guard.as_deref().filter(|b| b.len() == self.blocks.len()) else {
                return false;
            };
            full
        } else {
            &self.blocks
        };
        blocks.iter().zip(shared_blocks).all(|(vm, shared)| {
            vm.breakpoints == 0
                && vm.entry == shared.entry
                && vm.start == shared.start
                && vm.end == shared.end
                && vm.num_instructions == shared.num_instructions
                && vm.pcode.instructions == shared.pcode.instructions
                && same_exit(&vm.exit, &shared.exit, first)
        })
    }

    /// Fast structural check for deferred groups (`pcode_deferred == true`).
    ///
    /// Empty local `vm.pcode.instructions` is accepted ONLY when `pcode_deferred` is explicitly
    /// tracked by the VM (set solely on unmodified deferred restore or post-equivalence release)
    /// AND `self.can_defer_pcode()` holds. When `pcode_deferred == false`, stripped `lazy_record`
    /// metadata or empty local IR is strictly rejected (no `0 == 0` bypass).
    fn matches_fast(&self, blocks: &[Block], first: usize, pcode_deferred: bool) -> bool {
        if !pcode_deferred && self.lazy_record.is_some() {
            return false;
        }
        blocks.len() == self.blocks.len()
            && blocks.iter().zip(&self.blocks).all(|(vm, shared)| {
                vm.breakpoints == 0
                    && vm.entry == shared.entry
                    && vm.start == shared.start
                    && vm.end == shared.end
                    && vm.num_instructions == shared.num_instructions
                    && if pcode_deferred {
                        vm.pcode.instructions.is_empty() && self.can_defer_pcode()
                    } else {
                        !vm.pcode.instructions.is_empty()
                            && !shared.pcode.instructions.is_empty()
                            && vm.pcode.instructions.len() == shared.pcode.instructions.len()
                    }
                    && same_exit(&vm.exit, &shared.exit, first)
            })
    }

    fn mark_dirty_native(&self) {
        if !self.native_persisted.replace(true) {
            self.code.dirty_native.set(self.code.dirty_native.get() + 1);
        }
    }

    pub(super) fn native(
        &self,
        cpu: &Cpu,
        blocks: &[Block],
        first: usize,
        compile: bool,
        fast_match: bool,
        pcode_deferred: bool,
    ) -> Option<icicle_jit::JitFunction> {
        let ready = self.native.get();
        if ready.is_none()
            && ((!compile
                && self.native_slot.is_none()
                && self.prepared.borrow().is_none()
                && !self.async_link_queued.get())
                || self.compile_failed.get())
        {
            return None;
        }
        // Use O(1) `matches_fast` only when the VM explicitly tracks unmodified deferred P-code.
        // Whenever local P-code is present (`!pcode_deferred`), verify full instruction-by-instruction
        // equivalence via `matches()` before installing shared native so same-length local edits can
        // never be masked by stale native or overwritten by post-install release.
        let matched = if fast_match && pcode_deferred {
            self.matches_fast(blocks, first, true)
        } else {
            self.matches(blocks, first)
        };
        if !matched {
            return None;
        }
        if let Some(func) = ready {
            if self.async_linked_unconsumed.replace(false) {
                self.code.async_hits.set(self.code.async_hits.get() + 1);
                self.code
                    .async_batch_consumed
                    .set(self.code.async_batch_consumed.get() + 1);
            }
            return Some(func);
        }
        let mut jit = self.code.jit.borrow_mut();
        let jit = jit.get_or_insert_with(|| {
            let mut j = icicle_jit::JIT::new(cpu);
            if let Some(img) = self.code.native_image.borrow().as_ref() {
                j.set_native_image(img.clone());
            }
            for img in self.code.fallback_images.borrow().iter() {
                j.add_fallback_native_image(img.clone());
            }
            j
        });
        if let Some(slot) = self.native_slot {
            let entry = match slot {
                NativeSlot::Primary(slot) => jit.image_entry(slot).map(|f| (f, false)),
                NativeSlot::Fallback { image, slot } => {
                    jit.fallback_image_entry(usize::from(image), slot).map(|f| (f, true))
                }
            };
            if let Some((f, from_fallback)) = entry {
                self.native.set(Some(f));
                // Precompiled NAT2 entries (primary & fallback) are already compiled with the
                // optimizing backend (`speed` + `backtracking`) and reside in contiguous mmap
                // storage; mark them Tier-1 so `shared_native()` installs them directly without
                // triggering redundant runtime bincode materialization + Tier-1 recompilation.
                self.tier1.set(true);
                self.tier1_queued.set(true);
                self.code.image_hits.set(self.code.image_hits.get() + 1);
                if from_fallback {
                    self.code
                        .fallback_native_hits
                        .set(self.code.fallback_native_hits.get() + 1);
                }
                return Some(f);
            }
        }
        if self.async_link_queued.get() {
            self.code.link_pending_async_with_jit(
                jit,
                Some(self as *const CachedGroup),
                MAX_ASYNC_LINK_BATCH,
                MAX_ASYNC_LINK_BYTES,
            );
            self.async_link_queued.set(false);
            if let Some(func) = self.native.get() {
                if self.async_linked_unconsumed.replace(false) {
                    self.code.async_hits.set(self.code.async_hits.get() + 1);
                    self.code
                        .async_batch_consumed
                        .set(self.code.async_batch_consumed.get() + 1);
                }
                return Some(func);
            }
        }
        let persist = self.code.persist.get();
        let prepared = self.prepared.take();
        let compiled = if let Some(code) = prepared {
            self.code.async_hits.set(self.code.async_hits.get() + 1);
            if persist {
                *self.saved_native.borrow_mut() = Some(code.clone());
                self.mark_dirty_native();
            }
            self.tier1.set(true);
            jit.link_prepared(code)
        } else if !compile {
            return None;
        } else if persist {
            self.code.sync_compiles.set(self.code.sync_compiles.get() + 1);
            let mat_guard = self.lazy_record.as_ref().map(|(raw, start, end)| {
                let mut cache = self.materialized.borrow_mut();
                cache.get_or_insert_with(|| {
                    archive::decode_full_blocks(&raw[*start..*end]).unwrap_or_default()
                });
                drop(cache);
                self.materialized.borrow()
            });
            let compile_blocks = mat_guard
                .as_ref()
                .and_then(|g| g.as_deref())
                .filter(|b| b.len() == self.blocks.len())
                .unwrap_or(&self.blocks);
            match jit.prepare_code(compile_blocks) {
                Ok(code) => {
                    *self.saved_native.borrow_mut() = Some(code.clone());
                    self.mark_dirty_native();
                    jit.link_prepared(code)
                }
                Err(e) => Err(e),
            }
        } else {
            self.code.sync_compiles.set(self.code.sync_compiles.get() + 1);
            let mat_guard = self.lazy_record.as_ref().map(|(raw, start, end)| {
                let mut cache = self.materialized.borrow_mut();
                cache.get_or_insert_with(|| {
                    archive::decode_full_blocks(&raw[*start..*end]).unwrap_or_default()
                });
                drop(cache);
                self.materialized.borrow()
            });
            let compile_blocks = mat_guard
                .as_ref()
                .and_then(|g| g.as_deref())
                .filter(|b| b.len() == self.blocks.len())
                .unwrap_or(&self.blocks);
            jit.compile_shared(compile_blocks)
        };
        match compiled {
            Ok(func) => {
                self.native.set(Some(func));
                Some(func)
            }
            Err(e) => {
                tracing::error!("shared JIT compilation failed: {e:?}");
                self.compile_failed.set(true);
                None
            }
        }
    }
}

pub struct PreparedLift {
    key: (u64, u64), source: Vec<u8>, blocks: Vec<Block>, disassembly: Vec<(BlockKey, String)>,
    native: Option<icicle_jit::PreparedCode>,
}
/// Compact, Send-able precompiled cache record produced by offline static lifting.
pub struct CompiledCacheEntry {
    pub addr: u64,
    pub ctx: u64,
    pub source: Vec<u8>,
    pub(super) record_bytes: Vec<u8>,
    pub(super) native: Option<icicle_jit::PreparedCode>,
}
impl CompiledCacheEntry {
    pub fn has_native(&self) -> bool {
        self.native.is_some()
    }
}
impl PreparedLift {
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }
    pub fn into_compiled_entry(self) -> Option<CompiledCacheEntry> {
        archive::encode_prepared(self)
    }
}
impl SharedLifts {
    /// Set the adaptive Tier-1 background JIT worker limit (1..=12; 0 = default).
    /// An explicit `ALUMINA_JIT_WORKERS` environment variable still takes precedence.
    pub fn set_jit_worker_limit(limit: usize) {
        JIT_WORKER_LIMIT.store(limit, std::sync::atomic::Ordering::Relaxed);
    }

    /// Called only with a scratch VM configured identically to the consumer.
    pub fn prepare_owned(&self, vm: &mut Vm, addr: u64, mode: u8, hot: bool) -> Option<PreparedLift> {
        let key = (addr, *vm.cpu.arch.isa_mode_context.get(mode as usize)?);
        vm.cpu.block_id = u64::MAX;
        vm.cpu.set_isa_mode(mode);
        vm.lift(addr).ok()?;
        vm.shared_groups.clear();
        vm.code.flush_code();
        let versions = self.0.groups.borrow_mut().remove(&key)?;
        self.0.resident.set(self.0.resident.get() - 1 - versions.others.len());
        let group = Rc::try_unwrap(versions.first).ok()?;
        let native = if hot { vm.jit.prepare_code(&group.blocks).ok() } else { None };
        Some(PreparedLift { key, blocks: group.blocks, source: group.source, disassembly: group.disassembly, native })
    }
    pub fn accept(&self, item: PreparedLift) {
        use std::collections::hash_map::Entry;
        let mut groups = self.0.groups.borrow_mut();
        if self.0.resident.get() >= MAX_GROUPS { return; }
        match groups.entry(item.key) {
            Entry::Occupied(slot) => {
                if let Some(g) = slot.get().iter().find(|g| g.source == item.source && g.matches(&item.blocks, 0))
                    && item.native.is_some() && g.native.get().is_none() {
                    g.prepared.replace(item.native);
                }
            }
            Entry::Vacant(slot) => {
                slot.insert(Versions::new(Rc::new(CachedGroup { native_slot:None, source:item.source, blocks:item.blocks, lazy_record:None, materialized:RefCell::new(None), disassembly:item.disassembly, code:self.0.code.clone(), native:Cell::new(None), prepared:RefCell::new(item.native), saved_native:Default::default(), async_queued:Cell::new(false), async_link_queued:Cell::new(false), async_linked_unconsumed:Cell::new(false), native_persisted:Cell::new(false), compile_failed:Cell::new(false), tier1:Cell::new(false), tier1_queued:Cell::new(false) })));
                self.0.resident.set(self.0.resident.get()+1);
            }
        }
    }
    pub fn has_archive(&self) -> bool { self.0.archive.borrow().is_some() }
    pub fn use_archive(&self, archive: LiftArchive) { *self.0.archive.borrow_mut() = Some(archive); }
    pub fn use_native_image(&self, image: Arc<icicle_jit::NativeImage>) {
        *self.0.code.native_image.borrow_mut() = Some(image.clone());
        if let Some(jit) = self.0.code.jit.borrow_mut().as_mut() {
            jit.set_native_image(image);
        }
    }
    pub fn add_fallback_cache(
        &self,
        archive: LiftArchive,
        image: Option<Arc<icicle_jit::NativeImage>>,
    ) {
        let image_idx = image.and_then(|img| {
            let mut images = self.0.code.fallback_images.borrow_mut();
            let idx = u16::try_from(images.len()).ok()?;
            images.push(img.clone());
            if let Some(jit) = self.0.code.jit.borrow_mut().as_mut() {
                let jit_idx = jit.add_fallback_native_image(img);
                debug_assert_eq!(jit_idx, usize::from(idx));
            }
            Some(idx)
        });
        self.0
            .fallback_archives
            .borrow_mut()
            .push((archive, image_idx));
    }
    pub fn fallback_stats(&self) -> (usize, u64, u64, usize) {
        (
            self.0.fallback_archives.borrow().len(),
            self.0.fallback_hits.get(),
            self.0.fallback_lookups.get(),
            self.0.code.fallback_native_hits.get(),
        )
    }
    pub fn has_native_image(&self) -> bool {
        self.0.code.native_image.borrow().is_some()
    }
    pub fn enable_persistence(&self, enable: bool) {
        self.0.code.persist.set(enable);
    }
    pub fn dirty_counts(&self) -> (usize, usize) {
        (
            self.0.dirty_lifts.get(),
            self.0.code.dirty_native.get() + self.0.code.pending_dirty_native(),
        )
    }
    pub fn async_link_stats(&self) -> AsyncLinkStats {
        AsyncLinkStats {
            batches: self.0.code.async_batch_links.get(),
            linked: self.0.code.async_batch_linked.get(),
            consumed: self.0.code.async_batch_consumed.get(),
            failed: self.0.code.async_batch_failed.get(),
            pending: self.0.code.pending_async.borrow().len(),
            total_ns: self.0.code.async_batch_link_ns.get(),
            max_batch_ns: self.0.code.async_batch_max_ns.get(),
        }
    }
    pub fn pcode_memory_stats(&self) -> PcodeMemoryStats {
        PcodeMemoryStats {
            deferred_restores: self.0.code.pcode_deferred_restores.get(),
            deferred_non_nat2_restores: self.0.code.pcode_deferred_non_nat2_restores.get(),
            deferred_non_nat2_bytes: self.0.code.pcode_deferred_non_nat2_bytes.get(),
            released_groups: self.0.code.pcode_released_groups.get(),
            released_cap_bytes: self.0.code.pcode_released_cap_bytes.get(),
            rematerializations: self.0.code.pcode_rematerializations.get(),
        }
    }
    pub fn stats(&self) -> (usize, usize, usize, usize) {
        (
            self.0.resident.get(),
            self.0.code.image_hits.get(),
            self.0.code.async_hits.get(),
            self.0.code.sync_compiles.get(),
        )
    }
    pub fn cache_hit_stats(&self) -> (u64, u64, usize, usize, usize) {
        (
            self.0.restore_hits.get(),
            self.0.restore_misses.get(),
            self.0.code.image_hits.get(),
            self.0.code.async_hits.get(),
            self.0.code.sync_compiles.get(),
        )
    }
    pub fn export_cache(
        &self,
        ir_path: &Path,
        native_path: &Path,
        identity: [u8; 32],
    ) -> anyhow::Result<(usize, usize)> {
        self.collect_async_compiled_limit(usize::MAX, true);
        let archive = self.0.archive.borrow();
        let old_image = self.0.code.native_image.borrow();
        let fallback_images = self.0.code.fallback_images.borrow();
        let groups = self.0.groups.borrow();
        archive::export_merged(
            archive.as_ref(),
            old_image.as_deref(),
            &fallback_images,
            &groups,
            ir_path,
            native_path,
            identity,
        )
    }
    pub fn export_precompiled(
        existing_archive: Option<&LiftArchive>,
        existing_image: Option<&icicle_jit::NativeImage>,
        entries: Vec<CompiledCacheEntry>,
        ir_path: &Path,
        native_path: &Path,
        identity: [u8; 32],
    ) -> anyhow::Result<(usize, usize)> {
        archive::export_precompiled(
            existing_archive,
            existing_image,
            entries,
            ir_path,
            native_path,
            identity,
        )
    }
    pub fn register_native_override(&self, key: BlockKey, func: icicle_jit::JitFunction) {
        self.0.native_overrides.borrow_mut().insert(key, func);
    }
    pub fn native_override(&self, key: BlockKey) -> Option<icicle_jit::JitFunction> {
        self.0.native_overrides.borrow().get(&key).copied()
    }
    pub fn start_async_compiler(&self, template: Arc<VmTemplate>, config: cpu::Config) {
        let mut slot = self.0.async_pool.borrow_mut();
        if slot.is_none() {
            *slot = Some(AsyncCompilePool::start(template, config));
        }
    }
    pub(super) fn enqueue_async(&self, key: BlockKey, ctx: u64, group: &CachedGroup) {
        if group.async_queued.get()
            || group.native.get().is_some()
            || group.native_slot.is_some()
            || group.prepared.borrow().is_some()
            || group.compile_failed.get()
        {
            return;
        }
        let pool = self.0.async_pool.borrow();
        let Some(tx) = pool.as_ref().and_then(|p| p.tx.as_ref()) else {
            return;
        };
        let job = CompileJob::SharedGroup {
            key,
            ctx,
            source: group.source.clone(),
            blocks: group.materialize_full_blocks(),
            is_tier1: false,
        };
        if tx.try_send(job).is_ok() {
            group.async_queued.set(true);
            group.tier1_queued.set(true);
        }
    }
    pub(super) fn enqueue_tier1(&self, key: BlockKey, ctx: u64, group: &CachedGroup) {
        if group.tier1.get() || group.tier1_queued.get() || group.compile_failed.get() {
            return;
        }
        let pool = self.0.async_pool.borrow();
        let Some(tx) = pool.as_ref().and_then(|p| p.tx.as_ref()) else {
            return;
        };
        let blocks = group.materialize_full_blocks();
        if blocks.is_empty() {
            return;
        }
        let job = CompileJob::SharedGroup {
            key,
            ctx,
            source: group.source.clone(),
            blocks,
            is_tier1: true,
        };
        if tx.try_send(job).is_ok() {
            group.tier1_queued.set(true);
        }
    }
    pub(super) fn enqueue_superblock(
        &self,
        vm_id: u64,
        code_gen: u64,
        entries: Vec<BlockKey>,
        block_ids: Vec<usize>,
        blocks: Vec<(usize, Block)>,
    ) -> bool {
        let pool = self.0.async_pool.borrow();
        let Some(tx) = pool.as_ref().and_then(|p| p.tx.as_ref()) else {
            return false;
        };
        tx.try_send(CompileJob::Superblock {
            vm_id,
            code_gen,
            entries,
            block_ids,
            blocks,
        })
        .is_ok()
    }
    pub fn collect_async_compiled(&self) {
        self.collect_async_compiled_limit(512, false);
    }
    fn collect_async_compiled_limit(&self, limit: usize, flush_all: bool) {
        let pool = self.0.async_pool.borrow();
        let Some(pool) = pool.as_ref() else {
            return;
        };
        let groups = self.0.groups.borrow();
        let mut pending = self.0.pending_tier1.borrow_mut();
        for res in pool.rx.try_iter().take(limit) {
            match res {
                CompileResult::SharedGroup { key, ctx, source, code, is_tier1 } => {
                    if let Some(versions) = groups.get(&(key.vaddr, ctx)) {
                        if let Some(g) = versions.iter().find(|g| g.source == source) {
                            if is_tier1 {
                                if !g.tier1.get() {
                                    pending.push((key, g.clone(), code));
                                }
                            } else if g.native.get().is_none()
                                && g.native_slot.is_none()
                                && !g.compile_failed.get()
                                && g.prepared.borrow().is_none()
                                && !g.async_link_queued.get()
                            {
                                self.0.code.queue_pending_async(g, code);
                            }
                        }
                    }
                }
                CompileResult::Superblock { vm_id, code_gen, entries, block_ids, code } => {
                    self.0.superblocks_compiled.set(self.0.superblocks_compiled.get() + 1);
                    self.0
                        .superblock_results
                        .borrow_mut()
                        .entry(vm_id)
                        .or_default()
                        .push(SuperblockCompiled {
                            code_gen,
                            entries,
                            block_ids,
                            code,
                        });
                }
            }
        }
        drop(groups);
        if flush_all {
            let mut jit_guard = self.0.code.jit.borrow_mut();
            if let Some(jit) = jit_guard.as_mut() {
                while !self.0.code.pending_async.borrow().is_empty() {
                    if !self.0.code.link_pending_async_with_jit(
                        jit,
                        None,
                        MAX_ASYNC_LINK_BATCH,
                        MAX_ASYNC_LINK_BYTES,
                    ) {
                        break;
                    }
                }
            } else {
                drop(jit_guard);
                self.0.code.move_pending_async_to_prepared(usize::MAX);
            }
        } else if self.0.code.should_flush_pending_async() {
            let mut jit_guard = self.0.code.jit.borrow_mut();
            if let Some(jit) = jit_guard.as_mut() {
                self.0.code.link_pending_async_with_jit(
                    jit,
                    None,
                    MAX_ASYNC_LINK_BATCH,
                    MAX_ASYNC_LINK_BYTES,
                );
            } else {
                drop(jit_guard);
                self.0.code.move_pending_async_to_prepared(MAX_ASYNC_LINK_BATCH);
            }
        }
        let should_link = !pending.is_empty()
            && (flush_all
                || pending.len() >= 128
                || self
                    .0
                    .last_tier1_link
                    .get()
                    .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(25)));
        if should_link {
            let tier1_pending = std::mem::take(&mut *pending);
            drop(pending);
            self.0.last_tier1_link.set(Some(std::time::Instant::now()));
            let persist = self.0.code.persist.get();
            let codes: Vec<_> = tier1_pending.iter().map(|(_, _, c)| c.clone()).collect();
            let linked = {
                let mut jit_guard = self.0.code.jit.borrow_mut();
                jit_guard.as_mut().map(|jit| jit.link_prepared_batch(codes))
            };
            if let Some(funcs) = linked {
                let mut updates = self.0.tier1_updates.borrow_mut();
                for ((key, g, code), maybe_func) in tier1_pending.into_iter().zip(funcs) {
                    if let Some(func) = maybe_func {
                        g.native.set(Some(func));
                        g.tier1.set(true);
                        if persist {
                            *g.saved_native.borrow_mut() = Some(code);
                            self.0.code.dirty_native.set(self.0.code.dirty_native.get() + 1);
                        }
                        self.0.tier1_compiled.set(self.0.tier1_compiled.get() + 1);
                        updates.push((key, g, func));
                    }
                }
            } else {
                for (_, g, code) in tier1_pending {
                    if g.native.get().is_none() && g.prepared.borrow().is_none() {
                        g.prepared.replace(Some(code));
                    }
                }
            }
        }
    }
    pub(super) fn drain_tier1_updates(
        &self,
        cursor: &mut usize,
        mut apply: impl FnMut(BlockKey, &Rc<CachedGroup>, icicle_jit::JitFunction),
    ) {
        let updates = self.0.tier1_updates.borrow();
        if *cursor >= updates.len() {
            return;
        }
        for (key, group, func) in &updates[*cursor..] {
            apply(*key, group, *func);
        }
        *cursor = updates.len();
    }
    pub(super) fn take_superblocks(&self, vm_id: u64) -> Vec<SuperblockCompiled> {
        let mut map = self.0.superblock_results.borrow_mut();
        map.remove(&vm_id).unwrap_or_default()
    }
    pub(super) fn drop_vm_superblocks(&self, vm_id: u64) {
        self.0.superblock_results.borrow_mut().remove(&vm_id);
    }
    pub fn tier_stats(&self) -> (usize, usize) {
        (self.0.tier1_compiled.get(), self.0.superblocks_compiled.get())
    }
    pub fn record_to(&self, file: std::fs::File) { *self.0.recording.borrow_mut() = Some(std::io::BufWriter::new(file)); }
    pub(super) fn restore(
        &self,
        cpu: &mut Cpu,
        table: &mut BlockTable,
        addr: u64,
        context: u64,
        lazy_pcode: bool,
    ) -> Option<(BlockGroup, Rc<CachedGroup>, bool)> {
        let key = (addr, context);
        let mut groups = self.0.groups.borrow_mut();
        let mut cached = if let Some(versions) = groups.get(&key) {
            versions.matching(cpu, addr, table)
        } else {
            let native_image = self.0.code.native_image.borrow();
            let versions = self.0.archive.borrow_mut().as_mut().and_then(|arch| {
                arch.get(
                    addr,
                    context,
                    self.0.code.clone(),
                    native_image.as_deref(),
                )
            });
            if let Some(versions) = versions {
                let matched = versions.matching(cpu, addr, table);
                let total = self.0.resident.get() + 1 + versions.others.len();
                if total <= MAX_GROUPS {
                    groups.insert(key, versions);
                    self.0.resident.set(total);
                }
                matched
            } else {
                None
            }
        };
        if cached.is_none() {
            let mut fallbacks = self.0.fallback_archives.borrow_mut();
            if !fallbacks.is_empty() {
                self.0
                    .fallback_lookups
                    .set(self.0.fallback_lookups.get() + 1);
                let fb_images = self.0.code.fallback_images.borrow();
                for (arch, img_idx) in fallbacks.iter_mut() {
                    let fb_image = img_idx
                        .and_then(|idx| fb_images.get(usize::from(idx)))
                        .map(Arc::as_ref);
                    let Some(versions) = arch.get_with_slot(
                        addr,
                        context,
                        self.0.code.clone(),
                        fb_image,
                        *img_idx,
                    ) else {
                        continue;
                    };
                    if let Some(matched) = versions.matching(cpu, addr, table) {
                        self.0.fallback_hits.set(self.0.fallback_hits.get() + 1);
                        if self.0.resident.get() < MAX_GROUPS {
                            use std::collections::hash_map::Entry;
                            let inserted = match groups.entry(key) {
                                Entry::Occupied(mut occupied) => {
                                    if occupied
                                        .get()
                                        .iter()
                                        .any(|g| g.source == matched.source && g.matches(&matched.blocks, 0))
                                    {
                                        false
                                    } else {
                                        occupied.get_mut().others.push(matched.clone());
                                        true
                                    }
                                }
                                Entry::Vacant(vacant) => {
                                    vacant.insert(Versions::new(matched.clone()));
                                    true
                                }
                            };
                            if inserted {
                                self.0.resident.set(self.0.resident.get() + 1);
                                if self.0.code.persist.get() {
                                    self.0.dirty_lifts.set(self.0.dirty_lifts.get() + 1);
                                    if matched.native_slot.is_some() {
                                        self.0
                                            .code
                                            .dirty_native
                                            .set(self.0.code.dirty_native.get() + 1);
                                    }
                                }
                            }
                        }
                        cached = Some(matched);
                        break;
                    }
                }
            }
        }
        drop(groups);
        let Some(cached) = cached else {
            self.0.restore_misses.set(self.0.restore_misses.get() + 1);
            return None;
        };
        self.0.restore_hits.set(self.0.restore_hits.get() + 1);
        let len = cached.source.len();
        let start = table.blocks.len();
        table.blocks.reserve(cached.blocks.len());
        let defer_pcode = lazy_pcode && cached.can_defer_pcode();
        if defer_pcode {
            self.0
                .code
                .pcode_deferred_restores
                .set(self.0.code.pcode_deferred_restores.get() + 1);
            if cached.native_slot.is_none() {
                let avoided_bytes: u64 = cached
                    .blocks
                    .iter()
                    .map(|b| (b.pcode.instructions.len() * std::mem::size_of::<pcode::Instruction>()) as u64)
                    .sum();
                self.0
                    .code
                    .pcode_deferred_non_nat2_restores
                    .set(self.0.code.pcode_deferred_non_nat2_restores.get() + 1);
                self.0.code.pcode_deferred_non_nat2_bytes.set(
                    self.0
                        .code
                        .pcode_deferred_non_nat2_bytes
                        .get()
                        .saturating_add(avoided_bytes),
                );
            }
            for src in &cached.blocks {
                let mut exit = src.exit;
                map_internal_targets(&mut exit, |id| start + id);
                table.blocks.push(Block {
                    entry: src.entry,
                    start: src.start,
                    end: src.end,
                    context: src.context,
                    num_instructions: src.num_instructions,
                    breakpoints: 0,
                    exit,
                    pcode: pcode::Block {
                        instructions: Vec::new(),
                        next_tmp: src.pcode.next_tmp,
                    },
                });
            }
        } else {
            for mut block in cached.blocks.iter().cloned() {
                map_internal_targets(&mut block.exit, |id| start + id);
                table.blocks.push(block);
            }
            if cached.lazy_record.is_some() && !cached.materialize_into(table, start) {
                table.blocks.truncate(start);
                return None;
            }
        }
        if !cached.disassembly.is_empty() {
            table.disasm.extend(cached.disassembly.iter().cloned());
        }
        let group = BlockGroup {
            blocks: (start, table.blocks.len()),
            start: addr,
            end: addr + len as u64,
        };
        Some((group, cached, defer_pcode))
    }
    pub(super) fn save(
        &self,
        cpu: &mut Cpu,
        table: &BlockTable,
        key: BlockKey,
        context: u64,
        group: BlockGroup,
        region_end: u64,
    ) -> Option<Rc<CachedGroup>> {
        let mut cache = self.0.groups.borrow_mut();
        if self.0.resident.get() >= MAX_GROUPS
            || group.start != key.vaddr
            || group.end > region_end
            || !(1..=512).contains(&group.end.saturating_sub(group.start))
        {
            return None;
        }
        let first = group.blocks.0;
        let blocks = &table.blocks[group.range()];
        for b in blocks {
            let safe = |t: Target| match t {
                Target::Invalid(..) => false,
                Target::Internal(i) => group.range().contains(&i),
                Target::External(_) => true,
            };
            match b.exit {
                BlockExit::Jump { target } if !safe(target) => return None,
                BlockExit::Branch {
                    target,
                    fallthrough,
                    ..
                } if !safe(target) || !safe(fallthrough) => return None,
                _ => {}
            }
        }
        let mut source = vec![0; (group.end - group.start) as usize];
        cpu.mem
            .read_bytes(group.start, &mut source, mem::perm::NONE)
            .ok()?;
        let disassembly = blocks
            .iter()
            .flat_map(|b| b.instructions())
            .filter_map(|(addr, _)| {
                let k = key.with_vaddr(addr);
                table.disasm.get(&k).map(|text| (k, text.clone()))
            })
            .collect();
        let mut blocks = blocks.to_vec();
        for block in &mut blocks {
            map_internal_targets(&mut block.exit, |id| id - first);
        }
        let cached = Rc::new(CachedGroup {
            native_slot:None,
            source,
            blocks,
            lazy_record: None,
            materialized: RefCell::new(None),
            disassembly,
            code: self.0.code.clone(),
            native: Cell::new(None),
            prepared: Default::default(),
            saved_native: Default::default(),
            async_queued: Cell::new(false),
            async_link_queued: Cell::new(false),
            async_linked_unconsumed: Cell::new(false),
            native_persisted: Cell::new(false),
            compile_failed: Cell::new(false),
            tier1: Cell::new(false),
            tier1_queued: Cell::new(false),
        });
        use std::collections::hash_map::Entry;
        match cache.entry((key.vaddr, context)) {
            Entry::Occupied(mut occupied) => {
                if let Some(previous)=occupied.get().iter().find(|g| g.source==cached.source && g.matches(&cached.blocks,0)) {
                    return Some(previous.clone());
                }
                occupied.get_mut().others.push(cached.clone());
            }
            Entry::Vacant(vacant) => {vacant.insert(Versions::new(cached.clone()));}
        }
        self.0.resident.set(self.0.resident.get()+1);
        self.0.dirty_lifts.set(self.0.dirty_lifts.get()+1);
        if let Some(file)=self.0.recording.borrow_mut().as_mut(){archive::record(file,key.vaddr,context,&cached);}
        Some(cached)
    }

    pub fn lookup_full_blocks(&self, vaddr: u64, context: u64) -> Option<Vec<Block>> {
        let groups = self.0.groups.borrow();
        let versions = groups.get(&(vaddr, context))?;
        Some(versions.first.materialize_full_blocks())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn dummy_fn_a(_: *mut Cpu, addr: u64, _: u64) -> u64 {
        addr
    }
    unsafe extern "C" fn dummy_fn_b(_: *mut Cpu, addr: u64, _: u64) -> u64 {
        addr.wrapping_add(1)
    }
    unsafe extern "C" fn dummy_fn_c(_: *mut Cpu, addr: u64, _: u64) -> u64 {
        addr.wrapping_add(2)
    }

    fn dummy_group(code: Rc<SharedCode>, native_slot: Option<NativeSlot>) -> Rc<CachedGroup> {
        Rc::new(CachedGroup {
            native_slot,
            source: vec![0x01, 0x00, 0x80, 0xe2],
            blocks: Vec::new(),
            lazy_record: None,
            materialized: RefCell::new(None),
            disassembly: Vec::new(),
            code,
            native: Cell::new(None),
            prepared: RefCell::new(None),
            saved_native: RefCell::new(None),
            async_queued: Cell::new(true),
            async_link_queued: Cell::new(true),
            async_linked_unconsumed: Cell::new(false),
            native_persisted: Cell::new(false),
            compile_failed: Cell::new(false),
            tier1: Cell::new(false),
            tier1_queued: Cell::new(true),
        })
    }

    #[test]
    fn apply_async_batch_partial_and_whole_failure_preserves_sync_fallback() {
        let code = Rc::new(SharedCode::default());
        let g0 = dummy_group(code.clone(), None);
        let g1 = dummy_group(code.clone(), None);
        let g2 = dummy_group(code.clone(), None);

        // Partial batch failure: g0 and g2 succeed, g1 fails (`None`).
        code.apply_async_batch_results(
            vec![(g0.clone(), None), (g1.clone(), None), (g2.clone(), None)],
            vec![Some(dummy_fn_a), None, Some(dummy_fn_c)],
            false,
        );
        assert_eq!(g0.native.get().map(|f| f as usize), Some(dummy_fn_a as *const () as usize));
        assert!(g0.tier1.get());
        assert!(!g0.async_link_queued.get());
        assert!(g0.async_linked_unconsumed.get());
        assert!(!g0.compile_failed.get());

        // Failed entry g1 must NOT be marked compile_failed so sync fallback works.
        assert!(g1.native.get().is_none());
        assert!(!g1.tier1.get());
        assert!(!g1.async_link_queued.get());
        assert!(!g1.async_linked_unconsumed.get());
        assert!(!g1.compile_failed.get());

        assert_eq!(g2.native.get().map(|f| f as usize), Some(dummy_fn_c as *const () as usize));
        assert_eq!(code.async_batch_linked.get(), 2);
        assert_eq!(code.async_batch_failed.get(), 1);

        // Whole-batch failure (`finalize_definitions` error -> all `None`):
        // none of the entries may be bricked with `compile_failed`.
        let g3 = dummy_group(code.clone(), None);
        let g4 = dummy_group(code.clone(), None);
        code.apply_async_batch_results(
            vec![(g3.clone(), None), (g4.clone(), None)],
            vec![None, None],
            false,
        );
        for g in [&g3, &g4] {
            assert!(g.native.get().is_none());
            assert!(!g.async_link_queued.get());
            assert!(!g.async_linked_unconsumed.get());
            assert!(!g.compile_failed.get());
        }
        assert_eq!(code.async_batch_linked.get(), 2);
        assert_eq!(code.async_batch_failed.get(), 3);
    }

    #[test]
    fn apply_async_batch_skips_already_linked_and_nat2_groups() {
        let code = Rc::new(SharedCode::default());
        let already = dummy_group(code.clone(), None);
        already.native.set(Some(dummy_fn_a));
        let nat2 = dummy_group(code.clone(), Some(NativeSlot::Primary(7)));
        let fresh = dummy_group(code.clone(), None);

        code.apply_async_batch_results(
            vec![
                (already.clone(), None),
                (nat2.clone(), None),
                (fresh.clone(), None),
            ],
            vec![Some(dummy_fn_b), Some(dummy_fn_b), Some(dummy_fn_c)],
            false,
        );
        // Existing native entry must keep its original function pointer without duplicate count.
        assert_eq!(already.native.get().map(|f| f as usize), Some(dummy_fn_a as *const () as usize));
        assert!(!already.async_link_queued.get());
        // NAT2 entry must remain untouched.
        assert!(nat2.native.get().is_none());
        assert!(!nat2.async_link_queued.get());
        // Only the fresh non-NAT2 entry is linked.
        assert_eq!(fresh.native.get().map(|f| f as usize), Some(dummy_fn_c as *const () as usize));
        assert_eq!(code.async_batch_linked.get(), 1);
        assert_eq!(code.async_batch_failed.get(), 0);
    }

    fn push_test_entry(
        queue: &mut VecDeque<(Weak<CachedGroup>, Vec<u8>)>,
        pending_bytes: &Cell<usize>,
        g: &Rc<CachedGroup>,
        size: usize,
    ) {
        g.async_link_queued.set(true);
        queue.push_back((Rc::downgrade(g), vec![0u8; size]));
        pending_bytes.set(pending_bytes.get() + size);
    }

    #[test]
    fn take_async_batch_exact_full_and_one_byte_over_budget() {
        let code = Rc::new(SharedCode::default());
        let pending_bytes = Cell::new(0usize);
        let mut queue = VecDeque::new();

        // Case 1: Exactly full (100 + 156 == 256), third block (1 byte) must stay queued.
        let g0 = dummy_group(code.clone(), None);
        let g1 = dummy_group(code.clone(), None);
        let g2 = dummy_group(code.clone(), None);
        push_test_entry(&mut queue, &pending_bytes, &g0, 100);
        push_test_entry(&mut queue, &pending_bytes, &g1, 156);
        push_test_entry(&mut queue, &pending_bytes, &g2, 1);

        let b1 = SharedCode::take_async_batch_from(&mut queue, &pending_bytes, |v| v.len(), None, 64, 256);
        let b1_bytes: usize = b1.iter().map(|(_, v)| v.len()).sum();
        assert_eq!(b1.len(), 2);
        assert_eq!(b1_bytes, 256);
        assert!(Rc::ptr_eq(&b1[0].0, &g0));
        assert!(Rc::ptr_eq(&b1[1].0, &g1));
        assert_eq!(queue.len(), 1);
        assert_eq!(pending_bytes.get(), 1);
        assert!(g2.async_link_queued.get());

        // Case 2: Over by 1 byte (100 + 157 == 257 > 256) -> second block must NOT be pulled into batch 1.
        queue.clear();
        pending_bytes.set(0);
        let a0 = dummy_group(code.clone(), None);
        let a1 = dummy_group(code.clone(), None);
        let a2 = dummy_group(code.clone(), None);
        push_test_entry(&mut queue, &pending_bytes, &a0, 100);
        push_test_entry(&mut queue, &pending_bytes, &a1, 157);
        push_test_entry(&mut queue, &pending_bytes, &a2, 50);

        let b2 = SharedCode::take_async_batch_from(&mut queue, &pending_bytes, |v| v.len(), None, 64, 256);
        let b2_bytes: usize = b2.iter().map(|(_, v)| v.len()).sum();
        assert_eq!(b2.len(), 1, "100+157 exceeds 256 by 1 byte so batch must stop at a0");
        assert_eq!(b2_bytes, 100);
        assert!(Rc::ptr_eq(&b2[0].0, &a0));
        assert_eq!(queue.len(), 2, "a1 and a2 must remain pending");
        assert_eq!(pending_bytes.get(), 207);
        assert!(a1.async_link_queued.get());
        assert!(a2.async_link_queued.get());
    }

    #[test]
    fn take_async_batch_target_at_tail_reserves_budget_first() {
        let code = Rc::new(SharedCode::default());
        let pending_bytes = Cell::new(0usize);
        let mut queue = VecDeque::new();

        // Queue: [g0(150), g1(150), g2(60), tail_target(100)], max_bytes=256.
        // Taking tail_target(100) first leaves 156 bytes -> fits g0(150) (total 250 <= 256),
        // must stop before g1(150) (250+150=400 > 256), preserving g1 and g2 in order.
        let g0 = dummy_group(code.clone(), None);
        let g1 = dummy_group(code.clone(), None);
        let g2 = dummy_group(code.clone(), None);
        let tail = dummy_group(code.clone(), None);
        push_test_entry(&mut queue, &pending_bytes, &g0, 150);
        push_test_entry(&mut queue, &pending_bytes, &g1, 150);
        push_test_entry(&mut queue, &pending_bytes, &g2, 60);
        push_test_entry(&mut queue, &pending_bytes, &tail, 100);

        let batch = SharedCode::take_async_batch_from(
            &mut queue,
            &pending_bytes,
            |v| v.len(),
            Some(Rc::as_ptr(&tail)),
            64,
            256,
        );
        let total_bytes: usize = batch.iter().map(|(_, v)| v.len()).sum();
        assert!(
            batch.iter().any(|(g, _)| Rc::ptr_eq(g, &tail)),
            "on-demand tail target must be included immediately"
        );
        assert!(
            total_bytes <= 256,
            "target-at-tail batch must respect max_bytes=256, got {total_bytes}"
        );
        assert_eq!(batch.len(), 2);
        assert_eq!(total_bytes, 250);
        assert_eq!(queue.len(), 2);
        assert_eq!(pending_bytes.get(), 210);
        assert!(g1.async_link_queued.get());
        assert!(g2.async_link_queued.get());
    }

    #[test]
    fn take_async_batch_oversized_single_block_makes_forward_progress_alone() {
        let code = Rc::new(SharedCode::default());
        let pending_bytes = Cell::new(0usize);
        let mut queue = VecDeque::new();

        // 1. Oversized block behind a normal block: [g0(40), over(300), g1(40)], max_bytes=256.
        let g0 = dummy_group(code.clone(), None);
        let over = dummy_group(code.clone(), None);
        let g1 = dummy_group(code.clone(), None);
        push_test_entry(&mut queue, &pending_bytes, &g0, 40);
        push_test_entry(&mut queue, &pending_bytes, &over, 300);
        push_test_entry(&mut queue, &pending_bytes, &g1, 40);

        let b1 = SharedCode::take_async_batch_from(&mut queue, &pending_bytes, |v| v.len(), None, 64, 256);
        assert_eq!(b1.len(), 1);
        assert!(Rc::ptr_eq(&b1[0].0, &g0));
        assert_eq!(pending_bytes.get(), 340);

        // Next call: oversized block is at front with empty batch -> must link ALONE (forward progress).
        let b2 = SharedCode::take_async_batch_from(&mut queue, &pending_bytes, |v| v.len(), None, 64, 256);
        assert_eq!(b2.len(), 1);
        assert!(Rc::ptr_eq(&b2[0].0, &over));
        assert_eq!(b2[0].1.len(), 300);
        assert_eq!(queue.len(), 1);
        assert_eq!(pending_bytes.get(), 40);

        let b3 = SharedCode::take_async_batch_from(&mut queue, &pending_bytes, |v| v.len(), None, 64, 256);
        assert_eq!(b3.len(), 1);
        assert!(Rc::ptr_eq(&b3[0].0, &g1));
        assert!(queue.is_empty());
        assert_eq!(pending_bytes.get(), 0);

        // 2. Oversized block demanded as tail target: must link ALONE without pulling front blocks.
        let f0 = dummy_group(code.clone(), None);
        let f1 = dummy_group(code.clone(), None);
        let over_tail = dummy_group(code.clone(), None);
        push_test_entry(&mut queue, &pending_bytes, &f0, 40);
        push_test_entry(&mut queue, &pending_bytes, &f1, 40);
        push_test_entry(&mut queue, &pending_bytes, &over_tail, 300);

        let b4 = SharedCode::take_async_batch_from(
            &mut queue,
            &pending_bytes,
            |v| v.len(),
            Some(Rc::as_ptr(&over_tail)),
            64,
            256,
        );
        assert_eq!(b4.len(), 1, "oversized target must link alone without adding extra blocks");
        assert!(Rc::ptr_eq(&b4[0].0, &over_tail));
        assert_eq!(queue.len(), 2);
        assert_eq!(pending_bytes.get(), 80);
    }

    #[test]
    fn take_async_batch_flush_all_loop_no_loss_no_dup_with_mixed_and_stale() {
        let code = Rc::new(SharedCode::default());
        let pending_bytes = Cell::new(0usize);
        let mut queue = VecDeque::new();

        let sizes = [100usize, 156, 157, 300, 50, 206, 256, 1, 255, 257, 64, 64, 64];
        let mut live_groups = Vec::new();
        let mut stale_groups = Vec::new();
        for (i, &sz) in sizes.iter().enumerate() {
            let g = dummy_group(code.clone(), None);
            push_test_entry(&mut queue, &pending_bytes, &g, sz);
            live_groups.push(g);
            if i == 2 {
                // Inject a dead Weak entry.
                let dead = dummy_group(code.clone(), None);
                push_test_entry(&mut queue, &pending_bytes, &dead, 99);
                drop(dead);
            }
            if i == 5 {
                // Inject an already-native stale entry.
                let stale = dummy_group(code.clone(), None);
                stale.native.set(Some(dummy_fn_a));
                push_test_entry(&mut queue, &pending_bytes, &stale, 88);
                stale_groups.push(stale);
            }
        }

        let mut seen_ptrs = std::collections::HashSet::new();
        let mut batches = 0usize;
        while !queue.is_empty() {
            let batch = SharedCode::take_async_batch_from(
                &mut queue,
                &pending_bytes,
                |v| v.len(),
                None,
                4,
                256,
            );
            if batch.is_empty() {
                break;
            }
            batches += 1;
            let bytes: usize = batch.iter().map(|(_, v)| v.len()).sum();
            assert!(batch.len() <= 4);
            if batch.len() > 1 {
                assert!(bytes <= 256, "multi-block flush batch exceeded 256: {bytes}");
            }
            for (g, _) in batch {
                let ptr = Rc::as_ptr(&g) as usize;
                assert!(seen_ptrs.insert(ptr), "duplicate group popped in flush_all loop");
            }
        }
        assert!(queue.is_empty());
        assert_eq!(pending_bytes.get(), 0);
        assert_eq!(seen_ptrs.len(), live_groups.len(), "every live group must be flushed exactly once");
        for g in &live_groups {
            assert!(seen_ptrs.contains(&(Rc::as_ptr(g) as usize)));
        }
        for s in &stale_groups {
            assert!(!s.async_link_queued.get(), "stale entry must have async_link_queued cleared");
        }
        assert!(batches >= 5);
    }

    #[test]
    fn opt14_can_defer_pcode_requires_native_and_recoverable_ir_and_matches_fast_never_masks() {
        let code = Rc::new(SharedCode::default());
        let mut blk = Block {
            entry: Some(BlockKey { vaddr: 0x1000, isa_mode: 0 }),
            start: 0x1000,
            end: 0x1004,
            context: 0,
            num_instructions: 1,
            breakpoints: 0,
            exit: BlockExit::Return { target: pcode::Value::Const(0, 4) },
            pcode: pcode::Block::new(),
        };
        blk.pcode.push((pcode::Op::InstructionMarker, (0x1000u64, 4u64)));
        blk.pcode.push((pcode::VarNode::NONE, pcode::Op::Copy, pcode::Value::Const(1, 4)));

        // Group with complete IR but NO native entry yet -> cannot defer.
        let g = Rc::new(CachedGroup {
            native_slot: None,
            source: vec![0x01, 0x00, 0x80, 0xe2],
            blocks: vec![blk.clone()],
            lazy_record: None,
            materialized: RefCell::new(None),
            disassembly: Vec::new(),
            code: code.clone(),
            native: Cell::new(None),
            prepared: RefCell::new(None),
            saved_native: RefCell::new(None),
            async_queued: Cell::new(true),
            async_link_queued: Cell::new(true),
            async_linked_unconsumed: Cell::new(false),
            native_persisted: Cell::new(false),
            compile_failed: Cell::new(false),
            tier1: Cell::new(false),
            tier1_queued: Cell::new(true),
        });
        assert!(g.has_recoverable_pcode());
        assert!(!g.can_defer_pcode(), "queued/unlinked group must NOT defer pcode");

        // Native link failure (`None`) leaves native=None -> still cannot defer.
        code.apply_async_batch_results(vec![(g.clone(), None)], vec![None], false);
        assert!(!g.can_defer_pcode(), "link-failed group must NOT defer pcode");

        // Once native entry is actually installed -> can_defer_pcode becomes true.
        g.native.set(Some(dummy_fn_a));
        assert!(g.can_defer_pcode());

        // Emptied local block MUST be rejected if pcode_deferred == false (anti-masking!).
        let mut emptied_local = blk.clone();
        emptied_local.pcode.instructions.clear();
        assert!(
            !g.matches_fast(&[emptied_local.clone()], 0, false),
            "matches_fast must reject emptied local IR when pcode_deferred is false"
        );
        // Accepted ONLY when pcode_deferred == true AND breakpoints == 0.
        assert!(g.matches_fast(&[emptied_local.clone()], 0, true));

        // Breakpoint set on local block must ALWAYS reject even if pcode_deferred == true.
        let mut bp_local = emptied_local;
        bp_local.breakpoints = 1;
        assert!(!g.matches_fast(&[bp_local], 0, true));

        // Group with empty shared blocks and no lazy_record -> NOT recoverable -> cannot defer!
        let mut empty_shared = blk;
        empty_shared.pcode.instructions.clear();
        let unrecoverable = Rc::new(CachedGroup {
            native_slot: None,
            source: vec![0x01, 0x00, 0x80, 0xe2],
            blocks: vec![empty_shared],
            lazy_record: None,
            materialized: RefCell::new(None),
            disassembly: Vec::new(),
            code,
            native: Cell::new(Some(dummy_fn_a)),
            prepared: RefCell::new(None),
            saved_native: RefCell::new(None),
            async_queued: Cell::new(false),
            async_link_queued: Cell::new(false),
            async_linked_unconsumed: Cell::new(false),
            native_persisted: Cell::new(false),
            compile_failed: Cell::new(false),
            tier1: Cell::new(true),
            tier1_queued: Cell::new(true),
        });
        assert!(!unrecoverable.has_recoverable_pcode());
        assert!(!unrecoverable.can_defer_pcode());
    }

    #[test]
    fn opt14_counterexample_lazy_zero_len_loophole_and_same_len_matches() {
        let code = Rc::new(SharedCode::default());
        let mut full_blk = Block {
            entry: Some(BlockKey { vaddr: 0x1000, isa_mode: 0 }),
            start: 0x1000,
            end: 0x1004,
            context: 0,
            num_instructions: 1,
            breakpoints: 0,
            exit: BlockExit::Return { target: pcode::Value::Const(0, 4) },
            pcode: pcode::Block::new(),
        };
        full_blk.pcode.push((pcode::Op::InstructionMarker, (0x1000u64, 4u64)));
        full_blk.pcode.push((pcode::VarNode::NONE, pcode::Op::Copy, pcode::Value::Const(1, 4)));

        // Metadata-only block representing a lazy_record (NAT2) group whose `self.blocks` has empty pcode.
        let mut meta_blk = full_blk.clone();
        meta_blk.pcode.instructions.clear();

        let dummy_raw: Arc<[u8]> = Arc::from(vec![0u8; 8]);
        let lazy_group = Rc::new(CachedGroup {
            native_slot: Some(NativeSlot::Primary(0)),
            source: vec![0x01, 0x00, 0x80, 0xe2],
            blocks: vec![meta_blk.clone()],
            lazy_record: Some((dummy_raw, 0, 8)),
            materialized: RefCell::new(Some(vec![full_blk.clone()])),
            disassembly: Vec::new(),
            code: code.clone(),
            native: Cell::new(Some(dummy_fn_a)),
            prepared: RefCell::new(None),
            saved_native: RefCell::new(None),
            async_queued: Cell::new(false),
            async_link_queued: Cell::new(false),
            async_linked_unconsumed: Cell::new(false),
            native_persisted: Cell::new(true),
            compile_failed: Cell::new(false),
            tier1: Cell::new(true),
            tier1_queued: Cell::new(true),
        });

        // (A) Empty local block MUST be rejected when `pcode_deferred == false` even though
        //     `lazy_group.blocks[0].pcode.instructions` is also empty (0 == 0 loophole).
        assert!(
            !lazy_group.matches_fast(&[meta_blk.clone()], 0, false),
            "matches_fast must NOT bypass pcode_deferred via 0==0 when lazy_record metadata pcode is empty"
        );
        assert!(lazy_group.matches_fast(&[meta_blk.clone()], 0, true));

        // (B) Same-length instruction replacement in a materialized local block MUST be rejected
        //     by `matches()` even when `lazy_record.is_some()` and `self.blocks` has empty pcode.
        let mut modified_same_len = full_blk.clone();
        modified_same_len.pcode.instructions[1] =
            (pcode::VarNode::NONE, pcode::Op::Copy, pcode::Value::Const(99, 4)).into();
        assert_eq!(
            modified_same_len.pcode.instructions.len(),
            full_blk.pcode.instructions.len()
        );
        assert!(
            lazy_group.matches(&[full_blk.clone()], 0),
            "unmodified materialized block must still match lazy_record"
        );
        assert!(
            !lazy_group.matches(&[modified_same_len], 0),
            "matches() must NOT skip instruction comparison on lazy_record and mask same-length edits"
        );

        // (C) Corrupt lazy_record decode failure must return false and leave local table empty.
        let corrupt_raw: Arc<[u8]> = Arc::from(vec![0xffu8, 0x00, 0xde, 0xad]);
        let corrupt_lazy = Rc::new(CachedGroup {
            native_slot: Some(NativeSlot::Primary(0)),
            source: vec![0x01, 0x00, 0x80, 0xe2],
            blocks: vec![meta_blk.clone()],
            lazy_record: Some((corrupt_raw, 0, 4)),
            materialized: RefCell::new(None),
            disassembly: Vec::new(),
            code,
            native: Cell::new(Some(dummy_fn_a)),
            prepared: RefCell::new(None),
            saved_native: RefCell::new(None),
            async_queued: Cell::new(false),
            async_link_queued: Cell::new(false),
            async_linked_unconsumed: Cell::new(false),
            native_persisted: Cell::new(true),
            compile_failed: Cell::new(false),
            tier1: Cell::new(true),
            tier1_queued: Cell::new(true),
        });
        let mut table = BlockTable::default();
        table.blocks.push(meta_blk);
        assert!(!corrupt_lazy.materialize_into(&mut table, 0));
        assert!(table.blocks[0].pcode.instructions.is_empty());
    }

    #[test]
    fn opt14_counterexample_ensure_block_pcode_materialize_fail_preserves_deferred_and_aborts() {
        let mut config = icicle_cpu::Config {
            triple: "armv7-none".parse().unwrap(),
            enable_jit: false,
            shadow_stack: icicle_cpu::ShadowStackState::Disabled,
            ..icicle_cpu::Config::default()
        };
        let res_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("resources");
        config.enable_jit = false;
        let mut vm = crate::build_with_path(&config, &res_dir).expect("build armv7 vm");
        vm.cpu.mem.map_memory_len(
            0x1000,
            0x1000,
            icicle_cpu::mem::Mapping {
                perm: icicle_cpu::mem::perm::READ | icicle_cpu::mem::perm::EXEC,
                value: 0,
            },
        );
        let key = BlockKey { vaddr: 0x1000, isa_mode: 0 };
        let empty_blk = Block {
            entry: Some(key),
            start: 0x1000,
            end: 0x1004,
            context: 0,
            num_instructions: 1,
            breakpoints: 0,
            exit: BlockExit::Return { target: pcode::Value::Const(0x1004, 4) },
            pcode: pcode::Block::new(),
        };
        let corrupt_raw: Arc<[u8]> = Arc::from(vec![0xffu8, 0x00, 0xde, 0xad]);
        let corrupt_lazy = Rc::new(CachedGroup {
            native_slot: Some(NativeSlot::Primary(0)),
            source: vec![0x01, 0x00, 0x80, 0xe2],
            blocks: vec![empty_blk.clone()],
            lazy_record: Some((corrupt_raw, 0, 4)),
            materialized: RefCell::new(None),
            disassembly: Vec::new(),
            code: Rc::new(SharedCode::default()),
            native: Cell::new(Some(dummy_fn_a)),
            prepared: RefCell::new(None),
            saved_native: RefCell::new(None),
            async_queued: Cell::new(false),
            async_link_queued: Cell::new(false),
            async_linked_unconsumed: Cell::new(false),
            native_persisted: Cell::new(true),
            compile_failed: Cell::new(false),
            tier1: Cell::new(true),
            tier1_queued: Cell::new(true),
        });
        vm.code.blocks.push(empty_blk);
        vm.code.map.insert(key, BlockGroup { blocks: (0, 1), start: 0x1000, end: 0x1004 });
        vm.shared_groups.insert(
            0,
            crate::SharedGroupEntry { cached: corrupt_lazy, pcode_deferred: true },
        );

        // Calling ensure_block_pcode on a corrupt lazy_record MUST return false and NOT clear `pcode_deferred`.
        assert!(
            !vm.ensure_block_pcode(0),
            "ensure_block_pcode must return false when materialize_into fails"
        );
        assert!(
            vm.shared_groups[&0].pcode_deferred,
            "ensure_block_pcode must NOT clear pcode_deferred when materialize_into fails"
        );
        assert!(vm.code.blocks[0].pcode.instructions.is_empty());

        // Attempting interpreter execution MUST abort with CorruptedBlockMap instead of silently
        // executing empty IR.
        vm.cpu.set_isa_mode(0);
        vm.cpu.write_pc(0x1000);
        vm.cpu.block_id = 0;
        vm.cpu.block_offset = 0;
        let exit = vm.step(1);
        assert_eq!(
            exit,
            icicle_cpu::VmExit::UnhandledException((
                icicle_cpu::ExceptionCode::InternalError,
                icicle_cpu::InternalError::CorruptedBlockMap as u64,
            )),
            "interpreter must NOT silently execute empty IR when materialize_into fails (got {exit:?})"
        );

        // Contrast: a legitimately empty non-deferred block (e.g., pure-jump Thumb-2 `B.W` or empty
        // internal join block) MUST return `true` from `ensure_block_pcode` and NOT raise
        // `CorruptedBlockMap`.
        let key2 = BlockKey { vaddr: 0x1004, isa_mode: 0 };
        let legit_empty = Block {
            entry: Some(key2),
            start: 0x1004,
            end: 0x1008,
            context: 0,
            num_instructions: 1,
            breakpoints: 0,
            exit: BlockExit::Jump { target: Target::External(pcode::Value::Const(0x1008, 4)) },
            pcode: pcode::Block::new(),
        };
        vm.code.blocks.push(legit_empty);
        vm.code.map.insert(key2, BlockGroup { blocks: (1, 2), start: 0x1004, end: 0x1008 });
        assert!(
            vm.ensure_block_pcode(1),
            "legitimately empty non-deferred block (e.g. pure B.W jump) must succeed ensure_block_pcode"
        );
    }
}
