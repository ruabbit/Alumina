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
    #[cfg(target_os = "macos")]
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
    #[cfg(target_os = "macos")]
    pub fn materialize(&self) {
        if self.readback.borrow().is_none() { return; }
        if let Some(readback) = self.readback.take() {
            readback.copy_into(&mut self.bytes.borrow_mut());
        }
    }
    pub fn borrow(&self) -> std::cell::Ref<'_, Vec<u8>> {
        #[cfg(target_os = "macos")]
        self.materialize();
        self.bytes.borrow()
    }
    pub fn borrow_mut(&self) -> std::cell::RefMut<'_, Vec<u8>> {
        #[cfg(target_os = "macos")]
        self.materialize();
        self.version.set(self.version.get().wrapping_add(1));
        self.bytes.borrow_mut()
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
        out.copy_from_slice(self.data.borrow().get(r).ok_or(MemError::Unmapped)?);
        Ok(())
    }
    fn write(&mut self, addr: u64, input: &[u8]) -> MemResult<()> {
        if self.prot & 2 == 0 {
            return Err(MemError::WriteViolation);
        }
        let r = self.range(addr, input.len())?;
        self.data
            .borrow_mut()
            .get_mut(r)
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
