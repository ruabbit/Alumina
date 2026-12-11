use icicle_vm::{
    Vm,
    cpu::{Cpu, ValueSource, exec::helpers::PcodeOpHelper},
};
use pcode::{Value, VarNode};

#[derive(Clone, Copy)]
enum Op {
    Add,
    Sub,
    Mul,
    Min,
    Max,
    Equal,
    GreaterEqual,
    Greater,
    Estimate { root: bool, floating: bool },
    Refine { root: bool },
    ToSigned,
    ToUnsigned,
    FromSigned,
    FromUnsigned,
}
fn operand(bits: u32, status: &mut u32) -> f64 {
    let mag = bits & 0x7fff_ffff;
    if (1..0x0080_0000).contains(&mag) {
        *status |= 128;
        return f32::from_bits(bits & 0x8000_0000) as f64;
    }
    if mag > 0x7f80_0000 && bits & 0x0040_0000 == 0 {
        *status |= 1;
    }
    f32::from_bits(bits) as f64
}
fn rounded(x: f64, status: &mut u32) -> u32 {
    if x.is_nan() {
        return 0x7fc0_0000;
    }
    if x != 0. && x.abs() < f64::from(f32::MIN_POSITIVE) {
        *status |= 8;
        return if x.is_sign_negative() { 1 << 31 } else { 0 };
    }
    let v = x as f32;
    if f64::from(v) != x {
        *status |= 16;
        if v.is_infinite() {
            *status |= 4;
        }
    }
    v.to_bits()
}
fn to_integer(x: f64, signed: bool, status: &mut u32) -> u32 {
    let integer = x.trunc();
    let (lo, hi) = if signed {
        (i32::MIN as f64, i32::MAX as f64)
    } else {
        (0., u32::MAX as f64)
    };
    if x.is_nan() || integer < lo || integer > hi {
        *status |= 1;
    } else if x != integer {
        *status |= 16;
    }
    if signed {
        integer as i32 as u32
    } else {
        integer as u32
    }
}
fn lane(op: Op, a: u32, b: u32, status: &mut u32) -> u32 {
    match op {
        Op::Estimate { root, floating: false } => {
            let bin = a >> 23;
            if bin < if root { 128 } else { 256 } { u32::MAX }
            else { estimate_mantissa(bin, root) << 23 }
        }
        Op::Estimate { root, floating: true } => {
            let value = operand(a, status);
            let sign = a & 0x8000_0000;
            if value.is_nan() { return 0x7fc0_0000; }
            if value == 0.0 {
                *status |= 2;
                return sign | 0x7f80_0000;
            }
            if root && value < 0.0 { *status |= 1; return 0x7fc0_0000; }
            if value.is_infinite() { return sign; }
            let exp = (a >> 23) & 255;
            if !root && exp >= 253 { *status |= 8; return sign; }
            let bin = if root && exp & 1 != 0 { 128 | ((a >> 16) & 127) } else { 256 | ((a >> 15) & 255) };
            let power = if root { (380 - exp) / 2 } else { 253 - exp };
            sign | (power << 23) | ((estimate_mantissa(bin, root) & 255) << 15)
        }
        Op::Refine { root } => {
            let x = operand(a, status);
            let y = operand(b, status);
            if (x == 0.0 && y.is_infinite()) || (y == 0.0 && x.is_infinite()) {
                return if root { 1.5f32 } else { 2.0f32 }.to_bits();
            }
            // AArch32 rounds the multiply and subtract separately.
            let product = lane(Op::Mul, a, b, status);
            let constant = if root { 3.0f32 } else { 2.0f32 };
            let difference = lane(Op::Sub, constant.to_bits(), product, status);
            if root { lane(Op::Mul, difference, 0.5f32.to_bits(), status) } else { difference }
        }
        Op::Equal | Op::GreaterEqual | Op::Greater => {
            let x = operand(a, status);
            let y = operand(b, status);
            if !matches!(op, Op::Equal) && (x.is_nan() || y.is_nan()) { *status |= 1; }
            let matches = match op { Op::Equal => x == y, Op::GreaterEqual => x >= y, _ => x > y };
            if matches { u32::MAX } else { 0 }
        }
        Op::Min | Op::Max => {
            let x = operand(a, status);
            let y = operand(b, status);
            if x.is_nan() || y.is_nan() {
                return 0x7fc00000;
            }
            let a = (x as f32).to_bits();
            let b = (y as f32).to_bits();
            if x == y {
                return if matches!(op, Op::Min) { a | b } else { a & b };
            }
            if (x < y) == matches!(op, Op::Min) {
                a
            } else {
                b
            }
        }
        Op::FromSigned => rounded(f64::from(a as i32), status),
        Op::FromUnsigned => rounded(f64::from(a), status),
        Op::ToSigned | Op::ToUnsigned => {
            let x = operand(a, status);
            to_integer(x, matches!(op, Op::ToSigned), status)
        }
        Op::Add | Op::Sub | Op::Mul => {
            let x = operand(a, status);
            let y = operand(b, status);
            let v = match op {
                Op::Add => x + y,
                Op::Sub => x - y,
                _ => x * y,
            };
            if v.is_nan() && !x.is_nan() && !y.is_nan() {
                *status |= 1;
            }
            if matches!(op, Op::Add | Op::Sub) && v.is_finite() {
                let term = if matches!(op, Op::Sub) { -y } else { y };
                let residual = if x.abs() >= term.abs() {
                    (x - v) + term
                } else {
                    (term - v) + x
                };
                if residual != 0. {
                    *status |= 16;
                }
            }
            rounded(v, status)
        }
    }
}
// ARM RecipEstimate rounds the reciprocal of the midpoint of each nine-bit bin.
fn estimate_mantissa(bin: u32, root: bool) -> u32 {
    if root {
        let midpoint = if bin < 256 { 2 * bin + 1 } else { 2 * ((bin & !1) + 1) };
        return (((1u32 << 28) - 1) / midpoint).isqrt().div_ceil(2);
    }
    ((1 << 19) / (2 * bin + 1)).div_ceil(2)
}
fn vector(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], op: Op) {
    let compare = matches!(op, Op::Equal | Op::GreaterEqual | Op::Greater);
    if compare && cpu.args[0] != 2 {
        cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32;
        return;
    }
    let two = compare || matches!(op, Op::Refine { .. } | Op::Add | Op::Sub | Op::Mul | Op::Min | Op::Max);
    let a: u128 = cpu.read_dynamic(args[0]).zxt();
    let b: u128 = if two {
        cpu.read_dynamic(args[1]).zxt()
    } else {
        0
    };
    let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
    let mut status = cpu.read_var::<u32>(fpscr);
    let mut out = 0u128;
    for i in 0..dst.size / 4 {
        let shift = u32::from(i) * 32;
        out |= u128::from(lane(
            op,
            (a >> shift) as u32,
            (b >> shift) as u32,
            &mut status,
        )) << shift;
    }
    if dst.size == 8 {
        cpu.write_var(dst, out as u64)
    } else {
        cpu.write_var(dst, out)
    };
    cpu.write_var(fpscr, status);
}
fn estimate_vector(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], root: bool) {
    let floating = cpu.read_dynamic(args[1]).zxt::<u64, 8>() != 0;
    vector(cpu, dst, args, Op::Estimate { root, floating });
}
fn copy_narrow(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let width = cpu.read_dynamic(args[1]).zxt::<u32, 4>() * 8;
    if !matches!(width, 16 | 32 | 64) {
        cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32;
        return;
    }
    let source: u128 = cpu.read_dynamic(args[0]).zxt();
    let half = width / 2;
    let mask = (1u64 << half) - 1;
    let mut result = 0u64;
    for index in 0..128 / width {
        result |= (((source >> (index * width)) as u64) & mask) << (index * half);
    }
    cpu.write_var(dst, result);
}
fn fixed_vector(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], signed: bool, to_float: bool) {
    let fraction: u32 = cpu.read_dynamic(args[1]).zxt();
    if !(1..=32).contains(&fraction) { cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32; return; }
    let scale = f64::from(2).powi(fraction as i32);
    let source: u128 = cpu.read_dynamic(args[0]).zxt();
    let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
    let mut flags = cpu.read_var::<u32>(fpscr);
    let mut out = 0u128;
    for i in 0..dst.size / 4 {
        let shift = 32 * u32::from(i);
        let bits = (source >> shift) as u32;
        let value = if to_float {
            let fixed = if signed { f64::from(bits as i32) } else { f64::from(bits) };
            rounded(fixed / scale, &mut flags)
        } else { to_integer(operand(bits, &mut flags) * scale, signed, &mut flags) };
        out |= u128::from(value) << shift;
    }
    if dst.size == 8 { cpu.write_var(dst, out as u64); } else { cpu.write_var(dst, out); }
    cpu.write_var(fpscr, flags);
}
fn vfp_float_to_int(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], signed: bool) {
    let raw: u64 = cpu.read_dynamic(args[0]).zxt();
    let mode: u32 = cpu.read_dynamic(args[1]).zxt();
    let x = match args[0].size() {
        8 => f64::from_bits(raw),
        4 => f64::from(f32::from_bits(raw as u32)),
        _ => {
            let bits = raw as u16;
            let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
            let exp = ((bits >> 10) & 0x1f) as i32;
            let frac = (bits & 0x03ff) as f64;
            if exp == 0 {
                sign * (frac / 1024.0) * 2f64.powi(-14)
            } else if exp == 31 {
                if frac == 0.0 { sign * f64::INFINITY } else { f64::NAN }
            } else {
                sign * (1.0 + frac / 1024.0) * 2f64.powi(exp - 15)
            }
        }
    };
    let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
    let mut flags = cpu.read_var::<u32>(fpscr);
    let rounded = match mode & 3 {
        0 => x.round_ties_even(),
        1 => x.ceil(),
        2 => x.floor(),
        _ => x.trunc(),
    };
    let (lo, hi) = if signed {
        (i32::MIN as f64, i32::MAX as f64)
    } else {
        (0.0, u32::MAX as f64)
    };
    let out = if x.is_nan() {
        flags |= 1;
        0u32
    } else if rounded < lo {
        flags |= 1;
        if signed { i32::MIN as u32 } else { 0 }
    } else if rounded > hi {
        flags |= 1;
        if signed { i32::MAX as u32 } else { u32::MAX }
    } else {
        if x != rounded { flags |= 16; }
        if signed { rounded as i32 as u32 } else { rounded as u32 }
    };
    cpu.write_var(dst, out);
    cpu.write_var(fpscr, flags);
}
pub fn install(vm: &mut Vm) {
    let ops: &[(&str, PcodeOpHelper)] = &[
        ("NativeTableChunk", |c,d,a| table_bytes(c,d,a,false)),
        ("NativeTableRemainder", |c,d,a| table_bytes(c,d,a,true)),
        ("NativeLoadExclusive", load_exclusive),
        ("NativeStoreExclusive", store_exclusive),
        ("NativeClearExclusive", |cpu, _, _| cpu.mem.clear_exclusive()),
        // YIELD is an ARM scheduling hint with no required architectural effect.
        ("HintYield", |_, _, _| {}),
        ("VectorAddReturnHigh", add_high),
        ("NativeShiftAcc", |c,d,a| shift_accumulate(c,d,a,false)),
        ("VectorRoundShiftRightAccumulate", |c,d,a| shift_accumulate(c,d,a,true)),
        ("VectorRoundShiftRightNarrow", |c, d, a| {
            narrow_shift(c, d, a, true)
        }),
        ("VectorShiftNarrowRight", |c, d, a| {
            narrow_shift(c, d, a, false)
        }),
        ("FloatVectorMax", |c, d, a| vector(c, d, a, Op::Max)),
        ("FloatVectorMin", |c, d, a| vector(c, d, a, Op::Min)),
        ("FloatVectorCompareEqual", |c, d, a| vector(c, d, a, Op::Equal)),
        ("FloatVectorCompareGreaterThanOrEqual", |c, d, a| vector(c, d, a, Op::GreaterEqual)),
        ("FloatVectorCompareGreaterThan", |c, d, a| vector(c, d, a, Op::Greater)),
        ("VectorReciprocalEstimate", |c,d,a| estimate_vector(c,d,a,false)),
        ("VectorReciprocalSquareRootEstimate", |c,d,a| estimate_vector(c,d,a,true)),
        ("VectorReciprocalStep", |c,d,a| vector(c,d,a,Op::Refine { root: false })),
        ("VectorReciprocalSquareRootStep", |c,d,a| vector(c,d,a,Op::Refine { root: true })),
        ("VectorCopyNarrow", copy_narrow),
        ("VectorAbsoluteDifference", absolute_difference),
        ("VectorHalvingAdd", |c,d,a| halving(c,d,a,false,false)),
        ("VectorRoundHalvingAdd", |c,d,a| halving(c,d,a,false,true)),
        ("VectorHalvingSubtract", |c,d,a| halving(c,d,a,true,false)),
        ("NativeWideAdd", |c, d, a| wide(c, d, a, false)),
        ("NativeWideSub", |c, d, a| wide(c, d, a, true)),
        ("NativeSatShift", |c, d, a| sat_shift(c, d, a, false, false)),
        ("NativeRoundSatShift", |c, d, a| {
            sat_shift(c, d, a, false, true)
        }),
        ("NativeSatShiftImm", |c, d, a| {
            sat_shift(c, d, a, true, false)
        }),
        ("NativeSatSub", |c, d, a| saturated(c, d, a, Sat::Sub)),
        ("NativePairLong", pair_long),
        ("NativeShuffle", shuffle),
        ("NativeSatAdd", |c, d, a| saturated(c, d, a, Sat::Add)),
        ("NativeSatMulHigh", |c, d, a| saturated(c, d, a, Sat::Mul)),
        ("NativeRoundSatMulHigh", |c, d, a| {
            saturated(c, d, a, Sat::RoundMul)
        }),
        ("NativeNarrow", |c, d, a| {
            saturated(c, d, a, Sat::Narrow(true, false))
        }),
        ("NativeNarrowUnsigned", |c, d, a| {
            saturated(c, d, a, Sat::Narrow(true, true))
        }),
        ("NativeNarrowTrunc", |c, d, a| {
            saturated(c, d, a, Sat::Narrow(false, false))
        }),
        ("NativeNarrowUnsignedTrunc", |c, d, a| {
            saturated(c, d, a, Sat::Narrow(false, true))
        }),
        ("VectorShiftLongLeft", shift_long_left),
        ("NativeLongProduct", long_product),
        ("VectorPairwiseAdd", pairwise_add),
        ("FloatVectorPairwiseAdd", |c, d, a| pairwise_f32(c, d, a, Op::Add)),
        ("FloatVectorPairwiseMax", |c, d, a| pairwise_f32(c, d, a, Op::Max)),
        ("FloatVectorPairwiseMin", |c, d, a| pairwise_f32(c, d, a, Op::Min)),
        ("NativeShiftImm", shift_immediate),
        ("NativeShiftRegister", shift_register),
        ("NativeRev16", |c, d, a| reverse(c, d, a, 2)),
        ("NativeRev32", |c, d, a| reverse(c, d, a, 4)),
        ("NativeRev64", |c, d, a| reverse(c, d, a, 8)),
        ("NativeF32ToFixedS", |c,d,a| fixed_vector(c,d,a,true,false)),
        ("NativeF32ToFixedU", |c,d,a| fixed_vector(c,d,a,false,false)),
        ("NativeFixedSToF32", |c,d,a| fixed_vector(c,d,a,true,true)),
        ("NativeFixedUToF32", |c,d,a| fixed_vector(c,d,a,false,true)),
        ("NativeF32Add", |c, d, a| vector(c, d, a, Op::Add)),
        ("NativeF32Sub", |c, d, a| vector(c, d, a, Op::Sub)),
        ("NativeF32Mul", |c, d, a| vector(c, d, a, Op::Mul)),
        ("NativeF32ToS32", |c, d, a| vector(c, d, a, Op::ToSigned)),
        ("NativeF32ToU32", |c, d, a| vector(c, d, a, Op::ToUnsigned)),
        ("NativeS32ToF32", |c, d, a| vector(c, d, a, Op::FromSigned)),
        ("NativeU32ToF32", |c, d, a| {
            vector(c, d, a, Op::FromUnsigned)
        }),
        ("VectorFloatToSigned", |c, d, a| vfp_float_to_int(c, d, a, true)),
        ("VectorFloatToUnsigned", |c, d, a| vfp_float_to_int(c, d, a, false)),
    ];
    for &(name, helper) in ops {
        if let Some(id) = vm.cpu.arch.sleigh.get_userop(name) {
            vm.cpu.set_helper(id, helper);
        }
    }
}
fn reverse(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], chunk: usize) {
    let count = usize::from(dst.size);
    let lane: u64 = cpu.read_dynamic(args[1]).zxt();
    let lane = lane as usize;
    if !matches!(lane, 1 | 2 | 4) || lane >= chunk || !matches!(count, 8 | 16) {
        cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32;
        return;
    }
    let bits: u128 = cpu.read_dynamic(args[0]).zxt();
    let source = bits.to_le_bytes();
    let mut bytes = [0u8; 16];
    for (s, d) in source[..count]
        .chunks_exact(chunk)
        .zip(bytes[..count].chunks_exact_mut(chunk))
    {
        for (a, b) in s.chunks_exact(lane).rev().zip(d.chunks_exact_mut(lane)) {
            b.copy_from_slice(a);
        }
    }
    if count == 8 {
        cpu.write_var(dst, u64::from_le_bytes(bytes[..8].try_into().unwrap()))
    } else {
        cpu.write_var(dst, u128::from_le_bytes(bytes))
    }
}

fn table_bytes(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], retain: bool) {
    let indices: u64 = cpu.read_dynamic(args[0]).zxt();
    let data: u64 = cpu.read_dynamic(args[1]).zxt();
    let bytes = data.to_le_bytes();
    let base = cpu.args[0] as u8;
    let mut result = [0; 8];
    for (lane, index) in indices.to_le_bytes().into_iter().enumerate() {
        result[lane] = if retain {
            if index >= base { bytes[lane] } else { 0 }
        } else {
            bytes.get(index.wrapping_sub(base) as usize).copied().unwrap_or(0)
        };
    }
    cpu.write_var(dst, u64::from_le_bytes(result));
}
fn long_product(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let a: u128 = cpu.read_dynamic(args[0]).zxt();
    let b: u128 = cpu.read_dynamic(args[1]).zxt();
    let bits = cpu.args[0] as u32 * 8;
    let unsigned = cpu.args[1] != 0;
    let mask = (1u128 << (2 * bits)) - 1;
    let mut result = 0;
    for i in 0..64/bits {
        let at = i * bits;
        let factor = if args[1].size() < 8 {b} else {b >> at};
        let product = signed_lane(a >> at,bits,unsigned) * signed_lane(factor,bits,unsigned);
        result |= ((product as u128) & mask) << (2*at);
    }
    cpu.write_var(dst,result);
}

fn pairwise_f32(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], op: Op) {
    // The decoder passes the number of lanes in a D register.
    if dst.size != 8 || cpu.args[0] != 2 {
        cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32;
        return;
    }
    let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
    let mut status = cpu.read_var::<u32>(fpscr);
    let mut reduce = |arg| {
        let bits: u64 = cpu.read_dynamic(arg).zxt();
        lane(op, bits as u32, (bits >> 32) as u32, &mut status)
    };
    let low = reduce(args[0]);
    let high = reduce(args[1]);
    cpu.write_var(dst, u64::from(low) | (u64::from(high) << 32));
    cpu.write_var(fpscr, status);
}
fn pairwise_add(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let bits = cpu.args[0] as u32 * 8;
    let mask = (1u128 << bits) - 1;
    let half = u32::from(dst.size) * 4;
    let mut result = 0;
    for (j,v) in args.into_iter().enumerate() {
        let packed: u128 = cpu.read_dynamic(v).zxt();
        for at in (0..half).step_by(bits as usize) {
            let pair = packed >> (2*at);
            let sum = (pair & mask) + ((pair >> bits) & mask);
            result |= (sum & mask) << (j as u32 * half + at);
        }
    }
    if dst.size == 8 {cpu.write_var(dst,result as u64)} else {cpu.write_var(dst,result)}
}

fn shift_long_left(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let source: u64 = cpu.read_dynamic(args[0]).zxt();
    let shift: u32 = cpu.read_dynamic(args[1]).zxt();
    let bits = cpu.args[0] as u32;
    if !matches!(bits, 8 | 16 | 32) || shift > bits {
        cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32;
        return;
    }
    let unsigned = cpu.args[1] != 0;
    let mask = (1u128 << (2 * bits)) - 1;
    let mut result = 0;
    for offset in (0..64).step_by(bits as usize) {
        let lane = signed_lane(u128::from(source >> offset), bits, unsigned);
        result |= (((lane << shift) as u128) & mask) << (2 * offset);
    }
    cpu.write_var(dst, result);
}

fn shift_immediate(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let input: u128 = cpu.read_dynamic(args[0]).zxt();
    let mode: u64 = cpu.read_dynamic(args[1]).zxt();
    let bits = ((mode >> 8) & 255) as u32;
    let count = (mode & 255) as u32;
    let mask = (1u128 << bits) - 1;
    // Right shifts encode counts from 1 through the full lane width.
    let bias = if mode & (1 << 18) != 0 { 1i128 << (count - 1) } else { 0 };
    let mut output = 0;
    for offset in (0..u32::from(dst.size) * 8).step_by(bits as usize) {
        let lane = (input >> offset) & mask;
        let value = if mode & (1 << 16) == 0 {
            lane << count
        } else {
            let wide = signed_lane(lane, bits, mode & (1 << 17) != 0);
            ((wide + bias) >> count) as u128
        };
        output |= (value & mask) << offset;
    }
    if dst.size == 8 {
        cpu.write_var(dst, output as u64)
    } else {
        cpu.write_var(dst, output)
    }
}

#[derive(Clone, Copy)]
enum Sat {
    Add,
    Sub,
    Mul,
    RoundMul,
    Narrow(bool, bool),
}
fn saturated(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], op: Sat) {
    let a: u128 = cpu.read_dynamic(args[0]).zxt();
    let b: u128 = cpu.read_dynamic(args[1]).zxt();
    let narrow = matches!(op, Sat::Narrow(..));
    let output_bits = if narrow {
        cpu.args[0] as u32
    } else {
        cpu.args[0] as u32 * 8
    };
    let input_bits = if narrow { 2 * output_bits } else { output_bits };
    let unsigned = cpu.args[1] == 1;
    let scalar_rhs = cpu.args[1] == 2;
    let extended = |v: u128, w: u32, signed: bool| -> i128 {
        let lane = v & ((1u128 << w) - 1);
        if signed {
            ((lane << (128 - w)) as i128) >> (128 - w)
        } else {
            lane as i128
        }
    };
    let unsigned_output = unsigned || matches!(op, Sat::Narrow(_, true));
    let min = if unsigned_output {
        0
    } else {
        -(1i128 << (output_bits - 1))
    };
    let max = if unsigned_output {
        (1i128 << output_bits) - 1
    } else {
        (1i128 << (output_bits - 1)) - 1
    };
    let mut result = 0u128;
    let mut clipped = false;
    for i in 0..u32::from(dst.size) * 8 / output_bits {
        let lhs = extended(
            a >> (i * input_bits),
            input_bits,
            !unsigned || matches!(op, Sat::Narrow(_, true)),
        );
        let bits = match op {
            Sat::Narrow(round, _) => {
                let shift = b as u32;
                (lhs + if round && shift != 0 {
                    1i128 << (shift - 1)
                } else {
                    0
                }) >> shift
            }
            _ => {
                let rhs = extended(if scalar_rhs { b } else { b >> (i * input_bits) }, input_bits, !unsigned);
                match op {
                    Sat::Add => lhs + rhs,
                    Sat::Sub => lhs - rhs,
                    _ => {
                        (lhs * rhs * 2
                            + if matches!(op, Sat::RoundMul) {
                                1i128 << (input_bits - 1)
                            } else {
                                0
                            })
                            >> input_bits
                    }
                }
            }
        };
        let v = bits.clamp(min, max);
        clipped |= bits != v;
        result |= ((v as u128) & ((1u128 << output_bits) - 1)) << (i * output_bits);
    }
    if clipped {
        let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
        let flags = cpu.read_var::<u32>(fpscr);
        cpu.write_var(fpscr, flags | 1 << 27);
    }
    if dst.size == 8 {
        cpu.write_var(dst, result as u64)
    } else {
        cpu.write_var(dst, result)
    }
}

fn pair_long(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let v: u128 = cpu.read_dynamic(args[0]).zxt();
    let acc: u128 = cpu.read_dynamic(args[1]).zxt();
    let width = cpu.args[0] as u32 * 8;
    if !matches!(width, 8 | 16 | 32) {
        cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32;
        return;
    }
    let mask = (1u128 << width) - 1;
    let wide = (1u128 << (width * 2)) - 1;
    let lane = |i: u32| {
        let n = (v >> i) & mask;
        if cpu.args[1] == 0 && n >> (width - 1) != 0 {
            n | !mask
        } else {
            n
        }
    };
    let mut out = 0;
    for i in (0..8 * u32::from(dst.size)).step_by(width as usize * 2) {
        let sum = (acc >> i)
            .wrapping_add(lane(i))
            .wrapping_add(lane(i + width));
        out |= (sum & wide) << i;
    }
    if dst.size == 8 {
        cpu.write_var(dst, out as u64)
    } else {
        cpu.write_var(dst, out)
    }
}
fn shuffle(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let a: u128 = cpu.read_dynamic(args[0]).zxt();
    let b: u128 = cpu.read_dynamic(args[1]).zxt();
    let w = cpu.args[0] as usize * 8;
    let lanes = usize::from(dst.size) * 8 / w;
    let mode = cpu.args[1] as usize;
    let half = mode & 1;
    let mask = (1u128 << w) - 1;
    let mut out = 0;
    for i in 0..lanes {
        let (src, j) = match mode >> 1 {
            0 => (i & 1, (i & !1) + half),
            1 => (i & 1, i / 2 + half * lanes / 2),
            _ => {
                let index = i * 2 + half;
                (index / lanes, index % lanes)
            }
        };
        let word = if src == 0 { a } else { b };
        out |= ((word >> (j * w)) & mask) << (i * w);
    }
    if dst.size == 8 {
        cpu.write_var(dst, out as u64)
    } else {
        cpu.write_var(dst, out)
    }
}

fn shift_register(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let width = cpu.args[0] as u32 * 8;
    if !matches!(width, 8 | 16 | 32 | 64) {
        cpu.exception.code = icicle_vm::cpu::ExceptionCode::InvalidInstruction as u32;
        return;
    }
    let data: u128 = cpu.read_dynamic(args[0]).zxt();
    let shifts: u128 = cpu.read_dynamic(args[1]).zxt();
    let mask = (1u128 << width) - 1;
    let mut result = 0;
    for offset in (0..u32::from(dst.size) * 8).step_by(width as usize) {
        let value = (data >> offset) & mask;
        let shift = (shifts >> offset) as i8;
        let shifted = if shift < 0 {
            let count = u32::from(shift.unsigned_abs()).min(width);
            (signed_lane(value, width, cpu.args[1] != 0) >> count) as u128
        } else if u32::from(shift as u8) < width {
            value << shift
        } else { 0 };
        result |= (shifted & mask) << offset;
    }
    if dst.size == 8 { cpu.write_var(dst, result as u64); } else { cpu.write_var(dst, result); }
}
fn signed_lane(value: u128, width: u32, unsigned: bool) -> i128 {
    let masked = value & ((1u128 << width) - 1);
    if unsigned {
        masked as i128
    } else {
        ((masked << (128 - width)) as i128) >> (128 - width)
    }
}

fn absolute_difference(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let a: u128 = cpu.read_dynamic(args[0]).zxt();
    let b: u128 = cpu.read_dynamic(args[1]).zxt();
    let width = cpu.args[0] as u32 * 8;
    let unsigned = cpu.args[1] != 0;
    let lanes = u32::from(args[0].size()) * 8 / width;
    let result_width = u32::from(dst.size) * 8 / lanes;
    let mut result = 0;
    for i in 0..lanes {
        let lhs = signed_lane(a >> (i * width), width, unsigned);
        let rhs = signed_lane(b >> (i * width), width, unsigned);
        result |= lhs.abs_diff(rhs) << (i * result_width);
    }
    if dst.size == 8 { cpu.write_var(dst, result as u64); } else { cpu.write_var(dst, result); }
}

fn halving(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], subtract: bool, round: bool) {
    let a: u128 = cpu.read_dynamic(args[0]).zxt();
    let b: u128 = cpu.read_dynamic(args[1]).zxt();
    let width = cpu.args[0] as u32 * 8;
    let unsigned = cpu.args[1] != 0;
    let mask = (1u128 << width) - 1;
    let mut result = 0;
    for offset in (0..u32::from(dst.size)*8).step_by(width as usize) {
        let lhs = signed_lane(a >> offset, width, unsigned);
        let rhs = signed_lane(b >> offset, width, unsigned);
        let wide = if subtract { lhs - rhs } else { lhs + rhs };
        let half = (wide + i128::from(round)) >> 1;
        result |= ((half as u128) & mask) << offset;
    }
    if dst.size == 8 { cpu.write_var(dst, result as u64); } else { cpu.write_var(dst, result); }
}

fn wide(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], subtract: bool) {
    let lhs: u128 = cpu.read_dynamic(args[0]).zxt();
    let rhs: u128 = cpu.read_dynamic(args[1]).zxt();
    let bits = cpu.args[0] as u32 * 8;
    let left_bits = if args[0].size() == 16 { 2 * bits } else { bits };
    let unsigned = cpu.args[1] != 0;
    let mask = (1u128 << (2 * bits)) - 1;
    let mut result = 0;
    for i in 0..64 / bits {
        let left = signed_lane(lhs >> (i * left_bits), left_bits, unsigned);
        let right = signed_lane(rhs >> (i * bits), bits, unsigned);
        let sum = if subtract { left - right } else { left + right };
        result |= ((sum as u128) & mask) << (i * bits * 2);
    }
    cpu.write_var(dst, result);
}

fn sat_shift(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], immediate: bool, round: bool) {
    let source: u128 = cpu.read_dynamic(args[0]).zxt();
    let shifts: u128 = cpu.read_dynamic(args[1]).zxt();
    let bits = cpu.args[0] as u32 * if immediate { 1 } else { 8 };
    let unsigned = cpu.args[1] != 0;
    let min = if unsigned { 0 } else { -(1i128 << (bits - 1)) };
    let max = (1i128 << (bits - u32::from(!unsigned))) - 1;
    let mask = (1u128 << bits) - 1;
    let mut output = 0u128;
    let mut clipped = false;
    for offset in (0..u32::from(dst.size) * 8).step_by(bits as usize) {
        let lane = signed_lane(source >> offset, bits, unsigned);
        let shift = (if immediate { shifts } else { shifts >> offset }) as i8 as i32;
        let value = if shift < 0 {
            let right = shift.unsigned_abs();
            if right > bits {
                if !round && lane < 0 { -1 } else { 0 }
            } else {
                (lane + if round { 1i128 << (right - 1) } else { 0 }) >> right
            }
        } else if shift as u32 >= bits && lane != 0 {
            clipped = true;
            if lane > 0 { max } else { min }
        } else if lane == 0 {
            0
        } else {
            let x = lane << shift;
            clipped |= x < min || x > max;
            x.clamp(min, max)
        };
        output |= ((value as u128) & mask) << offset;
    }
    if clipped {
        let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
        let flags = cpu.read_var::<u32>(fpscr);
        cpu.write_var(fpscr, flags | 1 << 27);
    }
    if dst.size == 8 {
        cpu.write_var(dst, output as u64)
    } else {
        cpu.write_var(dst, output)
    }
}

fn narrow_shift(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], round: bool) {
    let source: u128 = cpu.read_dynamic(args[0]).zxt();
    let shift: u32 = cpu.read_dynamic(args[1]).zxt();
    let width = cpu.args[0] as u32;
    let mask = (1u128 << width) - 1;
    let wide_mask = (1u128 << (2 * width)) - 1;
    let bias = if round { 1u128 << (shift - 1) } else { 0 };
    let mut result = 0;
    for i in 0..64 / width {
        let lane = (source >> (i * width * 2)) & wide_mask;
        result |= (((lane + bias) >> shift) & mask) << (i * width);
    }
    cpu.write_var(dst, result as u64);
}

fn add_high(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let x: u128 = cpu.read_dynamic(args[0]).zxt();
    let y: u128 = cpu.read_dynamic(args[1]).zxt();
    let width = cpu.args[0] as u32 * 8;
    let half = width / 2;
    let mask = (1u128 << width) - 1;
    let mut result = 0;
    for i in 0..128 / width {
        let a = (x >> (width * i)) & mask;
        let b = (y >> (width * i)) & mask;
        result |= (((a + b) & mask) >> half) << (i * half);
    }
    cpu.write_var(dst, result as u64);
}
fn shift_accumulate(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], round: bool) {
    let a: u128 = cpu.read_dynamic(args[0]).zxt();
    let b: u128 = cpu.read_dynamic(args[1]).zxt();
    let width = cpu.args[0] as u32;
    let shift = cpu.args[1] as u32;
    let unsigned = cpu.args[2] != 0;
    let mask = (1u128 << width) - 1;
    let mut result = 0;
    for offset in (0..u32::from(dst.size) * 8).step_by(width as usize) {
        let value = signed_lane(b >> offset, width, unsigned);
        let bias = if round { 1i128 << (shift - 1) } else { 0 };
        let lane = (value + bias) >> shift;
        let sum = (a >> offset).wrapping_add(lane as u128);
        result |= (sum & mask) << offset;
    }
    if dst.size == 8 {
        cpu.write_var(dst, result as u64)
    } else {
        cpu.write_var(dst, result)
    }
}

fn load_exclusive(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    use icicle_vm::cpu::{Exception, ExceptionCode, mem::{MemError, perm}};
    let address = cpu.read_dynamic(args[0]).zxt::<u64, 8>();
    let result = if address % u64::from(dst.size) != 0 { Err(MemError::Unaligned) } else {
        match dst.size {
            1 => cpu.mem.read_u8(address, perm::READ).map(|v| cpu.write_var(dst,v)),
            2 => cpu.mem.read_u16(address, perm::READ).map(|v| cpu.write_var(dst,v)),
            4 => cpu.mem.read_u32(address, perm::READ).map(|v| cpu.write_var(dst,v)),
            8 => cpu.mem.read_u64(address, perm::READ).map(|v| cpu.write_var(dst,v)),
            _ => unreachable!(),
        }
    };
    match result {
        Ok(()) => cpu.mem.reserve_exclusive(address, dst.size),
        Err(error) => cpu.exception=Exception::new(ExceptionCode::from_load_error(error),address),
    }
}
fn store_exclusive(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    use icicle_vm::cpu::{Exception, ExceptionCode, mem::{MemError, perm}};
    let address = cpu.read_dynamic(args[0]).zxt::<u64, 8>();
    let width = args[1].size();
    let valid=cpu.mem.take_exclusive(address,width);
    let result=if address % u64::from(width) != 0 {Err(MemError::Unaligned)} else if !valid {Ok(1_u32)} else {
        let bits:u64=cpu.read_dynamic(args[1]).zxt();
        match width {
            1=>cpu.mem.write_u8(address,bits as u8,perm::WRITE),
            2=>cpu.mem.write_u16(address,bits as u16,perm::WRITE),
            4=>cpu.mem.write_u32(address,bits as u32,perm::WRITE),
            8=>cpu.mem.write_u64(address,bits,perm::WRITE),
            _=>unreachable!(),
        }.map(|()|0)
    };
    match result {Ok(value)=>cpu.write_var(dst,value),Err(error)=>cpu.exception=Exception::new(ExceptionCode::from_store_error(error),address)}
}
