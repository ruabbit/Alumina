use icicle_vm::cpu::mem::{Mmu, perm};
use std::ops::Range;

#[derive(Clone)]
pub struct Object {
    ranges: Vec<Range<u64>>,
    state: u32,
}
#[derive(Clone, Default)]
pub struct Purgeable(Vec<Object>);
impl Purgeable {
    pub fn add(&mut self, start: u32, size: u32) {
        if size > 0 {
            let base = u64::from(start);
            self.0.push(Object {
                ranges: vec![base..base + u64::from(size).next_multiple_of(4096)],
                state: 0,
            });
        }
    }
    pub fn remove(&mut self, start: u64, len: u64) {
        let end = start + len;
        for obj in &mut self.0 {
            if !obj.ranges.iter().any(|r| start < r.end && end > r.start) {
                continue;
            }
            let mut next = vec![];
            for r in obj.ranges.drain(..) {
                if start >= r.end || end <= r.start {
                    next.push(r);
                    continue;
                }
                if r.start < start {
                    next.push(r.start..start);
                }
                if end < r.end {
                    next.push(end..r.end);
                }
            }
            obj.ranges = next;
        }
        self.0.retain(|obj| !obj.ranges.is_empty());
    }
    pub fn control(
        &mut self,
        mem: &mut Mmu,
        addr: u32,
        control: u32,
        state: u32,
    ) -> Result<u32, u32> {
        let discard = |mem: &mut Mmu, obj: &mut Object| -> Result<(), u32> {
            for r in &obj.ranges {
                for page in r.clone().step_by(4096) {
                    mem.write_bytes_large(page, &[0; 4096], perm::NONE)
                        .map_err(|_| 1u32)?;
                }
            }
            obj.state = 2;
            Ok(())
        };
        if control == 2 {
            for obj in &mut self.0 {
                if obj.state == 1 {
                    discard(mem, obj)?;
                }
            }
            return Ok(0);
        }
        if control > 1 {
            return Err(4);
        }
        let addr = u64::from(addr);
        let Some(obj) = self
            .0
            .iter_mut()
            .find(|obj| obj.ranges.iter().any(|range| range.contains(&addr)))
        else {
            return Err(if mem.mapping.get(addr).is_some() {
                4
            } else {
                1
            });
        };
        let previous = obj.state;
        if control == 0 {
            match state & 3 {
                0 => obj.state = 0,
                1 if previous != 2 => obj.state = 1,
                1 => {}
                2 => discard(mem, obj)?,
                _ => return Err(4),
            }
        }
        Ok(previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use icicle_vm::cpu::mem::Mapping;
    #[test]
    fn discard_only_volatile_pages_still_in_the_object() {
        let mut memory = Mmu::default();
        let mut objects = Purgeable::default();
        assert!(memory.map_memory_len(
            0x1000,
            3 * 4096,
            Mapping {
                perm: perm::READ | perm::WRITE | perm::INIT,
                value: 7
            }
        ));
        objects.add(0x1000, 3 * 4096);
        objects.remove(0x2000, 4096);
        assert_eq!(objects.control(&mut memory, 0x1000, 0, 1), Ok(0));
        assert_eq!(objects.control(&mut memory, 0, 2, 0), Ok(0));
        assert_eq!(objects.control(&mut memory, 0x3000, 1, 0), Ok(2));
        assert_eq!(memory.read::<1>(0x1000, perm::READ).unwrap(), [0]);
        assert_eq!(memory.read::<1>(0x2000, perm::READ).unwrap(), [7]);
        assert_eq!(memory.read::<1>(0x3000, perm::READ).unwrap(), [0]);
    }
}
