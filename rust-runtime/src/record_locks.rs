use crate::{files::OpenFile, machine::Machine, threads::Wait};

const READ: i16 = 1;
const UNLOCK: i16 = 2;
const WRITE: i16 = 3;
const EOF: u64 = 1 << 63;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordLock {
    start: u64,
    end: u64,
    kind: i16,
    pid: u32,
}
impl RecordLock {
    fn decode(data: &[u8], position: usize, size: u64, pid: u32) -> Result<Self, u32> {
        let kind = i16::from_le_bytes(data[20..22].try_into().unwrap());
        let whence = i16::from_le_bytes(data[22..24].try_into().unwrap());
        let base = match whence {
            0 => 0,
            1 => position as i128,
            2 => size.into(),
            _ => return Err(22),
        };
        let offset = base + i128::from(i64::from_le_bytes(data[..8].try_into().unwrap()));
        let length = i128::from(i64::from_le_bytes(data[8..16].try_into().unwrap()));
        let (start, end) = match length.cmp(&0) {
            std::cmp::Ordering::Less => (offset + length, offset),
            std::cmp::Ordering::Equal => (offset, EOF.into()),
            std::cmp::Ordering::Greater => (offset, offset + length),
        };
        if !matches!(kind, READ | WRITE | UNLOCK) || start < 0 || end > EOF.into() || start >= end {
            return Err(22);
        }
        Ok(Self {
            start: start as u64,
            end: end as u64,
            kind,
            pid,
        })
    }
    fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
    fn conflict(self, locks: &[Self]) -> Option<Self> {
        locks
            .iter()
            .copied()
            .filter(|r| {
                r.pid != self.pid
                    && self.kind != UNLOCK
                    && (r.kind == WRITE || self.kind == WRITE)
                    && self.overlaps(*r)
            })
            .min_by_key(|r| r.start)
    }
    fn apply(self, locks: &mut Vec<Self>) -> bool {
        if self.conflict(locks).is_some() {
            return false;
        }
        let mut next = Vec::with_capacity(locks.len() + 1);
        for r in locks.drain(..) {
            if r.pid != self.pid || !self.overlaps(r) {
                next.push(r);
                continue;
            }
            if r.start < self.start {
                next.push(Self {
                    end: self.start,
                    ..r
                });
            }
            if self.end < r.end {
                next.push(Self {
                    start: self.end,
                    ..r
                });
            }
        }
        if self.kind != UNLOCK {
            next.push(self);
        }
        *locks = next;
        true
    }
    pub fn try_acquire(self, file: &OpenFile) -> bool {
        file.node
            .as_ref()
            .is_some_and(|n| self.apply(&mut n.borrow_mut().record_locks))
    }
    pub fn release(file: &OpenFile, pid: u32) {
        if let Some(node) = &file.node {
            node.borrow_mut().record_locks.retain(|r| r.pid != pid);
        }
    }
}
impl Machine {
    pub fn record_lock(&mut self, fd: u32, cmd: u32, ptr: u32) -> Result<(), u32> {
        let file = self.files.open.get(&fd).cloned().ok_or(9u32)?;
        let node = file.node.as_ref().ok_or(9u32)?;
        if !matches!(node.borrow().meta[1].as_str(), Some("f" | "d")) {
            return Err(9);
        }
        let mut data = self.read(ptr, 24).map_err(|_| 14u32)?;
        let req = RecordLock::decode(
            &data,
            file.pos.get(),
            node.borrow().meta[4].as_u64().unwrap_or(0),
            self.process.pid,
        )?;
        if cmd == 7 {
            if let Some(r) = req.conflict(&node.borrow().record_locks) {
                data[..8].copy_from_slice(&r.start.to_le_bytes());
                data[8..16].copy_from_slice(
                    &(if r.end == EOF { 0 } else { r.end - r.start }).to_le_bytes(),
                );
                data[16..20].copy_from_slice(&r.pid.to_le_bytes());
                data[20..22].copy_from_slice(&r.kind.to_le_bytes());
                data[22..24].fill(0);
            } else {
                data[20..22].copy_from_slice(&UNLOCK.to_le_bytes());
            }
            return self.put(ptr, &data).map_err(|_| 14);
        }
        let mode = file.flags.get() & 3;
        if (req.kind == READ && mode == 1) || (req.kind == WRITE && mode == 0) {
            return Err(9);
        }
        if !req.try_acquire(&file) {
            if cmd == 8 {
                return Err(35);
            }
            self.block_io(Wait::RecordLock(fd, req));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_directory_supports_shared_record_locks() -> anyhow::Result<()> {
        let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &spec, "/caller", false)?;
        let mut file = OpenFile::new("/", 0);
        file.node = m.pack.node("/");
        let fd = m.files.insert(std::rc::Rc::new(file), 0).unwrap();
        let ptr = m.allocate(24, 3)?;
        let mut flock = [0; 24];
        flock[20..22].copy_from_slice(&READ.to_le_bytes());
        m.put(ptr, &flock)?;
        assert_eq!(m.record_lock(fd, 9, ptr), Ok(()));

        let owner = m.process.pid;
        m.process.pid += 1;
        flock[20..22].copy_from_slice(&WRITE.to_le_bytes());
        m.put(ptr, &flock)?;
        assert_eq!(m.record_lock(fd, 7, ptr), Ok(()));
        let reply = m.read(ptr, 24)?;
        assert_eq!(&reply[16..20], &owner.to_le_bytes());
        assert_eq!(&reply[20..22], &READ.to_le_bytes());
        m.put(ptr, &flock)?;
        assert_eq!(m.record_lock(fd, 8, ptr), Err(9));

        m.process.pid = owner;
        flock[20..22].copy_from_slice(&UNLOCK.to_le_bytes());
        m.put(ptr, &flock)?;
        assert_eq!(m.record_lock(fd, 8, ptr), Ok(()));
        assert!(m.pack.node("/").unwrap().borrow().record_locks.is_empty());
        Ok(())
    }

    #[test]
    fn overlapping_owners_and_partial_unlock() {
        let mut locks = vec![];
        let first = RecordLock {
            start: 0,
            end: EOF,
            kind: READ,
            pid: 11,
        };
        let other = RecordLock {
            start: 10,
            end: 20,
            kind: WRITE,
            pid: 22,
        };
        assert!(first.apply(&mut locks));
        assert!(!other.apply(&mut locks));
        assert!(
            RecordLock {
                start: 10,
                end: 20,
                kind: UNLOCK,
                ..first
            }
            .apply(&mut locks)
        );
        assert!(other.apply(&mut locks));
        assert_eq!(
            RecordLock {
                kind: WRITE,
                ..first
            }
            .conflict(&locks),
            Some(other)
        );
        assert!(
            !RecordLock {
                start: 19,
                end: 21,
                ..other
            }
            .apply(&mut locks)
        );
    }
}
