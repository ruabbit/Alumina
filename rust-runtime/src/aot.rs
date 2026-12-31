use crate::{
    machine::Machine,
    macho,
    pack::{self, Pack},
    startup,
};
use anyhow::{Context, Result, bail, ensure};
use icicle_vm::{
    CompiledCacheEntry, SharedLifts, VmTemplate,
    cpu::{
        lifter::{Block, BlockExit, Target},
        mem::perm,
    },
};
use pcode::{Op, Value, VarNode};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const CORE_EXECUTABLES: &[&str] = &[
    "/usr/lib/dyld",
    "/sbin/launchd",
    "/usr/libexec/backboardd",
    "/System/Library/CoreServices/SpringBoard.app/SpringBoard",
    "/Applications/Preferences.app/Preferences",
    "/Applications/Setup.app/Setup",
    "/usr/libexec/lockdownd",
    "/usr/libexec/securityd",
];

const CORE_SHARED_LIBS: &[&str] = &[
    // UI, windowing, compositing and graphics pipeline (desktop & swipe hot path)
    "CoreFoundation",
    "Foundation",
    "UIKit",
    "QuartzCore",
    "CoreGraphics",
    "CoreUI",
    "GraphicsServices",
    "SpringBoardUI",
    "SpringBoardServices",
    "SpringBoardFoundation",
    "BackBoardServices",
    "OpenGLES",
    "libRIP.A.dylib",
    "libCGFreetype.dylib",
    "libCGFreetype.A.dylib",
    "IOSurface",
    // Core ObjC / GCD / XPC / C runtime / crypto / sqlite / startup hot path
    "libobjc.A.dylib",
    "libobjc.dylib",
    "libdispatch.dylib",
    "libxpc.dylib",
    "XPCObjects",
    "CoreServicesInternal",
    "libsystem_c.dylib",
    "libsystem_kernel.dylib",
    "libsystem_m.dylib",
    "libsystem_blocks.dylib",
    "libsystem_info.dylib",
    "libsystem_notify.dylib",
    "libsystem_network.dylib",
    "libdyld.dylib",
    "libSystem.B.dylib",
    "liblaunch.dylib",
    "libz.1.dylib",
    "libcorecrypto.dylib",
    "libmis.dylib",
    "libsqlite3.dylib",
    "SystemConfiguration",
    "libATCommandStudioDynamic.dylib",
];

/// Libraries whose code runs the first time a user opens Safari, Spotlight or the
/// keyboard, or lets go of the unlock slider half way. Without them the first use
/// translates tens of thousands of blocks while the animation waits, so they are
/// admitted before the built-in apps. Names differ slightly between iOS 5 and 6.
const FIRST_USE_SHARED_LIBS: &[&str] = &[
    // Slider, Spotlight, keyboard and text
    "TelephonyUI",
    "Search",
    "SearchFoundation",
    "CoreText",
    "libicucore.A.dylib",
    "TextInput_zh",
    "libmecabra.dylib",
    "AppSupport",
    "BulletinBoard",
    "Preferences",
    "ManagedConfiguration",
    // Safari
    "WebKit",
    "JavaScriptCore",
    "WebUI",
    "WebBookmarks",
    "CFNetwork",
    "libxml2.2.dylib",
    "ImageIO",
    "MobileCoreServices",
    "Security",
    // Shared services that wake up together with the home screen
    "CoreData",
    "IOKit",
    "CoreAudio",
    "AudioToolbox",
    "CoreMedia",
    "PersistentConnection",
    "ApplePushService",
    "libMobileGestalt.dylib",
    "libstdc++.6.dylib",
    "libc++.1.dylib",
    "libc++abi.dylib",
    // Large, with little of it executed: last, so they cannot push out the rest.
    "TextInput",
    "WebCore",
];
const FIRST_USE_PRIORITY: u32 = 60;

const CHUNK_SEEDS: usize = 256;
/// Upper bound on estimated compiled groups for offline precompilation.
/// The native image format addresses text with u32 offsets, so the whole
/// set (plus any merged runtime cache) must stay well below 4 GiB of text;
/// targets are admitted in priority order until this estimate is exhausted.
const MAX_AOT_GROUPS_EST: usize = 1_600_000;
const GROUPS_PER_SEED_EST: usize = 12;
const S_ATTR_PURE_INSTRUCTIONS: u32 = 0x8000_0000;
const S_ATTR_SOME_INSTRUCTIONS: u32 = 0x0000_0400;

#[derive(Default)]
pub struct Progress {
    done: AtomicUsize,
    total: AtomicUsize,
    groups: AtomicUsize,
    native: AtomicUsize,
    stage: Mutex<String>,
    notify: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Progress {
    pub fn with_notifier(notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            notify: Mutex::new(Some(notify)),
            ..Default::default()
        }
    }
    pub fn set_stage(&self, stage: impl Into<String>) {
        *self.stage.lock().unwrap() = stage.into();
        self.wake();
    }
    pub fn snapshot(&self) -> (usize, usize, usize, usize, String) {
        (
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
            self.groups.load(Ordering::Relaxed),
            self.native.load(Ordering::Relaxed),
            self.stage.lock().unwrap().clone(),
        )
    }
    fn wake(&self) {
        if let Some(cb) = self.notify.lock().unwrap().as_ref() {
            cb();
        }
    }
}

#[derive(Clone, Debug)]
pub struct Summary {
    pub targets: usize,
    pub seeds: usize,
    pub compiled_groups: usize,
    pub compiled_native: usize,
    pub saved_groups: usize,
    pub saved_native: usize,
    pub elapsed_secs: f64,
    pub bytes: u64,
}

struct RangeBitmap {
    lo: u32,
    hi: u32,
    base: u32,
    words: Vec<AtomicU64>,
}

struct VisitedBitmap {
    ranges: Vec<RangeBitmap>,
}

impl VisitedBitmap {
    fn from_ranges(code_ranges: &[(u32, u32)]) -> Self {
        let mut sorted: Vec<(u32, u32)> = code_ranges
            .iter()
            .copied()
            .filter(|&(lo, hi)| lo < hi)
            .collect();
        sorted.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(sorted.len());
        for (lo, hi) in sorted {
            if let Some(last) = merged.last_mut()
                && lo <= last.1
            {
                last.1 = last.1.max(hi);
            } else {
                merged.push((lo, hi));
            }
        }
        let ranges = merged
            .into_iter()
            .map(|(lo, hi)| {
                let base = lo & !1;
                let span = (hi.saturating_sub(base) as usize).saturating_add(2);
                let words = (0..span.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
                RangeBitmap { lo, hi, base, words }
            })
            .collect();
        Self { ranges }
    }

    fn insert(&self, addr: u32, mode: u8) -> bool {
        if mode > 1 {
            return false;
        }
        let align = if mode == 1 { 2 } else { 4 };
        if addr % align != 0 {
            return false;
        }
        let Some(range) = self.ranges.iter().find(|r| addr >= r.lo && addr < r.hi) else {
            return false;
        };
        let bit = ((addr - range.base) as usize) | (mode as usize);
        let mask = 1u64 << (bit & 63);
        let prev = range.words[bit >> 6].fetch_or(mask, Ordering::Relaxed);
        (prev & mask) == 0
    }
}

struct StandaloneTarget {
    name: String,
    bytes: Arc<[u8]>,
    arm_offset: usize,
    text_vmaddr: u32,
    text_vmsize: u64,
    text_fileoff: usize,
    text_filesize: usize,
    seeds: Vec<(u32, u8)>,
    visited: VisitedBitmap,
    compiled_groups: AtomicUsize,
    /// Admission tier for the compile budget: core executables 0, core
    /// shared libraries 10+rank, first-use libraries 60+rank and Safari 60,
    /// built-in apps 100, other libraries 200.
    priority: u32,
}

struct SharedTarget {
    name: String,
    seeds: Vec<(u32, u8)>,
    visited: VisitedBitmap,
    compiled_groups: AtomicUsize,
    priority: u32,
}

enum WorkChunk {
    Standalone { target: usize, start: usize, end: usize },
    Shared { target: usize, start: usize, end: usize },
}

fn read_u32(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(off..off + 4)?.try_into().ok()?))
}

fn read_u64(bytes: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(off..off + 8)?.try_into().ok()?))
}

fn read_uleb128(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *bytes.get(*pos)?;
        *pos += 1;
        result |= u64::from(b & 0x7f).checked_shl(shift)?;
        if (b & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

fn cstr_prefix(bytes: &[u8]) -> &str {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..len]).unwrap_or("")
}

fn string_at(bytes: &[u8], off: usize) -> &str {
    let Some(tail) = bytes.get(off..) else {
        return "";
    };
    cstr_prefix(tail)
}

fn va_to_offset(va: u64, mappings: &[(u32, u32, u32)]) -> Option<usize> {
    for &(map_va, map_size, map_offset) in mappings {
        let mv = u64::from(map_va);
        if va >= mv && va < mv + u64::from(map_size) {
            return Some((u64::from(map_offset) + va - mv) as usize);
        }
    }
    None
}

fn is_code_section(sectname: &str, flags: u32) -> bool {
    (flags & (S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS)) != 0
        || matches!(
            sectname,
            "__text" | "__stubs" | "__stub_helper" | "__picsymbolstub4" | "__symbol_stub4"
        )
}

fn in_ranges(addr: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(lo, hi)| addr >= lo && addr < hi)
}

fn walk_export_seeds(
    trie: &[u8],
    node_off: usize,
    image_va: u64,
    out: &mut Vec<(u32, u8)>,
    depth: usize,
) {
    if depth > 48 || node_off >= trie.len() {
        return;
    }
    let mut pos = node_off;
    let Some(term_size) = read_uleb128(trie, &mut pos) else {
        return;
    };
    let term_size = term_size as usize;
    if term_size > 0 {
        let Some(term_end) = pos.checked_add(term_size) else {
            return;
        };
        if term_end > trie.len() {
            return;
        }
        let mut tpos = pos;
        if let Some(flags) = read_uleb128(trie, &mut tpos) {
            let is_reexport = (flags & 0x08) != 0;
            let is_stub_and_resolver = (flags & 0x10) != 0;
            let is_regular = (flags & 0x03) == 0;
            if !is_reexport && (is_regular || is_stub_and_resolver)
                && let Some(sym_off) = read_uleb128(trie, &mut tpos)
            {
                let target = image_va.wrapping_add(sym_off);
                if let Ok(addr) = u32::try_from(target & !1) {
                    out.push((addr, (target & 1) as u8));
                }
            }
        }
        pos = term_end;
    }
    let Some(&child_count) = trie.get(pos) else {
        return;
    };
    pos += 1;
    for _ in 0..child_count {
        let Some(nul_rel) = trie.get(pos..).and_then(|s| s.iter().position(|&b| b == 0)) else {
            break;
        };
        pos += nul_rel + 1;
        let Some(child_off) = read_uleb128(trie, &mut pos) else {
            break;
        };
        walk_export_seeds(trie, child_off as usize, image_va, out, depth + 1);
    }
}

struct ParsedMacho {
    text_vmaddr: u32,
    text_vmsize: u64,
    text_fileoff: usize,
    text_filesize: usize,
    code_ranges: Vec<(u32, u32)>,
    seeds: Vec<(u32, u8)>,
}

fn parse_macho(file: &[u8], header_off: usize, image_va_hint: Option<u64>) -> Option<ParsedMacho> {
    if header_off + 28 > file.len() {
        return None;
    }
    if read_u32(file, header_off)? != 0xfeed_face || read_u32(file, header_off + 4)? != 12 {
        return None;
    }
    let ncmds = read_u32(file, header_off + 16)? as usize;
    let sizeofcmds = read_u32(file, header_off + 20)? as usize;
    let cmds_start = header_off + 28;
    let cmds_end = cmds_start.checked_add(sizeofcmds)?;
    if cmds_end > file.len() {
        return None;
    }

    let mut text: Option<(u32, u64, usize, usize)> = None;
    let mut code_ranges = Vec::new();
    let mut func_starts: Option<(usize, usize)> = None;
    let mut export_trie: Option<(usize, usize)> = None;
    let mut symtab: Option<(usize, usize)> = None;
    let mut entry_points = Vec::new();

    let mut pos = cmds_start;
    for _ in 0..ncmds {
        if pos + 8 > cmds_end {
            break;
        }
        let cmd = read_u32(file, pos)?;
        let cmdsize = read_u32(file, pos + 4)? as usize;
        if cmdsize < 8 || pos + cmdsize > cmds_end {
            break;
        }
        match cmd {
            0x01 if cmdsize >= 56 => {
                let segname = cstr_prefix(&file[pos + 8..pos + 24]);
                let vmaddr = read_u32(file, pos + 24)?;
                let vmsize = u64::from(read_u32(file, pos + 28)?);
                let fileoff = read_u32(file, pos + 32)? as usize;
                let filesize = read_u32(file, pos + 36)? as usize;
                let initprot = read_u32(file, pos + 44)?;
                let nsects = read_u32(file, pos + 48)? as usize;
                if (segname == "__TEXT" || (initprot & 4) != 0) && text.is_none() && filesize > 0 {
                    text = Some((vmaddr, vmsize, fileoff, filesize));
                }
                if segname == "__TEXT" || (initprot & 4) != 0 {
                    let mut spos = pos + 56;
                    for _ in 0..nsects {
                        if spos + 68 > pos + cmdsize {
                            break;
                        }
                        let sectname = cstr_prefix(&file[spos..spos + 16]);
                        let saddr = read_u32(file, spos + 32)?;
                        let ssize = read_u32(file, spos + 36)?;
                        let sflags = read_u32(file, spos + 56)?;
                        if ssize > 0 && is_code_section(sectname, sflags) {
                            code_ranges.push((saddr, saddr.saturating_add(ssize)));
                        }
                        spos += 68;
                    }
                }
            }
            0x26 if cmdsize >= 16 => {
                let off = read_u32(file, pos + 8)? as usize;
                let size = read_u32(file, pos + 12)? as usize;
                if size > 0 {
                    func_starts = Some((off, size));
                }
            }
            0x22 | 0x8000_0022 if cmdsize >= 48 => {
                let off = read_u32(file, pos + 40)? as usize;
                let size = read_u32(file, pos + 44)? as usize;
                if size > 0 {
                    export_trie = Some((off, size));
                }
            }
            0x02 if cmdsize >= 16 => {
                let symoff = read_u32(file, pos + 8)? as usize;
                let nsyms = read_u32(file, pos + 12)? as usize;
                if nsyms > 0 {
                    symtab = Some((symoff, nsyms));
                }
            }
            0x8000_0028 if cmdsize >= 16 => {
                let entryoff = read_u64(file, pos + 8)?;
                entry_points.push((entryoff, true));
            }
            0x05 if cmdsize >= 84 => {
                let pc = read_u32(file, pos + 76)?;
                let cpsr = read_u32(file, pos + 80)?;
                let thumb = ((cpsr >> 5) & 1) as u64;
                entry_points.push((u64::from(pc & !1) | thumb, false));
            }
            _ => {}
        }
        pos += cmdsize;
    }

    let (text_vmaddr, text_vmsize, text_fileoff, text_filesize) = text?;
    if code_ranges.is_empty() {
        let end = text_vmaddr.saturating_add(u32::try_from(text_vmsize).unwrap_or(u32::MAX));
        code_ranges.push((text_vmaddr, end));
    }
    let base_va = image_va_hint.unwrap_or(u64::from(text_vmaddr));
    let mut raw_seeds = Vec::new();

    for (ep, relative) in entry_points {
        let target = if relative { base_va.wrapping_add(ep) } else { ep };
        if let Ok(addr) = u32::try_from(target & !1) {
            raw_seeds.push((addr, (target & 1) as u8));
        }
    }

    // Primary: LC_FUNCTION_STARTS gives exact function boundaries with Thumb bit 0.
    let mut from_func_starts = 0usize;
    if let Some((off, size)) = func_starts
        && let Some(data) = file.get(off..off.checked_add(size)?)
    {
        let mut cur = base_va;
        let mut p = 0usize;
        while p < data.len() {
            let Some(delta) = read_uleb128(data, &mut p) else {
                break;
            };
            if delta == 0 {
                break;
            }
            cur = cur.wrapping_add(delta);
            if let Ok(addr) = u32::try_from(cur & !1) {
                raw_seeds.push((addr, (cur & 1) as u8));
                from_func_starts += 1;
            }
        }
    }

    // Fallback for older builds without LC_FUNCTION_STARTS: export trie + LC_SYMTAB.
    if from_func_starts == 0 {
        if let Some((off, size)) = export_trie
            && let Some(trie) = file.get(off..off.checked_add(size)?)
        {
            walk_export_seeds(trie, 0, base_va, &mut raw_seeds, 0);
        }
        if let Some((symoff, nsyms)) = symtab
            && let Some(syms) = file.get(symoff..symoff.checked_add(nsyms.saturating_mul(12))?)
        {
            for chunk in syms.chunks_exact(12) {
                let n_type = chunk[4];
                let n_desc = u16::from_le_bytes([chunk[6], chunk[7]]);
                let n_value = u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]);
                if (n_type & 0xe0) == 0 && (n_type & 0x0e) == 0x0e && n_value != 0 {
                    let mode = u8::from((n_desc & 0x0008) != 0);
                    raw_seeds.push((n_value & !1, mode));
                }
            }
        }
    }

    let mut seen = HashSet::with_capacity(raw_seeds.len());
    let mut seeds = Vec::with_capacity(raw_seeds.len());
    for (addr, mode) in raw_seeds {
        let align = if mode == 1 { 2 } else { 4 };
        if addr % align == 0 && in_ranges(addr, &code_ranges) && seen.insert((addr, mode)) {
            seeds.push((addr, mode));
        }
    }
    seeds.sort_unstable();
    Some(ParsedMacho {
        text_vmaddr,
        text_vmsize,
        text_fileoff,
        text_filesize,
        code_ranges,
        seeds,
    })
}

/// Basenames of libraries this Mach-O links (LC_LOAD_DYLIB and friends),
/// from a load-command walk only -- no seed extraction.
fn macho_deps(file: &[u8], header_off: usize) -> Vec<String> {
    let mut deps = Vec::new();
    let Some(ncmds) = read_u32(file, header_off + 16) else { return deps };
    let Some(sizeofcmds) = read_u32(file, header_off + 20) else { return deps };
    let cmds_start = header_off + 28;
    let Some(cmds_end) = cmds_start.checked_add(sizeofcmds as usize) else { return deps };
    if cmds_end > file.len() {
        return deps;
    }
    let mut pos = cmds_start;
    for _ in 0..ncmds {
        let Some(cmd) = read_u32(file, pos) else { break };
        let Some(cmdsize) = read_u32(file, pos + 4).map(|v| v as usize) else { break };
        if cmdsize < 8 || pos + cmdsize > cmds_end {
            break;
        }
        if matches!(cmd, 0x0c | 0x8000_0018 | 0x1f) && cmdsize >= 12 {
            if let Some(name_off) = read_u32(file, pos + 8).map(|v| v as usize)
                && name_off < cmdsize
            {
                let name = string_at(file, pos + name_off);
                if let Some(base) = name.rsplit('/').next()
                    && !base.is_empty()
                {
                    deps.push(base.to_owned());
                }
            }
        }
        pos += cmdsize;
    }
    deps
}

fn parse_standalone(name: String, bytes: Arc<[u8]>) -> Option<StandaloneTarget> {
    let slice = macho::arm_slice(&bytes).ok()?;
    let arm_offset = (slice.as_ptr() as usize).checked_sub(bytes.as_ptr() as usize)?;
    let parsed = parse_macho(slice, 0, None)?;
    if parsed.seeds.is_empty() {
        return None;
    }
    let visited = VisitedBitmap::from_ranges(&parsed.code_ranges);
    Some(StandaloneTarget {
        name,
        bytes,
        arm_offset,
        text_vmaddr: parsed.text_vmaddr,
        text_vmsize: parsed.text_vmsize,
        text_fileoff: parsed.text_fileoff,
        text_filesize: parsed.text_filesize,
        seeds: parsed.seeds,
        visited,
        compiled_groups: AtomicUsize::new(0),
        priority: 100,
    })
}

fn parse_shared_cache(
    cache: &Arc<[u8]>,
    seed_libs: &HashSet<String>,
) -> Result<(Vec<(u32, u64, usize)>, Vec<SharedTarget>)> {
    ensure!(
        cache.len() >= 32 && cache.starts_with(b"dyld_v1"),
        "unsupported dyld_shared_cache header"
    );
    let map_off = read_u32(cache, 16).context("shared cache mapping offset")? as usize;
    let map_cnt = read_u32(cache, 20).context("shared cache mapping count")? as usize;
    let img_off = read_u32(cache, 24).context("shared cache image offset")? as usize;
    let img_cnt = read_u32(cache, 28).context("shared cache image count")? as usize;
    ensure!(
        map_off.checked_add(map_cnt.saturating_mul(32)).is_some_and(|e| e <= cache.len()),
        "truncated shared cache mappings"
    );
    ensure!(
        img_off.checked_add(img_cnt.saturating_mul(32)).is_some_and(|e| e <= cache.len()),
        "truncated shared cache images"
    );

    let mut exec_ranges = Vec::new();
    let mut all_mappings = Vec::new();
    for i in 0..map_cnt {
        let base = map_off + i * 32;
        let addr = u32::try_from(read_u64(cache, base).context("mapping address")?)?;
        let size = read_u64(cache, base + 8).context("mapping size")?;
        let off = usize::try_from(read_u64(cache, base + 16).context("mapping file offset")?)?;
        let initprot = read_u32(cache, base + 28).context("mapping prot")?;
        if (initprot & 6) == 4 {
            exec_ranges.push((addr, size, off));
        }
        all_mappings.push((addr, u32::try_from(size)?, u32::try_from(off)?));
    }

    // Collect every image with its linked-library basenames, then grow the
    // allowed set to the transitive dependency closure of the core libraries
    // and whatever the standalone targets (core executables and built-in
    // apps discovered by the caller) link against.
    let mut images: Vec<(u64, String, usize, Vec<String>)> = Vec::new();
    for i in 0..img_cnt {
        let entry = img_off + i * 32;
        let image_va = read_u64(cache, entry).context("image va")?;
        let path_off = read_u32(cache, entry + 24).context("image path offset")? as usize;
        let path = string_at(cache, path_off);
        let base_name = path.rsplit('/').next().unwrap_or("").to_owned();
        let Some(header_off) = va_to_offset(image_va, &all_mappings) else {
            continue;
        };
        let deps = macho_deps(cache, header_off);
        images.push((image_va, base_name, header_off, deps));
    }
    let mut allowed: HashSet<String> =
        CORE_SHARED_LIBS.iter().chain(FIRST_USE_SHARED_LIBS).map(|name| (*name).to_owned()).collect();
    allowed.extend(seed_libs.iter().cloned());
    loop {
        let mut grown = false;
        for (_, name, _, deps) in &images {
            if allowed.contains(name) {
                for dep in deps {
                    if allowed.insert(dep.clone()) {
                        grown = true;
                    }
                }
            }
        }
        if !grown {
            break;
        }
    }

    let core_rank: HashMap<&str, usize> = CORE_SHARED_LIBS
        .iter()
        .enumerate()
        .map(|(rank, name)| (*name, rank))
        .collect();
    let mut seen_va = HashSet::new();
    let mut targets = Vec::new();
    for (image_va, base_name, header_off, _) in &images {
        if !allowed.contains(base_name) || !seen_va.insert(*image_va) {
            continue;
        }
        let Some(parsed) = parse_macho(cache, *header_off, Some(*image_va)) else {
            continue;
        };
        if !parsed.seeds.is_empty() {
            let visited = VisitedBitmap::from_ranges(&parsed.code_ranges);
            targets.push(SharedTarget {
                name: base_name.clone(),
                seeds: parsed.seeds,
                visited,
                compiled_groups: AtomicUsize::new(0),
                priority: core_rank
                    .get(base_name.as_str())
                    .map(|rank| 10 + *rank as u32)
                    .or_else(|| {
                        let rank = FIRST_USE_SHARED_LIBS.iter().position(|name| *name == base_name)?;
                        Some(FIRST_USE_PRIORITY + rank as u32)
                    })
                    .unwrap_or(200),
            });
        }
    }
    // Priority order for the compile budget in compile_targets: core
    // libraries first (in listed order), then the rest by ascending seed
    // count so smaller libraries fill the remaining budget first.
    targets.sort_by_key(|target| {
        (
            core_rank.get(target.name.as_str()).copied().unwrap_or(usize::MAX),
            target.seeds.len(),
        )
    });
    Ok((exec_ranges, targets))
}

fn next_isa_mode(block: &Block, isa_var: Option<VarNode>, current_mode: u8) -> Option<u8> {
    let Some(var) = isa_var else {
        return Some(current_mode);
    };
    for op in block.pcode.instructions.iter().rev() {
        if op.output == var {
            return match (op.op, op.inputs.first()) {
                (Op::Copy, Value::Const(v, _)) => Some((v & 1) as u8),
                _ => None,
            };
        }
    }
    Some(current_mode)
}

fn enqueue_target(
    raw_dst: u64,
    mode: Option<u8>,
    visited: &VisitedBitmap,
    queue: &mut VecDeque<(u32, u8)>,
) {
    let Some(mode) = mode else {
        return;
    };
    let Ok(dst) = u32::try_from(raw_dst & !1) else {
        return;
    };
    if visited.insert(dst, mode) {
        queue.push_back((dst, mode));
    }
}

fn expand_outgoing(
    blocks: &[Block],
    isa_var: Option<VarNode>,
    mode: u8,
    visited: &VisitedBitmap,
    queue: &mut VecDeque<(u32, u8)>,
) {
    for block in blocks {
        let target_mode = next_isa_mode(block, isa_var, mode);
        match block.exit {
            BlockExit::Call { target, fallthrough } => {
                enqueue_target(fallthrough, Some(mode), visited, queue);
                if let Value::Const(dst, _) = target {
                    enqueue_target(dst, target_mode, visited, queue);
                }
            }
            BlockExit::Jump { target: Target::External(Value::Const(dst, _)) } => {
                enqueue_target(dst, target_mode, visited, queue);
            }
            BlockExit::Branch { target, fallthrough, .. } => {
                if let Target::External(Value::Const(dst, _)) = target {
                    enqueue_target(dst, target_mode, visited, queue);
                }
                if let Target::External(Value::Const(dst, _)) = fallthrough {
                    enqueue_target(dst, Some(mode), visited, queue);
                }
            }
            _ => {}
        }
    }
}

fn ensure_shared_pages(
    vm: &mut icicle_vm::Vm,
    cache: &[u8],
    ranges: &[(u32, u64, usize)],
    mapped_pages: &mut HashSet<u64>,
    addr: u32,
) -> Result<bool> {
    let Some(&(lo, size, offset)) = ranges.iter().find(|&&(lo, size, _)| {
        (u64::from(lo)..u64::from(lo) + size).contains(&u64::from(addr))
    }) else {
        return Ok(false);
    };
    if lo % 4096 != 0 {
        return Ok(false);
    }
    let end = u64::from(lo) + size;
    let first = addr & !4095;
    for page in (u64::from(first)..end.min(u64::from(addr) + 512)).step_by(4096) {
        if !mapped_pages.insert(page) {
            continue;
        }
        let n = (end - page).min(4096);
        let off = offset + (page - u64::from(lo)) as usize;
        let Some(bytes) = cache.get(off..off + n as usize) else {
            return Ok(false);
        };
        macho::map(&mut vm.cpu, page as u32, n, 5)?;
        macho::copy_in(&mut vm.cpu, page as u32, bytes, perm::NONE)?;
    }
    Ok(true)
}

/// Compile what earlier runs executed and the static scan did not reach.
fn compile_learned(
    archive: &icicle_vm::LiftArchive,
    scanned: &[CompiledCacheEntry],
    template: &VmTemplate,
    config: &icicle_vm::cpu::Config,
    workers: usize,
    cancel: &AtomicBool,
    progress: &Progress,
) -> Result<Vec<CompiledCacheEntry>> {
    let mut known: HashMap<(u64, u64), Vec<&[u8]>> = HashMap::with_capacity(scanned.len());
    for entry in scanned {
        known.entry((entry.addr, entry.ctx)).or_default().push(&entry.source);
    }
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| -> Result<Vec<CompiledCacheEntry>> {
                    let mut vm = template.instantiate(config)?;
                    vm.use_optimizing_jit();
                    crate::neon::install(&mut vm);
                    crate::armv7s::install(&mut vm);
                    let mut out = Vec::new();
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            bail!("cancelled");
                        }
                        let page = next.fetch_add(1, Ordering::Relaxed);
                        if page >= archive.page_count() {
                            return Ok(out);
                        }
                        let entries = archive.compile_page(page, &mut vm, |addr, ctx, source| {
                            known.get(&(addr, ctx)).is_some_and(|all| all.contains(&source))
                        });
                        progress.groups.fetch_add(entries.len(), Ordering::Relaxed);
                        progress.native.fetch_add(entries.iter().filter(|e| e.has_native()).count(), Ordering::Relaxed);
                        out.extend(entries);
                    }
                })
            })
            .collect();
        let mut all = Vec::new();
        for handle in handles {
            all.extend(handle.join().map_err(|_| anyhow::anyhow!("AOT worker stopped unexpectedly"))??);
        }
        Ok(all)
    })
}

fn compile_targets(
    mut standalone: Vec<StandaloneTarget>,
    mut shared_cache: Option<(Arc<[u8]>, Vec<(u32, u64, usize)>, Vec<SharedTarget>)>,
    spec: &Path,
    cache_dir: &Path,
    fingerprint: &str,
    cancel: &Arc<AtomicBool>,
    progress: &Arc<Progress>,
) -> Result<Summary> {
    let t0 = Instant::now();
    // Admit targets in unified priority order (core executables, then core
    // shared libraries, then built-in apps, then remaining libraries; by
    // ascending seed count within a tier) until the estimated group budget
    // is exhausted.
    let trace_aot = std::env::var_os("ALUMINA_TRACE_AOT").is_some();
    {
        let mut admission: Vec<(u32, usize, bool, usize)> = Vec::new();
        for (idx, target) in standalone.iter().enumerate() {
            admission.push((target.priority, target.seeds.len(), false, idx));
        }
        if let Some((_, _, list)) = &shared_cache {
            for (idx, target) in list.iter().enumerate() {
                admission.push((target.priority, target.seeds.len(), true, idx));
            }
        }
        admission.sort();
        let mut budget = MAX_AOT_GROUPS_EST;
        let mut keep_standalone = vec![false; standalone.len()];
        let mut keep_shared = vec![false; shared_cache.as_ref().map_or(0, |(_, _, list)| list.len())];
        for (priority, seeds, shared, idx) in admission {
            let est = seeds.saturating_mul(GROUPS_PER_SEED_EST);
            if est <= budget {
                budget -= est;
                if shared { keep_shared[idx] = true; } else { keep_standalone[idx] = true; }
            } else if trace_aot {
                let name = if shared {
                    shared_cache.as_ref().unwrap().2[idx].name.as_str()
                } else {
                    standalone[idx].name.as_str()
                };
                eprintln!("aot-skip {} {} seeds={} priority={} (budget)", if shared { "shared" } else { "standalone" }, name, seeds, priority);
            }
        }
        let mut kept_idx = 0;
        standalone.retain(|_| { let keep = keep_standalone[kept_idx]; kept_idx += 1; keep });
        if let Some((_, _, list)) = &mut shared_cache {
            let mut kept_idx = 0;
            list.retain(|_| { let keep = keep_shared[kept_idx]; kept_idx += 1; keep });
        }
    }
    let target_count = standalone.len()
        + shared_cache.as_ref().map_or(0, |(_, _, list)| list.len());
    let mut chunks = Vec::new();
    let mut total_seeds = 0usize;
    for (idx, t) in standalone.iter().enumerate() {
        total_seeds += t.seeds.len();
        for start in (0..t.seeds.len()).step_by(CHUNK_SEEDS) {
            chunks.push(WorkChunk::Standalone {
                target: idx,
                start,
                end: (start + CHUNK_SEEDS).min(t.seeds.len()),
            });
        }
    }
    if let Some((_, _, list)) = &shared_cache {
        for (idx, t) in list.iter().enumerate() {
            total_seeds += t.seeds.len();
            for start in (0..t.seeds.len()).step_by(CHUNK_SEEDS) {
                chunks.push(WorkChunk::Shared {
                    target: idx,
                    start,
                    end: (start + CHUNK_SEEDS).min(t.seeds.len()),
                });
            }
        }
    }
    ensure!(total_seeds > 0, "no executable functions found to precompile");
    progress.total.store(total_seeds, Ordering::Relaxed);
    progress.set_stage("Preparing compiler…");

    let t_compile = Instant::now();
    let config = Arc::new(Machine::cpu_config(true));
    let template = Arc::new(VmTemplate::compile(&config, spec)?);
    let standalone = Arc::new(standalone);
    let shared_cache = Arc::new(shared_cache);
    let chunks = Arc::new(chunks);
    let cursor = Arc::new(AtomicUsize::new(0));
    let worker_count = thread::available_parallelism()
        .map_or(2, usize::from)
        .clamp(1, 8)
        .min(chunks.len().max(1));

    progress.set_stage(format!("Precompiling {target_count} modules ({worker_count} threads)…"));

    let mut handles = Vec::with_capacity(worker_count);
    for worker_id in 0..worker_count {
        let template = template.clone();
        let config = config.clone();
        let standalone = standalone.clone();
        let shared_cache = shared_cache.clone();
        let chunks = chunks.clone();
        let cursor = cursor.clone();
        let cancel = cancel.clone();
        let progress = progress.clone();
        handles.push(
            thread::Builder::new()
                .name(format!("AOT compiler {worker_id}"))
                .spawn(move || -> Result<Vec<CompiledCacheEntry>> {
                    let mut out = Vec::new();
                    let mut shared_vm: Option<(icicle_vm::Vm, SharedLifts, HashSet<u64>)> = None;
                    let mut bin_vm: Option<(usize, icicle_vm::Vm, SharedLifts)> = None;
                    let mut last_notify = Instant::now();

                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            bail!("cancelled");
                        }
                        let idx = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(chunk) = chunks.get(idx) else {
                            break;
                        };
                        match chunk {
                            WorkChunk::Standalone { target, start, end } => {
                                let t = &standalone[*target];
                                let needs_init = bin_vm.as_ref().is_none_or(|(id, _, _)| *id != *target);
                                if needs_init {
                                    let mut vm = template.instantiate(&config)?;
                                    vm.use_optimizing_jit();
                                    crate::neon::install(&mut vm);
                                    crate::armv7s::install(&mut vm);
                                    let lifts = SharedLifts::default();
                                    let seg_end = t.text_fileoff + t.text_filesize;
                                    let slice = &t.bytes[t.arm_offset..];
                                    if seg_end <= slice.len() && t.text_vmsize > 0 {
                                        macho::map(&mut vm.cpu, t.text_vmaddr, t.text_vmsize, 5)?;
                                        macho::copy_in(
                                            &mut vm.cpu,
                                            t.text_vmaddr,
                                            &slice[t.text_fileoff..seg_end],
                                            perm::NONE,
                                        )?;
                                        vm.share_text(
                                            u64::from(t.text_vmaddr)
                                                ..u64::from(t.text_vmaddr) + t.text_vmsize,
                                            &lifts,
                                        );
                                    }
                                    bin_vm = Some((*target, vm, lifts));
                                }
                                let (_, vm, lifts) = bin_vm.as_mut().unwrap();
                                let isa_var = vm.cpu.arch.reg_isa_mode;
                                let seeds = &t.seeds[*start..*end];
                                let mut queue = VecDeque::with_capacity(seeds.len() * 2);
                                for &(addr, mode) in seeds {
                                    if t.visited.insert(addr, mode) {
                                        queue.push_back((addr, mode));
                                    }
                                }
                                let mut chunk_groups = 0usize;
                                let mut chunk_native = 0usize;
                                while let Some((addr, mode)) = queue.pop_front() {
                                    if cancel.load(Ordering::Relaxed) {
                                        bail!("cancelled");
                                    }
                                    let Some(prepared) =
                                        lifts.prepare_owned(vm, u64::from(addr), mode, true)
                                    else {
                                        continue;
                                    };
                                    expand_outgoing(
                                        prepared.blocks(),
                                        isa_var,
                                        mode,
                                        &t.visited,
                                        &mut queue,
                                    );
                                    if let Some(entry) = prepared.into_compiled_entry() {
                                        chunk_groups += 1;
                                        chunk_native += usize::from(entry.has_native());
                                        out.push(entry);
                                    }
                                }
                                t.compiled_groups.fetch_add(chunk_groups, Ordering::Relaxed);
                                progress.done.fetch_add(seeds.len(), Ordering::Relaxed);
                                progress.groups.fetch_add(chunk_groups, Ordering::Relaxed);
                                progress.native.fetch_add(chunk_native, Ordering::Relaxed);
                                if worker_id == 0 && last_notify.elapsed() >= Duration::from_millis(150) {
                                    progress.set_stage(format!("Precompiling {}…", t.name));
                                    last_notify = Instant::now();
                                }
                            }
                            WorkChunk::Shared { target, start, end } => {
                                let (cache, exec_ranges, targets) =
                                    shared_cache.as_ref().as_ref().unwrap();
                                let t = &targets[*target];
                                if shared_vm.is_none() {
                                    let mut vm = template.instantiate(&config)?;
                                    vm.use_optimizing_jit();
                                    crate::neon::install(&mut vm);
                                    crate::armv7s::install(&mut vm);
                                    vm.cpu.mem.set_capacity(65536);
                                    let lifts = SharedLifts::default();
                                    for &(addr, size, _) in exec_ranges {
                                        vm.share_text(
                                            u64::from(addr)..u64::from(addr) + size,
                                            &lifts,
                                        );
                                    }
                                    shared_vm = Some((vm, lifts, HashSet::new()));
                                }
                                let (vm, lifts, mapped_pages) = shared_vm.as_mut().unwrap();
                                let isa_var = vm.cpu.arch.reg_isa_mode;
                                let seeds = &t.seeds[*start..*end];
                                let mut queue = VecDeque::with_capacity(seeds.len() * 2);
                                for &(addr, mode) in seeds {
                                    if t.visited.insert(addr, mode) {
                                        queue.push_back((addr, mode));
                                    }
                                }
                                let mut chunk_groups = 0usize;
                                let mut chunk_native = 0usize;
                                while let Some((addr, mode)) = queue.pop_front() {
                                    if cancel.load(Ordering::Relaxed) {
                                        bail!("cancelled");
                                    }
                                    if !ensure_shared_pages(
                                        vm,
                                        cache,
                                        exec_ranges,
                                        mapped_pages,
                                        addr,
                                    )? {
                                        continue;
                                    }
                                    let Some(prepared) =
                                        lifts.prepare_owned(vm, u64::from(addr), mode, true)
                                    else {
                                        continue;
                                    };
                                    expand_outgoing(
                                        prepared.blocks(),
                                        isa_var,
                                        mode,
                                        &t.visited,
                                        &mut queue,
                                    );
                                    if let Some(entry) = prepared.into_compiled_entry() {
                                        chunk_groups += 1;
                                        chunk_native += usize::from(entry.has_native());
                                        out.push(entry);
                                    }
                                }
                                t.compiled_groups.fetch_add(chunk_groups, Ordering::Relaxed);
                                progress.done.fetch_add(seeds.len(), Ordering::Relaxed);
                                progress.groups.fetch_add(chunk_groups, Ordering::Relaxed);
                                progress.native.fetch_add(chunk_native, Ordering::Relaxed);
                                if worker_id == 0 && last_notify.elapsed() >= Duration::from_millis(150) {
                                    progress.set_stage(format!("Precompiling {}…", t.name));
                                    last_notify = Instant::now();
                                }
                            }
                        }
                    }
                    Ok(out)
                })?,
        );
    }

    let mut all_entries = Vec::new();
    for handle in handles {
        let batch = handle
            .join()
            .map_err(|_| anyhow::anyhow!("AOT worker stopped unexpectedly"))??;
        all_entries.extend(batch);
    }
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    let vm = template.instantiate(&config)?;
    if let Some(archive) = startup::learned_archive(&vm.cpu, spec, cache_dir, fingerprint) {
        progress.set_stage("Compiling code used in earlier runs…");
        let learned = compile_learned(&archive, &all_entries, &template, &config, worker_count, cancel, progress)?;
        if trace_aot {
            eprintln!("aot learned={} of {} saved groups", learned.len(), archive.count());
        }
        all_entries.extend(learned);
    }
    let compile_secs = t_compile.elapsed().as_secs_f64();
    let compiled_groups = all_entries.len();
    let compiled_native = all_entries.iter().filter(|e| e.has_native()).count();
    if std::env::var_os("ALUMINA_TRACE_AOT").is_some() {
        let mut rows: Vec<(String, usize, usize)> = standalone
            .iter()
            .map(|t| (t.name.clone(), t.seeds.len(), t.compiled_groups.load(Ordering::Relaxed)))
            .collect();
        if let Some((_, _, list)) = shared_cache.as_ref() {
            rows.extend(list.iter().map(|t| {
                (t.name.clone(), t.seeds.len(), t.compiled_groups.load(Ordering::Relaxed))
            }));
        }
        rows.sort_by(|a, b| b.2.cmp(&a.2));
        eprintln!("aot compile_secs={compile_secs:.2}s compiled={compiled_groups} native={compiled_native}");
        for (name, seeds, groups) in rows {
            if groups > 0 {
                eprintln!("  aot-target {name:36} seeds={seeds:6} groups={groups:7}");
            }
        }
    }

    let t_write = Instant::now();
    progress.set_stage("Writing compiled cache…");
    let (saved_groups, saved_native) = startup::write_precompiled_cache(
        &vm.cpu,
        spec,
        cache_dir,
        fingerprint,
        all_entries,
    )?;
    if std::env::var_os("ALUMINA_TRACE_AOT").is_some() {
        eprintln!(
            "aot write_secs={:.2}s saved={saved_groups}/{saved_native}",
            t_write.elapsed().as_secs_f64()
        );
    }
    let bytes = std::fs::metadata(cache_dir.join("lifts.ir"))
        .map(|m| m.len())
        .unwrap_or(0)
        .saturating_add(
            std::fs::metadata(cache_dir.join("native.bin"))
                .map(|m| m.len())
                .unwrap_or(0),
        );
    Ok(Summary {
        targets: target_count,
        seeds: total_seeds,
        compiled_groups,
        compiled_native,
        saved_groups,
        saved_native,
        elapsed_secs: t0.elapsed().as_secs_f64(),
        bytes,
    })
}

pub fn precompile_pack(
    pack: &mut Pack,
    spec: &Path,
    cache_dir: &Path,
    fingerprint: &str,
    cancel: &Arc<AtomicBool>,
    progress: &Arc<Progress>,
) -> Result<Summary> {
    progress.set_stage("Scanning system binaries…");
    let mut standalone = Vec::new();
    let mut seed_libs: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    for &path in CORE_EXECUTABLES {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let Ok(bytes) = pack.file(path) else {
            continue;
        };
        seen_paths.insert(path.to_owned());
        if let Ok(slice) = macho::arm_slice(&bytes) {
            seed_libs.extend(macho_deps(slice, 0));
        }
        let name = path.rsplit('/').next().unwrap_or(path).to_owned();
        if let Some(mut target) = parse_standalone(name, bytes) {
            target.priority = 0;
            standalone.push(target);
        }
    }
    // Every built-in app under /Applications joins the offline translation
    // set: its executable is a standalone target and its linked libraries
    // seed the shared-cache dependency closure below.
    for (entry_name, _) in pack.list("/Applications") {
        if cancel.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        let Some(stem) = entry_name.strip_suffix(".app") else {
            continue;
        };
        let exe_path = format!("/Applications/{entry_name}/{stem}");
        if !seen_paths.insert(exe_path.clone()) {
            continue;
        }
        let Ok(bytes) = pack.file(&exe_path) else {
            continue;
        };
        if let Ok(slice) = macho::arm_slice(&bytes) {
            seed_libs.extend(macho_deps(slice, 0));
        }
        if let Some(mut target) = parse_standalone(stem.to_owned(), bytes) {
            if stem == "MobileSafari" {
                target.priority = FIRST_USE_PRIORITY;
            }
            standalone.push(target);
        }
    }

    // Smaller built-in apps first so the compile budget covers as many
    // apps as possible; core executables keep their priority order.
    let core_count = CORE_EXECUTABLES.len();
    if standalone.len() > core_count {
        standalone[core_count..].sort_by_key(|target| target.seeds.len());
    }
    progress.set_stage("Scanning dyld shared cache…");
    let shared_cache = if let Ok(cache) = pack.file(pack.device.dyld_cache()) {
        let (exec_ranges, targets) = parse_shared_cache(&cache, &seed_libs)?;
        if !exec_ranges.is_empty() && !targets.is_empty() {
            Some((cache, exec_ranges, targets))
        } else {
            None
        }
    } else {
        None
    };

    compile_targets(
        standalone,
        shared_cache,
        spec,
        cache_dir,
        fingerprint,
        cancel,
        progress,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use icicle_vm::cpu::{
        ValueSource,
        mem::{Mapping, perm},
    };
    use std::sync::atomic::AtomicUsize;

    fn push_uleb128(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn build_tiny_arm_macho() -> Vec<u8> {
        // __TEXT vmaddr = 0x1000, __text at offset 0x200 (addr 0x1200):
        // func_a (0x1200):
        //   0x1200: bl +0x10 (to 0x1218)  -> 0xeb000004
        //   0x1204: add r0, r0, #1        -> 0xe2800001
        //   0x1208: svc #0                -> 0xef000000
        // func_b (0x1218):
        //   0x1218: add r0, r0, #40       -> 0xe2800028
        //   0x121c: bx lr                 -> 0xe12fff1e
        let mut buf = vec![0u8; 0x1000];
        let write_u32 = |buf: &mut [u8], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        let lc_seg_size: u32 = 56 + 68;
        let lc_fs_size: u32 = 16;
        let sizeofcmds = lc_seg_size + lc_fs_size;

        // mach_header (28 bytes)
        write_u32(&mut buf, 0, 0xfeed_face);
        write_u32(&mut buf, 4, 12); // CPU_TYPE_ARM
        write_u32(&mut buf, 8, 9); // CPU_SUBTYPE_ARM_V7
        write_u32(&mut buf, 12, 2); // MH_EXECUTE
        write_u32(&mut buf, 16, 2); // ncmds
        write_u32(&mut buf, 20, sizeofcmds);
        write_u32(&mut buf, 24, 0);

        // LC_SEGMENT __TEXT (56 bytes) + 1 section __text (68 bytes)
        let seg = 28;
        write_u32(&mut buf, seg, 1);
        write_u32(&mut buf, seg + 4, lc_seg_size);
        buf[seg + 8..seg + 14].copy_from_slice(b"__TEXT");
        write_u32(&mut buf, seg + 24, 0x1000); // vmaddr
        write_u32(&mut buf, seg + 28, 0x1000); // vmsize
        write_u32(&mut buf, seg + 32, 0); // fileoff
        write_u32(&mut buf, seg + 36, 0x1000); // filesize
        write_u32(&mut buf, seg + 40, 7); // maxprot
        write_u32(&mut buf, seg + 44, 5); // initprot
        write_u32(&mut buf, seg + 48, 1); // nsects
        let sect = seg + 56;
        buf[sect..sect + 6].copy_from_slice(b"__text");
        buf[sect + 16..sect + 22].copy_from_slice(b"__TEXT");
        write_u32(&mut buf, sect + 32, 0x1200); // addr
        write_u32(&mut buf, sect + 36, 0x40); // size
        write_u32(&mut buf, sect + 40, 0x200); // offset
        write_u32(&mut buf, sect + 56, S_ATTR_PURE_INSTRUCTIONS);

        // LC_FUNCTION_STARTS pointing ONLY to func_a (offset 0x200 from 0x1000)
        let mut fs_data = Vec::new();
        push_uleb128(&mut fs_data, 0x200);
        fs_data.push(0);
        let fs_off = 0x300usize;
        buf[fs_off..fs_off + fs_data.len()].copy_from_slice(&fs_data);
        let fs_cmd = seg + lc_seg_size as usize;
        write_u32(&mut buf, fs_cmd, 0x26);
        write_u32(&mut buf, fs_cmd + 4, lc_fs_size);
        write_u32(&mut buf, fs_cmd + 8, fs_off as u32);
        write_u32(&mut buf, fs_cmd + 12, fs_data.len() as u32);

        // ARM instructions at file offset 0x200 (vmaddr 0x1200)
        write_u32(&mut buf, 0x200, 0xeb00_0004); // bl 0x1218
        write_u32(&mut buf, 0x204, 0xe280_0001); // add r0, r0, #1
        write_u32(&mut buf, 0x208, 0xef00_0000); // svc #0
        write_u32(&mut buf, 0x218, 0xe280_0028); // add r0, r0, #40
        write_u32(&mut buf, 0x21c, 0xe12f_ff1e); // bx lr
        buf
    }

    #[test]
    fn static_aot_discovers_call_and_fallthrough_and_hits_native_cache_on_first_run() -> Result<()> {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "alumina-aot-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let spec = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");

        let macho_bytes: Arc<[u8]> = Arc::from(build_tiny_arm_macho());
        let target = parse_standalone("tiny".to_owned(), macho_bytes.clone())
            .expect("tiny Mach-O should parse");
        assert_eq!(target.seeds, vec![(0x1200, 0)]);

        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(Progress::default());
        let summary = compile_targets(
            vec![target],
            None,
            &spec,
            &dir,
            "aot-test-fp",
            &cancel,
            &progress,
        )?;
        // BFS must find func_a (0x1200), post-call fallthrough (0x1204) and callee func_b (0x1218).
        assert!(summary.saved_groups >= 3, "expected >=3 groups, got {}", summary.saved_groups);
        assert_eq!(summary.saved_native, summary.saved_groups);

        // Rebuild with a scan that reaches only func_b. The groups saved before must
        // survive with native code, as code learned from earlier runs does.
        let mut narrow = parse_standalone("tiny".to_owned(), macho_bytes.clone()).unwrap();
        narrow.seeds = vec![(0x1218, 0)];
        let rebuilt = compile_targets(vec![narrow], None, &spec, &dir, "aot-test-fp", &cancel, &progress)?;
        assert_eq!(rebuilt.saved_groups, summary.saved_groups);
        assert_eq!(rebuilt.saved_native, rebuilt.saved_groups);
        // Another firmware's lifts are never taken over.
        let cpu = Machine::empty(Pack::empty(), &spec, "/sbin/launchd", true)?.vm;
        assert!(startup::learned_archive(&cpu.cpu, &spec, &dir, "aot-test-fp").is_some());
        assert!(startup::learned_archive(&cpu.cpu, &spec, &dir, "other-fp").is_none());

        let status = startup::inspect_disk_cache(&dir, "aot-test-fp");
        assert!(status.valid && status.precompiled);
        assert_eq!(status.groups, summary.saved_groups);
        assert_eq!(status.native, summary.saved_native);

        // Load precompiled cache in a fresh Machine with jit_warmup = 24 and verify hit-1 native execution.
        let mut m = Machine::empty(Pack::empty(), &spec, "/sbin/launchd", true)?;
        m.vm.jit_warmup = 24;
        let rx = Mapping { perm: perm::READ | perm::EXEC | perm::INIT, value: 0 };
        assert!(m.vm.cpu.mem.map_memory_len(0x1000, 0x1000, rx));
        m.vm.cpu.mem.write_bytes(0x1000, &macho_bytes, perm::NONE)?;
        m.vm.share_text(0x1000..0x2000, &m.world.lifts);
        assert!(startup::install_disk_cache(&m.world.lifts, &m.vm.cpu, &spec, &dir, "aot-test-fp")?);

        let r0 = m.vm.cpu.arch.sleigh.get_varnode("r0").unwrap();
        m.vm.cpu.write_var(r0, 1u32);
        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(0x1200);
        let _ = m.vm.run();
        assert_eq!(m.vm.cpu.read_var::<u32>(r0), 42);

        let (_, image_hits, _, sync_compiles) = m.world.lifts.stats();
        assert!(image_hits >= 3, "expected >=3 native image hits on first run, got {image_hits}");
        assert_eq!(sync_compiles, 0, "precompiled blocks must not sync-compile on first run");

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn first_use_libraries_rank_between_the_core_and_the_built_in_apps() {
        let core_last = 10 + CORE_SHARED_LIBS.len() as u32;
        let first_use_last = FIRST_USE_PRIORITY + FIRST_USE_SHARED_LIBS.len() as u32;
        assert!(core_last <= FIRST_USE_PRIORITY && first_use_last <= 100);
        for name in ["WebCore", "JavaScriptCore", "libicucore.A.dylib", "TextInput", "TelephonyUI"] {
            assert!(FIRST_USE_SHARED_LIBS.contains(&name), "{name}");
        }
        assert!(FIRST_USE_SHARED_LIBS.iter().all(|name| !CORE_SHARED_LIBS.contains(name)));
    }

    #[test]
    fn visited_bitmap_deduplicates_by_address_and_isa_mode() {
        let bm = VisitedBitmap::from_ranges(&[(0x1000, 0x1020), (0x1010, 0x1040)]);
        assert!(bm.insert(0x1000, 0));
        assert!(!bm.insert(0x1000, 0));
        assert!(bm.insert(0x1000, 1));
        assert!(!bm.insert(0x1000, 1));
        assert!(!bm.insert(0x1002, 0));
        assert!(bm.insert(0x1002, 1));
        assert!(!bm.insert(0x1002, 1));
        assert!(!bm.insert(0x0ffc, 0));
        assert!(!bm.insert(0x1040, 0));
        assert!(!bm.insert(0x1004, 2));
        assert!(bm.insert(0x103c, 0));
    }
}
