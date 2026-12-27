//! Apple A6 (armv7s) additions: VFPv4 fused multiply-accumulate, fixed-point
//! and half-precision conversions.
//!
//! The ops exist only in `resources/armv7s`, so the ARMv7 models keep their
//! instruction definitions, translation archive and caches unchanged.
use icicle_vm::{Vm, cpu::{Cpu, ValueSource}};
use pcode::{Value, VarNode};

const NEGATE_PRODUCT: u32 = 1;
const NEGATE_ADDEND: u32 = 2;

fn flush32(bits: u32, status: &mut u32) -> f32 {
    if (1..0x0080_0000).contains(&(bits & 0x7fff_ffff)) {
        *status |= 128;
        return f32::from_bits(bits & 0x8000_0000);
    }
    f32::from_bits(bits)
}

/// Advanced SIMD always flushes denormals and returns the default NaN.
fn fused_lane(n: u32, m: u32, a: u32, flags: u32, status: &mut u32) -> u32 {
    let (n, m, a) = (flush32(n, status), flush32(m, status), flush32(a, status));
    let n = if flags & NEGATE_PRODUCT != 0 { -n } else { n };
    let a = if flags & NEGATE_ADDEND != 0 { -a } else { a };
    let value = n.mul_add(m, a);
    if value.is_nan() {
        if !n.is_nan() && !m.is_nan() && !a.is_nan() { *status |= 1; }
        return 0x7fc0_0000;
    }
    if value.is_infinite() && n.is_finite() && m.is_finite() && a.is_finite() { *status |= 4 | 16; }
    if value.is_subnormal() {
        *status |= 8;
        return value.to_bits() & 0x8000_0000;
    }
    value.to_bits()
}

fn fused_vector(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let n: u128 = cpu.read_dynamic(args[0]).zxt();
    let m: u128 = cpu.read_dynamic(args[1]).zxt();
    let (a, flags) = (cpu.args[0], cpu.args[1] as u32);
    let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
    let mut status = cpu.read_var::<u32>(fpscr);
    let mut out = 0u128;
    for lane in 0..u32::from(dst.size) / 4 {
        let at = lane * 32;
        out |= u128::from(fused_lane((n >> at) as u32, (m >> at) as u32, (a >> at) as u32, flags, &mut status)) << at;
    }
    if dst.size == 8 { cpu.write_var(dst, out as u64); } else { cpu.write_var(dst, out); }
    cpu.write_var(fpscr, status);
}

fn fused_scalar(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let n: u64 = cpu.read_dynamic(args[0]).zxt();
    let m: u64 = cpu.read_dynamic(args[1]).zxt();
    let (a, flags) = (cpu.args[0] as u64, cpu.args[1] as u32);
    let (product, addend) = (flags & NEGATE_PRODUCT != 0, flags & NEGATE_ADDEND != 0);
    if dst.size == 8 {
        let (n, m, a) = (f64::from_bits(n), f64::from_bits(m), f64::from_bits(a));
        let value = (if product { -n } else { n }).mul_add(m, if addend { -a } else { a });
        cpu.write_var(dst, value.to_bits());
    } else {
        let (n, m, a) = (f32::from_bits(n as u32), f32::from_bits(m as u32), f32::from_bits(a as u32));
        let value = (if product { -n } else { n }).mul_add(m, if addend { -a } else { a });
        cpu.write_var(dst, value.to_bits());
    }
}

/// VCVT (floating-point to fixed-point): truncates, saturates to 16 or 32 bits
/// and extends the result to the whole destination register.
fn float_to_fixed(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], signed: bool) {
    let raw: u64 = cpu.read_dynamic(args[0]).zxt();
    let bits: u32 = cpu.read_dynamic(args[1]).zxt();
    let fraction = cpu.args[0] as u8;
    let x = if dst.size == 8 { f64::from_bits(raw) } else { f64::from(f32::from_bits(raw as u32)) };
    let scaled = x * 2f64.powi(i32::from(fraction));
    let (lo, hi) = if signed { (-(2f64.powi(bits as i32 - 1)), 2f64.powi(bits as i32 - 1) - 1.) } else { (0., 2f64.powi(bits as i32) - 1.) };
    let whole = scaled.trunc();
    let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
    let mut status = cpu.read_var::<u32>(fpscr);
    if x.is_nan() || whole < lo || whole > hi { status |= 1; } else if whole != scaled { status |= 16; }
    // NaN converts to zero; the cast itself saturates nothing after the clamp.
    let value = if x.is_nan() { 0 } else { whole.clamp(lo, hi) as i64 };
    if dst.size == 8 { cpu.write_var(dst, value as u64); } else { cpu.write_var(dst, value as u32); }
    cpu.write_var(fpscr, status);
}

/// VCVT (fixed-point to floating-point): reads the low 16 or 32 bits.
fn fixed_to_float(cpu: &mut Cpu, dst: VarNode, args: [Value; 2], signed: bool) {
    let raw: u64 = cpu.read_dynamic(args[0]).zxt();
    let bits: u32 = cpu.read_dynamic(args[1]).zxt();
    let fraction = cpu.args[0] as u8;
    let value = match (bits, signed) {
        (16, true) => f64::from(raw as i16),
        (16, false) => f64::from(raw as u16),
        (_, true) => f64::from(raw as i32),
        (_, false) => f64::from(raw as u32),
    } / 2f64.powi(i32::from(fraction));
    if dst.size == 8 { cpu.write_var(dst, value.to_bits()); return; }
    let single = value as f32;
    if f64::from(single) != value {
        let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
        let status = cpu.read_var::<u32>(fpscr) | 16;
        cpu.write_var(fpscr, status);
    }
    cpu.write_var(dst, single.to_bits());
}

fn half_to_single(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1f32 } else { 1. };
    let (exponent, fraction) = (i32::from(bits >> 10 & 31), f32::from(bits & 1023));
    match exponent {
        0 => sign * fraction * 2f32.powi(-24),
        31 if fraction == 0. => sign * f32::INFINITY,
        31 => f32::from_bits(0x7fc0_0000),
        _ => sign * (1024. + fraction) * 2f32.powi(exponent - 25),
    }
}

/// Rounds to nearest even; Advanced SIMD ignores the FPSCR rounding mode.
fn single_to_half(value: f32) -> u16 {
    if value.is_nan() { return 0x7e00; }
    let sign = (value.to_bits() >> 16) as u16 & 0x8000;
    let magnitude = f64::from(value.abs());
    if magnitude >= 65520. { return sign | 0x7c00; }
    // The unit in the last place is fixed below the smallest normal half.
    let exponent = ((value.to_bits() >> 23 & 255) as i32 - 127).max(-14);
    let units = (magnitude * 2f64.powi(10 - exponent)).round_ties_even() as u16;
    // A carry out of the fraction moves into the exponent on its own.
    sign | (((exponent + 14) as u16) << 10) + units
}

fn vector_half_to_single(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let source: u64 = cpu.read_dynamic(args[0]).zxt();
    let out = (0..4).fold(0u128, |q, i| q | u128::from(half_to_single((source >> (16 * i)) as u16).to_bits()) << (32 * i));
    cpu.write_var(dst, out);
}

fn vector_single_to_half(cpu: &mut Cpu, dst: VarNode, args: [Value; 2]) {
    let source: u128 = cpu.read_dynamic(args[0]).zxt();
    let out = (0..4).fold(0u64, |d, i| d | u64::from(single_to_half(f32::from_bits((source >> (32 * i)) as u32))) << (16 * i));
    cpu.write_var(dst, out);
}

/// A no-op for the ARMv7 definitions, so those models keep their behaviour.
pub fn install(vm: &mut Vm) {
    if vm.cpu.arch.sleigh.get_userop("NativeFusedVector").is_none() { return; }
    for (name, helper) in [
        ("NativeFusedVector", fused_vector as icicle_vm::cpu::exec::helpers::PcodeOpHelper),
        ("NativeFusedScalar", fused_scalar),
        ("VectorFloatToSignedFixed", |c, d, a| float_to_fixed(c, d, a, true)),
        ("VectorFloatToUnsignedFixed", |c, d, a| float_to_fixed(c, d, a, false)),
        ("VectorSignedFixedToFloat", |c, d, a| fixed_to_float(c, d, a, true)),
        ("VectorUnsignedFixedToFloat", |c, d, a| fixed_to_float(c, d, a, false)),
        ("VectorFloatHalfToSingle", vector_half_to_single),
        ("VectorFloatSingleToHalf", vector_single_to_half),
    ] {
        if let Some(id) = vm.cpu.arch.sleigh.get_userop(name) { vm.cpu.set_helper(id, helper); }
    }
}

#[cfg(test)]
mod tests {
    use crate::{machine::{Machine, reg, set}, macho::map, pack::{Device, Pack}};
    use anyhow::Result;
    use icicle_vm::{VmExit, cpu::ValueSource};
    use std::path::Path;

    fn machine(jit: bool, thumb: &[u16], arm: &[u32]) -> Result<Machine> {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(Pack::empty(), &Device::IPhone5_1.instruction_set(&resources), "/probe", jit)?;
        m.vm.jit_warmup = 0;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        m.put(0x1000, &thumb.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<_>>())?;
        m.put(0x1100, &arm.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>())?;
        Ok(m)
    }

    #[test]
    fn division_returns_the_architectural_result_without_trapping() -> Result<()> {
        // sdiv r0,r1,r2; udiv r3,r1,r2; b .  /  the same in ARM state
        let thumb = [0xfb91, 0xf0f2, 0xfbb1, 0xf3f2, 0xe7fe];
        let arm = [0xe710f211, 0xe733f211, 0xeafffffe];
        for jit in [true, false] {
            let mut m = machine(jit, &thumb, &arm)?;
            for entry in [0x1001u64, 0x1100] {
                for (n, d, signed, unsigned) in [
                    (100u32, 7u32, 14u32, 14u32), (-100i32 as u32, 7, -14i32 as u32, 613566742),
                    (5, 0, 0, 0), (0x8000_0000, u32::MAX, 0x8000_0000, 0), (0x8000_0000, 1, 0x8000_0000, 0x8000_0000),
                    (0, 0, 0, 0), (7, u32::MAX, -7i32 as u32, 0),
                ] {
                    (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, entry);
                    set(&mut m.vm.cpu, 1, n);
                    set(&mut m.vm.cpu, 2, d);
                    assert_eq!(m.vm.step(4), VmExit::InstructionLimit, "jit={jit} {n:#x}/{d:#x}");
                    assert_eq!((reg(&m.vm.cpu, 0), reg(&m.vm.cpu, 3)), (signed, unsigned), "jit={jit} entry={entry:#x} {n:#x}/{d:#x}");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn fused_scalars_round_once_and_obey_the_it_block() -> Result<()> {
        // cmp r0,#0; it eq; vfmaeq.f32 s0,s2,s4; vfms.f64 d3,d4,d5; b .
        let thumb = [0x2800, 0xbf08, 0xeea1, 0x0a02, 0xeea4, 0x3b45, 0xe7fe];
        for jit in [true, false] {
            let mut m = machine(jit, &thumb, &[])?;
            let var = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
            let (s0, s2, s4, d3, d4, d5) = (var("s0"), var("s2"), var("s4"), var("d3"), var("d4"), var("d5"));
            for (r0, taken) in [(0, true), (1, false)] {
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
                set(&mut m.vm.cpu, 0, r0);
                // x*x - (1 + 2e) is e*e fused, and zero once the product is rounded.
                let (a, x) = (-1.0f32 - 2.0 * f32::EPSILON, 1.0 + f32::EPSILON);
                m.vm.cpu.write_var(s0, a.to_bits());
                m.vm.cpu.write_var(s2, x.to_bits());
                m.vm.cpu.write_var(s4, x.to_bits());
                m.vm.cpu.write_var(d3, 10f64.to_bits());
                m.vm.cpu.write_var(d4, 3f64.to_bits());
                m.vm.cpu.write_var(d5, 2f64.to_bits());
                assert_eq!(m.vm.step(8), VmExit::InstructionLimit);
                let fused = x.mul_add(x, a);
                assert_ne!(fused, x * x + a, "the case separates fused from chained rounding");
                assert_eq!(m.vm.cpu.read_var::<u32>(s0), if taken { fused } else { a }.to_bits(), "jit={jit} r0={r0}");
                assert_eq!(f64::from_bits(m.vm.cpu.read_var::<u64>(d3)), 4.0);
            }
        }
        Ok(())
    }

    #[test]
    fn negated_scalar_forms_and_neon_lanes() -> Result<()> {
        // vfnma.f32 s0,s2,s4; vfnms.f32 s1,s2,s4; vfma.f32 q8,q9,q10; vfms.f32 d2,d3,d4; b .
        let thumb = [0xee91, 0x0a42, 0xeed1, 0x0a02, 0xef42, 0x0cf4, 0xef23, 0x2c14, 0xe7fe];
        for jit in [true, false] {
            let mut m = machine(jit, &thumb, &[])?;
            let var = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
            let names = [var("d0"), var("d1"), var("d2"), var("d3"), var("d4")];
            let (q8, q9, q10) = (var("q8"), var("q9"), var("q10"));
            let pair = |a: f32, b: f32| u64::from(a.to_bits()) | u64::from(b.to_bits()) << 32;
            let quad = |v: [f32; 4]| v.iter().enumerate().fold(0u128, |q, (i, f)| q | u128::from(f.to_bits()) << (32 * i));
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            m.vm.cpu.write_var(names[0], pair(1.0, 1.0));
            m.vm.cpu.write_var(names[1], pair(2.0, 0.0));
            m.vm.cpu.write_var(names[2], pair(3.0, 20.0));
            m.vm.cpu.write_var(names[3], pair(2.0, 4.0));
            m.vm.cpu.write_var(names[4], pair(5.0, 6.0));
            m.vm.cpu.write_var(q8, quad([1.0, 2.0, 3.0, 4.0]));
            m.vm.cpu.write_var(q9, quad([10.0, 20.0, 30.0, 40.0]));
            m.vm.cpu.write_var(q10, quad([2.0, 3.0, 4.0, 5.0]));
            assert_eq!(m.vm.step(8), VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u64>(names[0]), pair(-7.0, 5.0), "jit={jit}: -(n*m)-d and (n*m)-d");
            assert_eq!(m.vm.cpu.read_var::<u128>(q8), quad([21.0, 62.0, 123.0, 204.0]));
            assert_eq!(m.vm.cpu.read_var::<u64>(names[2]), pair(-7.0, -4.0));
        }
        Ok(())
    }

    #[test]
    fn fixed_point_conversions_saturate_and_extend() -> Result<()> {
        // vcvt.s32.f64 d4,d4,#8; vcvt.u16.f32 s0,s0,#4; vcvt.f32.s16 s1,s1,#4; vcvt.f64.u32 d1,d1,#1; b .
        let arm = [0xeebe4bcc, 0xeebf0a46, 0xeefa0a46, 0xeebb1bef, 0xeafffffe];
        for jit in [true, false] {
            let mut m = machine(jit, &[], &arm)?;
            let var = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
            let (d4, s0, s1, d1) = (var("d4"), var("s0"), var("s1"), var("d1"));
            for (x, fixed) in [(1.5f64, 384i64), (-1.5, -384), (1e12, i64::from(i32::MAX)), (-1e12, i64::from(i32::MIN)), (f64::NAN, 0)] {
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1100);
                m.vm.cpu.write_var(d4, x.to_bits());
                m.vm.cpu.write_var(s0, 5000f32.to_bits());
                m.vm.cpu.write_var(s1, 0xabcd_ffe8u32);
                m.vm.cpu.write_var(d1, 0xffff_ffff_8000_0001u64);
                assert_eq!(m.vm.step(8), VmExit::InstructionLimit);
                assert_eq!(m.vm.cpu.read_var::<u64>(d4) as i64, fixed, "jit={jit} {x}");
                assert_eq!(m.vm.cpu.read_var::<u32>(s0), 65535);
                assert_eq!(f32::from_bits(m.vm.cpu.read_var::<u32>(s1)), -1.5);
                assert_eq!(f64::from_bits(m.vm.cpu.read_var::<u64>(d1)), 1073741824.5);
            }
        }
        Ok(())
    }

    #[test]
    fn half_precision_lanes_round_trip_and_round_to_even() -> Result<()> {
        for bits in 0..=u16::MAX {
            let single = super::half_to_single(bits);
            if single.is_nan() { assert_eq!(super::single_to_half(single), 0x7e00); }
            else { assert_eq!(super::single_to_half(single), bits, "{bits:#x}"); }
        }
        let e = 2f32.powi(-11);
        for (value, bits) in [(1. + e, 0x3c00), (1. + 3. * e, 0x3c02), (65519., 0x7bff), (65520., 0x7c00), (2f32.powi(-25), 0), (3. * 2f32.powi(-25), 2)] {
            assert_eq!(super::single_to_half(value), bits, "{value}");
        }
        // vcvt.f32.f16 q8,d4; vcvt.f16.f32 d5,q8; b .
        let thumb = [0xfff6, 0x0704, 0xffb6, 0x5620, 0xe7fe];
        for jit in [true, false] {
            let mut m = machine(jit, &thumb, &[])?;
            let var = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
            let (d4, d5, q8) = (var("d4"), var("d5"), var("q8"));
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            m.vm.cpu.write_var(d4, 0x7bff_0001_c000_3c00u64);
            assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u128>(q8), 0x477fe000_33800000_c0000000_3f800000u128, "jit={jit}");
            assert_eq!(m.vm.cpu.read_var::<u64>(d5), 0x7bff_0001_c000_3c00u64);
        }
        Ok(())
    }
}
