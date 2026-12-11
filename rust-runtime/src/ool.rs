use crate::machine::Machine;
use anyhow::{Result, ensure};
use icicle_vm::cpu::mem::{MemoryMapping, perm};
use std::rc::Rc;

#[derive(Clone)]
pub(crate) enum Transfer {
    Bytes(Rc<[u8]>),
    Sparse { len: u32, spans: Rc<[(u32, Span)]> },
}
#[derive(Clone)]
pub(crate) enum Span {
    Bytes(Vec<u8>),
    Fill(u8, u32),
}
impl Transfer {
    pub fn capture(m: &mut Machine, addr: u32, len: u32) -> Result<Self> {
        let start = u64::from(addr);
        let end = start + u64::from(len);
        ensure!(end <= 1u64 << 32, "out-of-line address overflow");
        if len < 16384 {
            return Ok(Self::Bytes(m.read(addr, len as usize)?.into()));
        }
        let mut cursor = start;
        let mut spans = Vec::new();
        while cursor < end {
            let (_, hi, map) =
                m.vm.cpu
                    .mem
                    .mapping
                    .get_with_range(cursor)
                    .ok_or_else(|| anyhow::anyhow!("unmapped out-of-line memory"))?;
            let count = (hi.min(end - 1) - cursor + 1) as u32;
            let span = match map {
                MemoryMapping::Unallocated(entry) => {
                    ensure!(
                        entry.perm & perm::READ != 0,
                        "unreadable out-of-line memory"
                    );
                    (entry.value != 0).then_some(Span::Fill(entry.value, count))
                }
                _ => {
                    let bytes = m.read(cursor as u32, count as usize)?;
                    bytes.iter().any(|v| *v != 0).then_some(Span::Bytes(bytes))
                }
            };
            if let Some(span) = span {
                spans.push(((cursor - start) as u32, span));
            }
            cursor += u64::from(count);
        }
        Ok(Self::Sparse {
            len,
            spans: spans.into(),
        })
    }
    pub fn len(&self) -> u32 {
        match self {
            Self::Bytes(bytes) => bytes.len() as u32,
            Self::Sparse { len, .. } => *len,
        }
    }
    pub fn copy_out(&self, m: &mut Machine) -> Result<u32> {
        let size = self.len();
        if size == 0 {
            return Ok(0);
        }
        let dst = m.allocate(size, 3)?;
        let result = (|| -> Result<()> {
            match self {
                Self::Bytes(bytes) => m.put(dst, bytes)?,
                Self::Sparse { spans, .. } => {
                    for (off, span) in spans.iter() {
                        match span {
                            Span::Bytes(b) => m.put(dst + off, b)?,
                            Span::Fill(value, n) => {
                                m.vm.cpu
                                    .mem
                                    .fill_mem(u64::from(dst + off), u64::from(*n), *value)
                                    .map_err(|e| anyhow::anyhow!("out-of-line fill: {e:?}"))?
                            }
                        }
                    }
                }
            };
            Ok(())
        })();
        if let Err(e) = result {
            m.vm.cpu
                .mem
                .unmap_memory_len(dst.into(), u64::from(size).next_multiple_of(4096));
            return Err(e);
        }
        Ok(dst)
    }
}
