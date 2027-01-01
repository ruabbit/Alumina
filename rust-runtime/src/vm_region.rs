use crate::{machine::Machine, macho::word};
use icicle_vm::cpu::mem::{MemoryMapping, range_map::RangeMap};

// Keep the allocation boundary even when Icicle materializes or shares individual pages.
#[derive(Clone, Default)]
pub struct Regions(RangeMap<Entry>);
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Entry {
    origin: u64,
    offset: u64,
    maximum: u32,
    inheritance: u32,
    shared: bool,
}
impl Regions {
    pub(crate) fn forget(&mut self, base:u64, length:u64){self.0.remove_all(base..base+length);}
    pub(crate) fn excluded_from_fork(&self) -> Vec<(u64, u64)> {
        self.0
            .iter()
            .filter(|(_, _, entry)| entry.inheritance == 2)
            .map(|(lo, hi, _)| (lo, hi - lo + 1))
            .collect()
    }
    pub fn record(
        &mut self,
        base: u64,
        size: u64,
        offset: u64,
        maximum: u32,
        inheritance: u32,
        shared: bool,
    ) {
        if size == 0 {
            return;
        }
        let range = base..base + size;
        self.0.remove_all(range.clone());
        self.0
            .insert(
                range,
                Entry {
                    origin: base,
                    offset,
                    maximum,
                    inheritance,
                    shared,
                },
            )
            .unwrap();
    }
}
impl Machine {
    pub(crate) fn apply_fork_inheritance(&mut self) -> anyhow::Result<()> {
        // Shared IO handlers live outside Icicle's physical-memory snapshot. Materialize
        // only the child ranges explicitly inherited by copy, including partial mappings.
        let mut copies = Vec::new();
        for (lo,hi,entry) in self.regions.0.iter().filter(|(_,_,e)| e.inheritance == 1) {
            for (addr,length,mapping) in self.vm.cpu.mem.mapping.overlapping_iter(lo..=hi) {
                if let Some(MemoryMapping::Io(index)) = mapping {
                    let map = &self.shared_maps[*index];
                    let off = map.offset + (addr - u64::from(map.base)) as usize;
                    copies.push((addr,length,map.clone(),off,*entry));
                }
            }
        }
        for (addr,len,map,offset,entry) in copies {
            self.vm.cpu.mem.unmap_memory_len(addr,len);
            crate::macho::map(&mut self.vm.cpu,addr as u32,len,map.prot)?;
            crate::macho::copy_in(&mut self.vm.cpu,addr as u32,&map.data.try_borrow()?[offset..offset+len as usize],icicle_vm::cpu::mem::perm::NONE)?;
            self.regions.record(addr,len,entry.offset+addr-entry.origin,entry.maximum,1,false);
        }
        for (base,length) in self.regions.excluded_from_fork() {
            self.vm.cpu.mem.unmap_memory_len(base,length);
        }
        Ok(())
    }
    /// madvise(2). The advice itself has no effect on this guest, so only the
    /// range is checked, as xnu-1699 and xnu-2050 do: whole pages, EINVAL for a
    /// hole and ENOMEM beyond the address space. Guest memory is never read.
    pub(crate) fn madvise(&mut self, addr: u32, len: u32, advice: u32) -> Result<(), u32> {
        let result = self.advised_range(addr, len, advice);
        if (result.is_err() || len > 256 << 20) && std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
            let origin = self.regions.0.get(addr.into()).map(|entry| (entry.origin, entry.offset, entry.shared));
            let head = origin.and_then(|(start, _, _)| self.read(start as u32, 8).ok());
            eprintln!("madvise-region origin={origin:x?} head={head:02x?}");
            let reg = |i| crate::machine::reg(&self.vm.cpu, i);
            eprintln!("madvise pid={} program={} addr={addr:#x} len={len:#x} advice={advice} result={result:?} lr={:#x} r4={:#x} r5={:#x} r6={:#x} r7={:#x}",
                self.process.pid, self.program, reg(14), reg(4), reg(5), reg(6), reg(7));
        }
        result
    }
    fn advised_range(&self, addr: u32, len: u32, advice: u32) -> Result<(), u32> {
        if advice > 9 { return Err(22); }
        if len == 0 { return Ok(()); }
        let mut pos = u64::from(addr & !4095);
        let end = (u64::from(addr) + u64::from(len)).next_multiple_of(4096);
        if end > 1 << 32 { return Err(12); }
        while pos < end {
            let (_, last, _) = self.vm.cpu.mem.mapping.get_with_range(pos).ok_or(22u32)?;
            pos = last + 1;
        }
        Ok(())
    }
    pub(crate) fn protect_pages(&mut self, start: u64, len: u64, prot: u32, set_max: bool) -> Result<(), u32> {
        if len == 0 { return Ok(()); }
        let end = start.checked_add(len).filter(|n| *n <= 1 << 32).ok_or(1u32)?;
        if prot & !7 != 0 || start % 4096 != 0 || len % 4096 != 0 { return Err(4); }
        // Resolve every region first. A hole or an invalid protection on a later page
        // must not leave earlier mappings with new permissions.
        let mut segments = Vec::new();
        let mut pos = start;
        while pos < end {
            let (_, last, mapping) = self.vm.cpu.mem.mapping.get_with_range(pos).ok_or(1u32)?;
            let mut next = (last + 1).min(end);
            let max = self.regions.0.get(pos).map_or(7, |entry| entry.maximum);
            if prot & !max != 0 { return Err(2); }
            let (shared, original) = if let MemoryMapping::Io(i) = mapping {
                let map = self.shared_maps.get(*i).ok_or(1u32)?;
                (Some(*i), map.prot)
            } else { (None, u32::from(self.vm.cpu.mem.get_perm(pos) >> 1) & 7) };
            let wanted = if set_max {original & prot} else {prot};
            if shared.is_some() && wanted & 4 != 0 {return Err(2);}
            // Permissions and inheritance metadata may differ within a memory mapping.
            next = next.min((pos | 4095) + 1);
            if let Some((_, limit, prior_shared, prior_prot)) = segments.last_mut() && *limit == pos && *prior_shared == shared && *prior_prot == wanted {
                *limit = next;
            } else { segments.push((pos, next, shared, wanted)); }
            pos = next;
        }
        for (lo,hi,shared,wanted) in segments {
            if let Some(index) = shared {
                let old = self.shared_maps[index].clone();
                if old.prot != wanted {
                    let offset = old.offset + (lo - u64::from(old.base)) as usize;
                    self.vm.cpu.mem.unmap_memory_len(lo,hi-lo);
                    self.shared_region(lo,(hi-lo) as usize,wanted,&old.data,offset);
                }
            } else {
                self.vm.cpu.mem.update_perm(lo,hi-lo,icicle_vm::cpu::mem::perm::INIT | (wanted as u8) << 1).map_err(|_|1u32)?;
            }
        }
        if set_max {
            self.regions.0.overlapping_mut::<_, u32>(start..end, |origin,_,entry| {
                entry.get_or_insert(Entry {origin,offset:0,maximum:7,inheritance:1,shared:false}).maximum=prot;
                Ok(())
            })?;
        }
        Ok(())
    }
    pub(crate) fn set_inheritance(
        &mut self,
        address: u32,
        size: u32,
        mode: u32,
    ) -> Result<(), u32> {
        if mode > 2 || u64::from(address) + u64::from(size) > 1 << 32 {
            return Err(4);
        }
        if size == 0 {
            return Ok(());
        }
        let start = u64::from(address & !4095);
        let end = (u64::from(address) + u64::from(size)).next_multiple_of(4096);
        if self
            .vm
            .cpu
            .mem
            .mapping
            .overlapping_iter(start..end)
            .any(|(_, _, entry)| entry.is_none())
        {
            return Err(1);
        }
        self.regions
            .0
            .overlapping_mut(start..end, |base, _, entry| {
                let record = entry.get_or_insert(Entry {
                    origin: base,
                    offset: 0,
                    maximum: 7,
                    inheritance: 1,
                    shared: false,
                });
                record.inheritance = mode;
                Ok(())
            })
    }
    pub(crate) fn map_request(&mut self, request: &[u8]) -> Result<u32, u32> {
        let get = |offset| word(request, offset).unwrap();
        // The legacy vm_map takes 32-bit geometry, vm_map_64 widens the object
        // offset, and mach_vm_map uses 64-bit fields for all four VM quantities.
        let id=word(request,20).map_err(|_|(-304i32) as u32)?;
        let wide=id==4811;
        let (length,flags_at,offset_at,copy_at)=match id {
            4811=>(100,72,76,84), 3826=>(88,60,64,72), _=>(84,60,64,68),
        };
        if request.len()!=length || get(24)!=1 || request[39]!=0 {return Err((-304i32) as u32);}
        if wide && [52,60,68].iter().any(|&at|get(at)!=0) || (wide || id==3826) && get(offset_at+4)!=0 {return Err(4);}
        let (hint,size,mask) = if wide {(get(48),get(56),get(64))}else{(get(48),get(52),get(56))};
        let (flags,object_offset,copy)=(get(flags_at),get(offset_at),get(copy_at));
        const VM_PROT_IS_MASK: u32 = 0x40;
        let current_arg = get(copy_at + 4);
        let maximum_arg = get(copy_at + 8);
        let mut protection = current_arg & !VM_PROT_IS_MASK;
        let mut maximum = maximum_arg & !VM_PROT_IS_MASK;
        let inheritance = get(copy_at + 12);
        if copy>1            || size == 0
            || mask & mask.wrapping_add(1) != 0
            || flags & !0xff084013 != 0
            || protection & !7 != 0
            || maximum & !7 != 0
            || inheritance > 2
        {
            return Err(4);
        }
        let length = u64::from(size).next_multiple_of(4096);
        let object = get(28);
        let entry = if object == 0 {
            None
        } else {
            if self.rights.kind(object) != Some("memoryEntry") {
                return Err(4);
            }
            let entry = self
                .rights
                .memory_entries
                .borrow()
                .get(&object)
                .cloned()
                .ok_or(4u32)?;
            if object_offset % 4096 != 0 || u64::from(object_offset) + length > entry.length as u64 {
                return Err(4);
            }
            if current_arg & VM_PROT_IS_MASK != 0 { protection &= entry.protection; }
            if maximum_arg & VM_PROT_IS_MASK != 0 { maximum &= entry.protection; }
            if (protection | maximum) & !entry.protection != 0 {
                return Err(2);
            }
            Some(entry)
        };
        if protection & !maximum != 0 { return Err(4); }
        let align = (u64::from(mask) + 1).max(4096);
        let base = u64::from(hint & !4095);
        let address = if flags & 1 != 0 {
            self.vm
                .cpu
                .mem
                .find_free_memory(icicle_vm::cpu::mem::AllocLayout {
                    addr: Some(if base == 0 {
                        self.next_map.into()
                    } else {
                        base
                    }),
                    size: length,
                    align,
                })
                .map_err(|_| 3u32)?
        } else {
            base
        };
        if address % align != 0 || address + length > 1 << 32 {
            return Err(3);
        }
        if flags & 0x4000 == 0
            && self
                .vm
                .cpu
                .mem
                .mapping
                .get_range(address..address + length)
                .is_some()
        {
            return Err(3);
        }
        if flags & 0x4000 != 0 {
            self.vm.cpu.mem.unmap_memory_len(address, length);
            self.purgeable.remove(address, length);
        }
        let shared = entry.is_some() && copy == 0;
        if let Some(entry) = entry {
            let offset = entry.offset + object_offset as usize;
            if shared {
                self.shared_region(address, length as usize, protection, &entry.backing, offset);
            } else {
                crate::macho::map(&mut self.vm.cpu, address as u32, length, protection)
                    .map_err(|_| 3u32)?;
                crate::macho::copy_in(
                    &mut self.vm.cpu,
                    address as u32,
                    &entry.backing.borrow()[offset..offset + length as usize],
                    icicle_vm::cpu::mem::perm::NONE,
                )
                .map_err(|_| 3u32)?;
            }
        } else {
            crate::macho::map(&mut self.vm.cpu, address as u32, length, protection)
                .map_err(|_| 3u32)?;
        }
        self.regions.record(
            address,
            length,
            u64::from(object_offset),
            maximum,
            inheritance,
            shared,
        );
        if flags & 2 != 0 {
            self.purgeable.add(address as u32, size);
        }
        if flags & 1 != 0 {
            self.next_map = self
                .next_map
                .max((address + length).min(u64::from(u32::MAX)) as u32);
        }
        Ok(address as u32)
    }
    pub(crate) fn region_reply(&self, req: &[u8], id: u32) -> Result<Vec<u32>, u32> {
        let wide = id == 4816;
        if req.len() != if wide { 48 } else { 44 } {
            return Err((-304i32) as u32);
        }
        let get = |at| word(req, at).unwrap();
        let flavor = get(if wide { 40 } else { 36 });
        let capacity = get(if wide { 44 } else { 40 });
        let wide_offset = flavor == 9 || id != 3800;
        let count = if wide_offset { 9 } else { 8 };
        if !matches!(flavor, 9 | 10) || capacity < count {
            return Err(4);
        }
        if wide && get(36) != 0 {
            return Err(1);
        }
        let mem = &self.vm.cpu.mem;
        let address = u64::from(get(32));
        let next = if mem.mapping.get(address).is_some() {
            address
        } else {
            mem.mapping
                .iter()
                .find(|(lo, _, _)| *lo > address && *lo <= u64::from(u32::MAX))
                .map(|(lo, _, _)| lo)
                .ok_or(1u32)?
        };
        let (lo, hi, mapping) = mem.mapping.get_with_range(next).ok_or(1u32)?;
        let (start, end, entry) = self
            .regions
            .0
            .get_with_range(next)
            .map(|(a, b, e)| (a, b, *e))
            .unwrap_or((
                lo,
                hi,
                Entry {
                    origin: lo,
                    offset: 0,
                    maximum: 7,
                    inheritance: 1,
                    shared: false,
                },
            ));
        let (base, limit, prot, shared, inheritance, offset) = if let MemoryMapping::Io(i) = mapping
        {
            let m = self.shared_maps.get(*i).ok_or(1u32)?;
            (
                lo.max(start),
                hi.min(end),
                m.prot,
                true,
                entry.inheritance,
                m.offset as u64 + lo.max(start) - u64::from(m.base),
            )
        } else {
            let prot = (mem.get_perm(next) >> 1) & 7;
            let same = |at| {
                matches!(
                    mem.mapping.get(at),
                    Some(MemoryMapping::Physical(_) | MemoryMapping::Unallocated(_))
                ) && ((mem.get_perm(at) >> 1) & 7) == prot
            };
            let mut base = (next & !4095).max(start);
            let mut limit = (next | 4095).min(end);
            while base > start && same(base - 1) {
                base = base.saturating_sub(4096).max(start);
            }
            while limit < end && same(limit + 1) {
                limit = (limit + 4096).min(end);
            }
            (
                base,
                limit,
                u32::from(prot),
                entry.shared,
                entry.inheritance,
                entry.offset + base - entry.origin,
            )
        };
        let size = limit - base + 1;
        // Complex MIG success reply: one null object_name send right, then NDR and inline outputs.
        let mut out = vec![1, 0, 0, 17 << 16, 0, 1, base as u32];
        if wide {
            out.push(0);
        }
        out.push(size as u32);
        if wide {
            out.push((size >> 32) as u32);
        }
        out.extend([
            count,
            prot,
            entry.maximum,
            inheritance,
            shared as u32,
            0,
            offset as u32,
        ]);
        if wide_offset {
            out.push((offset >> 32) as u32);
        }
        out.extend([0, 0]);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::Pack;
    use icicle_vm::cpu::{ValueSource, mem::perm};
    use std::path::Path;

    #[test]
    fn madvise_checks_the_range_without_reading_or_stopping_the_guest() -> anyhow::Result<()> {
        let mut m = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        let base = m.allocate(4 * 4096, 3)?;
        m.put(base, b"kept")?;
        let call = |m: &mut Machine, addr, len, advice| -> anyhow::Result<(u32, bool)> {
            for (i, v) in [addr, len, advice].into_iter().enumerate() {
                let var = m.vm.cpu.arch.sleigh.get_varnode(["r0", "r1", "r2"][i]).unwrap();
                m.vm.cpu.write_var(var, v);
            }
            m.syscall(75)?;
            let carry: u8 = m.vm.cpu.read_var(m.vm.cpu.arch.sleigh.get_varnode("CY").unwrap());
            Ok((crate::machine::reg(&m.vm.cpu, 0), carry != 0))
        };
        for advice in 0..=9 {
            assert_eq!(call(&mut m, base, 4 * 4096, advice)?, (0, false), "advice {advice}");
        }
        assert_eq!(m.read(base, 4)?, b"kept", "advice leaves the contents alone");
        assert_eq!(call(&mut m, base + 100, 50, 3)?, (0, false), "the kernel rounds to whole pages");
        assert_eq!(call(&mut m, 0x10, 0, 3)?, (0, false), "an empty range is valid anywhere");
        assert_eq!(call(&mut m, base, 4096, 10)?, (22, true));
        assert_eq!(call(&mut m, base, 0x7000_0000 - base, 3)?, (22, true), "over 256 MiB with a hole");
        assert_eq!(call(&mut m, base, u32::MAX, 3)?, (12, true), "past the address space");
        // ImageIO's read-ahead passes `size - offset`, which is negative once the offset is past
        // the end of the file. A page-aligned address with such a length used to stop the machine.
        for (address, length) in [(base + 4096, -23560i32), (base + 0x7e, -23560), (base + 4096, -4096)] {
            assert_eq!(call(&mut m, address, length as u32, 3)?, (12, true), "{address:#x} {length}");
        }
        m.vm.cpu.mem.unmap_memory_len(u64::from(base) + 4096, 4096);
        assert_eq!(call(&mut m, base, 3 * 4096, 5)?, (22, true), "unmapped middle page");
        assert_eq!(call(&mut m, base + 2 * 4096, 2 * 4096, 5)?, (0, false), "the machine keeps running");
        m.vm.cpu.mem.update_perm(u64::from(base) + 8192, 4096, perm::INIT).unwrap();
        assert_eq!(call(&mut m, base + 2 * 4096, 4096, 4)?, (0, false), "protection does not matter");
        Ok(())
    }

    #[test]
    fn quartzcore_query_preserves_materialized_allocation_boundaries() -> anyhow::Result<()> {
        let mut m = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            false,
        )?;
        let first = m.allocate(3 * 4096, 3)?;
        m.put(first + 4096, b"pixels")?;
        let second = m.allocate(4096, 3)?;
        let query = |m: &Machine, address, count| {
            let req = [0, 44, 0, 0, 0, 3800, 0, 1, address, 10, count]
                .map(u32::to_le_bytes)
                .concat();
            m.region_reply(&req, 3800)
        };
        let full = vec![
            1,
            0,
            0,
            17 << 16,
            0,
            1,
            first,
            3 * 4096,
            8,
            3,
            7,
            1,
            0,
            0,
            0,
            0,
            0,
        ];
        assert_eq!(query(&m, first + 4099, 8), Ok(full.clone()));
        assert_eq!(query(&m, first - 1, 8), Ok(full));
        assert_eq!(query(&m, second + 1, 8).unwrap()[6..8], [second, 4096]);
        assert_eq!(query(&m, first, 7), Err(4));
        assert_eq!(query(&m, u32::MAX, 8), Err(1));
        m.vm.cpu
            .mem
            .update_perm(u64::from(first) + 4096, 4096, perm::INIT | perm::READ)
            .unwrap();
        assert_eq!(
            query(&m, first + 4099, 8).unwrap()[6..10],
            [first + 4096, 4096, 8, 1]
        );
        m.vm.cpu.mem.unmap_memory_len(first.into(), 4096);
        assert_eq!(query(&m, first, 8).unwrap()[6], first + 4096);
        Ok(())
    }
}
