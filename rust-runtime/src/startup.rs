use crate::{machine::Machine, macho};
use icicle_vm::{PreparedLift, SharedLifts, VmTemplate, cpu::mem::perm};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};
const HINTS: &[u8] = include_bytes!("../resources/boot-translation-hints.bin");
pub struct Pool {
    cancel: Arc<AtomicBool>,
    receiver: Option<Receiver<Vec<PreparedLift>>>,
    workers: Vec<thread::JoinHandle<()>>,
}
impl Pool {
    pub fn start(
        template: Arc<VmTemplate>,
        file: Arc<[u8]>,
        ranges: Vec<(u32, u64, usize)>,
    ) -> Self {
        let (send, rx) = mpsc::sync_channel(16);
        let cursor = Arc::new(AtomicUsize::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let mut workers = vec![];
        let count = thread::available_parallelism()
            .map_or(1, |n| n.get())
            .saturating_sub(1)
            .min(4);
        for i in 0..count {
            let (send, cursor, cancel, file, template, ranges) = (
                send.clone(),
                cursor.clone(),
                cancel.clone(),
                file.clone(),
                template.clone(),
                ranges.clone(),
            );
            let run = move || -> anyhow::Result<()> {
                let mut vm = template.instantiate(&Machine::cpu_config(true))?;
                crate::neon::install(&mut vm);
                let lifts = SharedLifts::default();
                for &(addr, size, _) in &ranges {
                    vm.share_text(u64::from(addr)..u64::from(addr) + size, &lifts);
                }
                vm.cpu.mem.set_capacity(65536);
                let mut pages = HashSet::new();
                loop {
                    let start = cursor.fetch_add(64 * 4, Ordering::Relaxed);
                    let Some(window) = HINTS.get(start..HINTS.len().min(start + 64 * 4)) else {
                        break;
                    };
                    if window.is_empty() {
                        break;
                    }
                    let mut batch = Vec::with_capacity(64);
                    for item in window.chunks_exact(4) {
                        if cancel.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        let value = u32::from_le_bytes(item.try_into().unwrap());
                        let addr = value & 0x7fff_fffe;
                        let Some(&(lo, size, offset)) = ranges.iter().find(|&&(lo, size, _)| {
                            (u64::from(lo)..u64::from(lo) + size).contains(&u64::from(addr))
                        }) else {
                            continue;
                        };
                        let end = u64::from(lo) + size;
                        if lo % 4096 != 0 {
                            continue;
                        }
                        // A group has at most 128 ARM instructions. The next page is
                        // needed only for a group starting near a page boundary.
                        let first = addr & !4095;
                        for page in (u64::from(first)..end.min(u64::from(addr) + 512)).step_by(4096)
                        {
                            if !pages.insert(page) {
                                continue;
                            }
                            let n = (end - page).min(4096);
                            let off = offset + (page - u64::from(lo)) as usize;
                            let bytes = file
                                .get(off..off + n as usize)
                                .ok_or_else(|| anyhow::anyhow!("short executable cache segment"))?;
                            macho::map(&mut vm.cpu, page as u32, n, 5)?;
                            macho::copy_in(&mut vm.cpu, page as u32, bytes, perm::NONE)?;
                        }
                        if let Some(group) = lifts.prepare_owned(
                            &mut vm,
                            addr.into(),
                            (value & 1) as u8,
                            value >> 31 != 0,
                        ) {
                            batch.push(group);
                        }
                    }
                    if send.send(batch).is_err() {
                        break;
                    }
                }
                Ok(())
            };
            match thread::Builder::new()
                .name(format!("ARM translator {i}"))
                .spawn(move || {
                    if let Err(e) = run() {
                        eprintln!("background translator: {e:#}")
                    }
                }) {
                Ok(worker) => workers.push(worker),
                Err(e) => eprintln!("background translator: {e}"),
            }
        }
        Self {
            cancel,
            receiver: Some(rx),
            workers,
        }
    }
    pub fn collect(&self, lifts: &SharedLifts) {
        if let Some(rx) = &self.receiver {
            for batch in rx.try_iter().take(4) {
                for entry in batch {
                    lifts.accept(entry);
                }
            }
        }
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.receiver.take();
        for worker in self.workers.drain(..) {
            if worker.join().is_err() {
                eprintln!("background translator stopped unexpectedly");
            }
        }
    }
}

const ARCHIVE: &[u8] = include_bytes!(env!("ARMV7_BUILT_ARCHIVE"));
pub fn has_bundled_archive() -> bool { !ARCHIVE.is_empty() }
const MACHINE_CODE: &[u8] = include_bytes!(env!("ARMV7_BUILT_IMAGE"));
fn specification_hash(spec: &std::path::Path) -> anyhow::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    fn walk(directory: &std::path::Path, hash: &mut Sha256) -> anyhow::Result<()> {
        let mut items = std::fs::read_dir(directory)?
            .map(|e| e.map(|v| v.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        items.sort();
        for item in items {
            if item.is_dir() {
                walk(&item, hash)?;
            } else {
                let bytes = std::fs::read(item)?;
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    walk(&spec.join("ARM"), &mut hash)?;
    Ok(hash.finalize().into())
}
pub fn install(
    lifts: &SharedLifts,
    cpu: &icicle_vm::cpu::Cpu,
    spec: &std::path::Path,
) -> anyhow::Result<()> {
    if let Some(path) = std::env::var_os("ARMV7_TRAIN_LIFTS") {
        lifts.record_to(std::fs::File::create_new(path)?);
        return Ok(());
    }
    if let Some(path) = std::env::var_os("ARMV7_RECORD_LIFT_MISSES") {
        lifts.record_to(std::fs::File::create_new(path)?);
    }
    if ARCHIVE.is_empty() {
        return Ok(());
    }
    if env!("ARMV7_MATCHING_LIFTER") != "yes"
        || specification_hash(spec)? != *include_bytes!("../translations/spec.sha256")
    {
        eprintln!("ARM lifter or instruction definitions changed; translating live instructions");
        return Ok(());
    }
    if ["ICICLE_ALWAYS_FLUSH_VARS", "ICICLE_DISABLE_JIT_MEM"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
    {
        return Ok(());
    }
    let identity = icicle_vm::NativeImage::identity(env!("ARMV7_COMPILER_BUILD"), cpu);
    if let Some(image) = icicle_vm::NativeImage::from_static(MACHINE_CODE, identity)? {
        let _ = icicle_vm::NativeImage::install_embedded(MACHINE_CODE, identity);
        lifts.use_native_image(image);
    } else if !MACHINE_CODE.is_empty() {
        eprintln!(
            "Native translation cache was built for a different compiler or ABI; compiling verified ARM blocks locally"
        );
    }
    lifts.use_archive(
        icicle_vm::LiftArchive::new(ARCHIVE)
            .ok_or_else(|| anyhow::anyhow!("invalid bundled ARM translations"))?,
    );
    Ok(())
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[derive(Clone, Debug, Default)]
pub struct DiskCacheStatus {
    pub valid: bool,
    pub precompiled: bool,
    pub groups: usize,
    pub native: usize,
    pub bytes: u64,
}

fn meta_compatible(saved: &serde_json::Value, expected: &serde_json::Value) -> bool {
    ["version", "identity", "spec", "lifter", "firmware"]
        .iter()
        .all(|k| saved.get(*k) == expected.get(*k))
}

fn disk_cache_meta(
    cpu: &icicle_vm::cpu::Cpu,
    spec: &std::path::Path,
    fingerprint: &str,
    precompiled: bool,
    counts: Option<(usize, usize)>,
) -> anyhow::Result<([u8; 32], serde_json::Value)> {
    let identity = icicle_vm::NativeImage::identity(env!("ARMV7_COMPILER_BUILD"), cpu);
    let spec_hash = specification_hash(spec)?;
    let mut meta = serde_json::json!({
        "version": 1,
        "identity": hex_bytes(&identity),
        "spec": hex_bytes(&spec_hash),
        "lifter": env!("ARMV7_LIFTER_HASH"),
        "firmware": fingerprint,
        "precompiled": precompiled,
    });
    if let Some((groups, native)) = counts
        && let Some(obj) = meta.as_object_mut()
    {
        obj.insert("groups".to_owned(), serde_json::json!(groups));
        obj.insert("native".to_owned(), serde_json::json!(native));
    }
    Ok((identity, meta))
}

pub fn inspect_disk_cache(cache_dir: &std::path::Path, fingerprint: &str) -> DiskCacheStatus {
    let meta_path = cache_dir.join("meta.json");
    let ir_path = cache_dir.join("lifts.ir");
    let native_path = cache_dir.join("native.bin");
    let Ok(raw) = std::fs::read_to_string(&meta_path) else {
        return DiskCacheStatus::default();
    };
    let Ok(meta) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return DiskCacheStatus::default();
    };
    let (Ok(ir_meta), Ok(native_meta)) = (std::fs::metadata(&ir_path), std::fs::metadata(&native_path)) else {
        return DiskCacheStatus::default();
    };
    let valid = meta.get("version").and_then(|v| v.as_u64()) == Some(1)
        && meta.get("lifter").and_then(|v| v.as_str()) == Some(env!("ARMV7_LIFTER_HASH"))
        && meta.get("firmware").and_then(|v| v.as_str()) == Some(fingerprint);
    if !valid {
        return DiskCacheStatus::default();
    }
    DiskCacheStatus {
        valid: true,
        precompiled: meta.get("precompiled").and_then(|v| v.as_bool()).unwrap_or(false),
        groups: meta.get("groups").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
        native: meta.get("native").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
        bytes: ir_meta.len().saturating_add(native_meta.len()),
    }
}

pub fn install_disk_cache(
    lifts: &SharedLifts,
    cpu: &icicle_vm::cpu::Cpu,
    spec: &std::path::Path,
    cache_dir: &std::path::Path,
    fingerprint: &str,
) -> anyhow::Result<bool> {
    if std::env::var_os("ALUMINA_DISABLE_JIT_CACHE").is_some()
        || ["ICICLE_ALWAYS_FLUSH_VARS", "ICICLE_DISABLE_JIT_MEM"]
            .iter()
            .any(|v| std::env::var_os(v).is_some())
    {
        return Ok(false);
    }
    lifts.enable_persistence(true);
    let meta_path = cache_dir.join("meta.json");
    let ir_path = cache_dir.join("lifts.ir");
    let native_path = cache_dir.join("native.bin");
    let Ok(saved_meta_raw) = std::fs::read_to_string(&meta_path) else {
        return Ok(false);
    };
    let Ok(saved_meta) = serde_json::from_str::<serde_json::Value>(&saved_meta_raw) else {
        return Ok(false);
    };
    let (identity, expected_meta) = disk_cache_meta(cpu, spec, fingerprint, false, None)?;
    if !meta_compatible(&saved_meta, &expected_meta) {
        return Ok(false);
    }
    let t0 = std::time::Instant::now();
    let Ok(ir_bytes) = std::fs::read(&ir_path) else {
        return Ok(false);
    };
    let Some(archive) = icicle_vm::LiftArchive::from_owned(ir_bytes) else {
        return Ok(false);
    };
    let Ok(native_bytes) = std::fs::read(&native_path) else {
        return Ok(false);
    };
    let Ok(Some(image)) =
        icicle_vm::NativeImage::from_bytes(std::sync::Arc::from(native_bytes), identity)
    else {
        return Ok(false);
    };
    let groups = archive.count();
    let native = image.native_count();
    lifts.use_native_image(image);
    lifts.use_archive(archive);
    if std::env::var_os("ARMV7_FRAME_TIMING").is_some()
        || std::env::var_os("ALUMINA_TRACE_JIT_CACHE").is_some()
    {
        eprintln!(
            "jit-cache loaded {groups} groups ({native} native) in {:.3}s from {}",
            t0.elapsed().as_secs_f64(),
            cache_dir.display()
        );
    }
    Ok(true)
}

const PRECOMPILED_SAVE_MIN_NATIVE: usize = 512;

pub fn write_precompiled_cache(
    cpu: &icicle_vm::cpu::Cpu,
    spec: &std::path::Path,
    cache_dir: &std::path::Path,
    fingerprint: &str,
    entries: Vec<icicle_vm::CompiledCacheEntry>,
) -> anyhow::Result<(usize, usize)> {
    let (identity, expected_meta) = disk_cache_meta(cpu, spec, fingerprint, true, None)?;
    let meta_path = cache_dir.join("meta.json");
    let ir_path = cache_dir.join("lifts.ir");
    let native_path = cache_dir.join("native.bin");
    // Merge an existing runtime warm cache so dynamic hot blocks stay preserved,
    // but rebuild cleanly when replacing an earlier precompiled cache.
    let merge_existing_warm = std::fs::read_to_string(&meta_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .is_some_and(|saved| {
            meta_compatible(&saved, &expected_meta)
                && !saved.get("precompiled").and_then(|v| v.as_bool()).unwrap_or(false)
        });
    let existing_archive = if merge_existing_warm {
        std::fs::read(&ir_path).ok().and_then(icicle_vm::LiftArchive::from_owned)
    } else {
        None
    };
    let existing_image = if merge_existing_warm {
        std::fs::read(&native_path)
            .ok()
            .and_then(|b| icicle_vm::NativeImage::from_bytes(std::sync::Arc::from(b), identity).ok().flatten())
    } else {
        None
    };
    std::fs::create_dir_all(cache_dir)?;
    let (groups, native) = SharedLifts::export_precompiled(
        existing_archive.as_ref(),
        existing_image.as_deref(),
        entries,
        &ir_path,
        &native_path,
        identity,
    )?;
    let (_, meta) = disk_cache_meta(cpu, spec, fingerprint, true, Some((groups, native)))?;
    let meta_tmp = cache_dir.join(format!("meta.{}.tmp", std::process::id()));
    std::fs::write(&meta_tmp, serde_json::to_vec_pretty(&meta)?)?;
    std::fs::rename(&meta_tmp, meta_path)?;
    Ok((groups, native))
}

pub fn save_disk_cache(
    lifts: &SharedLifts,
    cpu: &icicle_vm::cpu::Cpu,
    spec: &std::path::Path,
    cache_dir: &std::path::Path,
    fingerprint: &str,
) -> anyhow::Result<Option<(usize, usize)>> {
    if std::env::var_os("ALUMINA_DISABLE_JIT_CACHE").is_some()
        || ["ICICLE_ALWAYS_FLUSH_VARS", "ICICLE_DISABLE_JIT_MEM"]
            .iter()
            .any(|v| std::env::var_os(v).is_some())
    {
        return Ok(None);
    }
    let (dirty_lifts, dirty_native) = lifts.dirty_counts();
    let (resident, image_hits, async_hits, sync_compiles) = lifts.stats();
    let trace = std::env::var_os("ARMV7_FRAME_TIMING").is_some()
        || std::env::var_os("ALUMINA_TRACE_JIT_CACHE").is_some();
    if dirty_lifts == 0 && dirty_native == 0 {
        if trace {
            eprintln!(
                "jit-cache clean (resident={resident} image_hits={image_hits} async_hits={async_hits} sync_compiles={sync_compiles})"
            );
        }
        return Ok(None);
    }
    let t0 = std::time::Instant::now();
    let (identity, check_meta) = disk_cache_meta(cpu, spec, fingerprint, false, None)?;
    let was_precompiled = std::fs::read_to_string(cache_dir.join("meta.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .is_some_and(|saved| {
            meta_compatible(&saved, &check_meta)
                && saved.get("precompiled").and_then(|v| v.as_bool()).unwrap_or(false)
        });
    if was_precompiled && dirty_native < PRECOMPILED_SAVE_MIN_NATIVE {
        if trace {
            eprintln!(
                "jit-cache precompiled skip rewrite (dirty_lifts={dirty_lifts} dirty_native={dirty_native} resident={resident} image_hits={image_hits} async_hits={async_hits} sync_compiles={sync_compiles})"
            );
        }
        return Ok(None);
    }
    std::fs::create_dir_all(cache_dir)?;
    let ir_path = cache_dir.join("lifts.ir");
    let native_path = cache_dir.join("native.bin");
    let (groups, native) = lifts.export_cache(&ir_path, &native_path, identity)?;
    if groups == 0 {
        return Ok(None);
    }
    let (_, meta) = disk_cache_meta(cpu, spec, fingerprint, was_precompiled, Some((groups, native)))?;
    let meta_tmp = cache_dir.join(format!("meta.{}.tmp", std::process::id()));
    std::fs::write(&meta_tmp, serde_json::to_vec_pretty(&meta)?)?;
    std::fs::rename(&meta_tmp, cache_dir.join("meta.json"))?;
    if trace {
        eprintln!(
            "jit-cache saved {groups} groups ({native} native) in {:.3}s (resident={resident} image_hits={image_hits} async_hits={async_hits} sync_compiles={sync_compiles}) to {}",
            t0.elapsed().as_secs_f64(),
            cache_dir.display()
        );
    }
    Ok(Some((groups, native)))
}
pub fn relift(spec: &std::path::Path, dst: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let config = Machine::cpu_config(true);
    let mut vm = VmTemplate::compile(&config, spec)?.instantiate(&config)?;
    crate::neon::install(&mut vm);
    let output = std::fs::File::create_new(dst)?;
    let (count,total) = icicle_vm::LiftArchive::new(ARCHIVE).context("invalid bundled IR")?
        .relift(&mut vm,std::io::BufWriter::new(output))?;
    println!("retranslated {count} of {total} recorded groups");
    Ok(())
}
pub fn compile_image(spec: &std::path::Path, dst: &std::path::Path, reuse: bool) -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    ensure!(env!("ARMV7_MATCHING_LIFTER") == "yes", "retranslate the startup archive for the current ARM lifter");
    ensure!(
        specification_hash(spec)? == *include_bytes!("../translations/spec.sha256"),
        "ARM definition mismatch"
    );
    let config = Machine::cpu_config(true);
    let template = VmTemplate::compile(&config, spec)?;
    let factory = || -> anyhow::Result<_> {
        let mut vm = template.instantiate(&config)?;
        crate::neon::install(&mut vm);
        let compiler = icicle_vm::NativeCompiler::new_for_image(&vm.cpu, true);
        Ok((vm, compiler))
    };
    let (vm, _) = factory()?;
    let identity = icicle_vm::NativeImage::identity(env!("ARMV7_COMPILER_BUILD"), &vm.cpu);
    if reuse && icicle_vm::NativeImage::install_embedded(MACHINE_CODE, identity)? {
        println!("Reusing verified embedded native translation image");
        return Ok(());
    }
    let output = std::fs::File::create_new(dst)?;
    let result = icicle_vm::LiftArchive::new(ARCHIVE)
        .context("invalid bundled IR")?
        .compile_native(factory, std::io::BufWriter::new(output), identity);
    match result {
        Ok((count, total)) => {
            println!("compiled {count} of {total} translation groups");
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(dst);
            Err(e)
        }
    }
}

#[test]
fn disk_jit_cache_round_trips_merges_and_invalidates_on_fingerprint_change() -> anyhow::Result<()> {
    use icicle_vm::cpu::mem::{Mapping, perm};
    use icicle_vm::cpu::ValueSource;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrd};

    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "alumina-jit-cache-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, AtomicOrd::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let rx = Mapping { perm: perm::READ | perm::EXEC | perm::INIT, value: 0 };

    // Two tiny ARM snippets:
    // 0x10000: add r0, r0, #1 ; svc #0
    // 0x11000: add r0, r0, #2 ; svc #0
    let run_at = |m: &mut Machine, addr: u32, init_r0: u32| -> u32 {
        let r0 = m.vm.cpu.arch.sleigh.get_varnode("r0").unwrap();
        m.vm.cpu.write_var(r0, init_r0);
        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(u64::from(addr));
        let _ = m.vm.run();
        m.vm.cpu.read_var(r0)
    };
    let make_machine = || -> anyhow::Result<Machine> {
        let mut m = Machine::empty(crate::pack::Pack::empty(), &spec, "/sbin/launchd", true)?;
        m.vm.jit_warmup = 0;
        assert!(m.vm.cpu.mem.map_memory_len(0x10000, 0x2000, rx));
        m.vm.cpu.mem.write_bytes(0x10000, &0xe280_0001u32.to_le_bytes(), perm::NONE)?;
        m.vm.cpu.mem.write_bytes(0x10004, &0xef00_0000u32.to_le_bytes(), perm::NONE)?;
        m.vm.cpu.mem.write_bytes(0x11000, &0xe280_0002u32.to_le_bytes(), perm::NONE)?;
        m.vm.cpu.mem.write_bytes(0x11004, &0xef00_0000u32.to_le_bytes(), perm::NONE)?;
        m.vm.share_text(0x10000..0x12000, &m.world.lifts);
        Ok(m)
    };

    // 1. Cold run: miss cache, execute 0x10000, save cache.
    {
        let mut m = make_machine()?;
        assert!(!install_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-v1")?);
        assert_eq!(run_at(&mut m, 0x10000, 10), 11);
        let saved = save_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-v1")?;
        let (groups, native) = saved.expect("cold run must persist compiled group");
        assert_eq!((groups, native), (1, 1), "expected exactly one persisted group");
    }

    // 2. Warm run: load cache, verify native reuse for 0x10000, execute 0x11000 cold (interpreted only), merge-save.
    {
        let mut m = make_machine()?;
        m.vm.jit_warmup = 24;
        assert!(install_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-v1")?);
        assert_eq!(run_at(&mut m, 0x10000, 20), 21);
        assert!(m.vm.shared_jit_reuses > 0, "warm run must reuse persisted native code");
        assert_eq!(run_at(&mut m, 0x11000, 30), 32);
        let (_, image_hits, _, sync_compiles) = m.world.lifts.stats();
        assert_eq!(image_hits, 1);
        assert_eq!(sync_compiles, 0, "cold group must stay interpreted below warmup");
        let (groups, native) = save_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-v1")?
            .expect("second run must merge new page into cache");
        assert_eq!(
            (groups, native),
            (2, 1),
            "merged cache must deduplicate old group and preserve missing native slot"
        );
    }

    // 3. Third run: missing native slot at 0x11000 must NOT trigger sync compile on first hit; wrong fingerprint rejects cache.
    {
        let mut m = make_machine()?;
        m.vm.jit_warmup = 24;
        assert!(install_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-v1")?);
        assert_eq!(run_at(&mut m, 0x10000, 40), 41);
        assert_eq!(run_at(&mut m, 0x11000, 40), 42);
        let (_, image_hits, _, sync_compiles) = m.world.lifts.stats();
        assert_eq!(image_hits, 1);
        assert_eq!(sync_compiles, 0, "missing native slot must not force sync compile on hit 1");
        assert!(
            save_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-v1")?.is_none(),
            "clean warm run must not rewrite disk cache"
        );

        let m_bad = make_machine()?;
        assert!(!install_disk_cache(&m_bad.world.lifts, &m_bad.vm.cpu, &spec, &dir, "fp-v2")?);
    }

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn precompiled_disk_cache_skips_small_rewrite_on_shutdown() -> anyhow::Result<()> {
    use icicle_vm::cpu::mem::{Mapping, perm};
    use icicle_vm::cpu::ValueSource;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrd};

    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "alumina-precompiled-cache-test-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, AtomicOrd::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let rx = Mapping { perm: perm::READ | perm::EXEC | perm::INIT, value: 0 };

    let make_machine = || -> anyhow::Result<Machine> {
        let mut m = Machine::empty(crate::pack::Pack::empty(), &spec, "/sbin/launchd", true)?;
        m.vm.jit_warmup = 0;
        assert!(m.vm.cpu.mem.map_memory_len(0x10000, 0x2000, rx));
        m.vm.cpu.mem.write_bytes(0x10000, &0xe280_0001u32.to_le_bytes(), perm::NONE)?;
        m.vm.cpu.mem.write_bytes(0x10004, &0xef00_0000u32.to_le_bytes(), perm::NONE)?;
        m.vm.cpu.mem.write_bytes(0x11000, &0xe280_0002u32.to_le_bytes(), perm::NONE)?;
        m.vm.cpu.mem.write_bytes(0x11004, &0xef00_0000u32.to_le_bytes(), perm::NONE)?;
        m.vm.share_text(0x10000..0x12000, &m.world.lifts);
        Ok(m)
    };

    // Write a precompiled cache containing only 0x10000.
    {
        let mut m = make_machine()?;
        let prepared = m.world.lifts.prepare_owned(&mut m.vm, 0x10000, 0, true).expect("lift 0x10000");
        let entry = prepared.into_compiled_entry().expect("encode 0x10000");
        let (groups, native) = write_precompiled_cache(&m.vm.cpu, &spec, &dir, "fp-pre", vec![entry])?;
        assert_eq!((groups, native), (1, 1));
    }

    // Loading it and compiling 1 new block (well below threshold) must skip rewriting.
    {
        let mut m = make_machine()?;
        assert!(install_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-pre")?);
        let r0 = m.vm.cpu.arch.sleigh.get_varnode("r0").unwrap();
        m.vm.cpu.write_var(r0, 5u32);
        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(0x11000);
        let _ = m.vm.run();
        assert_eq!(m.vm.cpu.read_var::<u32>(r0), 7);
        assert!(
            save_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "fp-pre")?.is_none(),
            "small dirty delta on precompiled cache must skip full rewrite"
        );
    }

    // Rebuilding precompiled cache replaces old precompiled entries cleanly.
    {
        let mut m = make_machine()?;
        let prepared = m.world.lifts.prepare_owned(&mut m.vm, 0x11000, 0, true).expect("lift 0x11000");
        let entry = prepared.into_compiled_entry().expect("encode 0x11000");
        let (groups, native) = write_precompiled_cache(&m.vm.cpu, &spec, &dir, "fp-pre", vec![entry])?;
        assert_eq!((groups, native), (1, 1));
    }

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
