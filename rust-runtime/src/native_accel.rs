use icicle_vm::{
    cpu::{Cpu, Exception, ExceptionCode, ValueSource, lifter::BlockKey},
    JitFunction, SharedLifts,
};
use pcode::VarNode;
use std::sync::OnceLock;

#[derive(Clone, Copy)]
struct ArmRegs {
    r0: VarNode,
    r1: VarNode,
    r2: VarNode,
    lr: VarNode,
}

static REGS: OnceLock<ArmRegs> = OnceLock::new();

#[inline(always)]
fn regs(cpu: &Cpu) -> ArmRegs {
    *REGS.get_or_init(|| ArmRegs {
        r0: cpu.arch.sleigh.get_varnode("r0").unwrap(),
        r1: cpu.arch.sleigh.get_varnode("r1").unwrap(),
        r2: cpu.arch.sleigh.get_varnode("r2").unwrap(),
        lr: cpu.arch.sleigh.get_varnode("lr").unwrap(),
    })
}

#[inline(always)]
fn has_fuel(cpu: &mut Cpu, addr: u64, block_base: u64) -> bool {
    if cpu.fuel.remaining <= 0 {
        cpu.block_id = block_base;
        cpu.block_offset = 0;
        cpu.write_pc(addr);
        cpu.exception = Exception::new(ExceptionCode::InstructionLimit, addr);
        return false;
    }
    true
}

#[inline(always)]
fn fallback(cpu: &mut Cpu, addr: u64, block_base: u64) -> u64 {
    cpu.block_id = block_base;
    cpu.block_offset = 0;
    cpu.write_pc(addr);
    cpu.exception = Exception::SWITCH_TO_INTERPRETER;
    addr
}

#[inline(always)]
fn return_to_lr(cpu: &mut Cpu, lr: u32, cost: u64) -> u64 {
    let charge = (cost.min(i64::MAX as u64) as i64).min(cpu.fuel.remaining.max(0));
    cpu.fuel.remaining -= charge;
    let thumb = (lr & 1) as u8;
    let next = u64::from(lr & !1);
    cpu.set_isa_mode(thumb);
    cpu.write_pc(next);
    next
}

pub unsafe extern "C" fn native_memmove(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let dst: u32 = cpu.read_var(r.r0);
    let src: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    if !cpu.mem.fast_memmove(u64::from(dst), u64::from(src), len as usize) {
        return fallback(cpu, addr, block_base);
    }
    let cost = (u64::from(len) / 16).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_memset(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let dst: u32 = cpu.read_var(r.r0);
    let val: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    if !cpu.mem.fast_memset(u64::from(dst), (val & 0xff) as u8, len as usize) {
        return fallback(cpu, addr, block_base);
    }
    let cost = (u64::from(len) / 16).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_bzero(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let dst: u32 = cpu.read_var(r.r0);
    let len: u32 = cpu.read_var(r.r1);
    let lr: u32 = cpu.read_var(r.lr);
    if !cpu.mem.fast_memset(u64::from(dst), 0, len as usize) {
        return fallback(cpu, addr, block_base);
    }
    let cost = (u64::from(len) / 16).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_memcmp(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let a: u32 = cpu.read_var(r.r0);
    let b: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(diff) = cpu.mem.fast_memcmp(u64::from(a), u64::from(b), len as usize) else {
        return fallback(cpu, addr, block_base);
    };
    cpu.write_var(r.r0, diff as u32);
    let cost = (u64::from(len) / 16).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_strlen(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let s: u32 = cpu.read_var(r.r0);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(len) = cpu.mem.fast_strlen(u64::from(s)) else {
        return fallback(cpu, addr, block_base);
    };
    cpu.write_var(r.r0, len as u32);
    let cost = (len as u64 / 8).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_strnlen(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let s: u32 = cpu.read_var(r.r0);
    let maxlen: u32 = cpu.read_var(r.r1);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(len) = cpu.mem.fast_strnlen(u64::from(s), maxlen as usize) else {
        return fallback(cpu, addr, block_base);
    };
    cpu.write_var(r.r0, len as u32);
    let cost = (len as u64 / 8).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_strcmp(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let a: u32 = cpu.read_var(r.r0);
    let b: u32 = cpu.read_var(r.r1);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(diff) = cpu.mem.fast_strcmp(u64::from(a), u64::from(b)) else {
        return fallback(cpu, addr, block_base);
    };
    cpu.write_var(r.r0, diff as u32);
    return_to_lr(cpu, lr, 4)
}

pub unsafe extern "C" fn native_strncmp(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let a: u32 = cpu.read_var(r.r0);
    let b: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(diff) = cpu.mem.fast_strncmp(u64::from(a), u64::from(b), len as usize) else {
        return fallback(cpu, addr, block_base);
    };
    cpu.write_var(r.r0, diff as u32);
    let cost = (u64::from(len) / 16).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_strchr(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let s: u32 = cpu.read_var(r.r0);
    let c: u32 = cpu.read_var(r.r1);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(found) = cpu.mem.fast_strchr(u64::from(s), (c & 0xff) as u8) else {
        return fallback(cpu, addr, block_base);
    };
    cpu.write_var(r.r0, found as u32);
    return_to_lr(cpu, lr, 4)
}

pub unsafe extern "C" fn native_memchr(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let s: u32 = cpu.read_var(r.r0);
    let c: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(found) = cpu.mem.fast_memchr(u64::from(s), (c & 0xff) as u8, len as usize) else {
        return fallback(cpu, addr, block_base);
    };
    cpu.write_var(r.r0, found as u32);
    let cost = (u64::from(len) / 16).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_strcpy(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let dst: u32 = cpu.read_var(r.r0);
    let src: u32 = cpu.read_var(r.r1);
    let lr: u32 = cpu.read_var(r.lr);
    let Some(len) = cpu.mem.fast_strlen(u64::from(src)) else {
        return fallback(cpu, addr, block_base);
    };
    if !cpu.mem.fast_memmove(u64::from(dst), u64::from(src), len + 1) {
        return fallback(cpu, addr, block_base);
    }
    let cost = ((len as u64 + 1) / 8).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_strncpy(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let dst: u32 = cpu.read_var(r.r0);
    let src: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    let n = len as usize;
    if n == 0 {
        return return_to_lr(cpu, lr, 1);
    }
    let Some(slen) = cpu.mem.fast_strnlen(u64::from(src), n) else {
        return fallback(cpu, addr, block_base);
    };
    if slen > 0 && !cpu.mem.fast_memmove(u64::from(dst), u64::from(src), slen) {
        return fallback(cpu, addr, block_base);
    }
    if slen < n
        && !cpu
            .mem
            .fast_memset(u64::from(dst).wrapping_add(slen as u64), 0, n - slen)
    {
        return fallback(cpu, addr, block_base);
    }
    let cost = (u64::from(len) / 8).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

pub unsafe extern "C" fn native_adler32(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let adler: u32 = cpu.read_var(r.r0);
    let buf: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    if buf == 0 {
        cpu.write_var(r.r0, 1u32);
        return return_to_lr(cpu, lr, 1);
    }
    const MOD: u32 = 65521;
    let mut s1 = adler & 0xffff;
    let mut s2 = (adler >> 16) & 0xffff;
    let ok = cpu.mem.fast_read_visit(u64::from(buf), len as usize, |mut slice| {
        while !slice.is_empty() {
            let n = slice.len().min(5552);
            for &b in &slice[..n] {
                s1 += u32::from(b);
                s2 += s1;
            }
            s1 %= MOD;
            s2 %= MOD;
            slice = &slice[n..];
        }
    });
    if !ok {
        return fallback(cpu, addr, block_base);
    }
    cpu.write_var(r.r0, (s2 << 16) | s1);
    let cost = (u64::from(len) / 8).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

static CRC32_TABLE: OnceLock<[u32; 256]> = OnceLock::new();

fn crc32_table() -> &'static [u32; 256] {
    CRC32_TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for i in 0..256 {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            table[i] = c;
        }
        table
    })
}

pub unsafe extern "C" fn native_crc32(cpu_ptr: *mut Cpu, addr: u64, block_base: u64) -> u64 {
    let cpu = unsafe { &mut *cpu_ptr };
    if !has_fuel(cpu, addr, block_base) {
        return addr;
    }
    let r = regs(cpu);
    let crc: u32 = cpu.read_var(r.r0);
    let buf: u32 = cpu.read_var(r.r1);
    let len: u32 = cpu.read_var(r.r2);
    let lr: u32 = cpu.read_var(r.lr);
    if buf == 0 {
        cpu.write_var(r.r0, 0u32);
        return return_to_lr(cpu, lr, 1);
    }
    let table = crc32_table();
    let mut c = !crc;
    let ok = cpu.mem.fast_read_visit(u64::from(buf), len as usize, |slice| {
        for &b in slice {
            c = table[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
        }
    });
    if !ok {
        return fallback(cpu, addr, block_base);
    }
    cpu.write_var(r.r0, !c);
    let cost = (u64::from(len) / 8).clamp(1, 4096);
    return_to_lr(cpu, lr, cost)
}

fn string_at(bytes: &[u8], offset: usize) -> &str {
    if offset >= bytes.len() {
        return "";
    }
    let end = bytes[offset..]
        .iter()
        .position(|&b| b == 0)
        .map(|p| offset + p)
        .unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[offset..end]).unwrap_or("")
}

fn read_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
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

fn match_export_symbol(is_libc: bool, sym: &str) -> Option<JitFunction> {
    if is_libc {
        match sym {
            "_memcpy" | "_memmove" => Some(native_memmove),
            "_memset" => Some(native_memset),
            "_bzero" | "___bzero" => Some(native_bzero),
            "_memcmp" => Some(native_memcmp),
            "_strlen" => Some(native_strlen),
            "_strnlen" => Some(native_strnlen),
            "_strcmp" => Some(native_strcmp),
            "_strncmp" => Some(native_strncmp),
            "_strchr" | "_index" => Some(native_strchr),
            "_memchr" => Some(native_memchr),
            "_strcpy" => Some(native_strcpy),
            "_strncpy" => Some(native_strncpy),
            _ => None,
        }
    } else {
        match sym {
            "_adler32" => Some(native_adler32),
            "_crc32" => Some(native_crc32),
            _ => None,
        }
    }
}

fn match_variant_symbol(sym: &str) -> Option<JitFunction> {
    let (base, _) = sym.split_once("$VARIANT$")?;
    match base {
        "_memcpy" | "_memmove" => Some(native_memmove),
        "_memset" => Some(native_memset),
        "_bzero" | "___bzero" => Some(native_bzero),
        "_memcmp" => Some(native_memcmp),
        "_strlen" => Some(native_strlen),
        "_strnlen" => Some(native_strnlen),
        "_strcmp" => Some(native_strcmp),
        "_strncmp" => Some(native_strncmp),
        "_strchr" => Some(native_strchr),
        "_memchr" => Some(native_memchr),
        "_strcpy" => Some(native_strcpy),
        "_strncpy" => Some(native_strncpy),
        _ => None,
    }
}

fn walk_export_trie(
    trie: &[u8],
    node_off: usize,
    prefix: &mut String,
    is_libc: bool,
    image_va: u64,
    mappings: &[(u32, u32, u32)],
    out: &mut Vec<(BlockKey, JitFunction)>,
    depth: usize,
) {
    if depth > 32 || node_off >= trie.len() {
        return;
    }
    const TARGETS: &[&str] = &[
        "_memcpy",
        "_memmove",
        "_memset",
        "_bzero",
        "___bzero",
        "_memcmp",
        "_strlen",
        "_strnlen",
        "_strcmp",
        "_strncmp",
        "_strchr",
        "_index",
        "_memchr",
        "_strcpy",
        "_strncpy",
        "_adler32",
        "_crc32",
    ];
    if !prefix.is_empty() && !TARGETS.iter().any(|t| t.starts_with(prefix.as_str())) {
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
        if let Some(func) = match_export_symbol(is_libc, prefix) {
            let mut tpos = pos;
            if let Some(flags) = read_uleb128(trie, &mut tpos) {
                // Skip REEXPORT (0x08); for STUB_AND_RESOLVER (0x10) take only the
                // callable entry stub (first offset), never the dyld resolver.
                let is_reexport = (flags & 0x08) != 0;
                let is_stub_and_resolver = (flags & 0x10) != 0;
                let is_regular = (flags & 0x03) == 0;
                if !is_reexport && (is_stub_and_resolver || is_regular) {
                    if let Some(sym_off) = read_uleb128(trie, &mut tpos) {
                        let target = image_va.wrapping_add(sym_off);
                        let vaddr = target & !1;
                        if vaddr != 0 && va_to_offset(vaddr, mappings).is_some() {
                            let key = BlockKey {
                                vaddr,
                                isa_mode: target & 1,
                            };
                            out.push((key, func));
                        }
                    }
                }
            }
        }
        pos = term_end;
    }
    let Some(&child_count) = trie.get(pos) else {
        return;
    };
    pos += 1;
    let saved_len = prefix.len();
    for _ in 0..child_count {
        let Some(nul_rel) = trie.get(pos..).and_then(|s| s.iter().position(|&b| b == 0)) else {
            break;
        };
        let edge = std::str::from_utf8(&trie[pos..pos + nul_rel]).unwrap_or("");
        pos += nul_rel + 1;
        let Some(child_off) = read_uleb128(trie, &mut pos) else {
            break;
        };
        prefix.truncate(saved_len);
        prefix.push_str(edge);
        walk_export_trie(
            trie,
            child_off as usize,
            prefix,
            is_libc,
            image_va,
            mappings,
            out,
            depth + 1,
        );
    }
    prefix.truncate(saved_len);
}

pub fn discover(cache: &[u8], mappings: &[(u32, u32, u32)]) -> Vec<(BlockKey, JitFunction)> {
    let mut out = Vec::new();
    if std::env::var_os("ALUMINA_DISABLE_NATIVE_ACCEL").is_some() || cache.len() < 32 {
        return out;
    }
    let pos = read_u32(cache, 24) as usize;
    let images = read_u32(cache, 28) as usize;
    if pos.checked_add(images.saturating_mul(32)).is_none_or(|end| end > cache.len()) {
        return out;
    }
    let entries = &cache[pos..pos + images * 32];
    for i in 0..images {
        let entry = i * 32;
        let path_offset = read_u32(entries, entry + 24) as usize;
        let name_full = string_at(cache, path_offset);
        let name = name_full.rsplit('/').next().unwrap_or("");
        let is_libc = matches!(
            name,
            "libsystem_c.dylib" | "libsystem_platform.dylib" | "libSystem.B.dylib"
        );
        let is_zlib = name == "libz.1.dylib";
        if !is_libc && !is_zlib {
            continue;
        }
        let image_va = read_u64(entries, entry);
        let Some(start) = va_to_offset(image_va, mappings) else {
            continue;
        };
        if start + 28 > cache.len() {
            continue;
        }
        let ncmds = read_u32(cache, start + 16) as usize;
        let sizeofcmds = read_u32(cache, start + 20) as usize;
        if start + 28 + sizeofcmds > cache.len() {
            continue;
        }
        let commands = &cache[start + 28..start + 28 + sizeofcmds];
        let mut cmd = 0usize;
        for _ in 0..ncmds {
            if cmd + 8 > commands.len() {
                break;
            }
            let cmd_type = read_u32(commands, cmd);
            let cmd_size = read_u32(commands, cmd + 4) as usize;
            if cmd_size < 8 || cmd + cmd_size > commands.len() {
                break;
            }
            // LC_DYLD_INFO (0x22) / LC_DYLD_INFO_ONLY (0x8000_0022): export trie.
            if (cmd_type == 0x22 || cmd_type == 0x8000_0022) && cmd_size >= 48 {
                let export_off = read_u32(commands, cmd + 40) as usize;
                let export_size = read_u32(commands, cmd + 44) as usize;
                if export_size > 0
                    && export_off
                        .checked_add(export_size)
                        .is_some_and(|e| e <= cache.len())
                {
                    let mut prefix = String::new();
                    walk_export_trie(
                        &cache[export_off..export_off + export_size],
                        0,
                        &mut prefix,
                        is_libc,
                        image_va,
                        mappings,
                        &mut out,
                        0,
                    );
                }
            } else if is_libc && cmd_type == 2 && cmd_size >= 24 {
                // Also bind concrete $VARIANT$ implementations (never bare resolver symbols).
                let symoff = read_u32(commands, cmd + 8) as usize;
                let nsyms = read_u32(commands, cmd + 12) as usize;
                let stroff = read_u32(commands, cmd + 16) as usize;
                let strsize = read_u32(commands, cmd + 20) as usize;
                if symoff.checked_add(12 * nsyms).is_none_or(|e| e > cache.len())
                    || stroff.checked_add(strsize).is_none_or(|e| e > cache.len())
                {
                    break;
                }
                let symbols = &cache[symoff..symoff + 12 * nsyms];
                let strtab = &cache[stroff..stroff + strsize];
                for at in (0..symbols.len()).step_by(12) {
                    let n_type = symbols[at + 4];
                    let n_sect = symbols[at + 5];
                    if n_sect == 0 || (n_type & 0xe0) != 0 || (n_type & 0x0e) != 0x0e {
                        continue;
                    }
                    let str_index = read_u32(symbols, at) as usize;
                    let sym = string_at(strtab, str_index);
                    let Some(func) = match_variant_symbol(sym) else {
                        continue;
                    };
                    let value = read_u32(symbols, at + 8);
                    let n_desc = read_u16(symbols, at + 6);
                    let vaddr = u64::from(value & !1);
                    if vaddr == 0 || va_to_offset(vaddr, mappings).is_none() {
                        continue;
                    }
                    let thumb = (n_desc & 8) != 0 || (value & 1) != 0;
                    let key = BlockKey {
                        vaddr,
                        isa_mode: u64::from(thumb),
                    };
                    out.push((key, func));
                }
            }
            cmd += cmd_size;
        }
    }
    out.sort_unstable_by_key(|(k, _)| (k.vaddr, k.isa_mode));
    out.dedup_by_key(|(k, _)| *k);
    if std::env::var_os("ARMV7_FRAME_TIMING").is_some()
        || std::env::var_os("ALUMINA_TRACE_NATIVE_ACCEL").is_some()
    {
        eprintln!("native-accel installed {} overrides", out.len());
    }
    out
}

pub fn install(lifts: &SharedLifts, overrides: &[(BlockKey, JitFunction)]) {
    for &(key, func) in overrides {
        lifts.register_native_override(key, func);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Machine, reg, set};
    use crate::pack::Pack;
    use icicle_vm::cpu::mem::{Mapping, perm};
    use std::path::Path;

    fn test_machine() -> Machine {
        let spec = Path::new("resources");
        let mut m = Machine::empty(Pack::empty(), spec, "/sbin/launchd", true).unwrap();
        m.vm.jit_warmup = 0;
        let rw = Mapping { perm: perm::READ | perm::WRITE | perm::INIT, value: 0 };
        let rx = Mapping { perm: perm::READ | perm::EXEC | perm::INIT, value: 0 };
        let ro = Mapping { perm: perm::READ | perm::INIT, value: 0 };
        assert!(m.vm.cpu.mem.map_memory_len(0x10000, 0x1000, rx));
        assert!(m.vm.cpu.mem.map_memory_len(0x20000, 0x2000, rw));
        assert!(m.vm.cpu.mem.map_memory_len(0x30000, 0x1000, ro));
        m.vm.cpu.mem.write_bytes(0x10000, &0xe12fff1eu32.to_le_bytes(), perm::NONE).unwrap();
        m.vm.cpu.mem.write_bytes(0x10100, &0xef000000u32.to_le_bytes(), perm::NONE).unwrap();
        m.vm.share_text(0x10000..0x11000, &m.world.lifts);
        m
    }

    #[test]
    fn native_memmove_handles_overlap_and_page_boundary() {
        let mut m = test_machine();
        let data: Vec<u8> = (0..5000).map(|i| (i * 37 + 13) as u8).collect();
        m.vm.cpu.mem.write_bytes(0x20100, &data, perm::NONE).unwrap();
        assert!(m.vm.cpu.mem.fast_memmove(0x20200, 0x20100, data.len()));
        let mut readback = vec![0u8; data.len()];
        m.vm.cpu.mem.read_bytes(0x20200, &mut readback, perm::NONE).unwrap();
        assert_eq!(readback, data);
        assert!(m.vm.cpu.mem.fast_memmove(0x20080, 0x20200, data.len()));
        m.vm.cpu.mem.read_bytes(0x20080, &mut readback, perm::NONE).unwrap();
        assert_eq!(readback, data);
        assert!(m.vm.cpu.mem.fast_memmove(0x20090, 0x20080, 200));
        let mut small = vec![0u8; 200];
        m.vm.cpu.mem.read_bytes(0x20090, &mut small, perm::NONE).unwrap();
        assert_eq!(small, data[..200]);
    }

    #[test]
    fn native_overrides_fall_back_cleanly_on_fault_without_corruption() {
        let mut m = test_machine();
        m.vm.cpu.mem.write_bytes(0x20000, b"ABCDEFGH", perm::NONE).unwrap();
        assert!(!m.vm.cpu.mem.fast_memmove(0x30000, 0x20000, 8));
        assert!(!m.vm.cpu.mem.fast_memset(0x30000, 0x55, 8));
        m.vm.cpu.mem.write_bytes(0x21ff8, b"12345678", perm::NONE).unwrap();
        assert!(!m.vm.cpu.mem.fast_memset(0x21ff8, 0xaa, 16));
        let mut check = [0u8; 8];
        m.vm.cpu.mem.read_bytes(0x21ff8, &mut check, perm::NONE).unwrap();
        assert_eq!(&check, b"12345678");
    }

    #[test]
    fn native_jit_override_executes_and_returns_with_thumb_bit() {
        let mut m = test_machine();
        m.world.lifts.register_native_override(
            BlockKey { vaddr: 0x10000, isa_mode: 0 },
            native_adler32,
        );
        m.vm.cpu.mem.write_bytes(0x20000, b"Wikipedia", perm::NONE).unwrap();
        set(&mut m.vm.cpu, 0, 1);
        set(&mut m.vm.cpu, 1, 0x20000);
        set(&mut m.vm.cpu, 2, 9);
        set(&mut m.vm.cpu, 14, 0x10100);
        m.vm.cpu.set_isa_mode(0);
        m.vm.cpu.write_pc(0x10000);
        let _ = m.vm.run();
        assert_eq!(reg(&m.vm.cpu, 0), 0x11e6_0398);
        assert_eq!(m.vm.cpu.read_pc(), 0x10100);

        let mut m2 = test_machine();
        m2.vm.cpu.mem.write_bytes(0x10100, &0xdf00u16.to_le_bytes(), perm::NONE).unwrap();
        m2.world.lifts.register_native_override(
            BlockKey { vaddr: 0x10000, isa_mode: 0 },
            native_crc32,
        );
        m2.vm.cpu.mem.write_bytes(0x20000, b"123456789", perm::NONE).unwrap();
        set(&mut m2.vm.cpu, 0, 0);
        set(&mut m2.vm.cpu, 1, 0x20000);
        set(&mut m2.vm.cpu, 2, 9);
        set(&mut m2.vm.cpu, 14, 0x10101);
        m2.vm.cpu.set_isa_mode(0);
        m2.vm.cpu.write_pc(0x10000);
        let _ = m2.vm.run();
        assert_eq!(reg(&m2.vm.cpu, 0), 0xcbf4_3926);
        assert_eq!(m2.vm.cpu.read_pc(), 0x10100);
        assert_eq!(m2.vm.cpu.isa_mode(), 1);
    }

    #[test]
    fn native_memcmp_and_strlen_match_c_semantics() {
        let mut m = test_machine();
        m.vm.cpu.mem.write_bytes(0x20ff8, b"hello world\0", perm::NONE).unwrap();
        m.vm.cpu.mem.write_bytes(0x20100, b"hello worle\0", perm::NONE).unwrap();
        assert_eq!(m.vm.cpu.mem.fast_strlen(0x20ff8), Some(11));
        assert_eq!(m.vm.cpu.mem.fast_memcmp(0x20ff8, 0x20100, 10), Some(0));
        assert_eq!(m.vm.cpu.mem.fast_memcmp(0x20ff8, 0x20100, 11), Some(-1));
        assert_eq!(m.vm.cpu.mem.fast_memcmp(0x20100, 0x20ff8, 11), Some(1));
    }

    #[test]
    fn fast_string_and_memchr_semantics() {
        let mut m = test_machine();
        m.vm.cpu.fuel.remaining = 10_000;
        let r = regs(&m.vm.cpu);
        m.vm.cpu.mem.write_bytes(0x20000, b"hello\0", perm::NONE).unwrap();
        m.vm.cpu.mem.write_bytes(0x20100, b"hellp\0", perm::NONE).unwrap();
        m.vm.cpu.mem.write_bytes(0x20200, b"hello\0", perm::NONE).unwrap();
        m.vm.cpu.mem.write_bytes(0x20300, &[0xff, 0], perm::NONE).unwrap();

        // strcmp: equal, less, unsigned high byte
        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, 0x20200u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        let next = unsafe { native_strcmp(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(next, 0x10100);
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0) as i32, 0);

        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, 0x20100u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strcmp(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0) as i32, -1);

        m.vm.cpu.write_var(r.r0, 0x20300u32);
        m.vm.cpu.write_var(r.r1, 0x20000u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strcmp(&mut *m.vm.cpu, 0x10000, 0) };
        assert!((m.vm.cpu.read_var::<u32>(r.r0) as i32) > 0);

        // strncmp: prefix equal
        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, 0x20100u32);
        m.vm.cpu.write_var(r.r2, 4u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strncmp(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0) as i32, 0);

        // strchr: hit, NUL hit, miss
        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, b'l' as u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strchr(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x20002);

        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, 0u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strchr(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x20005);

        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, b'z' as u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strchr(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0);

        // memchr
        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, b'o' as u32);
        m.vm.cpu.write_var(r.r2, 5u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_memchr(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x20004);

        // strnlen
        m.vm.cpu.write_var(r.r0, 0x20000u32);
        m.vm.cpu.write_var(r.r1, 3u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strnlen(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 3);

        // strcpy & strncpy
        m.vm.cpu.write_var(r.r0, 0x21000u32);
        m.vm.cpu.write_var(r.r1, 0x20000u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strcpy(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x21000);
        let mut out = [0u8; 6];
        m.vm.cpu.mem.read_bytes(0x21000, &mut out, perm::NONE).unwrap();
        assert_eq!(&out, b"hello\0");

        m.vm.cpu.mem.write_bytes(0x21100, b"XXXXXXXX", perm::NONE).unwrap();
        m.vm.cpu.write_var(r.r0, 0x21100u32);
        m.vm.cpu.write_var(r.r1, 0x20000u32);
        m.vm.cpu.write_var(r.r2, 8u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strncpy(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x21100);
        let mut out8 = [0u8; 8];
        m.vm.cpu.mem.read_bytes(0x21100, &mut out8, perm::NONE).unwrap();
        assert_eq!(&out8, b"hello\0\0\0");

        // Unmapped address falls back cleanly
        m.vm.cpu.write_var(r.r0, 0x9000_0000u32);
        m.vm.cpu.write_var(r.r1, 0x20000u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_strcmp(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.exception, Exception::SWITCH_TO_INTERPRETER);
    }
}
