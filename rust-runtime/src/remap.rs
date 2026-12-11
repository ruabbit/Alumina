use crate::shared::{Backing, SharedMap};
use crate::{machine::Machine, macho::word};
use icicle_vm::cpu::mem::MemoryMapping;
use icicle_vm::cpu::mem::{AllocLayout, perm};
use std::{collections::VecDeque, rc::Rc};

pub struct RemoteRequest {
    pub source: Option<u32>,
    pub dest: Option<u32>,
    pub reply: u32,
    pub request: Vec<u8>,
}

struct Segment {
    offset: usize,
    length: usize,
    protection: u32,
    backing: Backing,
    backing_offset: usize,
    attach_source: bool,
}

#[derive(Clone)]
pub(crate) struct MemoryEntry {
    pub backing: Backing,
    pub offset: usize,
    pub length: usize,
    pub protection: u32,
    purge_state:Option<Rc<std::cell::Cell<u32>>>,
}
impl MemoryEntry {
    fn discard(&self) {
        self.backing.borrow_mut().fill(0);
        self.purge_state.as_ref().unwrap().set(2);
    }
}

impl Machine {
    pub(crate) fn shared_region(
        &mut self,
        address: u64,
        length: usize,
        protection: u32,
        backing: &Backing,
        offset: usize,
    ) {
        let mapping = SharedMap {
            base: address as u32,
            offset,
            prot: protection,
            data: backing.clone(),
        };
        let handler = self.vm.cpu.mem.register_io_handler(mapping.clone());
        self.shared_maps.push(mapping);
        assert!(
            self.vm
                .cpu
                .mem
                .map_memory_len(address, length as u64, handler)
        );
    }
    pub(crate) fn purge_control(&mut self, address:u32, control:u32, requested:u32) -> Result<u32,u32> {
        if control==2 {
            for entry in self.rights.memory_entries.borrow().values() {
                if entry.purge_state.as_ref().is_some_and(|s|s.get()==1) {entry.discard();}
            }
        } else if let Some(MemoryMapping::Io(index))=self.vm.cpu.mem.mapping.get(u64::from(address))
            && let Some(mapping)=self.shared_maps.get(*index)
            && let Some(entry)=self.rights.memory_entries.borrow().values().find(|e|e.purge_state.is_some() && Rc::ptr_eq(&e.backing,&mapping.data)) {
            let state=entry.purge_state.as_ref().unwrap();let previous=state.get();
            match (control,requested&3) {
                (1,_)=>{}, (0,0)=>state.set(0), (0,1) if previous!=2=>state.set(1),
                (0,1)=>{}, (0,2)=>entry.discard(), _=>return Err(4),
            }
            return Ok(previous);
        }
        self.purgeable.control(&mut self.vm.cpu.mem,address,control,requested)
    }
    pub(crate) fn share_guest_pages(&mut self,address:u64,length:u64,protection:u32) -> Result<(Backing,usize),u32> {
        if length==0 || address%4096!=0 || length%4096!=0 || address.checked_add(length).is_none_or(|end|end>1<<32) {return Err(4);}
        let size=length as usize;
        Ok(if let Some((_, end, MemoryMapping::Io(index))) =
            self.vm.cpu.mem.mapping.get_with_range(address)
        {
            let region = self.shared_maps.get(*index).ok_or(1u32)?;
            if end + 1 < address + length || protection & !region.prot != 0 {
                return Err(2);
            }
            (
                region.data.clone(),
                region.offset + (address - u64::from(region.base)) as usize,
            )
        } else {
            let original = u32::from(self.vm.cpu.mem.get_perm(address) >> 1) & 7;
            if protection & !original != 0 || original & 4 != 0 {
                return Err(2);
            }
            for page in (address..address + length).step_by(4096) {
                if !matches!(
                    self.vm.cpu.mem.mapping.get(page),
                    Some(MemoryMapping::Unallocated(_) | MemoryMapping::Physical(_))
                ) {
                    return Err(1);
                }
                if (u32::from(self.vm.cpu.mem.get_perm(page) >> 1) & 7) != original {
                    return Err(2);
                }
            }
            let backing = crate::shared::SharedBytes::new(self.read(address as u32, size).map_err(|_| 1u32)?);
            self.vm.cpu.mem.unmap_memory_len(address, length);
            self.shared_region(address, size, original, &backing, 0);
            (backing, 0)
        })
    }
    pub(crate) fn make_memory_entry(&mut self, request: &[u8]) -> Result<(u32, u32), u32> {
        let get = |off| word(request, off).unwrap();
        if request.len() != 68 || get(24) != 1 || request[39] != 0 {
            return Err((-304i32) as u32);
        }
        if get(52) != 0 || get(60) != 0 || get(48) == 0 {
            return Err(4);
        }
        let permission = get(64);
        const VM_PROT_IS_MASK: u32 = 0x40;
        if permission & !(0x60007 | VM_PROT_IS_MASK) != 0 || permission & 0x40000 != 0 && (permission & 0x20002 != 0x20002 || get(28) != 0) {
            return Err(4);
        }
        let address = u64::from(get(56) & !4095);
        let length = (u64::from(get(48)) + u64::from(get(56) & 4095)).next_multiple_of(4096);
        if length > 256 << 20 || address + length > 1 << 32 {
            return Err(3);
        }
        let mut protection = permission & 7;
        let masked = permission & VM_PROT_IS_MASK != 0;
        let size = length as usize;
        let parent = get(28);
        let mut purge_state=None;
        let (backing, offset) = if parent != 0 {
            if self.rights.kind(parent) != Some("memoryEntry") {
                return Err(4);
            }
            let entries = self.rights.memory_entries.borrow();
            let entry = entries.get(&parent).ok_or(4u32)?;
            if masked { protection &= entry.protection; }
            if address + length > entry.length as u64 || protection & !entry.protection != 0 {
                return Err(2);
            }
            purge_state=entry.purge_state.clone();
            (entry.backing.clone(), entry.offset + address as usize)
        } else if permission & 0x20000 != 0 {
            if permission & 0x40000 != 0 {purge_state=Some(Rc::new(std::cell::Cell::new(0)));}
            (crate::shared::SharedBytes::new(vec![0; size]), 0)
        } else {
            if masked {
                for page in (address..address+length).step_by(4096) {
                    let mapping = self.vm.cpu.mem.mapping.get(page).ok_or(1u32)?;
                    protection &= if let MemoryMapping::Io(index) = mapping {
                        self.shared_maps.get(*index).ok_or(1u32)?.prot
                    } else {
                        u32::from(self.vm.cpu.mem.get_perm(page) >> 1) & 7
                    };
                }
            }
            self.share_guest_pages(address,length,protection)?
        };
        let name = self.rights.alloc("memoryEntry");
        self.rights.memory_entries.borrow_mut().insert(
            name,
            MemoryEntry {
                backing,
                offset,
                length: size,
                protection, purge_state,
            },
        );
        Ok((name, size as u32))
    }

    fn remote_remap(
        source: &mut Machine,
        dest: &mut Machine,
        request: &[u8],
        wide: bool,
    ) -> Result<Vec<u32>, u32> {
        let get = |offset| word(request, offset).unwrap();
        if request.len() != if wide { 92 } else { 76 } || get(24) != 1 || request[39] != 0 {
            return Err((-304i32) as u32);
        }
        if wide && [52, 60, 68, 80].into_iter().any(|offset| get(offset) != 0) {
            return Err(4);
        }
        let (size, mask, flags, address, copy, inheritance) = if wide {
            (get(56), get(64), get(72), get(76), get(84) != 0, get(88))
        } else {
            (get(52), get(56), get(60), get(64), get(68) != 0, get(72))
        };
        if size == 0
            || mask & mask.wrapping_add(1) != 0
            || flags & !0x104001 != 0
            || inheritance > 2
            || u64::from(address) + u64::from(size) > 1 << 32
        {
            return Err(4);
        }
        let padding = u64::from(address & 4095);
        let base = u64::from(address) - padding;
        let length = (u64::from(size) + padding).next_multiple_of(4096);
        let hint = u64::from(get(48) & !4095);
        let align = (u64::from(mask) + 1).max(4096);
        let destination = if flags & 1 != 0 {
            dest.vm
                .cpu
                .mem
                .find_free_memory(AllocLayout {
                    addr: Some(if hint == 0 {
                        dest.next_map.into()
                    } else {
                        hint
                    }),
                    size: length,
                    align,
                })
                .map_err(|_| 3u32)?
        } else {
            hint
        };
        if destination % align != 0 || destination + length > 1 << 32 {
            return Err(3);
        }
        if flags & 0x4000 == 0
            && dest
                .vm
                .cpu
                .mem
                .mapping
                .get_range(destination..destination + length)
                .is_some()
        {
            return Err(3);
        }
        let mut segments = Vec::new();
        let mut current = 7;
        let mut offset = 0;
        while offset < length {
            let start = base + offset;
            let (_, end, mapping) = source
                .vm
                .cpu
                .mem
                .mapping
                .get_with_range(start)
                .ok_or(1u32)?;
            let (count, protection, backing, backing_offset, attach_source) = match mapping {
                MemoryMapping::Io(index) => {
                    let map = source.shared_maps.get(*index).ok_or(4u32)?;
                    let count = (end - start + 1).min(length - offset) as usize;
                    let mapped_offset = (start - map.base as u64) as usize + map.offset;
                    if mapped_offset
                        .checked_add(count)
                        .is_none_or(|end| end > map.data.borrow().len())
                    {
                        return Err(1);
                    }
                    (count, map.prot, map.data.clone(), mapped_offset, false)
                }
                _ => {
                    let protection = u32::from((source.vm.cpu.mem.get_perm(start) >> 1) & 7);
                    if protection & 1 == 0 || !copy && protection & 4 != 0 {
                        return Err(2);
                    }
                    let mut end = start;
                    while end < base + length
                        && matches!(
                            source.vm.cpu.mem.mapping.get(end),
                            Some(MemoryMapping::Physical(_) | MemoryMapping::Unallocated(_))
                        )
                        && u32::from((source.vm.cpu.mem.get_perm(end) >> 1) & 7) == protection
                    {
                        end += 4096;
                    }
                    let count = (end - start) as usize;
                    let bytes = source.read(start as u32, count).map_err(|_| 1u32)?;
                    (count, protection, crate::shared::SharedBytes::new(bytes), 0, !copy)
                }
            };
            current &= protection;
            segments.push(Segment {
                offset: offset as usize,
                length: count,
                protection,
                backing,
                backing_offset,
                attach_source,
            });
            offset += count as u64;
        }
        if flags & 0x4000 != 0 {
            dest.vm.cpu.mem.unmap_memory_len(destination, length);
            dest.purgeable.remove(destination, length);
        }
        for segment in segments {
            let from = base + segment.offset as u64;
            let to = destination + segment.offset as u64;
            if segment.attach_source {
                source
                    .vm
                    .cpu
                    .mem
                    .unmap_memory_len(from, segment.length as u64);
                source.shared_region(
                    from,
                    segment.length,
                    segment.protection,
                    &segment.backing,
                    segment.backing_offset,
                );
            }
            if copy {
                crate::macho::map(
                    &mut dest.vm.cpu,
                    to as u32,
                    segment.length as u64,
                    segment.protection,
                )
                .map_err(|_| 3u32)?;
                let data = segment.backing.borrow();
                crate::macho::copy_in(
                    &mut dest.vm.cpu,
                    to as u32,
                    &data[segment.backing_offset..segment.backing_offset + segment.length],
                    perm::NONE,
                )
                .map_err(|_| 3u32)?;
            } else {
                dest.shared_region(
                    to,
                    segment.length,
                    segment.protection,
                    &segment.backing,
                    segment.backing_offset,
                );
            }
        }
        dest.regions
            .record(destination, length, 0, 7, inheritance, !copy);
        if flags & 1 != 0 {
            dest.next_map = dest
                .next_map
                .max((destination + length).min(u64::from(u32::MAX)) as u32);
        }
        let address = (destination + if flags & 0x100000 != 0 { padding } else { 0 }) as u32;
        Ok(if wide {
            vec![address, 0, current, 7]
        } else {
            vec![address, current, 7]
        })
    }

    pub fn answer_remaps(&mut self, others: &mut VecDeque<Box<Machine>>) {
        let requests = self.world.remaps.take();
        for call in requests {
            let id = word(&call.request, 20).unwrap();
            let wide = id == 4813;
            let mut tasks: Vec<&mut Machine> = std::iter::once(&mut *self)
                .chain(others.iter_mut().map(Box::as_mut))
                .collect();
            let index = |pid| {
                tasks
                    .iter()
                    .position(|task| Some(task.process.pid) == pid && task.exit_code.is_none())
            };
            let result = match (index(call.source), index(call.dest)) {
                (Some(first), Some(second)) if first == second => {
                    tasks[first].remap_validated(&call.request, wide)
                }
                (Some(first), Some(second)) => {
                    let [source, dest] = tasks.get_disjoint_mut([first, second]).unwrap();
                    Self::remote_remap(source, dest, &call.request, wide)
                }
                _ => Err(4),
            };
            let mut reply = vec![0, 0, 0, call.reply, 0, id + 100, 0, 1];
            match result {
                Ok(payload) => {
                    reply.push(0);
                    reply.extend(payload);
                }
                Err(code) => reply.push(code),
            }
            reply[1] = 4 * reply.len() as u32;
            self.rights.enqueue_kernel(call.reply, reply);
        }
    }
}

impl Machine {
    pub(crate) fn remap_request(&mut self, req: &[u8], wide: bool) -> Result<Vec<u32>, u32> {
        let val = |off| word(req, off).unwrap();
        if req.len() != if wide { 92 } else { 76 } || val(24) != 1 || req[39] != 0 {
            return Err((-304i32) as u32);
        }
        if self.rights.kind(val(28)) != Some("task") {
            return Err(4);
        }
        self.remap_validated(req, wide)
    }
    fn remap_validated(&mut self, req: &[u8], wide: bool) -> Result<Vec<u32>, u32> {
        let val = |off| word(req, off).unwrap();
        if req.len() != if wide { 92 } else { 76 } || val(24) != 1 || req[39] != 0 {
            return Err((-304i32) as u32);
        }
        if wide && [52, 60, 68, 80].into_iter().any(|i| val(i) != 0) {
            return Err(4);
        }
        let hint = u64::from(val(48)) & !4095;
        let (size, mask, flags, src, copy, inherit) = if wide {
            (val(56), val(64), val(72), val(76), val(84), val(88))
        } else {
            (val(52), val(56), val(60), val(64), val(68), val(72))
        };
        if size == 0
            || mask & mask.wrapping_add(1) != 0
            || inherit > 2
            || flags & !0x104001 != 0
            || u64::from(src) + u64::from(size) > 1 << 32
        {
            return Err(4);
        }
        let align = (u64::from(mask) + 1).max(4096);
        let pad = u64::from(src % 4096);
        let len = (u64::from(size) + pad).next_multiple_of(4096);
        let base = u64::from(src) - pad;
        let mem = &mut self.vm.cpu.mem;
        let addr = if flags & 1 != 0 {
            mem.find_free_memory(AllocLayout {
                addr: Some(if hint != 0 {
                    hint
                } else {
                    self.next_map.into()
                }),
                size: len,
                align,
            })
            .map_err(|_| 3u32)?
        } else {
            hint
        };
        if addr + len > 1 << 32 || addr % align != 0 {
            return Err(3);
        }
        let mut protection = 7;
        let mut pages = Vec::new();
        for i in (0..len).step_by(4096) {
            let from = base + i;
            let to = addr + i;
            if mem
                .mapping
                .overlapping_iter(from..=from + 4095)
                .any(|(_, _, entry)| entry.is_none())
            {
                return Err(1);
            }
            if flags & 0x4000 == 0 && mem.mapping.get_range(to..=to + 4095).is_some() {
                return Err(3);
            }
            if mem
                .get_physical_index(to)
                .is_some_and(|p| mem.get_physical(p).executed)
            {
                return Err(2);
            }
            mem.read::<1>(from, perm::NONE).map_err(|_| 1u32)?;
            let idx = mem.get_physical_index(from).ok_or(4u32)?;
            protection &= u32::from((mem.get_perm(from) >> 1) & 7);
            let detach = mem.get_physical(idx).copy_on_write;
            let backing = if copy != 0 || detach {
                let dest = mem.alloc_physical(1).map_err(|_| 3u32)?[0];
                let contents = mem.get_physical(idx).data().clone();
                *mem.get_physical_mut(dest).data_mut() = contents;
                dest
            } else {
                idx
            };
            pages.push((from, to, backing, copy == 0 && detach));
        }
        for &(from, _, idx, detach) in &pages {
            if detach {
                mem.unmap_memory_len(from, 4096);
                mem.map_physical(from, idx);
            }
        }
        if flags & 0x4000 != 0 {
            mem.unmap_memory_len(addr, len);
            self.purgeable.remove(addr, len);
        }
        for (_, to, idx, _) in pages {
            if !mem.map_physical(to, idx) {
                return Err(3);
            }
        }
        self.regions.record(addr, len, 0, 7, inherit, copy == 0);
        if flags & 1 != 0 {
            self.next_map = self
                .next_map
                .max(u32::try_from(addr + len).unwrap_or(u32::MAX));
        }
        let result = (addr + if flags & 0x100000 != 0 { pad } else { 0 }) as u32;
        Ok(if wide {
            vec![result, 0, protection, 7]
        } else {
            vec![result, protection, 7]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{macho::map, pack::Pack};
    use std::path::Path;
    #[test]
    fn cross_task_remap_uses_the_source_namespace_and_keeps_shared_writes_visible()
    -> anyhow::Result<()> {
        let mut source = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            false,
        )?;
        let self_port = source.trap(-28, 0, 0, 0, 0, 0)?;
        source.fork_process()?;
        let mut dest = source.siblings.pop().unwrap();
        let dest_port = dest.trap(-28, 0, 0, 0, 0, 0)?;
        assert_ne!(self_port, dest_port);
        let address = source.allocate(8192, 3)?;
        let duplicate = dest.allocate(8192, 3)?;
        assert_eq!(address, duplicate);
        source.put(address + 4094, b"image")?;
        dest.put(duplicate + 4094, b"other")?;
        let request = |copy| {
            [
                0,
                76,
                dest_port,
                0,
                0,
                3814,
                1,
                self_port,
                0,
                19 << 16,
                0,
                1,
                0,
                8192,
                0,
                1,
                address,
                copy,
                1,
            ]
            .map(u32::to_le_bytes)
            .concat()
        };
        let alias = Machine::remote_remap(&mut source, &mut dest, &request(0), false).unwrap()[0];
        assert_eq!(dest.read(alias + 4094, 5)?, b"image");
        let private = Machine::remote_remap(&mut source, &mut dest, &request(1), false).unwrap()[0];
        dest.put(alias + 4094, b"write")?;
        assert_eq!(source.read(address + 4094, 5)?, b"write");
        assert_eq!(dest.read(duplicate + 4094, 5)?, b"other");
        assert_eq!(dest.read(private + 4094, 5)?, b"image");
        source.put(address + 4094, b"again")?;
        assert_eq!(dest.read(alias + 4094, 5)?, b"again");
        Ok(())
    }
    #[test]
    fn shared_subrange_protection_and_fork_inheritance() -> anyhow::Result<()> {
        let mut parent = Machine::empty(Pack::empty(), &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"), "/probe", false)?;
        let bytes = crate::shared::SharedBytes::new(vec![0u8; 12288]);
        let base = 0x10000u32;
        parent.shared_region(base.into(),12288,3,&bytes,0);
        parent.shared_region(0x20000,12288,3,&bytes,0);
        parent.regions.record(base.into(),12288,0,3,0,true);
        parent.set_inheritance(base+4096,4096,1).unwrap();
        parent.set_inheritance(base+8192,4096,2).unwrap();
        parent.protect_pages((base+4096).into(),4096,1,false).unwrap();
        assert_eq!(parent.protect_pages(base.into(),16384,0,false),Err(1));
        assert!(parent.put(base+4096,b"x").is_err());
        parent.put(0x21000,b"A")?;
        assert_eq!(parent.read(base+4096,1)?,b"A");
        parent.fork_process()?;
        let mut child=parent.siblings.pop().unwrap();
        child.put(base,b"S")?;
        assert_eq!(parent.read(base,1)?,b"S");
        parent.put(0x21000,b"B")?;
        assert_eq!(child.read(base+4096,1)?,b"A");
        assert!(child.put(base+4096,b"C").is_err());
        assert!(child.read(base+8192,1).is_err());
        assert_eq!(parent.read(base+8192,1)?,[0]);
        parent.vm.cpu.mem.unmap_memory_len(base.into(),4096);
        assert!(parent.read(base,1).is_err());
        Ok(())
    }
    #[test]
    fn remap_shares_or_copies_and_checks_collisions() -> anyhow::Result<()> {
        let mut m = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            true,
        )?;
        map(&mut m.vm.cpu, 0x1000, 4096, 3)?;
        m.put(0x1004, b"source")?;
        let task = m.rights.special("task");
        let req = |to, copy| {
            [
                0u32,
                76,
                task,
                0,
                0,
                3814,
                1,
                task,
                0,
                17 << 16,
                0,
                1,
                to,
                4092,
                0,
                0x100000,
                0x1004,
                copy,
                1,
            ]
            .map(u32::to_le_bytes)
            .concat()
        };
        assert_eq!(
            m.remap_request(&req(0x2000, 0), false),
            Ok(vec![0x2004, 3, 7])
        );
        assert_eq!(
            m.remap_request(&req(0x3000, 1), false),
            Ok(vec![0x3004, 3, 7])
        );
        m.put(0x2004, b"shared")?;
        assert_eq!(m.read(0x1004, 6)?, b"shared");
        assert_eq!(m.read(0x3004, 6)?, b"source");
        assert_eq!(m.remap_request(&req(0x2000, 1), false), Err(3));
        assert_eq!(m.read(0x2004, 6)?, b"shared");
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn photo_xpc_memory_entry_mask_respects_read_only_mapping() -> anyhow::Result<()> {
    let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut m = Machine::empty(crate::pack::Pack::empty(), &spec, "/probe", false)?;
    let base = m.allocate(4096, 3)?;
    m.put(base, b"JPEG")?;
    m.protect_pages(base.into(), 4096, 1, true).unwrap();
    let mut req = [0u8;68];
    for (at, value) in [(24,1u32),(48,4),(56,base),(64,3)] {
        req[at..at+4].copy_from_slice(&value.to_le_bytes());
    }
    assert_eq!(m.make_memory_entry(&req), Err(2));
    req[64] |= 0x40;
    let (port,len) = m.make_memory_entry(&req).unwrap();
    assert_eq!(len,4096);
    let entries = m.rights.memory_entries.borrow();
    let entry = &entries[&port];
    assert_eq!(entry.protection,1);
    assert_eq!(&entry.backing.borrow()[entry.offset..entry.offset+4], b"JPEG");
    drop(entries);
    let mut map = [0u8; 84];
    for (at, value) in [(20, 3812u32), (24, 1), (28, port), (52, len), (60, 1), (72, 0x43), (76, 0x43)] {
        map[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let alias = m.map_request(&map).unwrap();
    assert_eq!(m.read(alias, 4)?, b"JPEG");
    assert!(m.put(alias, b"test").is_err());
    map[72] = 3;
    assert_eq!(m.map_request(&map), Err(2));
    Ok(())
}

#[cfg(test)]
#[test]
fn named_purgeable_entry_shares_discard_state_and_data_across_tasks() -> anyhow::Result<()> {
    use crate::{machine::Machine,pack::Pack};
    let spec=std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    let mut owner=Machine::empty(Pack::empty(),&spec,"/probe",false)?;
    let mut request=vec![0;68];
    for (at,value) in [(24,1u32),(48,0x5000),(64,0x60001)] {request[at..at+4].copy_from_slice(&value.to_le_bytes());}
    assert_eq!(owner.make_memory_entry(&request),Err(4));
    request[64..].copy_from_slice(&0x60003u32.to_le_bytes());let (port,size)=owner.make_memory_entry(&request).unwrap();assert_eq!(size,0x5000);
    let mut map=vec![0;84];for (at,val) in [(24,1u32),(28,port),(52,size),(60,1),(72,3),(76,3),(80,0)] {map[at..at+4].copy_from_slice(&val.to_le_bytes());}
    let mut wide=vec![0;100];
    for (at,val) in [(20,4811u32),(24,1),(28,port),(56,size),(64,4095),(72,1),(88,3),(92,3),(96,2)] {wide[at..at+4].copy_from_slice(&val.to_le_bytes());}
    wide[68]=1;assert_eq!(owner.map_request(&wide),Err(4));wide[68]=0;
    let wide_addr=owner.map_request(&wide).unwrap();owner.put(wide_addr,b"named")?;
    let a=owner.map_request(&map).unwrap();assert_eq!(owner.read(a,5)?,b"named");let b=owner.map_request(&map).unwrap();owner.fork_process()?;let mut guest=owner.siblings.pop().unwrap();owner.put(a,b"event")?;
    assert_eq!(guest.read(b,5)?,b"event");assert_eq!(owner.purge_control(a,0,1),Ok(0));assert_eq!(guest.purge_control(b,1,0),Ok(1));
    assert_eq!(guest.purge_control(b,2,0),Ok(0));assert_eq!(owner.purge_control(a,1,0),Ok(2));assert_eq!(owner.read(a,5)?,[0;5]);Ok(())
}
