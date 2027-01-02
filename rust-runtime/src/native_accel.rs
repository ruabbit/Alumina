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

fn supports_resolver_variants(sym: &str) -> bool {
    matches!(sym, "_memcpy" | "_memmove" | "_memset" | "_bzero" | "___bzero")
}

fn decode_thumb2_movw_movt(hw1: u16, hw2: u16) -> Option<(bool, usize, u16)> {
    let op = hw1 & 0xfbf0;
    if (op != 0xf240 && op != 0xf2c0) || (hw2 & 0x8000) != 0 {
        return None;
    }
    let is_movt = op == 0xf2c0;
    let i = (hw1 >> 10) & 1;
    let imm4 = hw1 & 0xf;
    let imm3 = (hw2 >> 12) & 7;
    let rd = ((hw2 >> 8) & 0xf) as usize;
    let imm8 = hw2 & 0xff;
    let imm16 = (imm4 << 12) | (i << 11) | (imm3 << 8) | imm8;
    Some((is_movt, rd, imm16))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ResolverVal {
    Unknown,
    ImmLo(u16),
    Imm32(u32),
    GotAddr(u64),
    Candidate(BlockKey),
}

/// Extract concrete `$VARIANT$` implementation addresses provably returned in `r0`
/// via `bx lr` by an iOS Thumb-2 `STUB_AND_RESOLVER` resolver function (needed when
/// `dyld_shared_cache` redacts `$VARIANT$` symbol names in `LC_SYMTAB`).
///
/// Uses a bounded, strictly acyclic path-sensitive abstract verifier over the
/// elementary Thumb instruction subset emitted by Apple's commpage-dispatching
/// resolvers. Every reachable path must terminate at `bx lr` with a proven
/// `__TEXT` function pointer dereferenced from a PC-relative GOT slot in `r0`;
/// if ANY path hits an unrecognized instruction, backward/out-of-window branch,
/// state-budget overflow, or returns a non-proven value in `r0`, this returns an
/// empty list so the runtime falls back safely to original guest emulation.
fn resolve_stub_variants(
    cache: &[u8],
    mappings: &[(u32, u32, u32)],
    resolver_va: u64,
    text_range: (u64, u64),
) -> Vec<BlockKey> {
    use std::collections::HashSet;

    if (resolver_va & 1) == 0 {
        return Vec::new();
    }
    let va = resolver_va & !1;
    let Some(start_off) = va_to_offset(va, mappings) else {
        return Vec::new();
    };
    let max_len = 256.min(cache.len().saturating_sub(start_off));
    let code = &cache[start_off..start_off + max_len];
    if code.len() < 2 {
        return Vec::new();
    }

    const MAX_STATES: usize = 256;
    let init_regs = [ResolverVal::Unknown; 16];
    let mut worklist: Vec<(usize, [ResolverVal; 16])> = vec![(0, init_regs)];
    let mut visited: HashSet<(usize, [ResolverVal; 16])> = HashSet::new();
    visited.insert((0, init_regs));
    let mut out: Vec<BlockKey> = Vec::new();

    let enqueue = |next_p: usize,
                   next_regs: [ResolverVal; 16],
                   worklist: &mut Vec<(usize, [ResolverVal; 16])>,
                   visited: &mut HashSet<(usize, [ResolverVal; 16])>|
     -> bool {
        if next_p >= code.len() {
            return false;
        }
        if visited.insert((next_p, next_regs)) {
            if visited.len() > MAX_STATES {
                return false;
            }
            worklist.push((next_p, next_regs));
        }
        true
    };

    while let Some((p, mut regs)) = worklist.pop() {
        if p + 2 > code.len() {
            return Vec::new();
        }
        let hw1 = read_u16(code, p);
        let cur_va = va + p as u64;

        // 32-bit Thumb-2 instructions: accept ONLY `movw` / `movt` (rd != 15).
        if matches!(hw1 & 0xf800, 0xe800 | 0xf000 | 0xf800) {
            if p + 4 > code.len() {
                return Vec::new();
            }
            let hw2 = read_u16(code, p + 2);
            let Some((is_movt, rd, imm16)) = decode_thumb2_movw_movt(hw1, hw2) else {
                return Vec::new();
            };
            if rd == 15 {
                return Vec::new();
            }
            if is_movt {
                regs[rd] = match regs[rd] {
                    ResolverVal::ImmLo(lo) => {
                        ResolverVal::Imm32((u32::from(imm16) << 16) | u32::from(lo))
                    }
                    _ => ResolverVal::Unknown,
                };
            } else {
                regs[rd] = ResolverVal::ImmLo(imm16);
            }
            if !enqueue(p + 4, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // `bx lr`: the ONLY accepted exit. `r0` MUST hold a proven GOT-loaded __TEXT target.
        if hw1 == 0x4770 {
            let ResolverVal::Candidate(key) = regs[0] else {
                return Vec::new();
            };
            if !out.contains(&key) {
                out.push(key);
            }
            continue;
        }

        // `nop`
        if hw1 == 0xbf00 {
            if !enqueue(p + 2, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // Single-instruction `it <cond>` followed by Thumb-16 `mov rD, rM` (iOS 5.x pattern).
        if (hw1 & 0xff0f) == 0xbf08 && (hw1 & 0x00f0) < 0xe0 {
            if p + 4 > code.len() {
                return Vec::new();
            }
            let next_hw = read_u16(code, p + 2);
            if (next_hw & 0xff00) != 0x4600 {
                return Vec::new();
            }
            let rd = usize::from((next_hw & 7) | ((next_hw >> 4) & 8));
            let rm = usize::from((next_hw >> 3) & 0xf);
            if rd == 15 || rm == 15 {
                return Vec::new();
            }
            let mut taken_regs = regs;
            taken_regs[rd] = regs[rm];
            if !enqueue(p + 4, regs, &mut worklist, &mut visited)
                || !enqueue(p + 4, taken_regs, &mut worklist, &mut visited)
            {
                return Vec::new();
            }
            continue;
        }

        // `movs rD, #imm8` (Thumb-16 T1): sets `rD` to zero-extended 8-bit immediate
        // (emitted on iOS 5.0 `9A334` to build commpage address `0x4000_0080` before `movt`).
        // Produces `ImmLo`, never `Candidate`, so clobbering `r0` before `bx lr` still fails.
        if (hw1 & 0xf800) == 0x2000 {
            let rd = usize::from((hw1 >> 8) & 7);
            regs[rd] = ResolverVal::ImmLo(hw1 & 0xff);
            if !enqueue(p + 2, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // `ldr rD, [pc, #imm8*4]` (Thumb-16 literal pool load, iOS 4.3 `8L1` pattern):
        // loads a 32-bit PC-relative displacement or constant into `rD` as `Imm32`.
        if (hw1 & 0xf800) == 0x4800 {
            let rd = usize::from((hw1 >> 8) & 7);
            let lit_va = ((cur_va + 4) & !3).wrapping_add(u64::from(hw1 & 0xff) << 2);
            regs[rd] = if let Some(lit_off) = va_to_offset(lit_va, mappings)
                && lit_off + 4 <= cache.len()
            {
                ResolverVal::Imm32(read_u32(cache, lit_off))
            } else {
                ResolverVal::Unknown
            };
            if !enqueue(p + 2, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // `add rD, pc`: compute PC-relative GOT slot address.
        if (hw1 & 0xff78) == 0x4478 {
            let rd = usize::from((hw1 & 7) | ((hw1 >> 4) & 8));
            if rd == 15 {
                return Vec::new();
            }
            let disp = match regs[rd] {
                ResolverVal::Imm32(v) => Some(u64::from(v)),
                ResolverVal::ImmLo(lo) => Some(u64::from(lo)),
                _ => None,
            };
            regs[rd] = match disp {
                Some(d) => ResolverVal::GotAddr(u64::from(
                    cur_va.wrapping_add(4).wrapping_add(d) as u32,
                )),
                None => ResolverVal::Unknown,
            };
            if !enqueue(p + 2, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // `ldr rD, [rN, #0]` (Thumb-16 T1, imm5 == 0): dereference GOT slot or commpage word.
        if (hw1 & 0xffc0) == 0x6800 {
            let rd = usize::from(hw1 & 7);
            let rn = usize::from((hw1 >> 3) & 7);
            regs[rd] = match regs[rn] {
                ResolverVal::GotAddr(slot_va) => {
                    if let Some(slot_off) = va_to_offset(slot_va, mappings)
                        && slot_off + 4 <= cache.len()
                    {
                        let target = u64::from(read_u32(cache, slot_off));
                        let vaddr = target & !1;
                        if vaddr != 0
                            && vaddr != va
                            && vaddr >= text_range.0
                            && vaddr < text_range.1
                            && va_to_offset(vaddr, mappings).is_some()
                        {
                            ResolverVal::Candidate(BlockKey {
                                vaddr,
                                isa_mode: target & 1,
                            })
                        } else {
                            ResolverVal::Unknown
                        }
                    } else {
                        ResolverVal::Unknown
                    }
                }
                _ => ResolverVal::Unknown,
            };
            if !enqueue(p + 2, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // `mov rD, rM` (Thumb-16 T1)
        if (hw1 & 0xff00) == 0x4600 {
            let rd = usize::from((hw1 & 7) | ((hw1 >> 4) & 8));
            let rm = usize::from((hw1 >> 3) & 0xf);
            if rd == 15 || rm == 15 {
                return Vec::new();
            }
            regs[rd] = regs[rm];
            if !enqueue(p + 2, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // Flags-only comparisons: `cmp rN, rM`, `tst rN, rM`, `cmp rN, #imm8`.
        if (hw1 & 0xffc0) == 0x4280 || (hw1 & 0xffc0) == 0x4200 || (hw1 & 0xf800) == 0x2800 {
            if !enqueue(p + 2, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // Conditional branch `B<c>` T1 (strictly forward within window).
        if (hw1 & 0xf000) == 0xd000 && ((hw1 >> 8) & 0xf) < 14 {
            let imm = i64::from((hw1 & 0xff) as i8) << 1;
            let target_off = (p as i64) + 4 + imm;
            if target_off <= p as i64 || (target_off as usize) >= code.len() {
                return Vec::new();
            }
            if !enqueue(p + 2, regs, &mut worklist, &mut visited)
                || !enqueue(target_off as usize, regs, &mut worklist, &mut visited)
            {
                return Vec::new();
            }
            continue;
        }

        // `cbz` / `cbnz` (strictly forward within window).
        if (hw1 & 0xf500) == 0xb100 {
            let i = usize::from((hw1 >> 9) & 1);
            let imm5 = usize::from((hw1 >> 3) & 0x1f);
            let target_off = p + 4 + (((i << 5) | imm5) << 1);
            if target_off <= p || target_off >= code.len() {
                return Vec::new();
            }
            if !enqueue(p + 2, regs, &mut worklist, &mut visited)
                || !enqueue(target_off, regs, &mut worklist, &mut visited)
            {
                return Vec::new();
            }
            continue;
        }

        // Unconditional branch `B` T2 (strictly forward within window).
        if (hw1 & 0xf800) == 0xe000 {
            let raw = (hw1 & 0x7ff) as i16;
            let imm = i64::from((raw << 5) >> 5) << 1;
            let target_off = (p as i64) + 4 + imm;
            if target_off <= p as i64 || (target_off as usize) >= code.len() {
                return Vec::new();
            }
            if !enqueue(target_off as usize, regs, &mut worklist, &mut visited) {
                return Vec::new();
            }
            continue;
        }

        // Any unrecognized instruction bails out completely.
        return Vec::new();
    }

    out.sort_unstable_by_key(|k| (k.vaddr, k.isa_mode));
    out
}

/// Deduplicate discovered overrides by `BlockKey`. If two sources bind the same
/// `(vaddr, isa_mode)` to different native handlers, drop ALL entries for that
/// key so the runtime falls back safely to original guest emulation.
fn dedup_drop_conflicts(mut entries: Vec<(BlockKey, JitFunction)>) -> Vec<(BlockKey, JitFunction)> {
    entries.sort_unstable_by_key(|(k, _)| (k.vaddr, k.isa_mode));
    let mut out = Vec::with_capacity(entries.len());
    let mut i = 0usize;
    while i < entries.len() {
        let key = entries[i].0;
        let first_fn = entries[i].1;
        let mut j = i + 1;
        let mut conflict = false;
        while j < entries.len() && entries[j].0 == key {
            if entries[j].1 as *const () != first_fn as *const () {
                conflict = true;
            }
            j += 1;
        }
        if !conflict {
            out.push((key, first_fn));
        }
        i = j;
    }
    out
}

fn walk_export_trie(
    cache: &[u8],
    trie: &[u8],
    node_off: usize,
    prefix: &mut String,
    is_libc: bool,
    image_va: u64,
    text_range: (u64, u64),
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
            let term = &trie[pos..term_end];
            let mut tpos = 0usize;
            if let Some(flags) = read_uleb128(term, &mut tpos) {
                // Skip REEXPORT (0x08); for STUB_AND_RESOLVER (0x10) take the
                // callable entry stub (first offset), and for verified memory
                // functions inspect the Thumb-2 resolver (second offset).
                let is_reexport = (flags & 0x08) != 0;
                let is_stub_and_resolver = (flags & 0x10) != 0;
                let is_regular = (flags & 0x03) == 0;
                if !is_reexport && (is_stub_and_resolver || is_regular) {
                    if let Some(sym_off) = read_uleb128(term, &mut tpos) {
                        let target = image_va.wrapping_add(sym_off);
                        let vaddr = target & !1;
                        if vaddr != 0 && va_to_offset(vaddr, mappings).is_some() {
                            let key = BlockKey {
                                vaddr,
                                isa_mode: target & 1,
                            };
                            out.push((key, func));
                        }
                        // For STUB_AND_RESOLVER (0x10) on verified libc memory
                        // functions only, inspect the Thumb-2 resolver to bind
                        // concrete $VARIANT$ targets provably returned in r0.
                        if is_libc
                            && is_stub_and_resolver
                            && supports_resolver_variants(prefix)
                            && let Some(resolver_off) = read_uleb128(term, &mut tpos)
                        {
                            let resolver_va = image_va.wrapping_add(resolver_off);
                            for key in
                                resolve_stub_variants(cache, mappings, resolver_va, text_range)
                            {
                                out.push((key, func));
                            }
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
            cache,
            trie,
            child_off as usize,
            prefix,
            is_libc,
            image_va,
            text_range,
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
        let mut text_range = (image_va, image_va.saturating_add(0x20_0000));
        {
            let mut scan = 0usize;
            for _ in 0..ncmds {
                if scan + 8 > commands.len() {
                    break;
                }
                let ct = read_u32(commands, scan);
                let cs = read_u32(commands, scan + 4) as usize;
                if cs < 8 || scan + cs > commands.len() {
                    break;
                }
                if ct == 1 && cs >= 32 {
                    let seg = string_at(&commands[scan + 8..scan + 24], 0);
                    if seg == "__TEXT" {
                        let vmaddr = u64::from(read_u32(commands, scan + 24));
                        let vmsize = u64::from(read_u32(commands, scan + 28));
                        if vmsize > 0 {
                            text_range = (vmaddr, vmaddr.saturating_add(vmsize));
                            break;
                        }
                    }
                }
                scan += cs;
            }
        }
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
                        cache,
                        &cache[export_off..export_off + export_size],
                        0,
                        &mut prefix,
                        is_libc,
                        image_va,
                        text_range,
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
    let out = dedup_drop_conflicts(out);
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

    fn encode_thumb2_movw_movt(is_movt: bool, rd: u16, imm16: u16) -> [u8; 4] {
        let i = (imm16 >> 11) & 1;
        let imm4 = (imm16 >> 12) & 0xf;
        let imm3 = (imm16 >> 8) & 7;
        let imm8 = imm16 & 0xff;
        let base = if is_movt { 0xf2c0u16 } else { 0xf240u16 };
        let hw1 = base | (i << 10) | imm4;
        let hw2 = (imm3 << 12) | ((rd & 0xf) << 8) | imm8;
        let mut bytes = [0u8; 4];
        bytes[0..2].copy_from_slice(&hw1.to_le_bytes());
        bytes[2..4].copy_from_slice(&hw2.to_le_bytes());
        bytes
    }

    #[test]
    fn resolver_variant_scanner_extracts_variants_without_bleeding() {
        // Synthetic __TEXT (0x1000_0000..0x1000_1000) + __DATA GOT (0x1002_0000..0x1002_1000).
        let mut cache = vec![0u8; 0x3000];
        let mappings = [
            (0x1000_0000u32, 0x1000u32, 0x0000u32),
            (0x1002_0000u32, 0x1000u32, 0x1000u32),
        ];
        let text_range = (0x1000_0000u64, 0x1000_1000u64);
        let write_u32 = |buf: &mut [u8], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        // GOT slots in __DATA:
        // slot 0: Thumb variant 0x1000_0501
        // slot 1: ARM variant   0x1000_0600
        // slot 2: Thumb variant 0x1000_0681
        // slot 3: Adjacent decoy resolver's target 0x1000_0701 (must NOT bleed!)
        write_u32(&mut cache, 0x1000, 0x1000_0501);
        write_u32(&mut cache, 0x1004, 0x1000_0600);
        write_u32(&mut cache, 0x1008, 0x1000_0681);
        write_u32(&mut cache, 0x100c, 0x1000_0701);

        let emit_add_pc_load = |code: &mut Vec<u8>, base_va: u64, rd: u16, slot_va: u64| {
            let add_va = base_va + code.len() as u64 + 8;
            let disp = slot_va.wrapping_sub(add_va + 4) as u32;
            code.extend_from_slice(&encode_thumb2_movw_movt(false, rd, (disp & 0xffff) as u16));
            code.extend_from_slice(&encode_thumb2_movw_movt(true, rd, (disp >> 16) as u16));
            let add_hw: u16 = 0x4478 | (rd & 7) | ((rd & 8) << 4);
            code.extend_from_slice(&add_hw.to_le_bytes());
        };

        // Pattern A (iOS 6.x style): commpage load + cmp + beq/b + shared `ldr r0, [r0]; bx lr`,
        // followed immediately by an adjacent decoy resolver loading slot 3.
        {
            let base_va = 0x1000_0100u64;
            let mut code = Vec::new();
            // movw/movt r0, #0xffff1080; movw/movt r1, #0x0cc90e64; ldr r0, [r0]; cmp r0, r1
            code.extend_from_slice(&encode_thumb2_movw_movt(false, 0, 0x1080));
            code.extend_from_slice(&encode_thumb2_movw_movt(true, 0, 0xffff));
            code.extend_from_slice(&encode_thumb2_movw_movt(false, 1, 0x0e64));
            code.extend_from_slice(&encode_thumb2_movw_movt(true, 1, 0x0cc9));
            code.extend_from_slice(&0x6800u16.to_le_bytes()); // ldr r0, [r0]
            code.extend_from_slice(&0x4288u16.to_le_bytes()); // cmp r0, r1
            let beq_off = code.len();
            code.extend_from_slice(&0xd000u16.to_le_bytes()); // beq -> branch_b
            // Branch A: slot 0 -> early `ldr r0, [r0]; bx lr`
            emit_add_pc_load(&mut code, base_va, 0, 0x1002_0000);
            code.extend_from_slice(&0x6800u16.to_le_bytes()); // ldr r0, [r0]
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            // Branch B: slot 1 -> `ldr r2, [r2]; mov r0, r2; b common_ret`
            let branch_b_off = code.len();
            let beq_imm8 = ((branch_b_off as isize - (beq_off as isize + 4)) / 2) as u8;
            code[beq_off..beq_off + 2].copy_from_slice(&(0xd000u16 | u16::from(beq_imm8)).to_le_bytes());
            let bne_off = code.len();
            code.extend_from_slice(&0xd100u16.to_le_bytes()); // bne -> branch_c
            emit_add_pc_load(&mut code, base_va, 2, 0x1002_0004);
            code.extend_from_slice(&0x6812u16.to_le_bytes()); // ldr r2, [r2]
            code.extend_from_slice(&0x4610u16.to_le_bytes()); // mov r0, r2
            let b_common_off = code.len();
            code.extend_from_slice(&0xe000u16.to_le_bytes()); // b common_ret
            // Branch C: slot 2 -> `ldr r0, [r0]` then fallthrough to common_ret
            let branch_c_off = code.len();
            let bne_imm8 = ((branch_c_off as isize - (bne_off as isize + 4)) / 2) as u8;
            code[bne_off..bne_off + 2].copy_from_slice(&(0xd100u16 | u16::from(bne_imm8)).to_le_bytes());
            emit_add_pc_load(&mut code, base_va, 0, 0x1002_0008);
            code.extend_from_slice(&0x6800u16.to_le_bytes()); // ldr r0, [r0]
            // common_ret: bx lr
            let common_off = code.len();
            let b_imm11 = (((common_off as isize - (b_common_off as isize + 4)) / 2) & 0x7ff) as u16;
            code[b_common_off..b_common_off + 2]
                .copy_from_slice(&(0xe000u16 | b_imm11).to_le_bytes());
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            // Adjacent decoy resolver: loads slot 3 (must NOT bleed!)
            emit_add_pc_load(&mut code, base_va, 0, 0x1002_000c);
            code.extend_from_slice(&0x6800u16.to_le_bytes());
            code.extend_from_slice(&0x4770u16.to_le_bytes());

            cache[0x100..0x100 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert_eq!(
                keys,
                vec![
                    BlockKey { vaddr: 0x1000_0500, isa_mode: 1 },
                    BlockKey { vaddr: 0x1000_0600, isa_mode: 0 },
                    BlockKey { vaddr: 0x1000_0680, isa_mode: 1 },
                ],
                "iOS 6.x pattern must extract all proven r0 returns without bleeding into adjacent resolver"
            );
            // Non-Thumb resolver returns empty safely.
            assert!(resolve_stub_variants(&cache, &mappings, base_va, text_range).is_empty());
        }

        // Pattern B (iOS 5.x style): `it eq; moveq r0, r1; bx lr`.
        {
            let base_va = 0x1000_0180u64;
            let mut code = Vec::new();
            emit_add_pc_load(&mut code, base_va, 0, 0x1002_0000);
            emit_add_pc_load(&mut code, base_va, 1, 0x1002_0004);
            code.extend_from_slice(&0x6800u16.to_le_bytes()); // ldr r0, [r0]
            code.extend_from_slice(&0x6809u16.to_le_bytes()); // ldr r1, [r1]
            code.extend_from_slice(&0x429au16.to_le_bytes()); // cmp r2, r3
            code.extend_from_slice(&0xbf08u16.to_le_bytes()); // it eq
            code.extend_from_slice(&0x4608u16.to_le_bytes()); // moveq r0, r1
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            cache[0x180..0x180 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert_eq!(
                keys,
                vec![
                    BlockKey { vaddr: 0x1000_0500, isa_mode: 1 },
                    BlockKey { vaddr: 0x1000_0600, isa_mode: 0 },
                ],
                "iOS 5.x `it eq; moveq r0, r1; bx lr` must return both proven variants"
            );
        }
    }

    #[test]
    fn resolver_counterexamples_reject_unproven_returns_truncation_and_conflicts() {
        let mut cache = vec![0u8; 0x3000];
        let mappings = [
            (0x1000_0000u32, 0x1000u32, 0x0000u32),
            (0x1002_0000u32, 0x1000u32, 0x1000u32),
        ];
        let text_range = (0x1000_0000u64, 0x1000_1000u64);
        let write_u32 = |buf: &mut [u8], off: usize, v: u32| {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        };
        write_u32(&mut cache, 0x1000, 0x1000_0501); // valid variant A (Thumb)
        write_u32(&mut cache, 0x1004, 0x1000_0600); // unrelated same-image __TEXT fn B (ARM)
        write_u32(&mut cache, 0x1008, 0x1000_0701); // adjacent decoy fn C (Thumb)
        write_u32(&mut cache, 0x100c, 0x1002_0500); // data pointer outside __TEXT

        let emit_got_load = |code: &mut Vec<u8>, base_va: u64, rd: u16, slot_va: u64| {
            let add_va = base_va + code.len() as u64 + 8;
            let disp = slot_va.wrapping_sub(add_va + 4) as u32;
            code.extend_from_slice(&encode_thumb2_movw_movt(false, rd, (disp & 0xffff) as u16));
            code.extend_from_slice(&encode_thumb2_movw_movt(true, rd, (disp >> 16) as u16));
            let add_hw: u16 = 0x4478 | (rd & 7) | ((rd & 8) << 4);
            code.extend_from_slice(&add_hw.to_le_bytes());
            let ldr_hw: u16 = 0x6800 | (rd & 7) | ((rd & 7) << 3);
            code.extend_from_slice(&ldr_hw.to_le_bytes());
        };

        // 1. Unrelated same-image __TEXT function pointer loaded into r2, never moved to r0!
        //    r0 gets valid variant A, r2 gets unrelated B, then `bx lr` returns only r0 (A).
        {
            let base_va = 0x1000_0200u64;
            let mut code = Vec::new();
            emit_got_load(&mut code, base_va, 0, 0x1002_0000); // r0 = A
            emit_got_load(&mut code, base_va, 2, 0x1002_0004); // r2 = B (NOT returned!)
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            cache[0x200..0x200 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert_eq!(
                keys,
                vec![BlockKey { vaddr: 0x1000_0500, isa_mode: 1 }],
                "must NOT collect unrelated same-image __TEXT pointer in r2 that is never returned in r0"
            );
        }

        // 2a. r0 loaded from GOT then overwritten (`mov r0, r3`) before `bx lr` -> MUST reject!
        {
            let base_va = 0x1000_0300u64;
            let mut code = Vec::new();
            emit_got_load(&mut code, base_va, 0, 0x1002_0000); // r0 = A
            code.extend_from_slice(&0x4618u16.to_le_bytes()); // mov r0, r3 (overwrites r0!)
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            cache[0x300..0x300 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert!(
                keys.is_empty(),
                "must reject when r0 is overwritten via mov before bx lr, got {keys:?}"
            );
        }

        // 2b. r0 overwritten by `movs r0, #0` (unrecognized opcode) before `bx lr` -> MUST reject!
        {
            let base_va = 0x1000_0340u64;
            let mut code = Vec::new();
            emit_got_load(&mut code, base_va, 0, 0x1002_0000); // r0 = A
            code.extend_from_slice(&0x2000u16.to_le_bytes()); // movs r0, #0
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            cache[0x340..0x340 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert!(
                keys.is_empty(),
                "must reject when r0 is clobbered by movs before bx lr, got {keys:?}"
            );
        }

        // 3. No provable `bx lr` return (loads r0, then falls into `blx r2` / `pop {pc}`) -> MUST reject!
        {
            let base_va = 0x1000_0400u64;
            let mut code = Vec::new();
            emit_got_load(&mut code, base_va, 0, 0x1002_0000); // r0 = A
            code.extend_from_slice(&0x4790u16.to_le_bytes()); // blx r2 (indirect call, no bx lr!)
            code.extend_from_slice(&0xbd00u16.to_le_bytes()); // pop {pc}
            cache[0x400..0x400 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert!(
                keys.is_empty(),
                "must reject resolver with no provable bx lr return, got {keys:?}"
            );
        }

        // 4. `add r0, pc` WITHOUT `ldr r0, [r0]` (returns GOT slot address, not dereferenced target) -> MUST reject!
        {
            let base_va = 0x1000_0480u64;
            let mut code = Vec::new();
            let add_va = base_va + 8;
            let disp = 0x1002_0000u64.wrapping_sub(add_va + 4) as u32;
            code.extend_from_slice(&encode_thumb2_movw_movt(false, 0, (disp & 0xffff) as u16));
            code.extend_from_slice(&encode_thumb2_movw_movt(true, 0, (disp >> 16) as u16));
            code.extend_from_slice(&0x4478u16.to_le_bytes()); // add r0, pc (NO ldr!)
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            cache[0x480..0x480 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert!(
                keys.is_empty(),
                "must reject when GOT slot is not dereferenced via ldr before bx lr, got {keys:?}"
            );
        }

        // 5. One branch returns valid variant A, other branch returns data pointer outside __TEXT -> MUST reject all!
        {
            let base_va = 0x1000_0800u64;
            let mut code = Vec::new();
            let beq_off = code.len();
            code.extend_from_slice(&0xd000u16.to_le_bytes()); // beq -> bad_branch
            emit_got_load(&mut code, base_va, 0, 0x1002_0000); // r0 = A
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            let bad_off = code.len();
            let imm8 = ((bad_off as isize - (beq_off as isize + 4)) / 2) as u8;
            code[beq_off..beq_off + 2].copy_from_slice(&(0xd000u16 | u16::from(imm8)).to_le_bytes());
            emit_got_load(&mut code, base_va, 0, 0x1002_000c); // r0 = data ptr outside __TEXT
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            cache[0x800..0x800 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert!(
                keys.is_empty(),
                "must reject entire resolver if any path returns a non-__TEXT pointer, got {keys:?}"
            );
        }

        // 6. Truncated export-trie terminal: term_size=2 (only flags + 1-byte sym_off),
        //    followed immediately by bytes that look like resolver_off=0x201!
        //    walk_export_trie MUST NOT read resolver_off past term_end!
        {
            let mut trie = Vec::new();
            trie.push(0); // root term_size=0
            trie.push(1); // root child_count=1
            trie.extend_from_slice(b"_memcpy\0");
            let child_off = (trie.len() + 1) as u8;
            trie.push(child_off);
            assert_eq!(trie.len(), usize::from(child_off));
            trie.push(2); // term_size = 2 (TRUNCATED: missing resolver_off!)
            trie.push(0x10); // flags = STUB_AND_RESOLVER
            trie.push(0x10); // sym_off = 0x10 (stub at 0x1000_0010)
            // Child section starting right at term_end: if read past term_end as ULEB128 -> 0x201
            trie.push(0x81);
            trie.push(0x04);
            let mut out = Vec::new();
            let mut prefix = String::new();
            walk_export_trie(
                &cache,
                &trie,
                0,
                &mut prefix,
                true,
                0x1000_0000,
                text_range,
                &mappings,
                &mut out,
                0,
            );
            assert_eq!(
                out.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
                vec![BlockKey { vaddr: 0x1000_0010, isa_mode: 0 }],
                "truncated terminal must NOT read resolver_off past term_end"
            );
        }

        // 7. Non-memory STUB_AND_RESOLVER export (`_strlen`) MUST NOT scan resolver variants.
        {
            let mut trie = Vec::new();
            trie.push(0); // root term_size=0
            trie.push(1); // root child_count=1
            trie.extend_from_slice(b"_strlen\0");
            let child_off = (trie.len() + 1) as u8;
            trie.push(child_off);
            trie.push(4); // term_size = 4 (flags + sym_off + 2-byte resolver_off=0x201)
            trie.push(0x10); // flags = STUB_AND_RESOLVER
            trie.push(0x20); // sym_off = 0x20
            trie.push(0x81); // resolver_off = 0x201 (valid resolver at 0x1000_0201!)
            trie.push(0x04);
            trie.push(0); // 0 children
            let mut out = Vec::new();
            let mut prefix = String::new();
            walk_export_trie(
                &cache,
                &trie,
                0,
                &mut prefix,
                true,
                0x1000_0000,
                text_range,
                &mappings,
                &mut out,
                0,
            );
            assert_eq!(
                out.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
                vec![BlockKey { vaddr: 0x1000_0020, isa_mode: 0 }],
                "non-memory STUB_AND_RESOLVER export must NOT scan resolver variants"
            );
        }

        // 8. Adjacent function right after bx lr (with valid r0 return) must NOT bleed.
        {
            let base_va = 0x1000_04c0u64;
            let mut code = Vec::new();
            emit_got_load(&mut code, base_va, 0, 0x1002_0000); // r0 = A
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            // Adjacent function immediately after bx lr loading C into r0:
            emit_got_load(&mut code, base_va, 0, 0x1002_0008); // r0 = C (adjacent fn!)
            code.extend_from_slice(&0x4770u16.to_le_bytes()); // bx lr
            cache[0x4c0..0x4c0 + code.len()].copy_from_slice(&code);
            let keys = resolve_stub_variants(&cache, &mappings, base_va | 1, text_range);
            assert_eq!(
                keys,
                vec![BlockKey { vaddr: 0x1000_0500, isa_mode: 1 }],
                "must NOT bleed into adjacent function after bx lr"
            );
        }

        // 9. Conflicting bindings to the same BlockKey MUST drop ALL entries for that key;
        //    identical handler duplicates (e.g. _memcpy + _memmove -> native_memmove) collapse cleanly.
        {
            let k_shared = BlockKey { vaddr: 0x1000_0500, isa_mode: 1 };
            let k_conflict = BlockKey { vaddr: 0x1000_0600, isa_mode: 0 };
            let k_unique = BlockKey { vaddr: 0x1000_0680, isa_mode: 1 };
            let res = dedup_drop_conflicts(vec![
                (k_shared, native_memmove as JitFunction),
                (k_shared, native_memmove as JitFunction),
                (k_conflict, native_memset as JitFunction),
                (k_conflict, native_bzero as JitFunction),
                (k_unique, native_bzero as JitFunction),
            ]);
            assert_eq!(res.len(), 2, "conflicting BlockKey must be dropped completely");
            assert_eq!(res[0].0, k_shared);
            assert_eq!(res[0].1 as *const (), native_memmove as *const ());
            assert_eq!(res[1].0, k_unique);
            assert_eq!(res[1].1 as *const (), native_bzero as *const ());
        }
    }

    #[test]
    fn native_memory_handlers_preserve_return_values_and_overlap_semantics() {
        let mut m = test_machine();
        m.vm.cpu.fuel.remaining = 100_000;
        let r = regs(&m.vm.cpu);

        // Prepare pattern at 0x20100..0x20200
        let pattern: Vec<u8> = (0..256).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
        m.vm.cpu.mem.write_bytes(0x20100, &pattern, perm::NONE).unwrap();

        // 1. native_memmove: non-overlapping + r0 returns dst
        m.vm.cpu.write_var(r.r0, 0x20400u32);
        m.vm.cpu.write_var(r.r1, 0x20100u32);
        m.vm.cpu.write_var(r.r2, 256u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        let next = unsafe { native_memmove(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(next, 0x10100);
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x20400, "memmove must return dst in r0");
        let mut buf = vec![0u8; 256];
        m.vm.cpu.mem.read_bytes(0x20400, &mut buf, perm::NONE).unwrap();
        assert_eq!(buf, pattern);

        // 2. native_memmove: overlapping backward (dst > src) + r0 returns dst
        m.vm.cpu.write_var(r.r0, 0x20413u32);
        m.vm.cpu.write_var(r.r1, 0x20400u32);
        m.vm.cpu.write_var(r.r2, 200u32);
        m.vm.cpu.write_var(r.lr, 0x10100u32);
        let next = unsafe { native_memmove(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(next, 0x10100);
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x20413);
        let mut ov = vec![0u8; 200];
        m.vm.cpu.mem.read_bytes(0x20413, &mut ov, perm::NONE).unwrap();
        assert_eq!(ov, pattern[..200]);

        // 3. native_memmove: overlapping forward (dst < src) + r0 returns dst
        m.vm.cpu.write_var(r.r0, 0x20405u32);
        m.vm.cpu.write_var(r.r1, 0x20413u32);
        m.vm.cpu.write_var(r.r2, 200u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_memmove(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x20405);
        m.vm.cpu.mem.read_bytes(0x20405, &mut ov, perm::NONE).unwrap();
        assert_eq!(ov, pattern[..200]);

        // 4. native_memset: masks val > 0xff and returns dst in r0
        m.vm.cpu.write_var(r.r0, 0x20803u32);
        m.vm.cpu.write_var(r.r1, 0x1234_56abu32);
        m.vm.cpu.write_var(r.r2, 97u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_memset(&mut *m.vm.cpu, 0x10000, 0) };
        assert_eq!(m.vm.cpu.read_var::<u32>(r.r0), 0x20803, "memset must return dst in r0");
        let mut ms = vec![0u8; 97];
        m.vm.cpu.mem.read_bytes(0x20803, &mut ms, perm::NONE).unwrap();
        assert!(ms.iter().all(|&b| b == 0xab));

        // 5. native_bzero: clears exact byte range without touching guard bytes
        m.vm.cpu.mem.write_bytes(0x20900, &[0xeeu8; 100], perm::NONE).unwrap();
        m.vm.cpu.write_var(r.r0, 0x20905u32);
        m.vm.cpu.write_var(r.r1, 63u32);
        m.vm.cpu.write_var(r.lr, 0x10101u32);
        unsafe { native_bzero(&mut *m.vm.cpu, 0x10000, 0) };
        let mut bz = [0u8; 100];
        m.vm.cpu.mem.read_bytes(0x20900, &mut bz, perm::NONE).unwrap();
        assert!(bz[..5].iter().all(|&b| b == 0xee));
        assert!(bz[5..68].iter().all(|&b| b == 0));
        assert!(bz[68..].iter().all(|&b| b == 0xee));
    }

    /// Local-image end-to-end soundness & semantic audit across all installed
    /// iOS system images (`~/Library/Application Support/Alumina/systems/*`).
    /// Run explicitly via:
    /// `cargo test --release -- --ignored --nocapture --test-threads=1 audit_local_system_images_resolvers_and_guest_semantics`
    #[test]
    #[ignore]
    fn audit_local_system_images_resolvers_and_guest_semantics() {
        use std::collections::BTreeSet;
        use std::path::PathBuf;

        let home = std::env::var("HOME").expect("HOME");
        let sys_root = PathBuf::from(home).join("Library/Application Support/Alumina/systems");
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&sys_root)
            .expect("read systems dir")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.join("system.raw").is_file())
            .collect();
        dirs.sort();
        assert!(!dirs.is_empty(), "no local system.raw images found");

        fn parse_dsc_mappings(cache: &[u8]) -> Vec<(u32, u32, u32)> {
            let start = read_u32(cache, 16) as usize;
            let count = read_u32(cache, 20) as usize;
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let s = &cache[start + i * 32..];
                let addr = read_u64(s, 0) as u32;
                let size = read_u64(s, 8) as u32;
                let off = read_u64(s, 16) as u32;
                out.push((addr, size, off));
            }
            out
        }

        fn extract_resolver_exports(
            cache: &[u8],
            mappings: &[(u32, u32, u32)],
        ) -> Vec<(String, u64, (u64, u64))> {
            let pos = read_u32(cache, 24) as usize;
            let images = read_u32(cache, 28) as usize;
            let entries = &cache[pos..pos + images * 32];
            let mut found = Vec::new();
            for i in 0..images {
                let entry = i * 32;
                let name_full = string_at(cache, read_u32(entries, entry + 24) as usize);
                let name = name_full.rsplit('/').next().unwrap_or("");
                if !matches!(
                    name,
                    "libsystem_c.dylib" | "libsystem_platform.dylib" | "libSystem.B.dylib"
                ) {
                    continue;
                }
                let image_va = read_u64(entries, entry);
                let Some(start) = va_to_offset(image_va, mappings) else { continue };
                let ncmds = read_u32(cache, start + 16) as usize;
                let sizeofcmds = read_u32(cache, start + 20) as usize;
                let commands = &cache[start + 28..start + 28 + sizeofcmds];
                let mut text_range = (image_va, image_va.saturating_add(0x20_0000));
                let mut scan = 0usize;
                for _ in 0..ncmds {
                    let ct = read_u32(commands, scan);
                    let cs = read_u32(commands, scan + 4) as usize;
                    if ct == 1 && cs >= 32 && string_at(&commands[scan + 8..scan + 24], 0) == "__TEXT" {
                        let vmaddr = u64::from(read_u32(commands, scan + 24));
                        let vmsize = u64::from(read_u32(commands, scan + 28));
                        if vmsize > 0 {
                            text_range = (vmaddr, vmaddr + vmsize);
                            break;
                        }
                    }
                    scan += cs;
                }
                let mut cmd = 0usize;
                for _ in 0..ncmds {
                    let ct = read_u32(commands, cmd);
                    let cs = read_u32(commands, cmd + 4) as usize;
                    if (ct == 0x22 || ct == 0x8000_0022) && cs >= 48 {
                        let off = read_u32(commands, cmd + 40) as usize;
                        let sz = read_u32(commands, cmd + 44) as usize;
                        if sz > 0 && off + sz <= cache.len() {
                            fn walk(
                                trie: &[u8],
                                node_off: usize,
                                prefix: &mut String,
                                image_va: u64,
                                text_range: (u64, u64),
                                out: &mut Vec<(String, u64, (u64, u64))>,
                                depth: usize,
                            ) {
                                if depth > 32 || node_off >= trie.len() { return; }
                                let mut p = node_off;
                                let Some(ts) = read_uleb128(trie, &mut p) else { return };
                                let ts = ts as usize;
                                if ts > 0 {
                                    let te = p + ts;
                                    if te > trie.len() { return; }
                                    if supports_resolver_variants(prefix) {
                                        let term = &trie[p..te];
                                        let mut tp = 0usize;
                                        if let Some(flags) = read_uleb128(term, &mut tp)
                                            && (flags & 0x08) == 0
                                            && (flags & 0x10) != 0
                                            && read_uleb128(term, &mut tp).is_some()
                                            && let Some(res_off) = read_uleb128(term, &mut tp)
                                        {
                                            out.push((
                                                prefix.clone(),
                                                image_va.wrapping_add(res_off),
                                                text_range,
                                            ));
                                        }
                                    }
                                    p = te;
                                }
                                let Some(&cc) = trie.get(p) else { return };
                                p += 1;
                                let saved = prefix.len();
                                for _ in 0..cc {
                                    let Some(nr) = trie[p..].iter().position(|&b| b == 0) else { break };
                                    let edge = std::str::from_utf8(&trie[p..p + nr]).unwrap_or("");
                                    p += nr + 1;
                                    let Some(co) = read_uleb128(trie, &mut p) else { break };
                                    prefix.truncate(saved);
                                    prefix.push_str(edge);
                                    walk(trie, co as usize, prefix, image_va, text_range, out, depth + 1);
                                }
                                prefix.truncate(saved);
                            }
                            let mut pfx = String::new();
                            walk(&cache[off..off + sz], 0, &mut pfx, image_va, text_range, &mut found, 0);
                        }
                    }
                    cmd += cs;
                }
            }
            found
        }

        // Collect all 32-bit movw/movt immediate pairs and PC-relative literal pool words
        // in a resolver to drive every branch during guest execution.
        fn extract_resolver_immediates(
            cache: &[u8],
            mappings: &[(u32, u32, u32)],
            res_va: u64,
            code: &[u8],
        ) -> Vec<u32> {
            let mut vals = vec![0u32, 0xe732_83ae, 0x1e2d_6381, 0x573b_5eec, 0x0cc9_0e64, 0xdead_beef];
            let mut lo = [None; 16];
            let mut p = 0usize;
            while p + 2 <= code.len() {
                let hw1 = read_u16(code, p);
                if matches!(hw1 & 0xf800, 0xe800 | 0xf000 | 0xf800) && p + 4 <= code.len() {
                    let hw2 = read_u16(code, p + 2);
                    if let Some((is_movt, rd, imm16)) = decode_thumb2_movw_movt(hw1, hw2) {
                        if is_movt {
                            if let Some(l) = lo[rd] {
                                let v = (u32::from(imm16) << 16) | u32::from(l);
                                if !vals.contains(&v) { vals.push(v); }
                            }
                        } else {
                            lo[rd] = Some(imm16);
                        }
                    }
                    p += 4;
                } else {
                    if (hw1 & 0xf800) == 0x4800 {
                        let lit_va = (((res_va & !1) + p as u64 + 4) & !3)
                            .wrapping_add(u64::from(hw1 & 0xff) << 2);
                        if let Some(lit_off) = va_to_offset(lit_va, mappings)
                            && lit_off + 4 <= cache.len()
                        {
                            let v = read_u32(cache, lit_off);
                            if !vals.contains(&v) { vals.push(v); }
                        }
                    }
                    p += 2;
                }
            }
            vals
        }

        fn make_dsc_machine(cache: &[u8], mappings: &[(u32, u32, u32)], armv7s: bool) -> Machine {
            let spec = if armv7s { Path::new("resources/armv7s") } else { Path::new("resources") };
            let mut m = Machine::empty(Pack::empty(), spec, "/sbin/launchd", true).unwrap();
            m.vm.enable_jit = false; // Pure interpreter for exact ground-truth guest execution!
            m.vm.cpu.mem.set_capacity(131072);
            let rx = Mapping { perm: perm::READ | perm::EXEC | perm::INIT, value: 0 };
            let rw = Mapping { perm: perm::READ | perm::WRITE | perm::INIT, value: 0 };
            // Map sentinel return page (0x10000: svc #0 at 0x10100), scratch (0x2000_0000), stack (0x2dff_0000),
            // and both iOS 5.1+/6.x (0xffff_1000) and iOS 4/5.0 (0x4000_0000) commpages.
            assert!(m.vm.cpu.mem.map_memory_len(0x10000, 0x1000, rx));
            m.vm.cpu.mem.write_bytes(0x10100, &0xef00_0000u32.to_le_bytes(), perm::NONE).unwrap();
            assert!(m.vm.cpu.mem.map_memory_len(0x2000_0000, 0x4000, rw));
            assert!(m.vm.cpu.mem.map_memory_len(0x2dff_0000, 0x10000, rw));
            assert!(m.vm.cpu.mem.map_memory_len(0xffff_1000, 0x1000, rw));
            assert!(m.vm.cpu.mem.map_memory_len(0x4000_0000, 0x1000, rw));
            // Map DSC segments (first 2 segments = __TEXT and __DATA).
            for (idx, &(addr, size, off)) in mappings.iter().enumerate() {
                if idx >= 2 { break; }
                let seg_perm = if idx == 0 { rx } else { rw };
                assert!(m.vm.cpu.mem.map_memory_len(u64::from(addr), u64::from(size), seg_perm));
                m.vm.cpu.mem.write_bytes_large(
                    u64::from(addr),
                    &cache[off as usize..off as usize + size as usize],
                    perm::NONE,
                ).unwrap();
            }
            m
        }

        fn run_guest_fn(
            m: &mut Machine,
            entry: BlockKey,
            r0: u32,
            r1: u32,
            r2: u32,
        ) -> (u32, [u32; 8]) {
            set(&mut m.vm.cpu, 0, r0);
            set(&mut m.vm.cpu, 1, r1);
            set(&mut m.vm.cpu, 2, r2);
            set(&mut m.vm.cpu, 3, 0x3333_3333);
            for (i, reg_idx) in (4..=11).enumerate() {
                set(&mut m.vm.cpu, reg_idx, 0xa000_0000 + i as u32);
            }
            set(&mut m.vm.cpu, 13, 0x2dff_f000);
            set(&mut m.vm.cpu, 14, 0x10100); // ARM svc #0 sentinel
            m.vm.cpu.set_isa_mode(entry.isa_mode as u8);
            m.vm.cpu.write_pc(entry.vaddr);
            m.vm.cpu.exception = Exception::none();
            m.vm.icount_limit = m.vm.cpu.icount + 5_000_000;
            let _ = m.vm.run();
            assert_eq!(
                m.vm.cpu.read_pc(),
                0x10100,
                "guest fn {entry:?} did not return cleanly to sentinel lr (exc={:?}, pc={:#x})",
                m.vm.cpu.exception,
                m.vm.cpu.read_pc()
            );
            // Apple iOS ARMv7 ABI callee-saved registers: r4-r8, r10, r11, sp (r9 is scratch on iOS).
            let callee_saved = [
                reg(&m.vm.cpu, 4),
                reg(&m.vm.cpu, 5),
                reg(&m.vm.cpu, 6),
                reg(&m.vm.cpu, 7),
                reg(&m.vm.cpu, 8),
                reg(&m.vm.cpu, 10),
                reg(&m.vm.cpu, 11),
                reg(&m.vm.cpu, 13),
            ];
            (reg(&m.vm.cpu, 0), callee_saved)
        }

        let mut total_images = 0usize;
        let mut total_resolvers = 0usize;
        let mut total_variants_checked = 0usize;
        let mut semantic_targets = vec![
            "iPod5,1-10B329",
            "iPhone5,1-10B329",
            "iPhone4,1-9B206",
            "iPhone3,1-10B329",
        ];
        let mut semantic_verified_count = 0usize;

        for dir in &dirs {
            let label = dir.file_name().unwrap().to_string_lossy().to_string();
            let img_file = match std::fs::File::open(dir.join("system.raw")) {
                Ok(f) => f,
                Err(e) => {
                    println!("SKIP {label}: open system.raw error {e}");
                    continue;
                }
            };
            let mut pack = match Pack::open_with_image(dir, Some(img_file)) {
                Ok(p) => p,
                Err(e) => {
                    println!("SKIP {label}: open error {e}");
                    continue;
                }
            };
            let armv7s = pack.device.is_armv7s();
            let cache = match pack.file(pack.device.dyld_cache()) {
                Ok(c) => c,
                Err(e) => {
                    println!("SKIP {label}: dsc error {e}");
                    continue;
                }
            };
            let mappings = parse_dsc_mappings(&cache);
            let discovered = discover(&cache, &mappings);
            let resolvers = extract_resolver_exports(&cache, &mappings);
            total_images += 1;

            let mut m = make_dsc_machine(&cache, &mappings, armv7s);
            let mut img_variants = 0usize;

            for (sym, res_va, text_range) in &resolvers {
                total_resolvers += 1;
                let static_keys = resolve_stub_variants(&cache, &mappings, *res_va, *text_range);
                let static_set: BTreeSet<(u64, u64)> =
                    static_keys.iter().map(|k| (k.vaddr, k.isa_mode)).collect();

                // Execute the actual guest Thumb-2 resolver on icicle_vm across all CPU families!
                let res_off = va_to_offset(res_va & !1, &mappings).unwrap();
                let res_slice = &cache[res_off..(res_off + 256).min(cache.len())];
                let families = extract_resolver_immediates(&cache, &mappings, *res_va, res_slice);
                let mut runtime_set: BTreeSet<(u64, u64)> = BTreeSet::new();
                let mut runtime_zero_target = None;
                for &fam in &families {
                    m.vm.cpu.mem.write_bytes(0xffff_1080, &fam.to_le_bytes(), perm::NONE).unwrap();
                    m.vm.cpu.mem.write_bytes(0x4000_0080, &fam.to_le_bytes(), perm::NONE).unwrap();
                    let (ret_r0, _) = run_guest_fn(
                        &mut m,
                        BlockKey { vaddr: res_va & !1, isa_mode: res_va & 1 },
                        0,
                        0,
                        0,
                    );
                    let key_pair = (u64::from(ret_r0 & !1), u64::from(ret_r0 & 1));
                    if fam == 0 {
                        runtime_zero_target = Some(key_pair);
                    }
                    runtime_set.insert(key_pair);
                }

                // Bidirectional exact match between static abstract verifier and real guest resolver execution!
                assert_eq!(
                    static_set, runtime_set,
                    "MISMATCH on {label} {sym} (resolver={res_va:#x}): static={static_set:x?} vs runtime={runtime_set:x?}"
                );
                let expected_fn = match_export_symbol(true, sym).unwrap();
                for k in &static_keys {
                    let entry = discovered.iter().find(|(dk, _)| dk == k);
                    assert!(
                        entry.is_some(),
                        "discovered missing proven variant {k:?} for {label} {sym}"
                    );
                    assert_eq!(
                        entry.unwrap().1 as *const (),
                        expected_fn as *const (),
                        "wrong handler bound for {label} {sym} {k:?}"
                    );
                }
                img_variants += static_keys.len();
                total_variants_checked += static_keys.len();

                // Full guest-vs-native semantic equivalence check on representative images!
                if semantic_targets.contains(&label.as_str()) {
                    let init_buf: Vec<u8> = (0..4096).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
                    for k in &static_keys {
                        let cases: Vec<(&str, u32, u32, u32)> = match sym.as_str() {
                            "_memmove" => vec![
                                ("len0", 0x2000_0400, 0x2000_0100, 0),
                                ("small_unaligned", 0x2000_0403, 0x2000_0101, 7),
                                ("med_unaligned", 0x2000_0405, 0x2000_0102, 37),
                                ("large_512", 0x2000_0800, 0x2000_0100, 512),
                                ("overlap_fwd", 0x2000_0110, 0x2000_0123, 197),
                                ("overlap_bwd", 0x2000_0123, 0x2000_0110, 197),
                            ],
                            "_memcpy" => vec![
                                ("len0", 0x2000_0400, 0x2000_0100, 0),
                                ("small_unaligned", 0x2000_0403, 0x2000_0101, 7),
                                ("med_unaligned", 0x2000_0405, 0x2000_0102, 37),
                                ("large_512", 0x2000_0800, 0x2000_0100, 512),
                                ("overlap_fwd", 0x2000_0110, 0x2000_0123, 197),
                                ("overlap_bwd", 0x2000_0123, 0x2000_0110, 197),
                            ],
                            "_memset" => vec![
                                ("len0", 0x2000_0400, 0x1234_56ab, 0),
                                ("unaligned_13", 0x2000_0403, 0x1234_56ab, 13),
                                ("large_257", 0x2000_0501, 0x0000_ff7c, 257),
                                ("zero_128", 0x2000_0600, 0x0000_0000, 128),
                            ],
                            "_bzero" | "___bzero" => vec![
                                ("len0", 0x2000_0400, 0, 0),
                                ("unaligned_19", 0x2000_0405, 19, 0),
                                ("large_256", 0x2000_0500, 256, 0),
                            ],
                            _ => unreachable!(),
                        };
                        for (cname, a0, a1, a2) in cases {
                            // 1) Original guest execution
                            m.vm.cpu.mem.write_bytes(0x2000_0000, &init_buf, perm::NONE).unwrap();
                            let (guest_r0, guest_saved) = run_guest_fn(&mut m, *k, a0, a1, a2);
                            let mut guest_mem = vec![0u8; 4096];
                            m.vm.cpu.mem.read_bytes(0x2000_0000, &mut guest_mem, perm::NONE).unwrap();

                            // 2) Native override execution
                            m.vm.cpu.mem.write_bytes(0x2000_0000, &init_buf, perm::NONE).unwrap();
                            set(&mut m.vm.cpu, 0, a0);
                            set(&mut m.vm.cpu, 1, a1);
                            set(&mut m.vm.cpu, 2, a2);
                            for (i, reg_idx) in (4..=11).enumerate() {
                                set(&mut m.vm.cpu, reg_idx, 0xa000_0000 + i as u32);
                            }
                            set(&mut m.vm.cpu, 13, 0x2dff_f000);
                            set(&mut m.vm.cpu, 14, 0x10100);
                            m.vm.cpu.exception = Exception::none();
                            m.vm.cpu.update_fuel(5_000_000);
                            let next = unsafe { expected_fn(&mut *m.vm.cpu, k.vaddr, 0) };
                            assert_eq!(next, 0x10100, "native {sym} did not return to sentinel lr");
                            let native_r0 = reg(&m.vm.cpu, 0);
                            let native_saved = [
                                reg(&m.vm.cpu, 4),
                                reg(&m.vm.cpu, 5),
                                reg(&m.vm.cpu, 6),
                                reg(&m.vm.cpu, 7),
                                reg(&m.vm.cpu, 8),
                                reg(&m.vm.cpu, 10),
                                reg(&m.vm.cpu, 11),
                                reg(&m.vm.cpu, 13),
                            ];
                            let mut native_mem = vec![0u8; 4096];
                            m.vm.cpu.mem.read_bytes(0x2000_0000, &mut native_mem, perm::NONE).unwrap();

                            assert_eq!(
                                native_mem, guest_mem,
                                "MEMORY DIFF on {label} {sym} {k:?} case={cname}"
                            );
                            if sym != "_bzero" && sym != "___bzero" {
                                assert_eq!(
                                    native_r0, guest_r0,
                                    "R0 DIFF on {label} {sym} {k:?} case={cname}: native={native_r0:#x} guest={guest_r0:#x}"
                                );
                            }
                            assert_eq!(
                                native_saved, guest_saved,
                                "CALLEE-SAVED DIFF on {label} {sym} {k:?} case={cname}"
                            );
                            semantic_verified_count += 1;
                        }
                    }
                }
                let _ = runtime_zero_target;
            }
            semantic_targets.retain(|&t| t != label.as_str());
            println!(
                "OK {label:18} overrides={:2} resolvers={} variants={} exact_match=true",
                discovered.len(),
                resolvers.len(),
                img_variants
            );
        }
        assert!(semantic_targets.is_empty(), "missing representative images: {semantic_targets:?}");
        println!(
            "LOCAL_IMAGE_AUDIT_PASS images={} resolvers={} variants_exact_match={} guest_vs_native_cases={}",
            total_images, total_resolvers, total_variants_checked, semantic_verified_count
        );
    }
}
