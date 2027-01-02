use super::*;
mod archive;
pub use archive::LiftArchive;
use cpu::lifter::{Block, BlockExit, BlockGroup};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
};

/// Upper bound on the number of cached groups. A cold boot touches well over 30 000 distinct
/// groups of shared text, after which every further group used to be lifted again per process.
const MAX_GROUPS: usize = 1_500_000;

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
    /// Materialize full P-code instructions into `table.blocks[first..first + len]` if
    /// this group was restored lazily without P-code instructions.
    pub(super) fn materialize_into(&self, table: &mut BlockTable, first: usize) {
        let len = self.blocks.len();
        let Some(dst_blocks) = table.blocks.get_mut(first..first + len) else {
            return;
        };
        if dst_blocks.iter().all(|b| !b.pcode.instructions.is_empty()) {
            return;
        }
        if let Some((ref raw, start, end)) = self.lazy_record {
            let mut cache = self.materialized.borrow_mut();
            let full = cache.get_or_insert_with(|| {
                archive::decode_full_blocks(&raw[start..end]).unwrap_or_default()
            });
            if full.len() == len {
                for (dst, src) in dst_blocks.iter_mut().zip(full.iter()) {
                    if dst.pcode.instructions.is_empty() {
                        dst.pcode = src.pcode.clone();
                    }
                }
            }
        } else {
            for (dst, src) in dst_blocks.iter_mut().zip(self.blocks.iter()) {
                if dst.pcode.instructions.is_empty() {
                    dst.pcode = src.pcode.clone();
                }
            }
        }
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
    fn matches(&self, blocks: &[Block], first: usize) -> bool {
        blocks.len() == self.blocks.len()
            && blocks.iter().zip(&self.blocks).all(|(vm, shared)| {
                vm.breakpoints == 0
                    && vm.entry == shared.entry
                    && vm.start == shared.start
                    && vm.end == shared.end
                    && vm.num_instructions == shared.num_instructions
                    && (vm.pcode.instructions == shared.pcode.instructions
                        || (self.lazy_record.is_some() && shared.pcode.instructions.is_empty()))
                    && same_exit(&vm.exit, &shared.exit, first)
            })
    }

    /// Returns native code for `blocks` if they still match this group. The code must be called
    /// with a block-id base of `first`. Unless `compile` is set, only code that has already been
    /// compiled (by any VM) is returned.
    fn matches_fast(&self, blocks: &[Block], first: usize) -> bool {
        blocks.len() == self.blocks.len()
            && blocks.iter().zip(&self.blocks).all(|(vm, shared)| {
                vm.breakpoints == 0
                    && vm.entry == shared.entry
                    && vm.start == shared.start
                    && vm.end == shared.end
                    && vm.num_instructions == shared.num_instructions
                    && (vm.pcode.instructions.len() == shared.pcode.instructions.len()
                        || (vm.pcode.instructions.is_empty() && self.native_slot.is_some()))
                    && same_exit(&vm.exit, &shared.exit, first)
            })
    }

    pub(super) fn native(
        &self,
        cpu: &Cpu,
        blocks: &[Block],
        first: usize,
        compile: bool,
        fast_match: bool,
    ) -> Option<icicle_jit::JitFunction> {
        let ready = self.native.get();
        if ready.is_none() && ((!compile && self.native_slot.is_none() && self.prepared.borrow().is_none()) || self.compile_failed.get()) {
            return None;
        }
        let matched = if fast_match {
            self.matches_fast(blocks, first)
        } else {
            self.matches(blocks, first)
        };
        if !matched {
            return None;
        }
        if let Some(func) = ready {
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
        let persist = self.code.persist.get();
        let prepared = self.prepared.take();
        let compiled = if let Some(code) = prepared {
            self.code.async_hits.set(self.code.async_hits.get() + 1);
            if persist {
                *self.saved_native.borrow_mut() = Some(code.clone());
                self.code.dirty_native.set(self.code.dirty_native.get() + 1);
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
                    self.code.dirty_native.set(self.code.dirty_native.get() + 1);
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
                slot.insert(Versions::new(Rc::new(CachedGroup { native_slot:None, source:item.source, blocks:item.blocks, lazy_record:None, materialized:RefCell::new(None), disassembly:item.disassembly, code:self.0.code.clone(), native:Cell::new(None), prepared:RefCell::new(item.native), saved_native:Default::default(), async_queued:Cell::new(false), compile_failed:Cell::new(false), tier1:Cell::new(false), tier1_queued:Cell::new(false) })));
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
        (self.0.dirty_lifts.get(), self.0.code.dirty_native.get())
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
                            } else if g.native.get().is_none() && g.prepared.borrow().is_none() {
                                g.prepared.replace(Some(code));
                                if self.0.code.persist.get() {
                                    self.0.code.dirty_native.set(self.0.code.dirty_native.get() + 1);
                                }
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
    ) -> Option<(BlockGroup, Rc<CachedGroup>)> {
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
        let defer_pcode = lazy_pcode && cached.native_slot.is_some();
        if defer_pcode {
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
            if cached.lazy_record.is_some() {
                cached.materialize_into(table, start);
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
        Some((group, cached))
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
