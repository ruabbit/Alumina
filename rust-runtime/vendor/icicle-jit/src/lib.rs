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

pub struct CompilationTarget<'a> {
    pub blocks: &'a [IcicleBlock],
    pub targets: &'a [usize],
}

impl<'a> CompilationTarget<'a> {
    pub fn new(blocks: &'a [IcicleBlock], targets: &'a [usize]) -> Self {
        Self { blocks, targets }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (usize, &IcicleBlock)> {
        self.targets.iter().copied().map(|id| (id, &self.blocks[id]))
    }

    pub(crate) fn entry_points(&self) -> impl Iterator<Item = BlockKey> + '_ {
        self.targets.iter().copied().filter_map(|id| self.blocks[id].entry)
    }
}

const FAST_LOOKUP_TABLE_SIZE: usize = 0x10000;

/// Relocatable code produced by another compiler in this process for the same CPU layout.
/// Private fields keep executable input inside this crate's code generator.
#[derive(Clone)]
pub struct PreparedCode {
    signature: Signature,
    bytes: Vec<u8>,
    alignment: u64,
    relocs: Vec<cranelift_module::ModuleReloc>,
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

    /// Cached JIT functions indexed by entrypoint.
    pub entry_points: HashMap<BlockKey, JitFunction>,

    /// The block-id base for entry points whose code came from [JIT::install_shared]. Entries
    /// compiled by this JIT are absent and use a base of zero.
    entry_base: HashMap<BlockKey, u32>,

    /// The JIT functions (with generation and block-id base) for each address that are currently
    /// active.
    active: Box<[(BlockKey, JitFunction, u32, u32); FAST_LOOKUP_TABLE_SIZE]>,
    generation:u32,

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

const INITIAL_LOOKUP_TABLE_VALUE: (BlockKey, JitFunction, u32, u32) =
    (BlockKey{vaddr:INVALID_JUMP_TARGET,isa_mode:0},runtime::bad_lookup_error,0,0);

impl JIT {
    pub fn new(cpu: &icicle_cpu::Cpu) -> Self { Self::new_for_image(cpu, false) }
    pub fn new_for_image(cpu: &icicle_cpu::Cpu, portable: bool) -> Self {
        let endianness = match cpu.arch.sleigh.big_endian {
            false => Endianness::Little,
            true => Endianness::Big,
        };

        let (module, functions) = init_module(endianness, portable);
        let mut translator_ctx = TranslatorCtx::new(&cpu);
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
            generation:1,
            active: vec![INITIAL_LOOKUP_TABLE_VALUE; FAST_LOOKUP_TABLE_SIZE]
                .into_boxed_slice()
                .try_into()
                .ok()
                .unwrap(),
            compiled: vec![],
            entry_points: HashMap::new(),
            entry_base: HashMap::new(),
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
        self.entry_base.clear();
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
                self.active[Self::lookup_key(entry.vaddr)] = INITIAL_LOOKUP_TABLE_VALUE;
                self.entry_points.remove(&entry);
                self.entry_base.remove(&entry);
                self.dead += 1;
            }
        }
    }

    #[inline(always)]
    fn lookup_key(addr: u64) -> usize {
        addr as usize % FAST_LOOKUP_TABLE_SIZE
    }

    #[inline(always)]
    pub fn lookup_fast(&self, key: BlockKey) -> Option<(JitFunction, u64)> {
        let (cached, entry, generation, base) = self.active[Self::lookup_key(key.vaddr)];
        if generation==self.generation && cached==key { Some((entry, base as u64)) } else { None }
    }

    /// The block-id base that must be passed when calling the entry point registered for `key`.
    pub fn entry_base(&self, key: BlockKey) -> u64 {
        self.entry_base.get(&key).map_or(0, |base| *base as u64)
    }

    pub fn add_fast_lookup(&mut self, key: BlockKey, entry: JitFunction) {
        let base = self.entry_base.get(&key).copied().unwrap_or(0);
        self.active[Self::lookup_key(key.vaddr)] = (key, entry, self.generation, base);
    }

    pub fn remove_fast_lookup(&mut self, addr: u64) {
        self.active[Self::lookup_key(addr)] = INITIAL_LOOKUP_TABLE_VALUE;
    }

    pub fn clear_fast_lookup(&mut self) {
        self.generation=self.generation.wrapping_add(1);
        if self.generation==0 {self.active.fill(INITIAL_LOOKUP_TABLE_VALUE);self.generation=1;}
    }

    pub fn compile(&mut self, target: &CompilationTarget) -> ModuleResult<()> {
        let (func, _size) = self.translate_and_define(target, false)?;
        self.module.finalize_definitions()?;

        for entry in target.entry_points() {
            let jit_fn = self.get_jit_func(func);
            if self.entry_points.insert(entry, jit_fn).is_some() {
                self.dead += 1;
            }
            // Code compiled here embeds this VM's block ids.
            self.entry_base.remove(&entry);
            self.add_fast_lookup(entry,jit_fn);
        }
        let group_id = self.compiled.len();
        self.compiled.push(target.entry_points().collect());

        for &block_id in target.targets {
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
        if self.entry_points.insert(entry, func).is_some() {
            self.dead += 1;
        }
        self.entry_base.insert(entry, base);
        self.add_fast_lookup(entry, func);

        let group_id = self.compiled.len();
        self.compiled.push(vec![entry]);
        for block_id in blocks {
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
        self.translate_target(&CompilationTarget::new(blocks, &ids), false);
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

    let opt_level = if portable { "speed".to_owned() } else { std::env::var("OPT_LEVEL").unwrap_or_else(|_| "none".to_string()) };
    flag_builder.set("opt_level", &opt_level).unwrap();
    // Offline compilation can spend time reducing register spills in frequently reused native code.
    let allocator = if portable { "backtracking" } else { "single_pass" };
    flag_builder.set("regalloc_algorithm", allocator).unwrap();

    // Enable e-graph optimizations in Cranelift
    //
    // Note: default is true.
    if let Ok(value) = std::env::var("CRANELIFT_USE_EGRAPHS") {
        flag_builder.set("use_egraphs", &value).unwrap();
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
