mod platform;
mod renderer;
#[cfg(target_os = "macos")]
pub(crate) mod readback;
#[cfg(target_os = "macos")]
pub(crate) use readback::{IssueOutcome, Readback};
use crate::{
    machine::{Machine, reg},
    macho,
};
use anyhow::Result;
use icicle_vm::cpu::mem::perm;
use renderer::Renderer;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

#[derive(Default, Clone)]
pub struct Gli {
    sites: Arc<BTreeMap<u32, u32>>,
    next: u32,
    formats: BTreeSet<u32>,
    groups: BTreeMap<u32, u32>,
    contexts: BTreeMap<u32, (u32, Rc<RefCell<Renderer>>)>,
}
const PAGE: u32 = 0x1000;
const READ: u32 = 1;
const EXEC: u32 = 4;

const VENEER_BASE: u32 = 0xfffe_0000;
const VENEER_COUNT: usize = 905;

/// A discovered export site in the shared cache.
#[derive(Debug, Clone)]
pub struct ExportSite {
    pub addr: u32,
    pub thumb: bool,
    pub id: u32,
}

const GLENGINE_EXPORTS: &[&str] = &[
    "gliInitializeLibrary",
    "gliChoosePixelFormat",
    "gliDestroyPixelFormat",
    "gliQueryRendererInfo",
    "gliDestroyRendererInfo",
    "gliCreateContext",
    "gliCreateContextWithShared",
    "gliDestroyContext",
    "gliAttachDrawable",
    "gliAttachDrawableWithOptions",
    "gliSwapBuffers",
    "gliSetInteger",
    "gliGetInteger",
    "gliGetAttribute",
    "gliSetAttribute",
    "gliCopyAttributes",
    "gliGetVersion",
    "gliBindViewES",
    "gliPresentViewES",
    "gliTerminateLibrary",
];

const GFXSHARED_EXPORTS: &[&str] = &[
    "gfxCreateSharedState",
    "gfxRetainSharedStateAndHash",
    "gfxReleaseSharedStateAndHash",
    "gfxRetainSharedState",
    "gfxReleaseSharedState",
    "gfxDestroySharedState",
];

// ---------------------------------------------------------------------------
// Shared-cache symbol parser
// ---------------------------------------------------------------------------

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

fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn read_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

/// Resolve a virtual address to a file offset using the ordered mappings.
fn va_to_offset(va: u64, mappings: &[(u32, u32, u32)]) -> Option<usize> {
    for &(map_va, map_size, map_offset) in mappings {
        let mv = map_va as u64;
        if va >= mv && va < mv + map_size as u64 {
            return Some((map_offset as u64 + va - mv) as usize);
        }
    }
    None
}

/// Parse the dyld shared cache to find export sites for GLEngine and
/// libGFXShared symbols.  Returns addresses, thumb flags, and GLD slot ids.
pub fn export_sites(cache: &[u8], mappings: &[(u32, u32, u32)]) -> Vec<ExportSite> {
    let mut sites = Vec::new();
    if cache.len() < 32 {
        return sites;
    }

    let pos = read_u32(cache, 24) as usize;
    let images = read_u32(cache, 28) as usize;
    if pos + images * 32 > cache.len() {
        return sites;
    }

    let entries = &cache[pos..pos + images * 32];

    for i in 0..images {
        let entry = i * 32;
        let path_offset = read_u32(entries, entry + 24) as usize;
        if path_offset >= cache.len() {
            continue;
        }

        let name_full = string_at(cache, path_offset);
        let name = name_full.rsplit('/').next().unwrap_or("");

        let (names, base_id): (&[&str], u32) = if name == "GLEngine" {
            (GLENGINE_EXPORTS, 960)
        } else if name == "libGFXShared.dylib" {
            (GFXSHARED_EXPORTS, 980)
        } else {
            continue;
        };

        let image_va = read_u64(entries, entry);
        let start = match va_to_offset(image_va, mappings) {
            Some(s) => s,
            None => continue,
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
        let mut cmd: usize = 0;

        for _ in 0..ncmds {
            if cmd + 8 > commands.len() {
                break;
            }
            let cmd_type = read_u32(commands, cmd);
            let cmd_size = read_u32(commands, cmd + 4) as usize;
            if cmd_size < 8 || cmd + cmd_size > commands.len() {
                break;
            }

            // LC_SYMTAB = 2
            if cmd_type == 2 && cmd_size >= 24 {
                let symoff = read_u32(commands, cmd + 8) as usize;
                let nsyms = read_u32(commands, cmd + 12) as usize;
                let stroff = read_u32(commands, cmd + 16) as usize;
                let strsize = read_u32(commands, cmd + 20) as usize;

                if symoff + 12 * nsyms > cache.len() || stroff + strsize > cache.len() {
                    break;
                }

                let symbols = &cache[symoff..symoff + 12 * nsyms];
                let strtab = &cache[stroff..stroff + strsize];

                for at in (0..symbols.len()).step_by(12) {
                    // n_type != 0 check (symbols[at+5] in 12-byte nlist)
                    if symbols[at + 5] == 0 {
                        continue;
                    }
                    let str_index = read_u32(symbols, at) as usize;
                    let sym = string_at(strtab, str_index);
                    if !sym.starts_with('_') || sym.len() < 2 {
                        continue;
                    }
                    let bare = &sym[1..];
                    if let Some(idx) = names.iter().position(|&n| n == bare) {
                        let value = read_u32(symbols, at + 8);
                        let n_desc = read_u16(symbols, at + 6);
                        sites.push(ExportSite {
                            addr: value,
                            thumb: (n_desc & 8) != 0,
                            id: base_id + idx as u32,
                        });
                    }
                }
            }

            cmd += cmd_size;
        }
    }

    sites
}

// ---------------------------------------------------------------------------
// Veneer generation (matches JS: ldr ip,[pc,#4]; svc #0x80; bx lr; .word tag)
// ---------------------------------------------------------------------------

fn build_veneers() -> Vec<u8> {
    let byte_len = ((VENEER_COUNT * 16 + PAGE as usize - 1) / PAGE as usize) * PAGE as usize;
    let mut buf = vec![0u8; byte_len];
    for i in 0..VENEER_COUNT {
        let off = i * 16;
        let words: [u32; 4] = [
            0xe59f_c004, // ldr ip, [pc, #4]
            0xef00_0080, // svc #0x80
            0xe12f_ff1e, // bx lr
            0x7e00_0000 + i as u32,
        ];
        for (j, &w) in words.iter().enumerate() {
            let p = off + j * 4;
            buf[p..p + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    buf
}

/// Build the GLD dispatch table: count entries, each pointing to its veneer.
fn build_table() -> Vec<u8> {
    let mut buf = vec![0u8; VENEER_COUNT * 4];
    for i in 0..VENEER_COUNT {
        let addr = VENEER_BASE + (i as u32) * 16;
        buf[i * 4..i * 4 + 4].copy_from_slice(&addr.to_le_bytes());
    }
    buf
}

// ---------------------------------------------------------------------------

impl Gli {
    pub fn install(
        &mut self,
        m: &mut Machine,
        sites: Arc<BTreeMap<u32, u32>>,
        exports: &[ExportSite],
    ) -> Result<()> {
        if !self.sites.is_empty() || sites.is_empty() {
            return Ok(());
        }
        let veneers = build_veneers();
        macho::map(
            &mut m.vm.cpu,
            VENEER_BASE,
            veneers.len() as u64,
            READ | EXEC,
        )?;
        macho::copy_in(&mut m.vm.cpu, VENEER_BASE, &veneers, perm::NONE)?;
        for site in exports {
            let bytes = if site.thumb {
                (0xdf00 + (160 + site.id - 960) as u16)
                    .to_le_bytes()
                    .to_vec()
            } else {
                (0xef000000 + 160 + site.id - 960).to_le_bytes().to_vec()
            };
            macho::copy_in(&mut m.vm.cpu, site.addr, &bytes, perm::NONE)?;
        }
        self.sites = sites;
        Ok(())
    }
    fn next(&mut self) -> u32 {
        self.next = self.next.checked_add(1).expect("exhausted GL handles");
        self.next
    }
    pub fn slot(&self, pc: u32, ip: u32) -> Option<(u32, bool)> {
        if let Some(&id) = self.sites.get(&pc) {
            return Some((id, true));
        }
        let offset = pc.checked_sub(VENEER_BASE)?;
        let slot = offset / 16;
        (offset % 16 == 4 && slot < VENEER_COUNT as u32 && ip == 0x7e000000 + slot)
            .then_some((slot, false))
    }
    pub fn call(&mut self, m: &mut Machine, id: u32) -> Result<u32> {
        let r: [u32; 4] = std::array::from_fn(|i| reg(&m.vm.cpu, i));
        let sp = reg(&m.vm.cpu, 13);
        let v = match id {
            960 | 964 | 968..=970 | 972..=975 | 977..=979 => 0,
            961 => {
                let addr = m.allocate(52, 3)?;
                m.put(addr + 4, &148992u32.to_le_bytes())?;
                m.put(addr + 8, &256u32.to_le_bytes())?;
                m.put(r[0], &addr.to_le_bytes())?;
                self.formats.insert(addr);
                0
            }
            962 => {
                if self.formats.remove(&r[0]) {
                    m.vm.cpu.mem.unmap_memory_len(r[0].into(), 4096);
                }
                0
            }
            963 => 10000,
            965 | 966 => {
                if r[0] == 0 || r[3] == 0 {
                    return Ok(10014);
                }
                if m.u32(sp + 4)? & 8 == 0 {
                    return Ok(10004);
                }
                let group = (if id == 965 {
                    self.contexts.get(&r[2]).map(|(g, _)| *g)
                } else {
                    self.groups.get(&r[2]).copied()
                })
                .unwrap_or_else(|| self.next());
                let share = self
                    .contexts
                    .values()
                    .find(|(g, _)| *g == group)
                    .map(|(_, ctx)| ctx.borrow());
                let renderer = match Renderer::new(share.as_deref(), m.screen_size()) {
                    Ok(r) => r,
                    Err(e) => {
                        m.stdout
                            .extend_from_slice(format!("OpenGL context: {e:#}\n").as_bytes());
                        return Ok(10004);
                    }
                };
                drop(share);
                let handle = self.next();
                m.put(r[3], &build_table())?;
                m.put(r[0], &handle.to_le_bytes())?;
                self.contexts
                    .insert(handle, (group, Rc::new(RefCell::new(renderer))));
                0
            }
            967 => {
                self.contexts.remove(&r[0]);
                0
            }
            971 => {
                if r[1] == 910 && r[2] != 0 {
                    let name = m.u32(r[2])?;
                    let target = m.u32(r[2] + 4)?;
                    let Some(s) = m.world.display.borrow().surface(name) else {
                        return Ok(10014);
                    };
                    let Some((_, ctx)) = self.contexts.get(&r[0]) else {
                        return Ok(10004);
                    };
                    ctx.borrow_mut().attach(s, target)?;
                }
                0
            }
            976 => {
                for (i, val) in [2u32, 3, 131072].into_iter().enumerate() {
                    if r[i] != 0 {
                        m.put(r[i], &val.to_le_bytes())?;
                    }
                }
                1
            }
            980 => {
                let id = self.next();
                self.groups.insert(id, id);
                id
            }
            981 | 983 => 0,
            982 | 984 | 985 => {
                self.groups.remove(&r[0]);
                0
            }
            _ => {
                let Some((_, ctx)) = self.contexts.get(&r[0]) else {
                    return Ok(0);
                };
                ctx.borrow_mut().call(m, id, r, sp)?
            }
        };
        Ok(v)
    }
}
