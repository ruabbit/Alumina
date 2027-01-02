use super::*;
use bincode::Options;
use pcode::{Instruction, Op, Value, VarNode};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read, Write},
    path::Path,
    sync::Arc,
};
type Reg = (i16, u8, u8);
fn reg(v: VarNode) -> Reg {
    (v.id, v.offset, v.size)
}
fn var(r: Reg) -> VarNode {
    VarNode {
        id: r.0,
        offset: r.1,
        size: r.2,
    }
}
#[derive(Serialize, Deserialize)]
enum Val {
    Register(Reg),
    Constant(u64, u8),
}
impl From<Value> for Val {
    fn from(v: Value) -> Self {
        match v {
            Value::Var(r) => Self::Register(reg(r)),
            Value::Const(n, w) => Self::Constant(n, w),
        }
    }
}
impl From<Val> for Value {
    fn from(v: Val) -> Self {
        match v {
            Val::Register(r) => Self::Var(var(r)),
            Val::Constant(n, w) => Self::Const(n, w),
        }
    }
}
#[derive(Serialize, Deserialize)]
enum Dest {
    Internal(u32),
    External(Val),
}
fn dest(t: Target) -> Option<Dest> {
    Some(match t {
        Target::Internal(n) => Dest::Internal(n.try_into().ok()?),
        Target::External(v) => Dest::External(v.into()),
        Target::Invalid(..) => return None,
    })
}
impl From<Dest> for Target {
    fn from(t: Dest) -> Self {
        match t {
            Dest::Internal(n) => Self::Internal(n as usize),
            Dest::External(v) => Self::External(v.into()),
        }
    }
}
#[derive(Serialize, Deserialize)]
enum Exit {
    Jump(Dest),
    Branch(Val, Dest, Dest),
    Call(Val, u64),
    Return(Val),
}
#[derive(Serialize, Deserialize)]
struct DiskBlock {
    entry: Option<(u64, u64)>,
    start: u64,
    end: u64,
    context: u64,
    count: u32,
    exit: Exit,
    tmp: i16,
    inst: Vec<(u8, u16, Reg, Val, Val)>,
}
#[derive(Serialize, Deserialize)]
struct Record {
    source: Vec<u8>,
    blocks: Vec<DiskBlock>,
    asm: Vec<(u64, u64, String)>,
}
struct SkipInsts;
impl<'de> serde::Deserialize<'de> for SkipInsts {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = SkipInsts;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("encoded pcode instructions")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<(u8, u16, Reg, Val, Val)>()?.is_some() {}
                Ok(SkipInsts)
            }
        }
        deserializer.deserialize_seq(Visitor)
    }
}
#[derive(Deserialize)]
struct LightDiskBlock {
    entry: Option<(u64, u64)>,
    start: u64,
    end: u64,
    context: u64,
    count: u32,
    exit: Exit,
    tmp: i16,
    _inst: SkipInsts,
}
impl LightDiskBlock {
    fn decode_meta(self) -> Block {
        let exit = match self.exit {
            Exit::Jump(t) => BlockExit::Jump { target: t.into() },
            Exit::Branch(c, t, f) => BlockExit::Branch {
                cond: c.into(),
                target: t.into(),
                fallthrough: f.into(),
            },
            Exit::Call(t, f) => BlockExit::Call {
                target: t.into(),
                fallthrough: f,
            },
            Exit::Return(t) => BlockExit::Return { target: t.into() },
        };
        Block {
            entry: self
                .entry
                .map(|(vaddr, isa_mode)| BlockKey { vaddr, isa_mode }),
            start: self.start,
            end: self.end,
            context: self.context,
            num_instructions: self.count,
            breakpoints: 0,
            exit,
            pcode: pcode::Block {
                instructions: Vec::new(),
                next_tmp: self.tmp,
            },
        }
    }
}
#[derive(Deserialize)]
struct LightRecord {
    source: Vec<u8>,
    blocks: Vec<LightDiskBlock>,
}
#[derive(Deserialize)]
struct FastRecord {
    source: Vec<u8>,
    blocks: Vec<DiskBlock>,
}
pub(super) fn decode_full_blocks(record_bytes: &[u8]) -> Option<Vec<Block>> {
    let record: FastRecord = bincode::DefaultOptions::new()
        .allow_trailing_bytes()
        .with_limit(16 << 20)
        .deserialize(record_bytes)
        .ok()?;
    record.blocks.into_iter().map(DiskBlock::decode).collect()
}
fn encode_op(op: Op) -> Option<(u8, u16)> {
    Some(match op {
        Op::Copy => (0, 0),
        Op::ZeroExtend => (1, 0),
        Op::SignExtend => (2, 0),
        Op::IntToFloat => (3, 0),
        Op::UintToFloat => (4, 0),
        Op::FloatToFloat => (5, 0),
        Op::FloatToInt => (6, 0),
        Op::IntAdd => (7, 0),
        Op::IntSub => (8, 0),
        Op::IntXor => (9, 0),
        Op::IntOr => (10, 0),
        Op::IntAnd => (11, 0),
        Op::IntMul => (12, 0),
        Op::IntDiv => (13, 0),
        Op::IntSignedDiv => (14, 0),
        Op::IntRem => (15, 0),
        Op::IntSignedRem => (16, 0),
        Op::IntLeft => (17, 0),
        Op::IntRotateLeft => (18, 0),
        Op::IntRight => (19, 0),
        Op::IntSignedRight => (20, 0),
        Op::IntRotateRight => (21, 0),
        Op::IntEqual => (22, 0),
        Op::IntNotEqual => (23, 0),
        Op::IntLess => (24, 0),
        Op::IntSignedLess => (25, 0),
        Op::IntLessEqual => (26, 0),
        Op::IntSignedLessEqual => (27, 0),
        Op::IntCarry => (28, 0),
        Op::IntSignedCarry => (29, 0),
        Op::IntSignedBorrow => (30, 0),
        Op::IntNot => (31, 0),
        Op::IntNegate => (32, 0),
        Op::IntCountOnes => (33, 0),
        Op::IntCountLeadingZeroes => (34, 0),
        Op::BoolAnd => (35, 0),
        Op::BoolOr => (36, 0),
        Op::BoolXor => (37, 0),
        Op::BoolNot => (38, 0),
        Op::FloatAdd => (39, 0),
        Op::FloatSub => (40, 0),
        Op::FloatMul => (41, 0),
        Op::FloatDiv => (42, 0),
        Op::FloatNegate => (43, 0),
        Op::FloatAbs => (44, 0),
        Op::FloatSqrt => (45, 0),
        Op::FloatCeil => (46, 0),
        Op::FloatFloor => (47, 0),
        Op::FloatRound => (48, 0),
        Op::FloatIsNan => (49, 0),
        Op::FloatEqual => (50, 0),
        Op::FloatNotEqual => (51, 0),
        Op::FloatLess => (52, 0),
        Op::FloatLessEqual => (53, 0),
        Op::MultiEqual => (54, 0),
        Op::Indirect => (55, 0),
        Op::Exception => (56, 0),
        Op::InstructionMarker => (57, 0),
        Op::Invalid => (58, 0),
        Op::Select(x) => (59, x as u16),
        Op::Subpiece(x) => (60, x as u16),
        Op::Load(x) => (61, x as u16),
        Op::Store(x) => (62, x as u16),
        Op::Arg(x) => (63, x as u16),
        Op::PcodeOp(x) => (64, x as u16),
        Op::PcodeBranch(x) => (65, x as u16),
        Op::PcodeLabel(x) => (66, x as u16),
        Op::Hook(x) => (67, x as u16),
        Op::HookIf(x) => (68, x as u16),
        Op::TracerLoad(x) => (69, x as u16),
        Op::TracerStore(x) => (70, x as u16),
        Op::Branch(h) => (
            127,
            match h {
                pcode::BranchHint::Jump => 0,
                pcode::BranchHint::Call => 1,
                pcode::BranchHint::Return => 2,
            },
        ),
        _ => return None,
    })
}
fn decode_op(kind: u8, arg: u16) -> Option<Op> {
    Some(match kind {
        0 => Op::Copy,
        1 => Op::ZeroExtend,
        2 => Op::SignExtend,
        3 => Op::IntToFloat,
        4 => Op::UintToFloat,
        5 => Op::FloatToFloat,
        6 => Op::FloatToInt,
        7 => Op::IntAdd,
        8 => Op::IntSub,
        9 => Op::IntXor,
        10 => Op::IntOr,
        11 => Op::IntAnd,
        12 => Op::IntMul,
        13 => Op::IntDiv,
        14 => Op::IntSignedDiv,
        15 => Op::IntRem,
        16 => Op::IntSignedRem,
        17 => Op::IntLeft,
        18 => Op::IntRotateLeft,
        19 => Op::IntRight,
        20 => Op::IntSignedRight,
        21 => Op::IntRotateRight,
        22 => Op::IntEqual,
        23 => Op::IntNotEqual,
        24 => Op::IntLess,
        25 => Op::IntSignedLess,
        26 => Op::IntLessEqual,
        27 => Op::IntSignedLessEqual,
        28 => Op::IntCarry,
        29 => Op::IntSignedCarry,
        30 => Op::IntSignedBorrow,
        31 => Op::IntNot,
        32 => Op::IntNegate,
        33 => Op::IntCountOnes,
        34 => Op::IntCountLeadingZeroes,
        35 => Op::BoolAnd,
        36 => Op::BoolOr,
        37 => Op::BoolXor,
        38 => Op::BoolNot,
        39 => Op::FloatAdd,
        40 => Op::FloatSub,
        41 => Op::FloatMul,
        42 => Op::FloatDiv,
        43 => Op::FloatNegate,
        44 => Op::FloatAbs,
        45 => Op::FloatSqrt,
        46 => Op::FloatCeil,
        47 => Op::FloatFloor,
        48 => Op::FloatRound,
        49 => Op::FloatIsNan,
        50 => Op::FloatEqual,
        51 => Op::FloatNotEqual,
        52 => Op::FloatLess,
        53 => Op::FloatLessEqual,
        54 => Op::MultiEqual,
        55 => Op::Indirect,
        56 => Op::Exception,
        57 => Op::InstructionMarker,
        58 => Op::Invalid,
        59 => Op::Select(arg as _),
        60 => Op::Subpiece(arg as _),
        61 => Op::Load(arg as _),
        62 => Op::Store(arg as _),
        63 => Op::Arg(arg as _),
        64 => Op::PcodeOp(arg as _),
        65 => Op::PcodeBranch(arg as _),
        66 => Op::PcodeLabel(arg as _),
        67 => Op::Hook(arg as _),
        68 => Op::HookIf(arg as _),
        69 => Op::TracerLoad(arg as _),
        70 => Op::TracerStore(arg as _),
        127 => Op::Branch(match arg {
            0 => pcode::BranchHint::Jump,
            1 => pcode::BranchHint::Call,
            2 => pcode::BranchHint::Return,
            _ => return None,
        }),
        _ => return None,
    })
}
impl DiskBlock {
    fn encode(b: &Block) -> Option<Self> {
        let exit = match b.exit {
            BlockExit::Jump { target } => Exit::Jump(dest(target)?),
            BlockExit::Branch {
                cond,
                target,
                fallthrough,
            } => Exit::Branch(cond.into(), dest(target)?, dest(fallthrough)?),
            BlockExit::Call {
                target,
                fallthrough,
            } => Exit::Call(target.into(), fallthrough),
            BlockExit::Return { target } => Exit::Return(target.into()),
        };
        let inst = b
            .pcode
            .instructions
            .iter()
            .map(|i| {
                let (op, arg) = encode_op(i.op)?;
                let [a, b] = i.inputs.get();
                Some((op, arg, reg(i.output), a.into(), b.into()))
            })
            .collect::<Option<_>>()?;
        Some(Self {
            entry: b.entry.map(|k| (k.vaddr, k.isa_mode)),
            start: b.start,
            end: b.end,
            context: b.context,
            count: b.num_instructions,
            tmp: b.pcode.next_tmp,
            exit,
            inst,
        })
    }
    fn decode(self) -> Option<Block> {
        let exit = match self.exit {
            Exit::Jump(t) => BlockExit::Jump { target: t.into() },
            Exit::Branch(c, t, f) => BlockExit::Branch {
                cond: c.into(),
                target: t.into(),
                fallthrough: f.into(),
            },
            Exit::Call(t, f) => BlockExit::Call {
                target: t.into(),
                fallthrough: f,
            },
            Exit::Return(t) => BlockExit::Return { target: t.into() },
        };
        let instructions = self
            .inst
            .into_iter()
            .map(|(op, arg, r, a, b)| {
                Some(Instruction {
                    op: decode_op(op, arg)?,
                    output: var(r),
                    inputs: pcode::Inputs::new(Value::from(a), Value::from(b)),
                })
            })
            .collect::<Option<_>>()?;
        Some(Block {
            entry: self
                .entry
                .map(|(vaddr, isa_mode)| BlockKey { vaddr, isa_mode }),
            start: self.start,
            end: self.end,
            context: self.context,
            num_instructions: self.count,
            breakpoints: 0,
            exit,
            pcode: pcode::Block {
                instructions,
                next_tmp: self.tmp,
            },
        })
    }
}
pub(super) fn record(w: &mut impl Write, addr: u64, ctx: u64, g: &CachedGroup) {
    if let Some((ref raw, start, end)) = g.lazy_record {
        let data = &raw[start..end];
        w.write_all(&addr.to_le_bytes())
            .and_then(|_| w.write_all(&ctx.to_le_bytes()))
            .and_then(|_| w.write_all(&(data.len() as u32).to_le_bytes()))
            .and_then(|_| w.write_all(data))
            .expect("write IR training stream");
        return;
    }
    let Some(blocks) = g
        .blocks
        .iter()
        .map(DiskBlock::encode)
        .collect::<Option<_>>()
    else {
        return;
    };
    let data = Record {
        source: g.source.clone(),
        blocks,
        asm: g
            .disassembly
            .iter()
            .map(|(k, s)| (k.vaddr, k.isa_mode, s.clone()))
            .collect(),
    };
    let data = bincode::DefaultOptions::new().serialize(&data).unwrap();
    w.write_all(&addr.to_le_bytes())
        .and_then(|_| w.write_all(&ctx.to_le_bytes()))
        .and_then(|_| w.write_all(&(data.len() as u32).to_le_bytes()))
        .and_then(|_| w.write_all(&data))
        .expect("write IR training stream");
}

fn encode_record(g: &CachedGroup) -> Option<Vec<u8>> {
    if let Some((ref raw, start, end)) = g.lazy_record {
        return Some(raw[start..end].to_vec());
    }
    let blocks = g
        .blocks
        .iter()
        .map(DiskBlock::encode)
        .collect::<Option<_>>()?;
    let data = Record {
        source: g.source.clone(),
        blocks,
        asm: g
            .disassembly
            .iter()
            .map(|(k, s)| (k.vaddr, k.isa_mode, s.clone()))
            .collect(),
    };
    bincode::DefaultOptions::new().serialize(&data).ok()
}

pub(super) fn encode_prepared(item: PreparedLift) -> Option<CompiledCacheEntry> {
    let blocks = item
        .blocks
        .iter()
        .map(DiskBlock::encode)
        .collect::<Option<_>>()?;
    let data = Record {
        source: item.source.clone(),
        blocks,
        asm: item
            .disassembly
            .iter()
            .map(|(k, s)| (k.vaddr, k.isa_mode, s.clone()))
            .collect(),
    };
    let record_bytes = bincode::DefaultOptions::new().serialize(&data).ok()?;
    let (addr, ctx) = item.key;
    Some(CompiledCacheEntry { addr, ctx, source: item.source, record_bytes, native: item.native })
}

enum ArchiveData {
    Static(&'static [u8]),
    Owned(Arc<[u8]>),
}
impl ArchiveData {
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Static(s) => s,
            Self::Owned(v) => v,
        }
    }
}

pub struct LiftArchive {
    bytes: ArchiveData,
    pages: usize,
    count: usize,
    decoded: HashMap<u64, ArchivePage>,
}
struct ArchivePage {
    raw: Arc<[u8]>,
    entries: BTreeMap<(u64, u64, u32), (usize, usize)>,
}
impl ArchivePage {
    fn entry_slice(&self, range: (usize, usize)) -> &[u8] {
        &self.raw[range.0..range.1]
    }
}
fn word(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize)
}
impl LiftArchive {
    fn parse(bytes: ArchiveData) -> Option<Self> {
        let slice = bytes.as_slice();
        if !matches!(slice.get(..4)?, b"IRV2" | b"IRV3") {
            return None;
        }
        let count = word(slice, 4)?;
        let pages = word(slice, 8)?;
        slice.get(..12 + 12 * pages)?;
        Some(Self {
            bytes,
            pages,
            count,
            decoded: HashMap::new(),
        })
    }
    pub fn new(bytes: &'static [u8]) -> Option<Self> {
        Self::parse(ArchiveData::Static(bytes))
    }
    pub fn from_owned(bytes: Vec<u8>) -> Option<Self> {
        Self::parse(ArchiveData::Owned(Arc::from(bytes)))
    }
    pub fn count(&self) -> usize {
        self.count
    }
    fn page(&self, index: usize) -> Option<ArchivePage> {
        let raw_bytes = self.bytes.as_slice();
        let at = 12 + 12 * index;
        let offset = word(raw_bytes, at + 4)?;
        let length = word(raw_bytes, at + 8)?;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(raw_bytes.get(offset..offset.checked_add(length)?)?)
            .take(32 << 20)
            .read_to_end(&mut raw)
            .ok()?;
        let mut entries = BTreeMap::new();
        let mut pos = 0usize;
        while pos < raw.len() {
            let slice = raw.get(pos..)?;
            let addr = u64::from_le_bytes(slice.get(..8)?.try_into().ok()?);
            let ctx = u64::from_le_bytes(slice.get(8..16)?.try_into().ok()?);
            let len = word(slice, 16)?;
            let data_start = pos.checked_add(20)?;
            let data_end = data_start.checked_add(len)?;
            let bytes = raw.get(data_start..data_end)?;
            let slot = u32::try_from(word(bytes, 0)?).ok()?;
            if entries.insert((addr, ctx, slot), (data_start, data_end)).is_some() {
                return None;
            }
            pos = data_end;
        }
        Some(ArchivePage {
            raw: Arc::from(raw),
            entries,
        })
    }
    pub fn page_count(&self) -> usize {
        self.pages
    }
    /// Native code for the recorded groups of one page, except those `known` already covers.
    /// The records hold blocks that a real run executed, many of which no static scan can find.
    pub fn compile_page(
        &self,
        index: usize,
        vm: &mut Vm,
        known: impl Fn(u64, u64, &[u8]) -> bool,
    ) -> Vec<CompiledCacheEntry> {
        let mut out = Vec::new();
        let Some(page) = self.page(index) else {
            return out;
        };
        for (&(addr, ctx, _), &range) in &page.entries {
            let bytes = page.entry_slice(range);
            let Some(record_bytes) = bytes.get(4..) else { continue };
            let Ok(record) = bincode::DefaultOptions::new()
                .allow_trailing_bytes()
                .with_limit(16 << 20)
                .deserialize::<FastRecord>(record_bytes)
            else {
                continue;
            };
            if !(1..=512).contains(&record.source.len()) || known(addr, ctx, &record.source) {
                continue;
            }
            let Some(blocks) =
                record.blocks.into_iter().map(DiskBlock::decode).collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            out.push(CompiledCacheEntry {
                addr,
                ctx,
                source: record.source,
                record_bytes: record_bytes.to_vec(),
                native: vm.jit.prepare_code(&blocks).ok(),
            });
        }
        out
    }
    fn index(&self, page: u64) -> Option<usize> {
        let raw_bytes = self.bytes.as_slice();
        let mut lo = 0;
        let mut hi = self.pages;
        while lo < hi {
            let mid = (lo + hi) / 2;
            if (word(raw_bytes, 12 + mid * 12)? as u64) < page {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo < self.pages && word(raw_bytes, 12 + lo * 12)? as u64 == page).then_some(lo)
    }
    pub(super) fn get(
        &mut self,
        addr: u64,
        ctx: u64,
        code: Rc<SharedCode>,
        native_image: Option<&icicle_jit::NativeImage>,
    ) -> Option<Versions> {
        self.get_with_slot(addr, ctx, code, native_image, None)
    }
    pub(super) fn get_with_slot(
        &mut self,
        addr: u64,
        ctx: u64,
        code: Rc<SharedCode>,
        native_image: Option<&icicle_jit::NativeImage>,
        fallback_image: Option<u16>,
    ) -> Option<Versions> {
        let page = addr >> 12;
        if !self.decoded.contains_key(&page) {
            let entries = self.page(self.index(page)?)?;
            self.decoded.insert(page, entries);
        }
        let page_data = self.decoded.get(&page)?;
        let mut candidates = page_data.entries.range((addr, ctx, 0)..=(addr, ctx, u32::MAX));
        let first_range = *candidates.next()?.1;
        let first = Self::decode(
            &page_data.raw,
            first_range,
            self.count,
            code.clone(),
            native_image,
            fallback_image,
        )?;
        let mut versions = Versions::new(Rc::new(first));
        for (_, &range) in candidates {
            versions.others.push(Rc::new(Self::decode(
                &page_data.raw,
                range,
                self.count,
                code.clone(),
                native_image,
                fallback_image,
            )?));
        }
        Some(versions)
    }
    fn decode(
        page_raw: &Arc<[u8]>,
        range: (usize, usize),
        count: usize,
        code: Rc<SharedCode>,
        native_image: Option<&icicle_jit::NativeImage>,
        fallback_image: Option<u16>,
    ) -> Option<CachedGroup> {
        let bytes = &page_raw[range.0..range.1];
        let slot = word(bytes, 0)?;
        if slot >= count {
            return None;
        }
        let rec_start = range.0.checked_add(4)?;
        let rec_bytes = page_raw.get(rec_start..range.1)?;
        let has_native = native_image.is_some_and(|img| img.has_entry(slot as u32));
        let native_slot = has_native.then(|| match fallback_image {
            Some(image) => NativeSlot::Fallback {
                image,
                slot: slot as u32,
            },
            None => NativeSlot::Primary(slot as u32),
        });
        if has_native {
            // Fast path: native machine code already lives in `native.bin`, so decode only
            // block metadata here and defer P-code IR materialization to cold paths.
            let record: LightRecord = bincode::DefaultOptions::new()
                .allow_trailing_bytes()
                .with_limit(16 << 20)
                .deserialize(rec_bytes)
                .ok()?;
            if !(1..=512).contains(&record.source.len()) {
                return None;
            }
            return Some(CachedGroup {
                native_slot,
                source: record.source,
                blocks: record
                    .blocks
                    .into_iter()
                    .map(LightDiskBlock::decode_meta)
                    .collect(),
                lazy_record: Some((page_raw.clone(), rec_start, range.1)),
                materialized: RefCell::new(None),
                disassembly: Vec::new(),
                code,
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
        }
        let record: FastRecord = bincode::DefaultOptions::new()
            .allow_trailing_bytes()
            .with_limit(16 << 20)
            .deserialize(rec_bytes)
            .ok()?;
        if !(1..=512).contains(&record.source.len()) {
            return None;
        }
        Some(CachedGroup {
            native_slot,
            source: record.source,
            blocks: record
                .blocks
                .into_iter()
                .map(DiskBlock::decode)
                .collect::<Option<_>>()?,
            lazy_record: None,
            materialized: RefCell::new(None),
            disassembly: Vec::new(),
            code,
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
        })
    }
    /// Rebuild portable translations using only the recorded instruction bytes,
    /// address and decoder context. A new lifter can change block boundaries.
    /// Groups that now require additional bytes are left for live translation.
    pub fn relift(&self, vm: &mut Vm, mut output: impl Write) -> anyhow::Result<(usize, usize)> {
        use anyhow::{Context, ensure};
        let mut pages = Vec::with_capacity(self.pages);
        let mut count = 0u32;
        let mut seen = 0;
        for index in 0..self.pages {
            let page_data = self.page(index).context("invalid portable cache page")?;
            let mut page = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(2));
            let page_number = word(self.bytes.as_slice(), 12 + index * 12).unwrap() as u32;
            for (&(addr, context, _), &range) in &page_data.entries {
                let bytes = page_data.entry_slice(range);
                let old: Record = bincode::DefaultOptions::new().with_limit(16 << 20).deserialize(&bytes[4..])?;
                let source = old.source;
                ensure!((1..=512).contains(&source.len()) && addr >> 12 == u64::from(page_number), "invalid recorded instruction range");
                seen += 1;
                vm.cpu.mem.clear();
                vm.code.flush_code();
                vm.cpu.set_isa_mode((context >> 63) as u8);
                // Branches record decoding hints at future addresses. Other groups can
                // originate in unrelated processes with the same virtual address.
                vm.lifter.instruction_lifter = lifter::InstructionLifter::new();
                vm.lifter.set_context(context);
                let base = addr & !4095;
                let end = addr + source.len() as u64;
                ensure!(vm.cpu.mem.map_memory_len(base, (end + 16 - base).next_multiple_of(4096), mem::Mapping { perm: mem::perm::INIT | mem::perm::READ | mem::perm::EXEC, value: 0 }), "cannot map recorded group");
                vm.cpu.mem.write_bytes(addr, &source, mem::perm::NONE).map_err(|e| anyhow::anyhow!("copy source: {e:?}"))?;
                let key = vm.get_block_key(addr);
                let mut ctx = lifter::Context::new(&mut *vm.cpu, &mut vm.code, key);
                let Ok(group) = vm.lifter.lift_block(&mut ctx) else {continue};
                let cache = SharedLifts::default();
                let Some(fresh) = cache.save(&mut vm.cpu, &vm.code, key, context, group, end) else {continue};
                if source != fresh.source || old.asm.len() != fresh.disassembly.len() ||
                    !old.asm.iter().zip(&fresh.disassembly).all(|((addr, mode, text), (key, asm))|
                        *addr == key.vaddr && *mode == key.isa_mode && text == asm) {continue;}

                let mut raw = Vec::new();
                record(&mut raw, addr, context, &fresh);
                if raw.is_empty() {continue;}
                page.write_all(&raw[..16])?;
                page.write_all(&u32::try_from(raw.len()-20+4)?.to_le_bytes())?;
                page.write_all(&count.to_le_bytes())?;
                page.write_all(&raw[20..])?;
                count += 1;
            }
            pages.push((page_number, page.finish()?));
        }
        ensure!(seen == self.count && count > 0, "incomplete source archive");
        output.write_all(b"IRV3")?;
        output.write_all(&count.to_le_bytes())?;
        output.write_all(&u32::try_from(pages.len())?.to_le_bytes())?;
        let mut offset = u32::try_from(12+12*pages.len())?;
        for (number,page) in &pages {
            let length = u32::try_from(page.len())?;
            output.write_all(&number.to_le_bytes())?;
            output.write_all(&offset.to_le_bytes())?;
            output.write_all(&length.to_le_bytes())?;
            offset = offset.checked_add(length).context("archive size overflow")?;
        }
        for (_,page) in pages {output.write_all(&page)?;}
        output.flush()?;
        Ok((count as usize, seen))
    }
    pub fn compile_native(
        &self,
        factory: impl Fn() -> anyhow::Result<(Vm, icicle_jit::JIT)> + Sync,
        dst: impl Write,
        identity: [u8; 32],
    ) -> anyhow::Result<(usize, usize)> {
        use anyhow::{Context, ensure};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cursor = AtomicUsize::new(0);
        let n = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8);
        let batches = std::thread::scope(|scope| -> anyhow::Result<Vec<_>> {
            let workers = (0..n)
                .map(|_| {
                    scope.spawn(|| -> anyhow::Result<Vec<_>> {
                        let (_vm, mut jit) = factory()?;
                        let mut result = Vec::new();
                        loop {
                            let index = cursor.fetch_add(1, Ordering::Relaxed);
                            if index >= self.pages {
                                break;
                            }
                            let page_data = self.page(index).context("invalid compiled IR page")?;
                            for (_, &range) in &page_data.entries {
                                let bytes = page_data.entry_slice(range);
                                let slot = word(bytes, 0).context("missing cache slot")?;
                                let record: Record = bincode::DefaultOptions::new()
                                    .with_limit(16 << 20)
                                    .deserialize(&bytes[4..])?;
                                let blocks = record
                                    .blocks
                                    .into_iter()
                                    .map(DiskBlock::decode)
                                    .collect::<Option<Vec<_>>>()
                                    .context("invalid IR opcode")?;
                                ensure!(
                                    blocks
                                        .iter()
                                        .flat_map(|b| &b.pcode.instructions)
                                        .all(|op| _vm.cpu.validate(op)),
                                    "invalid register in compiled IR"
                                );
                                result.push((slot, jit.prepare_code(&blocks)?));
                            }
                        }
                        Ok(result)
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .map(|w| {
                    w.join()
                        .map_err(|_| anyhow::anyhow!("native compiler worker stopped"))?
                })
                .collect()
        })?;
        let mut compiled = batches.into_iter().flatten().collect::<Vec<_>>();
        compiled.sort_unstable_by_key(|(slot, _)| *slot);
        ensure!(compiled.len() == self.count, "incomplete native image");
        let mut image = icicle_jit::ImageBuilder::new(self.count);
        let mut linked = 0;
        for (i, (slot, code)) in compiled.into_iter().enumerate() {
            ensure!(i == slot, "invalid native slot order");
            linked += usize::from(image.insert(slot, code)?);
        }
        image.write(dst, identity)?;
        Ok((linked, self.count))
    }
}

enum NativeSource {
    None,
    Prepared(icicle_jit::PreparedCode),
    OldSlot(u32),
    FallbackSlot(usize, u32),
}

fn write_archive_and_image(
    pages: BTreeMap<u32, Vec<(u64, u64, Vec<u8>, NativeSource)>>,
    old_image: Option<&icicle_jit::NativeImage>,
    fallback_images: &[Arc<icicle_jit::NativeImage>],
    ir_path: &Path,
    native_path: &Path,
    identity: [u8; 32],
) -> anyhow::Result<(usize, usize)> {
    use anyhow::Context;
    let total_count: usize = pages.values().map(Vec::len).sum();
    if total_count == 0 {
        return Ok((0, 0));
    }
    let slot_index = old_image.map(|img| img.slot_index());
    let mut fallback_indices: Vec<_> = (0..fallback_images.len()).map(|_| None).collect();
    let mut image = icicle_jit::ImageBuilder::new(total_count);
    let mut compressed_pages = Vec::with_capacity(pages.len());
    let mut slot = 0u32;
    let mut native_count = 0usize;

    for (page_no, mut entries) in pages {
        entries.sort_unstable_by_key(|(addr, ctx, _, _)| (*addr, *ctx));
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        for (addr, ctx, rec_bytes, native) in entries {
            let entry_len = u32::try_from(rec_bytes.len() + 4).context("IR entry too large")?;
            encoder.write_all(&addr.to_le_bytes())?;
            encoder.write_all(&ctx.to_le_bytes())?;
            encoder.write_all(&entry_len.to_le_bytes())?;
            encoder.write_all(&slot.to_le_bytes())?;
            encoder.write_all(&rec_bytes)?;
            let inserted = match native {
                NativeSource::None => false,
                NativeSource::Prepared(code) => image.insert(slot as usize, code)?,
                NativeSource::OldSlot(old_slot) => {
                    if let Some(ref idx) = slot_index {
                        image.insert_from_image(slot as usize, idx, old_slot)?
                    } else {
                        false
                    }
                }
                NativeSource::FallbackSlot(img_idx, old_slot) => {
                    if let Some(img) = fallback_images.get(img_idx) {
                        let idx = fallback_indices[img_idx].get_or_insert_with(|| img.slot_index());
                        image.insert_from_image(slot as usize, idx, old_slot)?
                    } else {
                        false
                    }
                }
            };
            native_count += usize::from(inserted);
            slot += 1;
        }
        compressed_pages.push((page_no, encoder.finish()?));
    }

    let pid = std::process::id();
    let ir_tmp = ir_path.with_extension(format!("ir.{pid}.tmp"));
    let native_tmp = native_path.with_extension(format!("bin.{pid}.tmp"));

    {
        let mut out = std::io::BufWriter::new(std::fs::File::create(&ir_tmp)?);
        out.write_all(b"IRV3")?;
        out.write_all(&slot.to_le_bytes())?;
        out.write_all(&u32::try_from(compressed_pages.len())?.to_le_bytes())?;
        let mut offset = u32::try_from(12 + 12 * compressed_pages.len())?;
        for (page_no, data) in &compressed_pages {
            let length = u32::try_from(data.len())?;
            out.write_all(&page_no.to_le_bytes())?;
            out.write_all(&offset.to_le_bytes())?;
            out.write_all(&length.to_le_bytes())?;
            offset = offset.checked_add(length).context("IR archive size overflow")?;
        }
        for (_, data) in compressed_pages {
            out.write_all(&data)?;
        }
        out.flush()?;
    }
    {
        let out = std::io::BufWriter::new(std::fs::File::create(&native_tmp)?);
        image.write(out, identity)?;
    }
    std::fs::rename(&native_tmp, native_path)?;
    std::fs::rename(&ir_tmp, ir_path)?;
    Ok((slot as usize, native_count))
}

pub(super) fn export_merged(
    archive: Option<&LiftArchive>,
    old_image: Option<&icicle_jit::NativeImage>,
    fallback_images: &[Arc<icicle_jit::NativeImage>],
    groups: &HashMap<(u64, u64), Versions>,
    ir_path: &Path,
    native_path: &Path,
    identity: [u8; 32],
) -> anyhow::Result<(usize, usize)> {
    use anyhow::Context;
    let mut pages: BTreeMap<u32, Vec<(u64, u64, Vec<u8>, NativeSource)>> = BTreeMap::new();
    let mut resident_sources: HashMap<(u64, u64), Vec<Vec<u8>>> = HashMap::new();

    for (&(addr, ctx), versions) in groups {
        let page_no = u32::try_from(addr >> 12).context("address page overflow")?;
        let seen = resident_sources.entry((addr, ctx)).or_default();
        for g in versions.iter() {
            let record_bytes = if let Some((ref raw, start, end)) = g.lazy_record {
                raw[start..end].to_vec()
            } else {
                let Some(bytes) = encode_record(g) else {
                    continue;
                };
                bytes
            };
            seen.push(g.source.clone());
            let native = if let Some(code) = g.saved_native.borrow().as_ref().cloned() {
                NativeSource::Prepared(code)
            } else if let Some(code) = g.prepared.borrow().as_ref().cloned() {
                NativeSource::Prepared(code)
            } else if let Some(slot) = g.native_slot {
                match slot {
                    NativeSlot::Primary(s) => NativeSource::OldSlot(s),
                    NativeSlot::Fallback { image, slot } => {
                        NativeSource::FallbackSlot(usize::from(image), slot)
                    }
                }
            } else {
                NativeSource::None
            };
            pages
                .entry(page_no)
                .or_default()
                .push((addr, ctx, record_bytes, native));
        }
    }

    if let Some(arch) = archive {
        let raw_bytes = arch.bytes.as_slice();
        for page_index in 0..arch.pages {
            let Some(page_no) =
                word(raw_bytes, 12 + page_index * 12).and_then(|v| u32::try_from(v).ok())
            else {
                continue;
            };
            let decoded_owned;
            let page_entries = if let Some(existing) = arch.decoded.get(&u64::from(page_no)) {
                existing
            } else {
                let Some(decoded) = arch.page(page_index) else {
                    continue;
                };
                decoded_owned = decoded;
                &decoded_owned
            };
            for (&(addr, ctx, old_slot), &range) in &page_entries.entries {
                let bytes = page_entries.entry_slice(range);
                let Some(rec_slice) = bytes.get(4..) else {
                    continue;
                };
                if let Some(existing_sources) = resident_sources.get(&(addr, ctx)) {
                    if let Ok(source) = bincode::DefaultOptions::new()
                        .with_limit(4096)
                        .allow_trailing_bytes()
                        .deserialize::<Vec<u8>>(rec_slice)
                    {
                        if existing_sources.iter().any(|s| s == &source) {
                            continue;
                        }
                    }
                }
                let native = if old_image.is_some() {
                    NativeSource::OldSlot(old_slot)
                } else {
                    NativeSource::None
                };
                pages
                    .entry(page_no)
                    .or_default()
                    .push((addr, ctx, rec_slice.to_vec(), native));
            }
        }
    }

    write_archive_and_image(pages, old_image, fallback_images, ir_path, native_path, identity)
}

pub(super) fn export_precompiled(
    archive: Option<&LiftArchive>,
    old_image: Option<&icicle_jit::NativeImage>,
    entries: Vec<CompiledCacheEntry>,
    ir_path: &Path,
    native_path: &Path,
    identity: [u8; 32],
) -> anyhow::Result<(usize, usize)> {
    use anyhow::Context;
    let mut pages: BTreeMap<u32, Vec<(u64, u64, Vec<u8>, NativeSource)>> = BTreeMap::new();
    let mut seen: HashMap<(u64, u64), Vec<(Vec<u8>, u32, usize)>> = HashMap::new();

    for entry in entries {
        let page_no = u32::try_from(entry.addr >> 12).context("address page overflow")?;
        let bucket = seen.entry((entry.addr, entry.ctx)).or_default();
        if let Some((_, existing_page, idx)) = bucket.iter().find(|(s, _, _)| s == &entry.source) {
            if let Some(code) = entry.native {
                if let Some(list) = pages.get_mut(existing_page)
                    && matches!(list[*idx].3, NativeSource::None)
                {
                    list[*idx].3 = NativeSource::Prepared(code);
                }
            }
            continue;
        }
        let native = match entry.native {
            Some(code) => NativeSource::Prepared(code),
            None => NativeSource::None,
        };
        let list = pages.entry(page_no).or_default();
        let idx = list.len();
        list.push((entry.addr, entry.ctx, entry.record_bytes, native));
        bucket.push((entry.source, page_no, idx));
    }

    if let Some(arch) = archive {
        let raw_bytes = arch.bytes.as_slice();
        for page_index in 0..arch.pages {
            let Some(page_no) =
                word(raw_bytes, 12 + page_index * 12).and_then(|v| u32::try_from(v).ok())
            else {
                continue;
            };
            let Some(page_entries) = arch.page(page_index) else {
                continue;
            };
            for (&(addr, ctx, old_slot), &range) in &page_entries.entries {
                let bytes = page_entries.entry_slice(range);
                let Some(rec_slice) = bytes.get(4..) else {
                    continue;
                };
                if let Some(bucket) = seen.get(&(addr, ctx))
                    && let Ok(source) = bincode::DefaultOptions::new()
                        .with_limit(4096)
                        .allow_trailing_bytes()
                        .deserialize::<Vec<u8>>(rec_slice)
                    && let Some((_, existing_page, idx)) = bucket.iter().find(|(s, _, _)| s == &source)
                {
                    if old_image.is_some_and(|img| img.has_entry(old_slot))
                        && let Some(list) = pages.get_mut(existing_page)
                        && matches!(list[*idx].3, NativeSource::None)
                    {
                        list[*idx].3 = NativeSource::OldSlot(old_slot);
                    }
                    continue;
                }
                let native = if old_image.is_some() {
                    NativeSource::OldSlot(old_slot)
                } else {
                    NativeSource::None
                };
                pages
                    .entry(page_no)
                    .or_default()
                    .push((addr, ctx, rec_slice.to_vec(), native));
            }
        }
    }

    write_archive_and_image(pages, old_image, &[], ir_path, native_path, identity)
}
