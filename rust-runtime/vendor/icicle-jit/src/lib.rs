mod debug;
pub mod runtime;
mod translate;

use ahash::{HashMap, HashMapExt};

use codegen::ir::Endianness;
use cranelift::{codegen::Context as CodeContext, prelude::*};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, ModuleResult};

use icicle_cpu::{
    Cpu,
    lifter::{Block as IcicleBlock, BlockKey},
};

use crate::translate::{TranslatorCtx, TranslatorFlags};

/// `(cpu, addr, block_base) -> next_addr`.
///
/// Compiled code adds `block_base` to every block id it reports through `Cpu::block_id`. Code
/// compiled for one VM embeds that VM's block ids and is called with a base of zero. Code from
/// [JIT::compile_shared] embeds ids relative to the start of its group, so the same machine code
/// serves any VM that passes the id of the group's first block in its own block table.
pub type JitFunction = unsafe extern "C" fn(*mut Cpu, u64, u64) -> u64;

mod image;
pub use image::{ImageBuilder, NativeImage};

pub(crate) struct MemHandler<T> {
    pub load8: T,
    pub load16: T,
    pub load32: T,
    pub load64: T,
    pub load128: T,

    pub store8: T,
    pub store16: T,
    pub store32: T,
    pub store64: T,
    pub store128: T,
}

pub(crate) struct RuntimeFunctions {
    pub mmu: MemHandler<FuncId>,

    pub push_shadow_stack: FuncId,
    pub pop_shadow_stack: FuncId,

    pub run_interpreter: FuncId,
    pub hook_signature: Signature,
}

enum TargetSource<'a> {
    Indexed {
        blocks: &'a [IcicleBlock],
        targets: &'a [usize],
    },
    Explicit(&'a [(usize, IcicleBlock)]),
}

pub struct CompilationTarget<'a> {
    source: TargetSource<'a>,
}

pub(crate) struct TargetIter<'a> {
    source: &'a TargetSource<'a>,
    idx: usize,
}

impl<'a> Iterator for TargetIter<'a> {
    type Item = (usize, &'a IcicleBlock);
    fn next(&mut self) -> Option<Self::Item> {
        let out = match self.source {
            TargetSource::Indexed { blocks, targets } => {
                let id = *targets.get(self.idx)?;
                (id, &blocks[id])
            }
            TargetSource::Explicit(pairs) => {
                let (id, block) = pairs.get(self.idx)?;
                (*id, block)
            }
        };
        self.idx += 1;
        Some(out)
    }
}

impl<'a> CompilationTarget<'a> {
    pub fn new(blocks: &'a [IcicleBlock], targets: &'a [usize]) -> Self {
        Self {
            source: TargetSource::Indexed { blocks, targets },
        }
    }

    pub fn from_pairs(pairs: &'a [(usize, IcicleBlock)]) -> Self {
        Self {
            source: TargetSource::Explicit(pairs),
        }
    }

    pub(crate) fn iter(&'a self) -> TargetIter<'a> {
        TargetIter {
            source: &self.source,
            idx: 0,
        }
    }

    pub(crate) fn entry_points(&'a self) -> impl Iterator<Item = BlockKey> + 'a {
        self.iter().filter_map(|(_, b)| b.entry)
    }
}

const FAST_LOOKUP_WAYS: usize = 4;
const FAST_LOOKUP_SETS: usize = 0x4000; // 16,384 sets x 4 ways = 65,536 entries (2 MiB, 128B/set)

#[derive(Clone, Copy)]
pub struct CompiledEntry {
    pub entry: JitFunction,
    pub base: u32,
    pub tier: u8,
}

/// Consolidated compiled-entry map keeping `Index<&BlockKey, Output = JitFunction>` compatibility.
#[derive(Default)]
pub struct EntryTable(HashMap<BlockKey, CompiledEntry>);

impl EntryTable {
    #[inline]
    pub fn new() -> Self {
        Self(HashMap::new())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.0.clear();
    }

    #[inline]
    pub fn get(&self, key: &BlockKey) -> Option<&JitFunction> {
        self.0.get(key).map(|e| &e.entry)
    }

    #[inline]
    pub fn get_entry(&self, key: &BlockKey) -> Option<CompiledEntry> {
        self.0.get(key).copied()
    }

    #[inline]
    pub fn insert_entry(&mut self, key: BlockKey, entry: CompiledEntry) -> Option<CompiledEntry> {
        self.0.insert(key, entry)
    }

    #[inline]
    pub fn remove(&mut self, key: &BlockKey) -> Option<CompiledEntry> {
        self.0.remove(key)
    }
}

impl std::ops::Index<&BlockKey> for EntryTable {
    type Output = JitFunction;

    #[inline]
    fn index(&self, key: &BlockKey) -> &Self::Output {
        &self.0[key].entry
    }
}

/// Relocatable code produced by another compiler in this process for the same CPU layout.
/// Private fields keep executable input inside this crate's code generator.
#[derive(Clone)]
pub struct PreparedCode {
    signature: Signature,
    bytes: Vec<u8>,
    alignment: u64,
    relocs: Vec<cranelift_module::ModuleReloc>,
}

impl PreparedCode {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

pub struct JIT {
    image: Option<image::LinkedImage>,
    native_image: Option<std::sync::Arc<image::NativeImage>>,
    fallback_images: Vec<(std::sync::Arc<image::NativeImage>, Option<image::LinkedImage>)>,
    portable: bool,
    /// The endianness of the guest architecture
    endianness: Endianness,

    /// The function builder context, which is reused across multiple FunctionBuilder instances.
    builder_ctx: FunctionBuilderContext,

    /// Cranelift codegen context.
    code_ctx: CodeContext,

    /// Context for translator.
    translator_ctx: TranslatorCtx,

    /// The module, with the jit backend, which manages the JIT'd functions.
    module: JITModule,

    /// The runtime functions available to the JIT.
    functions: RuntimeFunctions,

    /// (debugging) Storage for writting the current IL to after compilation.
    /// If `None`, no IL will be written.
    pub il_dump: Option<String>,

    /// Number of times we hit the fast lookup table.
    pub jit_hit: u64,

    /// Number of times we missed the fast lookup table.
    pub jit_miss: u64,

    /// Cached JIT functions, shared block-id bases, and optimization tiers indexed by entrypoint.
    pub entry_points: EntryTable,

    /// 4-way set-associative, 128-byte cache-line aligned fast lookup table (2 MiB total).
    active: Box<[FastSet; FAST_LOOKUP_SETS]>,
    generation: u32,

    /// Keeps track of the guest entry points of all code compiled by the JIT.
    compiled: Vec<Vec<BlockKey>>,

    /// A mapping from `block_id` to the compilation group it is a part of.
    block_mapping: HashMap<usize, usize>,

    /// Number of dead compilation units.
    pub dead: usize,

    /// A list of declared functions (id, size, guest addrs) used for debugging.
    declared_functions: Vec<(FuncId, u32, Vec<BlockKey>)>,
}

/// Default address to fill the fast lookup table with which does not match any valid address (this
/// will normally be in a `hole' in memory). The bottom bits are randomized to catch bugs.
const INVALID_JUMP_TARGET: u64 = 0x8fff_ffff_45a3_6277;
const TIER1_PROMOTE_HITS: u16 = 12;
const TIER2_PROMOTE_HITS: u16 = 128;

#[derive(Clone, Copy)]
#[repr(C)]
struct FastEntry {
    vaddr: u64,
    /// Packed `((generation as u64) << 8) | (isa_mode as u64)` so a single 16-byte `ldp` +
    /// two comparisons validate `(vaddr, generation, isa_mode)` together.
    gen_mode: u64,
    entry: JitFunction,
    base: u32,
    hits: u16,
    tier: u8,
    _pad: u8,
}

#[derive(Clone, Copy)]
#[repr(C, align(128))]
struct FastSet([FastEntry; FAST_LOOKUP_WAYS]);

const _: () = {
    assert!(std::mem::size_of::<FastEntry>() == 32);
    assert!(std::mem::size_of::<FastSet>() == 128);
};

const INITIAL_LOOKUP_TABLE_VALUE: FastEntry = FastEntry {
    vaddr: INVALID_JUMP_TARGET,
    gen_mode: 0,
    entry: runtime::bad_lookup_error,
    base: 0,
    hits: 0,
    tier: 2,
    _pad: 0,
};

const INITIAL_LOOKUP_SET: FastSet = FastSet([INITIAL_LOOKUP_TABLE_VALUE; FAST_LOOKUP_WAYS]);

impl JIT {
    pub fn new(cpu: &icicle_cpu::Cpu) -> Self { Self::new_for_image(cpu, false) }
    pub fn new_for_image(cpu: &icicle_cpu::Cpu, portable: bool) -> Self {
        let opt_level = if portable {
            "speed".to_owned()
        } else {
            std::env::var("OPT_LEVEL").unwrap_or_else(|_| "none".to_string())
        };
        let allocator = if portable { "backtracking" } else { "single_pass" };
        let use_egraphs = std::env::var("CRANELIFT_USE_EGRAPHS")
            .ok()
            .map_or(true, |v| v != "false" && v != "0");
        Self::new_with_options(cpu, &opt_level, allocator, use_egraphs, portable)
    }
    pub fn new_with_options(
        cpu: &icicle_cpu::Cpu,
        opt_level: &str,
        allocator: &str,
        use_egraphs: bool,
        portable: bool,
    ) -> Self {
        Self::new_with_translator_options(cpu, opt_level, allocator, use_egraphs, portable, true)
    }

    pub fn new_with_translator_options(
        cpu: &icicle_cpu::Cpu,
        opt_level: &str,
        allocator: &str,
        use_egraphs: bool,
        portable: bool,
        flush_before_mem: bool,
    ) -> Self {
        let endianness = match cpu.arch.sleigh.big_endian {
            false => Endianness::Little,
            true => Endianness::Big,
        };

        let (module, functions) =
            init_module_with_options(endianness, opt_level, allocator, use_egraphs, portable);
        let mut translator_ctx = TranslatorCtx::new(&cpu);
        if !flush_before_mem {
            translator_ctx.flags.remove(TranslatorFlags::FLUSH_BEFORE_MEM);
        }
        if std::env::var_os("ICICLE_ALWAYS_FLUSH_VARS").is_some() {
            translator_ctx.flags.set(TranslatorFlags::ALWAYS_FLUSH_VARS, true);
        }
        translator_ctx.flags.set(
            TranslatorFlags::DISABLE_JIT_MEM,
            std::env::var_os("ICICLE_DISABLE_JIT_MEM").is_some(),
        );
        translator_ctx.flags.set(
            TranslatorFlags::ENABLE_SHADOW_STACK,
            cpu.shadow_stack_state != icicle_cpu::cpu::ShadowStackState::Disabled,
        );

        Self {
            image: None,
            native_image: None,
            fallback_images: Vec::new(),
            portable,
            endianness,
            builder_ctx: FunctionBuilderContext::new(),
            code_ctx: cranelift_codegen::Context::new(),
            translator_ctx,
            module,
            functions,
            il_dump: None,
            jit_hit: 0,
            jit_miss: 0,
            // Exploit the fact that `vec![]` has a specialized implementation using `#[rustc_box]`
            generation: 1,
            active: vec![INITIAL_LOOKUP_SET; FAST_LOOKUP_SETS]
                .into_boxed_slice()
                .try_into()
                .ok()
                .unwrap(),
            compiled: vec![],
            entry_points: EntryTable::new(),
            block_mapping: HashMap::new(),
            dead: 0,
            declared_functions: vec![],
        }
    }

    pub fn clear(&mut self) {
        tracing::debug!("clearing JIT");

        self.code_ctx.clear();
        self.clear_fast_lookup();
        self.compiled.clear();
        self.entry_points.clear();
        self.block_mapping.clear();
        self.dead = 0;
        self.declared_functions.clear();
    }

    /// Fully clear and re-initialize that state of the JIT.
    ///
    /// # Safety
    ///
    /// This invalidates any references to the JITed functions.
    ///
    /// @fixme: Prevent any references to JITed functions from occuring outside of the JIT.
    pub unsafe fn reset(&mut self) {
        self.clear();

        // Redefine a new module
        let (mut module, functions) = init_module(self.endianness, self.portable);
        self.image = None;
        std::mem::swap(&mut self.module, &mut module);
        self.functions = functions;

        // Destroy the old module
        module.free_memory();
    }

    /// Releases the memory backing all code generated by this JIT.
    ///
    /// # Safety
    ///
    /// No function returned by this JIT may be called afterwards.
    pub unsafe fn free(self) {
        self.module.free_memory();
    }

    /// Returns whether we should purge the jit cache.
    pub fn should_purge(&self) -> bool {
        // Currently we purge when more than half the blocks are dead or over a fixed threshold.
        self.dead > self.entry_points.len() / 2 || self.dead > 0x1000
    }

    /// Invalidates any generated code that references the specified block.
    pub fn invalidate(&mut self, block_id: usize) {
        if let Some(&id) = self.block_mapping.get(&block_id) {
            for &entry in &self.compiled[id] {
                let set = &mut self.active[Self::lookup_set(entry.vaddr)].0;
                for slot in set.iter_mut() {
                    if slot.vaddr == entry.vaddr && (slot.gen_mode & 0xff) == (entry.isa_mode & 0xff) {
                        *slot = INITIAL_LOOKUP_TABLE_VALUE;
                    }
                }
                self.entry_points.remove(&entry);
                self.dead += 1;
            }
        }
    }

    #[inline(always)]
    pub fn lookup_set(addr: u64) -> usize {
        // Shift out Thumb alignment bit 0 and fold upper address bits to prevent 64 KiB
        // direct-mapped stride aliasing across dyld_shared_cache dylibs.
        (((addr >> 1) ^ (addr >> 15)) as usize) & (FAST_LOOKUP_SETS - 1)
    }

    #[inline(always)]
    fn pack_gen_mode(generation: u32, isa_mode: u64) -> u64 {
        (u64::from(generation) << 8) | (isa_mode & 0xff)
    }

    #[inline(always)]
    fn finish_fast_hit(slot: &mut FastEntry) -> (JitFunction, u64, u8) {
        let entry = slot.entry;
        let base = slot.base as u64;
        if slot.tier >= 2 {
            return (entry, base, 0);
        }
        if slot.hits > 1 {
            slot.hits -= 1;
            return (entry, base, 0);
        }
        let promote = slot.tier + 1;
        slot.tier = 2;
        slot.hits = 0;
        (entry, base, promote)
    }

    #[inline(always)]
    pub fn lookup_fast(&mut self, key: BlockKey) -> Option<(JitFunction, u64, u8)> {
        let gen_mode = Self::pack_gen_mode(self.generation, key.isa_mode);
        let ways = &mut self.active[Self::lookup_set(key.vaddr)].0;
        if ways[0].vaddr == key.vaddr && ways[0].gen_mode == gen_mode {
            return Some(Self::finish_fast_hit(&mut ways[0]));
        }
        if ways[1].vaddr == key.vaddr && ways[1].gen_mode == gen_mode {
            ways.swap(0, 1);
            return Some(Self::finish_fast_hit(&mut ways[0]));
        }
        if ways[2].vaddr == key.vaddr && ways[2].gen_mode == gen_mode {
            ways.swap(0, 2);
            return Some(Self::finish_fast_hit(&mut ways[0]));
        }
        if ways[3].vaddr == key.vaddr && ways[3].gen_mode == gen_mode {
            ways.swap(0, 3);
            return Some(Self::finish_fast_hit(&mut ways[0]));
        }
        None
    }

    /// Single-map reload path for `lookup_fast` misses on already-compiled blocks.
    #[inline]
    pub fn reload_fast_lookup(&mut self, key: BlockKey) -> Option<CompiledEntry> {
        let compiled = self.entry_points.get_entry(&key)?;
        self.insert_fast_entry(key, compiled.entry, compiled.base, compiled.tier);
        Some(compiled)
    }

    /// The block-id base that must be passed when calling the entry point registered for `key`.
    pub fn entry_base(&self, key: BlockKey) -> u64 {
        self.entry_points.get_entry(&key).map_or(0, |e| u64::from(e.base))
    }

    pub fn entry_tier(&self, key: BlockKey) -> u8 {
        self.entry_points.get_entry(&key).map_or(2, |e| e.tier)
    }

    pub fn add_fast_lookup(&mut self, key: BlockKey, entry: JitFunction) {
        let (base, tier) = self
            .entry_points
            .get_entry(&key)
            .map_or((0, 2), |e| (e.base, e.tier));
        self.insert_fast_entry(key, entry, base, tier);
    }

    pub fn add_fast_lookup_tiered(&mut self, key: BlockKey, entry: JitFunction, tier: u8) {
        let base = self.entry_points.get_entry(&key).map_or(0, |e| e.base);
        self.insert_fast_entry(key, entry, base, tier);
    }

    fn insert_fast_entry(&mut self, key: BlockKey, entry: JitFunction, base: u32, tier: u8) {
        let hits = match tier {
            0 => TIER1_PROMOTE_HITS,
            1 => TIER2_PROMOTE_HITS,
            _ => 0,
        };
        let gen_mode = Self::pack_gen_mode(self.generation, key.isa_mode);
        let new_entry = FastEntry {
            vaddr: key.vaddr,
            gen_mode,
            entry,
            base,
            hits,
            tier,
            _pad: 0,
        };
        let ways = &mut self.active[Self::lookup_set(key.vaddr)].0;
        // Deduplicate in place if already live in this set, otherwise prefer a stale/empty slot.
        let mut target = FAST_LOOKUP_WAYS - 1;
        let mut first_stale = None;
        for (i, slot) in ways.iter().enumerate() {
            if slot.vaddr == key.vaddr && slot.gen_mode == gen_mode {
                target = i;
                first_stale = None;
                break;
            }
            if first_stale.is_none() && (slot.gen_mode >> 8) != u64::from(self.generation) {
                first_stale = Some(i);
            }
        }
        if let Some(stale) = first_stale {
            target = stale;
        }
        for i in (1..=target).rev() {
            ways[i] = ways[i - 1];
        }
        ways[0] = new_entry;
    }

    pub fn remove_fast_lookup(&mut self, addr: u64) {
        let ways = &mut self.active[Self::lookup_set(addr)].0;
        for slot in ways.iter_mut() {
            if slot.vaddr == addr {
                *slot = INITIAL_LOOKUP_TABLE_VALUE;
            }
        }
    }

    pub fn clear_fast_lookup(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.active.fill(INITIAL_LOOKUP_SET);
            self.generation = 1;
        }
    }

    pub fn compile(&mut self, target: &CompilationTarget) -> ModuleResult<()> {
        let (func, _size) = self.translate_and_define(target, false)?;
        self.module.finalize_definitions()?;

        for entry in target.entry_points() {
            let jit_fn = self.get_jit_func(func);
            // Code compiled here embeds this VM's block ids (base = 0).
            if self
                .entry_points
                .insert_entry(entry, CompiledEntry { entry: jit_fn, base: 0, tier: 2 })
                .is_some()
            {
                self.dead += 1;
            }
            self.insert_fast_entry(entry, jit_fn, 0, 2);
        }
        let group_id = self.compiled.len();
        self.compiled.push(target.entry_points().collect());

        for (block_id, _) in target.iter() {
            self.block_mapping.insert(block_id, group_id);
        }

        Ok(())
    }

    /// Compiles one complete block group whose internal jump targets are indices into `blocks`.
    ///
    /// The generated code reports block ids relative to the start of the group, so it can be run
    /// by any VM holding an identical group, see [JitFunction]. Nothing is registered with this
    /// JIT; callers install the result with [JIT::install_shared].
    pub fn compile_shared(&mut self, blocks: &[IcicleBlock]) -> ModuleResult<JitFunction> {
        let targets: Vec<usize> = (0..blocks.len()).collect();
        let target = CompilationTarget::new(blocks, &targets);
        let (func, _size) = self.translate_and_define(&target, false)?;
        self.module.finalize_definitions()?;
        // Shared code is never looked up through this JIT's debug listing.
        self.declared_functions.pop();
        Ok(self.get_jit_func(func))
    }

    /// Registers `func`, compiled by another JIT with [JIT::compile_shared], as the code for
    /// `entry`. `blocks` are the ids of the group in this VM and `base` is the id of its first
    /// block. The entry takes part in lookup and invalidation exactly like locally compiled code.
    ///
    /// # Safety
    /// `func` must implement this group for the local CPU and the owning JIT must remain alive
    /// for as long as the entry can be called.
    pub unsafe fn install_shared(
        &mut self,
        entry: BlockKey,
        func: JitFunction,
        base: u32,
        blocks: std::ops::Range<usize>,
    ) {
        unsafe { self.install_shared_tiered(entry, func, base, blocks, 2) };
    }

    pub unsafe fn install_shared_tiered(
        &mut self,
        entry: BlockKey,
        func: JitFunction,
        base: u32,
        blocks: std::ops::Range<usize>,
        tier: u8,
    ) {
        if self
            .entry_points
            .insert_entry(entry, CompiledEntry { entry: func, base, tier })
            .is_some()
        {
            self.dead += 1;
        }
        self.insert_fast_entry(entry, func, base, tier);

        let group_id = self.compiled.len();
        self.compiled.push(vec![entry]);
        for block_id in blocks {
            self.block_mapping.insert(block_id, group_id);
        }
    }

    /// Upgrade an already-installed shared entry from a lower tier (e.g. Tier-0 -> Tier-1)
    /// without overwriting a Tier-2 superblock.
    pub fn upgrade_shared_entry(&mut self, entry: BlockKey, func: JitFunction, base: u32, tier: u8) {
        let Some(cur) = self.entry_points.get_entry(&entry) else {
            return;
        };
        if cur.tier >= tier {
            return;
        }
        self.entry_points
            .insert_entry(entry, CompiledEntry { entry: func, base, tier });
        self.insert_fast_entry(entry, func, base, tier);
    }

    /// Install a VM-local superblock (block_base = 0) covering multiple entry points and block IDs.
    pub fn install_superblock(&mut self, entries: &[BlockKey], block_ids: &[usize], func: JitFunction) {
        let group_id = self.compiled.len();
        self.compiled.push(entries.to_vec());
        for &entry in entries {
            self.entry_points
                .insert_entry(entry, CompiledEntry { entry: func, base: 0, tier: 2 });
            self.insert_fast_entry(entry, func, 0, 2);
        }
        for &block_id in block_ids {
            self.block_mapping.insert(block_id, group_id);
        }
    }

    pub fn compile_debug(
        &mut self,
        target: &CompilationTarget,
    ) -> ModuleResult<(JitFunction, u32, String, String)> {
        self.il_dump = Some(String::new());
        let (func, size) = self.translate_and_define(target, true)?;

        let disasm = self
            .code_ctx
            .compiled_code()
            .as_ref()
            .and_then(|x| x.vcode.clone())
            .unwrap_or_else(|| "unknown".into());

        self.module.finalize_definitions()?;
        let jit_fn = self.get_jit_func(func);

        Ok((jit_fn, size, self.il_dump.take().unwrap(), disasm))
    }

    fn get_jit_func(&self, func: FuncId) -> JitFunction {
        let fn_ptr = self.module.get_finalized_function(func);
        // Safety: the finalized function is expected to be generated correctly.
        unsafe { std::mem::transmute(fn_ptr) }
    }

    fn translate_target(&mut self, target: &CompilationTarget, want_disasm: bool) {
        self.module.clear_context(&mut self.code_ctx);
        self.code_ctx.want_disasm = want_disasm;
        for region in translate::ALL_REGIONS {
            self.code_ctx.func.dfg.alias_regions.push(region.clone());
        }

        let mut builder = FunctionBuilder::new(&mut self.code_ctx.func, &mut self.builder_ctx);

        // Declare all blocks that we are compiling as part of this function.
        self.translator_ctx.clear();
        for (id, guest_block) in target.iter() {
            self.translator_ctx.declare_block(&mut builder, id, guest_block);
        }

        translate::translate(
            &mut self.module,
            builder,
            &mut self.translator_ctx,
            &self.functions,
            target,
        );

        if let Some(out) = &mut self.il_dump {
            *out = debug::debug_il(&self.code_ctx, target);
        }

    }

    pub fn prepare_code(&mut self, blocks: &[IcicleBlock]) -> ModuleResult<PreparedCode> {
        let ids: Vec<_> = (0..blocks.len()).collect();
        self.prepare_target(&CompilationTarget::new(blocks, &ids))
    }

    pub fn prepare_superblock(&mut self, blocks: &[(usize, IcicleBlock)]) -> ModuleResult<PreparedCode> {
        self.prepare_target(&CompilationTarget::from_pairs(blocks))
    }

    fn prepare_target(&mut self, target: &CompilationTarget) -> ModuleResult<PreparedCode> {
        self.translate_target(target, false);
        self.code_ctx.compile(self.module.isa(), &mut Default::default())?;
        let compiled = self.code_ctx.compiled_code().unwrap();
        let func = &self.code_ctx.func;
        let placeholder = FuncId::from_u32(0);
        let relocs = compiled.buffer.relocs().iter().map(|r| cranelift_module::ModuleReloc::from_mach_reloc(r, func, placeholder)).collect();
        Ok(PreparedCode { signature: func.signature.clone(), bytes: compiled.code_buffer().to_vec(), alignment: compiled.buffer.alignment.into(), relocs })
    }
    pub fn link_prepared(&mut self, mut code: PreparedCode) -> ModuleResult<JitFunction> {
        let func = self.module.declare_anonymous_function(&code.signature)?;
        for r in &mut code.relocs {
            if let cranelift_module::ModuleRelocTarget::FunctionOffset(id, _) = &mut r.name { *id = func; }
        }
        self.module.define_function_bytes(func, code.alignment, &code.bytes, &code.relocs)?;
        self.module.finalize_definitions()?;
        Ok(self.get_jit_func(func))
    }

    /// Link a batch of prepared functions with a single `finalize_definitions()` call,
    /// amortizing `mprotect` / `icache_invalidate` overhead on Apple Silicon.
    pub fn link_prepared_batch(&mut self, codes: Vec<PreparedCode>) -> Vec<Option<JitFunction>> {
        let mut func_ids = Vec::with_capacity(codes.len());
        let mut any = false;
        for mut code in codes {
            let defined = self.module.declare_anonymous_function(&code.signature).and_then(|func| {
                for r in &mut code.relocs {
                    if let cranelift_module::ModuleRelocTarget::FunctionOffset(id, _) = &mut r.name {
                        *id = func;
                    }
                }
                self.module.define_function_bytes(func, code.alignment, &code.bytes, &code.relocs)?;
                Ok(func)
            });
            match defined {
                Ok(id) => {
                    any = true;
                    func_ids.push(Some(id));
                }
                Err(_) => func_ids.push(None),
            }
        }
        if !any {
            return vec![None; func_ids.len()];
        }
        if self.module.finalize_definitions().is_err() {
            return vec![None; func_ids.len()];
        }
        func_ids
            .into_iter()
            .map(|id| id.map(|f| self.get_jit_func(f)))
            .collect()
    }

    /// Translate the pending blocks to Cranelift IR function, and define it in the module.
    fn translate_and_define(
        &mut self,
        target: &CompilationTarget,
        want_disasm: bool,
    ) -> ModuleResult<(FuncId, u32)> {
        self.translate_target(target, want_disasm);
        let func = self.module.declare_anonymous_function(&self.code_ctx.func.signature)?;
        self.module.define_function(func, &mut self.code_ctx).inspect_err(|_| {
            let entry = target.iter().find_map(|(_, block)| block.entry).map_or(0x0, |x| x.vaddr);
            std::fs::write(
                format!("failed_function_{entry:#0x}.clif"),
                debug::debug_il(&self.code_ctx, target),
            )
            .unwrap();
        })?;
        let size = self.code_ctx.compiled_code().unwrap().code_info().total_size;

        let entry_points = target.entry_points().collect();
        self.declared_functions.push((func, size, entry_points));

        Ok((func, size))
    }

    #[cfg(target_os = "linux")]
    pub fn dump_jit_mapping(
        &self,
        path: &std::path::Path,
        debug_info: &icicle_cpu::debug_info::DebugInfo,
    ) -> std::io::Result<()> {
        use std::io::Write;

        let jitdump_filename = format!("./jit-{}.dump", std::process::id());

        const EM_X86_64: u32 = 62;

        let e_machine = match self.module.isa().triple().architecture {
            target_lexicon::Architecture::X86_64 => EM_X86_64,
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "Unsupported architecture for JIT mapping",
                ));
            }
        };

        let mut jitdump_file =
            wasmtime_jit_debug::perf_jitdump::JitDumpFile::new(jitdump_filename, e_machine)?;

        let mut writer = std::io::BufWriter::new(std::fs::File::create(path)?);
        for (func_id, size, guest_addresses) in &self.declared_functions {
            let host_addr = self.get_jit_func(*func_id);
            for guest_addr in guest_addresses {
                writeln!(writer, "{func_id},{host_addr:#p},{:#x}", guest_addr.vaddr)?;
            }

            // @fixme: add support for symbolizing relocated targets.
            let name = match debug_info
                .symbolize_addr(guest_addresses[0].vaddr)
                .and_then(|x| x.label())
            {
                Some(label) => format!("{label}: {guest_addresses:x?}"),
                None => format!("{guest_addresses:x?}"),
            };
            let timestamp = jitdump_file.get_time_stamp();
            let pid = std::process::id();
            let tid = 0;
            // Safety: Cranelift produces valid start/len values for the generated code.
            let code = unsafe { std::slice::from_raw_parts(host_addr as *mut u8, *size as usize) };
            jitdump_file.dump_code_load_record(&name, code, timestamp, pid, tid)?;
        }

        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    pub fn dump_jit_mapping(
        &self,
        path: &std::path::Path,
        _debug_info: &icicle_cpu::debug_info::DebugInfo,
    ) -> std::io::Result<()> {
        use std::io::Write;

        let mut writer = std::io::BufWriter::new(std::fs::File::create(path)?);
        for (func_id, _size, guest_addresses) in &self.declared_functions {
            let host_addr = self.get_jit_func(*func_id);
            for guest_addr in guest_addresses {
                writeln!(writer, "{func_id},{host_addr:#p},{:#x}", guest_addr.vaddr)?;
            }
        }

        Ok(())
    }
}

fn init_module(endianness: Endianness, portable: bool) -> (JITModule, RuntimeFunctions) {
    let opt_level = if portable {
        "speed".to_owned()
    } else {
        std::env::var("OPT_LEVEL").unwrap_or_else(|_| "none".to_string())
    };
    let allocator = if portable { "backtracking" } else { "single_pass" };
    let use_egraphs = std::env::var("CRANELIFT_USE_EGRAPHS")
        .ok()
        .map_or(true, |v| v != "false" && v != "0");
    init_module_with_options(endianness, &opt_level, allocator, use_egraphs, portable)
}

fn init_module_with_options(
    endianness: Endianness,
    opt_level: &str,
    allocator: &str,
    use_egraphs: bool,
    portable: bool,
) -> (JITModule, RuntimeFunctions) {
    let mut flag_builder = cranelift_codegen::settings::builder();

    // We will never relocate the JITed code, so we don't use position-independent-code to avoid
    // needing a GOT. (Note: this currently has a minimal impact on performance).
    flag_builder.set("is_pic", "false").unwrap();

    // Always enable frame pointers to make debugging easier.
    flag_builder.set("preserve_frame_pointers", "true").unwrap();

    if let Ok(value) = std::env::var("ICICLE_ENABLE_JIT_VERIFIER") {
        flag_builder.set("enable_verifier", &value).unwrap();
    }
    else {
        // The JIT verifier is quite slow, so disable it by default
        flag_builder.set("enable_verifier", "false").unwrap();
    }

    flag_builder.set("opt_level", opt_level).unwrap();
    flag_builder.set("regalloc_algorithm", allocator).unwrap();
    if !use_egraphs {
        let _ = flag_builder.set("use_egraphs", "false");
    }

    let flags = settings::Flags::new(flag_builder);
    tracing::trace!("cranelift flags: {}", flags.to_string());

    let isa_builder = cranelift_native::builder_with_options(!portable).expect("host machine is not supported");
    let isa = isa_builder.finish(flags).expect("failed to create isa");
    let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());

    macro_rules! define_fn_symbol {
        ($func:path) => {{ define_fn_symbol!(stringify!($func), $func) }};
        ($name:expr, $func:path) => {{
            builder.symbol($name, $func as *const u8);
        }};
    }

    define_fn_symbol!("load8", runtime::load8);
    define_fn_symbol!("store8", runtime::store8);
    match endianness {
        Endianness::Big => {
            define_fn_symbol!("load16", runtime::load16be);
            define_fn_symbol!("load32", runtime::load32be);
            define_fn_symbol!("load64", runtime::load64be);
            define_fn_symbol!("load128", runtime::load128be);

            define_fn_symbol!("store16", runtime::store16be);
            define_fn_symbol!("store32", runtime::store32be);
            define_fn_symbol!("store64", runtime::store64be);
            define_fn_symbol!("store128", runtime::store128be);
        }
        Endianness::Little => {
            define_fn_symbol!("load16", runtime::load16le);
            define_fn_symbol!("load32", runtime::load32le);
            define_fn_symbol!("load64", runtime::load64le);
            define_fn_symbol!("load128", runtime::load128le);

            define_fn_symbol!("store16", runtime::store16le);
            define_fn_symbol!("store32", runtime::store32le);
            define_fn_symbol!("store64", runtime::store64le);
            define_fn_symbol!("store128", runtime::store128le);
        }
    }

    define_fn_symbol!(runtime::push_shadow_stack);
    define_fn_symbol!(runtime::pop_shadow_stack);
    define_fn_symbol!(runtime::run_interpreter);

    let mut module = JITModule::new(builder);
    tracing::debug!(
        "JIT module created with isa={:?}, calling conv={:?}",
        module.isa(),
        module.isa().default_call_conv()
    );

    let functions =
        declare_runtime_functions(&mut module).expect("Failed to declared runtime functions");

    (module, functions)
}

fn declare_runtime_functions(module: &mut JITModule) -> ModuleResult<RuntimeFunctions> {
    use types::{I8, I16, I32, I64};

    let call_conv = module.isa().default_call_conv();

    macro_rules! import_fn {
        ($name:expr, ($($arg_ty:expr),*) -> ($($ret_ty:expr),*)) => {{
            let mut sig = Signature::new(call_conv);
            for arg in &[$($arg_ty),*] {
                sig.params.push(AbiParam::new(*arg));
            }
            for ret in &[$($ret_ty),*] {
                sig.returns.push(AbiParam::new(*ret));
            }
            module.declare_function($name, Linkage::Import, &sig)?
        }};
    }

    Ok(RuntimeFunctions {
        mmu: MemHandler {
            load8: import_fn!("load8", (I64, I64) -> (I8)),
            load16: import_fn!("load16", (I64, I64) -> (I16)),
            load32: import_fn!("load32", (I64, I64) -> (I32)),
            load64: import_fn!("load64", (I64, I64) -> (I64)),
            load128: import_fn!("load128", (I64, I64, I64) -> ()),

            store8: import_fn!("store8", (I64, I64, I8) -> ()),
            store16: import_fn!("store16", (I64, I64, I16) -> ()),
            store32: import_fn!("store32", (I64, I64, I32) -> ()),
            store64: import_fn!("store64", (I64, I64, I64) -> ()),
            store128: import_fn!("store128", (I64, I64, I64, I64) -> ()),
        },

        push_shadow_stack: import_fn!("runtime::push_shadow_stack", (I64, I64) -> ()),
        pop_shadow_stack: import_fn!("runtime::pop_shadow_stack", (I64, I64) -> ()),

        run_interpreter: import_fn!("runtime::run_interpreter", (I64, I64, I64, I64, I64) -> ()),

        hook_signature: {
            let mut sig = Signature::new(call_conv);
            sig.params.push(AbiParam::new(I64)); // cpu_ptr
            sig.params.push(AbiParam::new(I64)); // pc
            sig.params.push(AbiParam::new(I64)); // data_ptr
            sig
        },
    })
}
