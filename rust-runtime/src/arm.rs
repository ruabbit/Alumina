use crate::machine::{Machine, reg, set};
use anyhow::Result;
use icicle_vm::cpu::ValueSource;
impl Machine {
    pub fn assist_instruction(&mut self) -> Result<bool> {
        let pc = self.vm.cpu.read_pc() as u32;
        let thumb = self.vm.cpu.isa_mode() != 0;
        let bytes = self.read(pc, 4)?;
        let raw = u32::from_le_bytes(bytes.try_into().unwrap());
        let word = if thumb { raw.rotate_left(16) } else { raw };
        // Aligned A32 VLD4.32 to all lanes uses the special size=11 encoding.
        if !thumb && word & 0xffb0_0fd0 == 0xf4a0_0fd0 {
            let rn = ((word >> 16) & 15) as usize;
            let rm = (word & 15) as usize;
            let first = ((word >> 12) & 15) | ((word >> 18) & 16);
            let stride = 1 + ((word >> 5) & 1);
            let base = reg(&self.vm.cpu, rn);
            if rn == 15 || first + 3 * stride >= 32 || base & 15 != 0 { return Ok(false); }
            let increment = match rm { 15 => 0, 13 => 16, _ => reg(&self.vm.cpu, rm) };
            let data = self.read(base, 16)?;
            for (i, bytes) in data.chunks_exact(4).enumerate() {
                let name = format!("d{}", first + i as u32 * stride);
                let register = self.vm.cpu.arch.sleigh.get_varnode(&name).unwrap();
                let lane = u64::from(u32::from_le_bytes(bytes.try_into()?));
                self.vm.cpu.write_var(register, lane | lane << 32);
            }
            if rm != 15 { set(&mut self.vm.cpu, rn, base.wrapping_add(increment)); }
            self.vm.cpu.exception = Default::default();
            self.vm.cpu.write_pc(u64::from(pc.wrapping_add(4)));
            return Ok(true);
        }
        // FSTMX/FLDMX reserve one extra word after the double-register list.
        if word & 0x0e000f01 == 0x0c000b01 && (thumb || word >> 28 == 14) {
            let up = word & (1 << 23) != 0;
            let before = word & (1 << 24) != 0;
            let wb = word & (1 << 21) != 0;
            let rn = (word >> 16 & 15) as usize;
            let first = (word >> 12 & 15) + (word >> 18 & 16);
            let n = (word & 255) / 2;
            if rn != 15
                && n != 0
                && n <= 16
                && first + n <= 32
                && ((!before && up) || (before && !up && wb))
            {
                let size = (word & 255) * 4;
                let base = reg(&self.vm.cpu, rn);
                let addr = if up { base } else { base.wrapping_sub(size) };
                let regs: Vec<_> = (first..first + n)
                    .map(|i| {
                        self.vm
                            .cpu
                            .arch
                            .sleigh
                            .get_varnode(&format!("d{i}"))
                            .unwrap()
                    })
                    .collect();
                if word & (1 << 20) != 0 {
                    let data = self.read(addr, n as usize * 8)?;
                    for (r, bytes) in regs.into_iter().zip(data.chunks_exact(8)) {
                        self.vm
                            .cpu
                            .write_var(r, u64::from_le_bytes(bytes.try_into()?));
                    }
                } else {
                    let mut data = vec![];
                    for r in regs {
                        data.extend(self.vm.cpu.read_var::<u64>(r).to_le_bytes())
                    }
                    self.put(addr, &data)?;
                }
                if wb {
                    set(
                        &mut self.vm.cpu,
                        rn,
                        if up { base.wrapping_add(size) } else { addr },
                    )
                }
                self.vm.cpu.exception = Default::default();
                self.vm.cpu.write_pc(u64::from(pc.wrapping_add(4)));
                return Ok(true);
            }
        }
        let cpu = &mut self.vm.cpu;
        // UQSUB8 subtracts four independent unsigned bytes and leaves APSR unchanged.
        if !thumb && raw & 0x0ff0_0ff0 == 0x0660_0ff0 && raw >> 28 != 15 {
            let rd = (raw >> 12 & 15) as usize;
            let rn = (raw >> 16 & 15) as usize;
            let rm = (raw & 15) as usize;
            if [rd, rn, rm].contains(&15) { return Ok(false); }
            let cond = raw >> 28;
            let flag = |name| cpu.read_var::<u8>(cpu.arch.sleigh.get_varnode(name).unwrap()) != 0;
            let positive = match cond >> 1 {
                0 => flag("ZR"), 1 => flag("CY"), 2 => flag("NG"), 3 => flag("OV"),
                4 => flag("CY") && !flag("ZR"), 5 => flag("NG") == flag("OV"),
                6 => !flag("ZR") && flag("NG") == flag("OV"), _ => true,
            };
            if positive == (cond & 1 == 0) {
                let a = reg(cpu, rn).to_le_bytes();
                let b = reg(cpu, rm).to_le_bytes();
                let lanes = std::array::from_fn(|i| a[i].saturating_sub(b[i]));
                set(cpu, rd, u32::from_le_bytes(lanes));
            }
            cpu.exception = Default::default();
            cpu.write_pc(u64::from(pc.wrapping_add(4)));
            return Ok(true);
        }
        if !thumb && raw >> 25 == 0x7d {
            let disp = ((raw << 8) as i32 >> 6) as u32 | (raw >> 23 & 2);
            set(cpu, 14, pc + 4);
            cpu.set_isa_mode(1);
            cpu.write_pc(pc.wrapping_add(8).wrapping_add(disp) as u64);
        } else {
            let word = if thumb { raw.rotate_left(16) } else { raw };
            if word & 0x0fff0fff == 0x0e1d0f70 && (thumb || word >> 28 == 14) {
                set(cpu, (word >> 12 & 15) as usize, self.tls);
                cpu.write_pc((pc + 4) as u64)
            } else if word & 0x0fbf0e50 == 0x0eb80a40 && (thumb || word >> 28 == 14) {
                let source = ((word & 15) * 2) + (word >> 5 & 1);
                let src = cpu.arch.sleigh.get_varnode(&format!("s{source}")).unwrap();
                let bits = cpu.read_var::<u32>(src);
                let value = if word & 128 != 0 {
                    (bits as i32) as f64
                } else {
                    bits as f64
                };
                let vd = word >> 12 & 15;
                let high = word >> 22 & 1;
                if word & 0x100 != 0 {
                    let dst = cpu
                        .arch
                        .sleigh
                        .get_varnode(&format!("d{}", vd + high * 16))
                        .unwrap();
                    cpu.write_var(dst, value.to_bits());
                } else {
                    let dst = cpu
                        .arch
                        .sleigh
                        .get_varnode(&format!("s{}", vd * 2 + high))
                        .unwrap();
                    let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
                    let status = cpu.read_var::<u32>(fpscr);
                    let mut result = value as f32;
                    if f64::from(result) != value {
                        let mode = status >> 22 & 3;
                        if (mode == 1 || mode == 3 && value < 0.) && f64::from(result) < value {
                            result = result.next_up();
                        } else if (mode == 2 || mode == 3 && value > 0.)
                            && f64::from(result) > value
                        {
                            result = result.next_down();
                        }
                        cpu.write_var(fpscr, status | (1 << 4));
                    }
                    cpu.write_var(dst, result.to_bits());
                }
                cpu.write_pc((pc + 4) as u64);
            } else if word & 0x0fbe0f50 == 0x0ebc0b40 && (thumb || word >> 28 == 14) {
                let src = cpu
                    .arch
                    .sleigh
                    .get_varnode(&format!("d{}", (word & 15) + (word >> 5 & 1) * 16))
                    .unwrap();
                let dst = cpu
                    .arch
                    .sleigh
                    .get_varnode(&format!("s{}", (word >> 12 & 15) * 2 + (word >> 22 & 1)))
                    .unwrap();
                let fpscr = cpu.arch.sleigh.get_varnode("fpscr").unwrap();
                let mut fps = cpu.read_var::<u32>(fpscr);
                let x = f64::from_bits(cpu.read_var(src));
                let n = if word & 128 != 0 {
                    x.trunc()
                } else {
                    match fps >> 22 & 3 {
                        0 => x.round_ties_even(),
                        1 => x.ceil(),
                        2 => x.floor(),
                        _ => x.trunc(),
                    }
                };
                let signed = word & 0x10000 != 0;
                let (lo, hi) = if signed {
                    (i32::MIN as f64, i32::MAX as f64)
                } else {
                    (0., u32::MAX as f64)
                };
                if !x.is_finite() || n < lo || n > hi {
                    fps |= 1
                } else if x != n {
                    fps |= 16
                }
                cpu.write_var(fpscr, fps);
                cpu.write_var(dst, if signed { n as i32 as u32 } else { n as u32 });
                cpu.write_pc((pc + 4) as u64);
            } else {
                return Ok(false);
            }
        }
        cpu.exception = Default::default();
        Ok(true)
    }
}
use std::{cell::Cell, rc::Rc};
pub struct Reservation {
    addr: u32,
    width: usize,
    hook: u32,
    valid: Rc<Cell<bool>>,
}
impl Machine {
    pub fn clear_reservation(&mut self) {
        self.vm.cpu.mem.clear_exclusive();
        if let Some(old) = self.held.take() {
            self.vm.cpu.mem.remove_write_hook(old.hook);
        }
    }
    pub fn exclusive(&mut self) -> Result<bool> {
        let pc = self.vm.cpu.read_pc() as u32;
        let thumb = self.vm.cpu.isa_mode() != 0;
        let w = u32::from_le_bytes(self.read(pc, 4)?.try_into().unwrap());
        let h = w & 65535;
        let l = w >> 16;
        if (!thumb && w == 0xf57ff01f) || (thumb && h == 0xf3bf && l == 0x8f2f) {
            self.clear_reservation();
        } else {
            let (load, width, rn, delta, rt, rt2, rd) = if thumb {
                let rn = h & 15;
                let rt = l >> 12;
                let d = (l >> 8) & 15;
                let m = l & 15;
                if h & 0xfff0 == 0xe850 && d == 15 {
                    (true, 4, rn, (l & 255) * 4, rt, 0, 0)
                } else if h & 0xfff0 == 0xe840 {
                    (false, 4, rn, (l & 255) * 4, rt, 0, d)
                } else if h & 0xffe0 == 0xe8c0 {
                    let width = match (l >> 4) & 15 {
                        4 => 1,
                        5 => 2,
                        7 => 8,
                        _ => return Ok(false),
                    };
                    (h & 16 != 0, width, rn, 0, rt, d, m)
                } else {
                    return Ok(false);
                }
            } else if w & 0x0f900fff == 0x01900f9f || w & 0x0f900ff0 == 0x01800f90 {
                let load = w & (1 << 20) != 0;
                let d = (w >> 12) & 15;
                let r = if load { d } else { w & 15 };
                (
                    load,
                    [4, 8, 1, 2][((w >> 21) & 3) as usize],
                    (w >> 16) & 15,
                    0,
                    r,
                    r + 1,
                    d,
                )
            } else {
                return Ok(false);
            };
            let addr = reg(&self.vm.cpu, rn as usize).wrapping_add(delta);
            anyhow::ensure!(
                addr % width as u32 == 0,
                "unaligned exclusive transfer {addr:#010x}"
            );
            if load {
                let data = self.read(addr, width)?;
                let mut v = [0u8; 8];
                v[..width].copy_from_slice(&data);
                set(
                    &mut self.vm.cpu,
                    rt as usize,
                    u32::from_le_bytes(v[..4].try_into().unwrap()),
                );
                if width == 8 {
                    set(
                        &mut self.vm.cpu,
                        rt2 as usize,
                        u32::from_le_bytes(v[4..].try_into().unwrap()),
                    )
                }
                self.clear_reservation();
                let valid = Rc::new(Cell::new(true));
                let flag = valid.clone();
                let base = u64::from(addr & !7);
                let hook = self
                    .vm
                    .cpu
                    .mem
                    .add_write_hook(
                        base.saturating_sub(15),
                        base + 8,
                        Box::new(move |_: &mut icicle_vm::cpu::Mmu, a: u64, v: &[u8]| {
                            if a + v.len() as u64 > base {
                                flag.set(false)
                            }
                        }),
                    )
                    .unwrap();
                self.held = Some(Reservation {
                    addr,
                    width,
                    hook,
                    valid,
                });
            } else {
                let valid = self
                    .held
                    .as_ref()
                    .is_some_and(|r| r.addr == addr && r.width == width && r.valid.get());
                self.clear_reservation();
                if valid {
                    let mut data = [0u8; 8];
                    data[..4].copy_from_slice(&reg(&self.vm.cpu, rt as usize).to_le_bytes());
                    if width == 8 {
                        data[4..].copy_from_slice(&reg(&self.vm.cpu, rt2 as usize).to_le_bytes())
                    }
                    self.put(addr, &data[..width])?;
                }
                set(&mut self.vm.cpu, rd as usize, (!valid) as u32);
            }
        }
        let next = self.vm.cpu.read_var::<u64>(self.vm.cpu.arch.reg_next_pc);
        self.vm.cpu.exception = Default::default();
        self.vm.cpu.write_pc(next);
        Ok(true)
    }
}
