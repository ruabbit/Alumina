use super::*;
use anyhow::{Context, Result, ensure};
use cranelift_codegen::binemit::Reloc;
use cranelift_module::{ModuleReloc, ModuleRelocTarget};
use icicle_cpu::{
    Cpu, Exception,
    cpu::{Fuel, JitContext},
    mem,
};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    mem::{offset_of, size_of},
    ops::Range,
    sync::{Arc, OnceLock},
};

const MAGIC: &[u8; 4] = b"NAT2";
const MISSING: u32 = u32::MAX;
type Import = (u32, Reloc, u32, i64);
static INSTALLED: OnceLock<Arc<NativeImage>> = OnceLock::new();

enum ImageData {
    Static(&'static [u8]),
    Owned(Arc<[u8]>),
}
impl ImageData {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Owned(v) => v,
        }
    }
}

pub struct NativeImage {
    data: ImageData,
    entries_range: Range<usize>,
    text_range: Range<usize>,
    imports: Vec<Import>,
}

pub struct SlotIndex<'a> {
    text: &'a [u8],
    ranges: Vec<Option<(u32, u32)>>,
    sorted_imports: Vec<Import>,
}

pub struct ImageBuilder {
    entries: Vec<u32>,
    text: Vec<u8>,
    imports: Vec<Import>,
}
impl ImageBuilder {
    pub fn new(count: usize) -> Self {
        Self {
            entries: vec![MISSING; count],
            text: Vec::new(),
            imports: Vec::new(),
        }
    }
    pub fn insert(&mut self, slot: usize, code: PreparedCode) -> Result<bool> {
        let mut imports = Vec::with_capacity(code.relocs.len());
        for relocation in &code.relocs {
            let ModuleRelocTarget::User {
                namespace: 0,
                index: name @ 0..=12,
            } = relocation.name
            else {
                return Ok(false);
            };
            // Whole-slab linking preserves offsets within a function. A reference
            // to another function or a jump table needs its own compilation unit.
            imports.push((relocation.offset, relocation.kind, name, relocation.addend));
        }
        let align = usize::try_from(code.alignment)?.max(16);
        ensure!(
            align.is_power_of_two() && align <= 64,
            "unsupported native alignment {align}"
        );
        let offset = self.text.len().next_multiple_of(align);
        let offset32 = u32::try_from(offset)?;
        self.entries[slot] = offset32;
        self.text.resize(offset, 0);
        self.text.extend_from_slice(&code.bytes);
        for (position, kind, name, addend) in imports {
            self.imports.push((
                offset32
                    .checked_add(position)
                    .context("relocation overflow")?,
                kind,
                name,
                addend,
            ));
        }
        Ok(true)
    }
    pub fn insert_from_image(
        &mut self,
        dst_slot: usize,
        index: &SlotIndex<'_>,
        src_slot: u32,
    ) -> Result<bool> {
        let Some(&(start, end)) = index.ranges.get(src_slot as usize).and_then(Option::as_ref)
        else {
            return Ok(false);
        };
        let slice = &index.text[start as usize..end as usize];
        let offset = self.text.len().next_multiple_of(16);
        let offset32 = u32::try_from(offset)?;
        self.entries[dst_slot] = offset32;
        self.text.resize(offset, 0);
        self.text.extend_from_slice(slice);
        let lo = index.sorted_imports.partition_point(|&(off, _, _, _)| off < start);
        for &(imp_off, kind, name, addend) in &index.sorted_imports[lo..] {
            if imp_off >= end {
                break;
            }
            let rel = imp_off - start;
            self.imports.push((
                offset32.checked_add(rel).context("relocation overflow")?,
                kind,
                name,
                addend,
            ));
        }
        Ok(true)
    }
    pub fn write(&self, mut output: impl Write, identity: [u8; 32]) -> Result<()> {
        let imports = bincode::serialize(&self.imports)?;
        output.write_all(MAGIC)?;
        output.write_all(&identity)?;
        for n in [self.entries.len(), imports.len(), self.text.len()] {
            output.write_all(&u32::try_from(n)?.to_le_bytes())?;
        }
        for entry in &self.entries {
            output.write_all(&entry.to_le_bytes())?;
        }
        output.write_all(&imports)?;
        output.write_all(&self.text)?;
        output.flush()?;
        Ok(())
    }
}
impl NativeImage {
    // These include the host fields referenced by generated machine code. The
    // application contributes the compiler sources, dependency lock, Rust version,
    // target, ARM specification and exact translated instruction archive.
    pub fn identity(build: &str, cpu: &Cpu) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(build.as_bytes());
        for offset in [
            size_of::<Cpu>(),
            offset_of!(Cpu, regs),
            offset_of!(Cpu, args),
            offset_of!(Cpu, block_id),
            offset_of!(Cpu, block_offset),
            offset_of!(Cpu, exception),
            offset_of!(Exception, code),
            offset_of!(Exception, value),
            offset_of!(Cpu, fuel),
            offset_of!(Fuel, remaining),
            offset_of!(Cpu, jit_ctx),
            offset_of!(JitContext, tlb_ptr),
            offset_of!(mem::tlb::TranslationCache, read),
            offset_of!(mem::tlb::TranslationCache, write),
            size_of::<mem::tlb::TLBEntry>(),
            mem::physical::PAGE_SIZE as usize,
        ] {
            h.update(offset.to_le_bytes());
        }
        h.update([translate::TranslatorCtx::new(cpu).flags.bits()]);
        h.finalize().into()
    }
    fn parse(data: ImageData, identity: [u8; 32]) -> Result<Option<Arc<Self>>> {
        let bytes = data.as_slice();
        if bytes.is_empty() {
            return Ok(None);
        }
        ensure!(
            bytes.get(..4) == Some(MAGIC),
            "unknown native translation image format"
        );
        if bytes.get(4..36) != Some(identity.as_slice()) {
            return Ok(None);
        }
        let word = |n: usize| -> Result<usize> {
            Ok(u32::from_le_bytes(
                bytes
                    .get(n..n + 4)
                    .context("short native header")?
                    .try_into()?,
            ) as usize)
        };
        let count = word(36)?;
        let reloc = word(40)?;
        let size = word(44)?;
        let end_entries = 48usize
            .checked_add(count.checked_mul(4).context("oversize table")?)
            .context("oversize table")?;
        let end_imports = end_entries
            .checked_add(reloc)
            .context("oversize import table")?;
        ensure!(
            end_imports.checked_add(size) == Some(bytes.len()),
            "native image size mismatch"
        );
        let imports: Vec<Import> = bincode::deserialize(&bytes[end_entries..end_imports])?;
        ensure!(
            imports
                .iter()
                .all(|(offset, _, name, _)| (*offset as usize) < size && *name <= 12),
            "invalid image import"
        );
        let total_len = bytes.len();
        Ok(Some(Arc::new(Self {
            data,
            entries_range: 48..end_entries,
            text_range: end_imports..total_len,
            imports,
        })))
    }
    pub fn from_static(bytes: &'static [u8], identity: [u8; 32]) -> Result<Option<Arc<Self>>> {
        Self::parse(ImageData::Static(bytes), identity)
    }
    pub fn from_bytes(bytes: Arc<[u8]>, identity: [u8; 32]) -> Result<Option<Arc<Self>>> {
        Self::parse(ImageData::Owned(bytes), identity)
    }
    /// `bytes` must come from the signed/linked application, never a guest file.
    pub fn install_embedded(bytes: &'static [u8], identity: [u8; 32]) -> Result<bool> {
        let Some(image) = Self::from_static(bytes, identity)? else {
            return Ok(false);
        };
        if INSTALLED.get().is_none() {
            let _ = INSTALLED.set(image);
        }
        Ok(true)
    }
    pub fn available() -> bool {
        INSTALLED.get().is_some()
    }
    pub fn entries(&self) -> &[u8] {
        &self.data.as_slice()[self.entries_range.clone()]
    }
    pub fn text(&self) -> &[u8] {
        &self.data.as_slice()[self.text_range.clone()]
    }
    pub fn has_entry(&self, slot: u32) -> bool {
        let pos = slot as usize * 4;
        let entries = self.entries();
        let Some(raw) = entries.get(pos..pos + 4) else {
            return false;
        };
        let offset = u32::from_le_bytes(raw.try_into().unwrap()) as usize;
        offset < self.text().len()
    }
    pub fn native_count(&self) -> usize {
        let text_len = self.text().len();
        self.entries()
            .chunks_exact(4)
            .filter(|c| (u32::from_le_bytes((*c).try_into().unwrap()) as usize) < text_len)
            .count()
    }
    pub fn slot_index(&self) -> SlotIndex<'_> {
        let entries = self.entries();
        let text = self.text();
        let count = entries.len() / 4;
        let mut present = Vec::new();
        for slot in 0..count {
            let off = u32::from_le_bytes(entries[slot * 4..slot * 4 + 4].try_into().unwrap());
            if (off as usize) < text.len() {
                present.push((off, slot));
            }
        }
        present.sort_unstable_by_key(|&(off, _)| off);
        let mut ranges = vec![None; count];
        for i in 0..present.len() {
            let (start, slot) = present[i];
            let end = present
                .get(i + 1)
                .map(|&(next, _)| next)
                .unwrap_or(text.len() as u32);
            if end > start {
                ranges[slot] = Some((start, end));
            }
        }
        let mut sorted_imports = self.imports.clone();
        sorted_imports.sort_unstable_by_key(|&(off, _, _, _)| off);
        SlotIndex {
            text,
            ranges,
            sorted_imports,
        }
    }
}

pub(super) struct LinkedImage(*const u8);
impl JIT {
    pub fn set_native_image(&mut self, image: Arc<NativeImage>) {
        if self.image.is_none() {
            self.native_image = Some(image);
        }
    }
    pub fn add_fallback_native_image(&mut self, image: Arc<NativeImage>) -> usize {
        let index = self.fallback_images.len();
        self.fallback_images.push((image, None));
        index
    }
    fn link_native_image(&mut self, image: &NativeImage) -> Option<LinkedImage> {
        let mut signature = self.module.make_signature();
        let ptr = self.module.target_config().pointer_type();
        for _ in 0..3 {
            signature
                .params
                .push(cranelift_codegen::ir::AbiParam::new(ptr));
        }
        signature
            .returns
            .push(cranelift_codegen::ir::AbiParam::new(ptr));
        let func = self.module.declare_anonymous_function(&signature).ok()?;
        let relocs = image
            .imports
            .iter()
            .map(|&(offset, kind, index, addend)| ModuleReloc {
                offset,
                kind,
                name: ModuleRelocTarget::user(0, index),
                addend,
            })
            .collect::<Vec<_>>();
        self.module
            .define_function_bytes(func, 64, image.text(), &relocs)
            .ok()?;
        self.module.finalize_definitions().ok()?;
        Some(LinkedImage(self.module.get_finalized_function(func)))
    }
    pub fn image_entry(&mut self, slot: u32) -> Option<JitFunction> {
        let image = self.native_image.clone().or_else(|| INSTALLED.get().cloned())?;
        let pos = slot as usize * 4;
        let entries = image.entries();
        let text = image.text();
        let offset = u32::from_le_bytes(entries.get(pos..pos + 4)?.try_into().ok()?) as usize;
        if offset >= text.len() {
            return None;
        }
        if self.image.is_none() {
            self.image = self.link_native_image(&image);
        }
        // The module owns the linked slab for this JIT's lifetime. Each slot is the
        // start of one independently compiled JitFunction with relative block IDs.
        Some(unsafe {
            std::mem::transmute::<*const u8, JitFunction>(self.image.as_ref()?.0.add(offset))
        })
    }
    pub fn fallback_image_entry(&mut self, index: usize, slot: u32) -> Option<JitFunction> {
        let image = self.fallback_images.get(index)?.0.clone();
        let pos = slot as usize * 4;
        let entries = image.entries();
        let text = image.text();
        let offset = u32::from_le_bytes(entries.get(pos..pos + 4)?.try_into().ok()?) as usize;
        if offset >= text.len() {
            return None;
        }
        if self.fallback_images[index].1.is_none() {
            let linked = self.link_native_image(&image)?;
            self.fallback_images[index].1 = Some(linked);
        }
        let base = self.fallback_images[index].1.as_ref()?.0;
        Some(unsafe { std::mem::transmute::<*const u8, JitFunction>(base.add(offset)) })
    }
}
