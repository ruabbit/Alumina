use icicle_vm::cpu::mem::{IoMemory, MemError, MemResult};
use std::{cell::RefCell, rc::Rc};
pub type Backing = Rc<SharedBytes>;
#[derive(Default)]
pub struct SharedBytes {
    bytes: RefCell<Vec<u8>>,
    #[cfg(target_os = "macos")]
    readback: RefCell<Option<crate::gli::Readback>>,
    version: std::cell::Cell<u64>,
}
impl SharedBytes {
    pub fn new(bytes: Vec<u8>) -> Backing {Rc::new(Self { bytes: RefCell::new(bytes), ..Default::default() })}
    pub fn version(&self) -> u64 {self.version.get()}
    pub fn len(&self) -> usize { self.bytes.borrow().len() }
    #[cfg(target_os = "macos")]
    pub fn defer_readback(&self, readback: crate::gli::Readback) {
        self.readback.replace(Some(readback));
        self.version.set(self.version.get().wrapping_add(1));
    }
    /// Records another write into a target whose read is still pending.
    #[cfg(target_os = "macos")]
    pub fn bump_unissued_readback(&self) -> bool {
        let pending = self.readback.borrow().as_ref().is_some_and(|r| !r.issued());
        if pending { self.version.set(self.version.get().wrapping_add(1)); }
        pending
    }
    /// Starts the async GPU -> PBO readback for a deferred draw target without blocking on CPU copy.
    /// If PBO allocation fails while the owning context is valid, synchronously materializes pixels
    /// while preserving row padding and clears the pending readback.
    #[cfg(target_os = "macos")]
    pub fn issue_or_materialize_readback(&self) -> crate::gli::IssueOutcome {
        let mut slot = self.readback.borrow_mut();
        let Some(readback) = slot.as_mut() else {
            return crate::gli::IssueOutcome::MaterializedSync;
        };
        let outcome = readback.issue_or_materialize(&self.bytes);
        if matches!(outcome, crate::gli::IssueOutcome::MaterializedSync) {
            *slot = None;
        }
        outcome
    }
    /// Returns true if this backing currently holds a deferred readback tied to `ctx`.
    #[cfg(target_os = "macos")]
    pub fn has_readback_for_context(&self, ctx: *mut std::ffi::c_void) -> bool {
        self.readback.borrow().as_ref().is_some_and(|r| r.context() == ctx)
    }
    /// Returns true if this backing currently holds any deferred readback.
    #[cfg(target_os = "macos")]
    pub fn has_readback(&self) -> bool {
        self.readback.borrow().is_some()
    }
    /// Materialize any deferred GL readback on a normal observation path.
    /// On context bind failure, returns `Err` and preserves the deferred readback
    /// intact (including any issued PBO) so callers can observe failure and retry.
    pub fn try_materialize(&self) -> anyhow::Result<()> {
        #[cfg(target_os = "macos")]
        {
            let mut slot = self.readback.borrow_mut();
            let Some(readback) = slot.as_mut() else {
                return Ok(());
            };
            readback.try_copy_into(&mut self.bytes.borrow_mut())?;
            *slot = None;
        }
        Ok(())
    }
    /// Termination-only cleanup invoked exclusively when the owning CGL context is
    /// being destroyed (`Platform::drop` -> `readback::finish_context`). Materializes
    /// pixels if the context can still be bound; otherwise discards the readback with
    /// zero wrong-context GL operations and explicit discard logging/accounting.
    #[cfg(target_os = "macos")]
    pub fn finish_for_context_drop(&self) {
        let Some(mut readback) = self.readback.take() else {
            return;
        };
        let mut bytes = self.bytes.borrow_mut();
        if let Err(err) = readback.try_copy_into(&mut bytes) {
            readback.discard_for_destroyed_context(&err);
        }
    }
    /// Fallible normal-path immutable borrow. Preserves any deferred readback on error.
    pub fn try_borrow(&self) -> anyhow::Result<std::cell::Ref<'_, Vec<u8>>> {
        self.try_materialize()?;
        Ok(self.bytes.borrow())
    }
    /// Fallible normal-path mutable borrow. Refuses mutation and leaves both bytes and
    /// `version` untouched if deferred readback materialization fails.
    pub fn try_borrow_mut(&self) -> anyhow::Result<std::cell::RefMut<'_, Vec<u8>>> {
        self.try_materialize()?;
        self.version.set(self.version.get().wrapping_add(1));
        Ok(self.bytes.borrow_mut())
    }
    /// Borrow disjoint IOSurface metadata header bytes (`metadata + 8..20`, strictly
    /// outside pixel range `0..bytes <= metadata`) without touching deferred pixel readback.
    pub fn borrow_metadata(&self) -> std::cell::Ref<'_, Vec<u8>> {
        self.bytes.borrow()
    }
    /// Mutably borrow disjoint IOSurface metadata header bytes (`metadata + 8..20`)
    /// without touching deferred pixel readback or pixel version.
    pub fn borrow_metadata_mut(&self) -> std::cell::RefMut<'_, Vec<u8>> {
        self.bytes.borrow_mut()
    }
    pub fn borrow(&self) -> std::cell::Ref<'_, Vec<u8>> {
        self.try_borrow()
            .expect("SharedBytes::borrow: failed to materialize deferred GL readback")
    }
    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, Vec<u8>> {
        self.try_borrow_mut()
            .expect("SharedBytes::borrow_mut: failed to materialize deferred GL readback")
    }
}
pub struct Shm {pub data:Backing,pub mode:u32,pub len:std::cell::Cell<u32>}
impl Shm{pub fn new(mode:u32,mut bytes:Vec<u8>)->Rc<Self>{let len=bytes.len();bytes.resize(len.next_multiple_of(4096),0);Rc::new(Self{mode,data:SharedBytes::new(bytes),len:std::cell::Cell::new(len as u32)})}}
#[derive(Clone)]
pub struct SharedMap {
    pub base: u32,
    pub offset: usize,
    pub prot: u32,
    pub data: Backing,
}
impl SharedMap {
    fn range(&self, addr: u64, n: usize) -> MemResult<std::ops::Range<usize>> {
        let offset = addr
            .checked_sub(self.base.into())
            .and_then(|v| usize::try_from(v).ok())
            .and_then(|v| v.checked_add(self.offset))
            .ok_or(MemError::Unmapped)?;
        let end = offset.checked_add(n).ok_or(MemError::Unmapped)?;
        Ok(offset..end)
    }
}
impl IoMemory for SharedMap {
    fn read(&mut self, addr: u64, out: &mut [u8]) -> MemResult<()> {
        if self.prot & 1 == 0 {
            return Err(MemError::ReadViolation);
        }
        let r = self.range(addr, out.len())?;
        let data = self.data.try_borrow().map_err(|_| MemError::ReadViolation)?;
        out.copy_from_slice(data.get(r).ok_or(MemError::Unmapped)?);
        Ok(())
    }
    fn write(&mut self, addr: u64, input: &[u8]) -> MemResult<()> {
        if self.prot & 2 == 0 {
            return Err(MemError::WriteViolation);
        }
        let r = self.range(addr, input.len())?;
        let mut data = self
            .data
            .try_borrow_mut()
            .map_err(|_| MemError::WriteViolation)?;
        data.get_mut(r)
            .ok_or(MemError::Unmapped)?
            .copy_from_slice(input);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separate_guest_addresses_share_bytes_and_apply_protection() {
        let data = SharedBytes::new(vec![0; 8192]);
        let mut writer = SharedMap {
            base: 0x1000,
            offset: 4096,
            prot: 3,
            data: data.clone(),
        };
        let mut reader = SharedMap {
            base: 0x3000,
            offset: 0,
            prot: 1,
            data,
        };
        writer.write(0x1004, b"data").unwrap();
        let mut dst = [0; 4];
        reader.read(0x4004, &mut dst).unwrap();
        assert_eq!(&dst, b"data");
        assert!(reader.write(0x4004, b"bad").is_err());
        assert!(writer.read(0xfff, &mut dst).is_err());
    }
}
