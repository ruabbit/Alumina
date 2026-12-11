use anyhow::{Context, Result, ensure};
use icicle_vm::cpu::{
    Cpu,
    mem::{Mapping, perm},
};

pub fn word(s: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        s.get(offset..offset + 4)
            .context("truncated Mach-O field")?
            .try_into()?,
    ))
}
pub(crate) fn arm_slice(bytes: &[u8]) -> Result<&[u8]> {
    let magic = word(bytes, 0)?;
    if magic == 0xfeedface {
        return Ok(bytes);
    }
    ensure!(
        matches!(magic, 0xbebafeca | 0xcafebabe),
        "expected a 32-bit ARM Mach-O"
    );
    let n = |i| {
        word(bytes, i).map(|v| {
            if magic == 0xbebafeca {
                v.swap_bytes()
            } else {
                v
            }
        })
    };
    let count = n(4)? as usize;
    ensure!(count <= (bytes.len() - 8) / 20, "truncated FAT header");
    let mut best = None;
    let mut rank = 0;
    for a in (8..8 + count * 20).step_by(20) {
        if n(a)? != 12 {
            continue;
        }
        let sub = n(a + 4)? & 0xffffff;
        let score = match sub {
            9 => 3,
            6 => 2,
            0 => 1,
            _ => 0,
        };
        if score <= rank {
            continue;
        }
        let pos = n(a + 8)? as usize;
        let len = n(a + 12)? as usize;
        let align = n(a + 16)?;
        ensure!(
            align < 32 && pos >= 8 + count * 20 && pos % (1usize << align) == 0,
            "bad FAT slice"
        );
        let s = bytes.get(pos..pos + len).context("truncated FAT slice")?;
        ensure!(
            word(s, 4)? == 12 && word(s, 8)? & 0xffffff == sub,
            "FAT ARM subtype mismatch"
        );
        best = Some(s);
        rank = score;
    }
    best.context("no ARMv7 compatible Mach-O slice")
}
pub fn map(cpu: &mut Cpu, addr: u32, size: u64, prot: u32) -> Result<()> {
    ensure!(
        size > 0 && (addr as u64) + size <= 1 << 32,
        "invalid guest mapping"
    );
    let flags = perm::INIT | ((prot as u8 & 7) << 1);
    ensure!(
        cpu.mem.map_memory_len(
            addr.into(),
            size,
            Mapping {
                perm: flags,
                value: 0
            }
        ),
        "guest mapping collision at {addr:#010x}"
    );
    Ok(())
}
pub fn copy_in(cpu: &mut Cpu, addr: u32, data: &[u8], permission: u8) -> Result<()> {
    cpu.mem
        .write_bytes(addr.into(), data, permission)
        .map_err(|e| anyhow::anyhow!("guest write {addr:#010x}: {e:?}"))
}
pub struct Image {
    pub header: u32,
    pub entry: u32,
    pub flags: u32,
    pub dyld: Option<String>,
    pub minimum_ios: u32,
    /// Address and size of the first segment mapped read-execute (`__TEXT`).
    pub text: Option<(u32, u64)>,
}
pub fn load(cpu: &mut Cpu, bytes: &[u8]) -> Result<Image> {
    let b = arm_slice(bytes)?;
    ensure!(
        word(b, 0)? == 0xfeedface && word(b, 4)? == 12,
        "invalid ARM Mach-O"
    );
    let end = 28 + word(b, 20)? as usize;
    ensure!(end <= b.len(), "truncated load commands");
    let mut pos = 28;
    let (mut header, mut entry, mut flags, mut dyld) = (None, None, 0, None);
    let mut text = None;
    let mut main_offset = None;
    let mut text_file_bytes = 0;
    let mut minimum_ios = 0;
    for _ in 0..word(b, 16)? {
        let len = word(b, pos + 4)? as usize;
        ensure!(len >= 8 && pos + len <= end, "invalid load command");
        let c = &b[pos..pos + len];
        match word(c, 0)? {
            1 => {
                let addr = word(c, 24)?;
                let size = word(c, 28)? as u64;
                let off = word(c, 32)? as usize;
                let len = word(c, 36)? as usize;
                let prot = word(c, 44)?;
                ensure!(
                    len as u64 <= size && off + len <= b.len(),
                    "invalid Mach-O segment"
                );
                if off == 0 && len > 0 {
                    header = Some(addr)
                }
                if size > 0 && prot != 0 {
                    map(cpu, addr, size.next_multiple_of(4096), prot)?;
                    copy_in(cpu, addr, &b[off..off + len], perm::NONE)?;
                    if prot & 7 == 5 && text.is_none() {
                        text = Some((addr, size));
                        if off == 0 { text_file_bytes = len; }
                    }
                }
            }
            5 if word(c, 8)? == 1 && word(c, 12)? == 17 => {
                entry = Some(word(c, 76)?);
                flags = word(c, 80)?;
            }
            0x80000028 => { // LC_MAIN, used by dynamically linked iOS 6 executables.
                ensure!(len == 24 && main_offset.is_none(), "invalid LC_MAIN");
                main_offset = Some(u64::from_le_bytes(c[8..16].try_into()?));
            }
            0x25 => minimum_ios = word(c, 8)?,
            14 => {
                let start = word(c, 8)? as usize;
                let s = c.get(start..).context("invalid loader path")?;
                let n = s
                    .iter()
                    .position(|&b| b == 0)
                    .context("unterminated loader path")?;
                dyld = Some(std::str::from_utf8(&s[..n])?.to_owned());
            }
            _ => {}
        }
        pos += len;
    }
    ensure!(pos == end, "incorrect Mach-O command count");
    if let Some(offset) = main_offset {
        ensure!(dyld.is_some() && entry.is_none(), "LC_MAIN requires a dynamic executable");
        ensure!(offset < text_file_bytes as u64, "LC_MAIN entry outside executable text");
        entry = header.and_then(|addr| addr.checked_add(offset as u32));
    }
    Ok(Image {
        header: header.context("missing Mach-O header")?,
        entry: entry.context("missing Mach-O entry point")?,
        flags,
        dyld,
        minimum_ios,
        text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_incomplete_fat_tables_and_slices() {
        let mut b = vec![0; 28];
        b[..4].copy_from_slice(&0xcafebabeu32.to_be_bytes());
        b[4..8].copy_from_slice(&1u32.to_be_bytes());
        for n in 0..28 {
            assert!(arm_slice(&b[..n]).is_err());
        }
        b[8..12].copy_from_slice(&12u32.to_be_bytes());
        b[12..16].copy_from_slice(&9u32.to_be_bytes());
        b[16..20].copy_from_slice(&4096u32.to_be_bytes());
        b[20..24].copy_from_slice(&4096u32.to_be_bytes());
        assert!(arm_slice(&b).is_err());
    }
}
