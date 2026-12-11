use crate::{machine::{Machine, reg, set}, macho::map, pack::Pack};
use anyhow::Result;
use icicle_vm::{VmExit, cpu::ValueSource};
use std::path::Path;

#[test]
fn register_shifts_use_signed_low_bytes_and_respect_each_lane_width() -> Result<()> {
    for jit in [true, false] {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", jit)?;
        m.vm.jit_warmup = 0;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        m.put(0x1000, &[0x62, 0xff, 0xe4, 0x44, 0xfe, 0xe7])?;
        m.put(0x1010, &[0x01, 0x04, 0x12, 0xf2, 0xfe, 0xff, 0xff, 0xea])?;
        let var = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
        let (q10, q9, d0, d1, d2) = (var("q10"), var("q9"), var("d0"), var("d1"), var("d2"));
        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
        m.vm.cpu.write_var(q10, 0x00112233_00445566_80000000_00000001u128);
        m.vm.cpu.write_var(q9, 0x00000020_00000080_000010ff_10000001u128);
        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(m.vm.cpu.read_var::<u128>(q10), 0x40000000_00000002);
        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1010);
        m.vm.cpu.write_var(d1, 0xffff_8000_7fff_0002u64);
        m.vm.cpu.write_var(d2, 0x00f0_00ff_00fd_0002u64);
        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(m.vm.cpu.read_var::<u64>(d0), 0xffff_c000_0fff_0008);
    }
    Ok(())
}

#[test]
fn fixed_point_conversion_scales_all_audio_lanes_and_sets_fpscr() -> Result<()> {
    for jit in [true, false] {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", jit)?;
        m.vm.jit_warmup = 0;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        m.put(0x1000, &[0xe1, 0xef, 0x74, 0x4f, 0xfe, 0xe7])?;
        m.put(0x1010, &[0x12, 0x1e, 0xa0, 0xf3, 0xfe, 0xff, 0xff, 0xea])?;
        let var = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
        let (q10, fpscr, src, dst) = (var("q10"), var("fpscr"), var("d2"), var("d1"));
        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
        let lanes = [0.5f32, -0.25, f32::NAN, 2.0].map(f32::to_le_bytes).concat();
        m.vm.cpu.write_var(q10, u128::from_le_bytes(lanes.try_into().unwrap()));
        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(m.vm.cpu.read_var::<u128>(q10), 0x7fffffff_00000000_e0000000_40000000);
        assert_ne!(m.vm.cpu.read_var::<u32>(fpscr) & 1, 0);
        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1010);
        m.vm.cpu.write_var(src, 0x80000000_40000000u64);
        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(m.vm.cpu.read_var::<u64>(dst), u64::from(0.25f32.to_bits()) | u64::from(0.5f32.to_bits()) << 32);
    }
    Ok(())
}

#[test]
fn thumb_signed_filter_coefficients_and_compass_accumulator() -> Result<()> {
    for jit in [true,false] {
        let mut m=Machine::empty(Pack::empty(),&Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),"/probe",jit)?;
        m.vm.jit_warmup=0;
        map(&mut m.vm.cpu,0x1000,4096,7)?;
        // vmlal.s16 q11,d12,d20; smlawt lr,r2,r0,lr; b .
        m.put(0x1000,&[0xdc,0xef,0x24,0x68,0x32,0xfb,0x10,0xee,0xfe,0xe7])?;
        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu,0x1001);
        let var=|name|m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
        let (src,coeff,acc,q)=(var("d12"),var("d20"),var("q11"),var("Q"));
        m.vm.cpu.write_var(src,0x0004_0003_0002_0001u64);
        m.vm.cpu.write_var(coeff,0xfffc_0003_fffe_ffffu64);
        m.vm.cpu.write_var(acc,0x00000010_00000010_00000010_00000010u128);
        set(&mut m.vm.cpu,0,0x00010000);
        set(&mut m.vm.cpu,2,0x10000);
        set(&mut m.vm.cpu,14,0x7fffffff);
        assert_eq!(m.vm.step(4),VmExit::InstructionLimit);
        assert_eq!(m.vm.cpu.read_var::<u128>(acc),0x00000000_00000019_0000000c_0000000fu128);
        assert_eq!(reg(&m.vm.cpu,14),0x80000000);
        assert_ne!(m.vm.cpu.read_var::<u8>(q),0);
    }
    Ok(())
}

#[test]
fn thumb_vmov_i8_sets_every_byte_of_the_d_register() -> Result<()> {
    for jit in [false, true] {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", jit)?;
        m.vm.jit_warmup = 0;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        // vmov.i8 d4, #0x10 ; b .
        m.put(0x1000, &[0x81, 0xef, 0x10, 0x4e, 0xfe, 0xe7])?;
        (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
        let d4 = m.vm.cpu.arch.sleigh.get_varnode("d4").unwrap();
        assert_eq!(m.vm.step(4), VmExit::InstructionLimit);
        assert_eq!(m.vm.cpu.read_var::<u64>(d4), 0x1010_1010_1010_1010);
    }
    Ok(())
}

#[test]
fn thumb_float_immediate_two_is_nonzero_in_an_it_block() -> Result<()> {
    for jit in [false, true] {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", jit)?;
        m.vm.jit_warmup = 0;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        // cmp r0, #0; it ne; vmovne.f32 d1, #2.0; b .
        m.put(0x1000, &[0x00,0x28,0x18,0xbf,0x80,0xef,0x10,0x1f,0xfe,0xe7])?;
        let d1 = m.vm.cpu.arch.sleigh.get_varnode("d1").unwrap();
        for condition in [0, 1] {
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x1001);
            set(&mut m.vm.cpu, 0, condition);
            let original = 0x3f80_0000_3f80_0000u64;
            m.vm.cpu.write_var(d1, original);
            assert_eq!(m.vm.step(5), VmExit::InstructionLimit);
            assert_eq!(m.vm.cpu.read_var::<u64>(d1), if condition == 0 { original } else { 0x4000_0000_4000_0000 });
        }
    }
    Ok(())
}

#[test]
fn zero_payload_expands_according_to_neon_immediate_mode() -> Result<()> {
    for jit in [false, true] {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", jit)?;
        m.vm.jit_warmup = 0;
        map(&mut m.vm.cpu, 0x1000, 4096, 7)?;
        // vmov.f32 q1,#2; vmov.i32 d0,#0xff (cmode 12); vmov.i32 d1,#0xffff (cmode 13); b .
        m.put(0x1000, &[0x50,0x2f,0x80,0xf2,0x10,0x0c,0x80,0xf2,0x10,0x1d,0x80,0xf2,0xfe,0xff,0xff,0xea])?;
        m.put(0x1010, &[0x80,0xef,0x50,0x2f,0x80,0xef,0x10,0x0c,0x80,0xef,0x10,0x1d,0xfe,0xe7])?;
        for entry in [0x1000, 0x1011] {
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, entry);
            assert_eq!(m.vm.step(5), VmExit::InstructionLimit);
            let var = |name| m.vm.cpu.arch.sleigh.get_varnode(name).unwrap();
            assert_eq!(m.vm.cpu.read_var::<u128>(var("q1")), 0x40000000_40000000_40000000_40000000);
            assert_eq!(m.vm.cpu.read_var::<u64>(var("d0")), 0x000000ff_000000ff);
            assert_eq!(m.vm.cpu.read_var::<u64>(var("d1")), 0x0000ffff_0000ffff);
        }
    }
    Ok(())
}
