use crate::machine::Machine;
use anyhow::Result;
const RETURNED: u32 = 0x80000000;
struct Attributes {
    mask: [u32; 5],
    known: [u32; 5],
    actual: [u32; 5],
    fixed: Vec<u8>,
    strings: Vec<(usize, Vec<u8>)>,
}
impl Attributes {
    fn field(&mut self, g: usize, bit: u32, bytes: &[u8]) {
        self.known[g] |= bit;
        if self.mask[g] & bit != 0 {
            self.actual[g] |= bit;
            self.fixed.extend(bytes);
        }
    }
    fn string(&mut self, g: usize, bit: u32, value: &str) {
        let base = self.fixed.len();
        self.field(g, bit, &[0; 8]);
        if self.mask[g] & bit != 0 {
            let mut s = value.as_bytes().to_vec();
            s.push(0);
            self.strings.push((base, s));
        }
    }
    fn finish(mut self, options: u32, capacity: usize) -> Option<Vec<u8>> {
        let ret = self.mask[0] & RETURNED != 0;
        if (0..5).any(|g| self.mask[g] & !self.known[g] != 0) && (!ret || options & 8 != 0) {
            return None;
        }
        if ret {
            for (i, v) in self.actual.iter().enumerate() {
                self.fixed[4 + 4 * i..8 + 4 * i].copy_from_slice(&v.to_le_bytes());
            }
        }
        for (base, bytes) in self.strings {
            let delta = (self.fixed.len() - base) as u32;
            self.fixed[base..base + 4].copy_from_slice(&delta.to_le_bytes());
            self.fixed[base + 4..base + 8].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            self.fixed.extend(bytes);
            self.fixed.resize(self.fixed.len().next_multiple_of(4), 0);
        }
        let count = self.fixed.len().min(capacity);
        let size = if options & 4 != 0 {
            self.fixed.len()
        } else {
            count
        };
        self.fixed[..4].copy_from_slice(&(size as u32).to_le_bytes());
        self.fixed.truncate(count);
        Some(self.fixed)
    }
}
impl Machine {
    pub fn attributes(&mut self, is_fd: bool, args: [u32; 5]) -> Result<u32> {
        let [item, list, out, cap, options] = args;
        if self.u32(list)? != 5 || options & !15 != 0 {
            return Ok(22);
        }
        if cap < 4 {
            return Ok(34);
        }
        let mut mask = [0; 5];
        for (i, n) in mask.iter_mut().enumerate() {
            *n = self.u32(list + 4 + 4 * i as u32)?;
        }
        let (path, meta, flags, times, owner, ino) = if is_fd {
            let Some(fd) = self.files.open.get(&item) else {
                return Ok(9);
            };
            let Some(n) = &fd.node else {
                return Ok(22);
            };
            let n = n.borrow();
            (
                n.meta[0].as_str().unwrap_or(&fd.name).to_owned(),
                n.meta.clone(),
                n.flags,
                n.times,
                n.owner,
                n.inode,
            )
        } else {
            let raw = self.string(item)?;
            let name = self.process.path(&raw);
            let name = if options & 1 != 0 && name != "/" {
                match self.pack.leaf(&name) {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                }
            } else {
                self.pack.resolve(&name)?
            };
            let Some(meta) = self.pack.raw(&name) else {
                return Ok(2);
            };
            let (flags, times, owner) = self
                .pack
                .node_at(name.clone())
                .map_or((0, None, [0, 0]), |n| {
                    (n.borrow().flags, n.borrow().times, n.borrow().owner)
                });
            let Some(ino) = self.pack.file_id(&name) else {return Ok(2);};
            (name, meta, flags, times, owner, ino)
        };
        let kind = match meta[1].as_str() {
            Some("f") => 1u32,
            Some("d") => 2,
            Some("c") => 4,
            Some("l") => 5,
            Some("s") => 6,
            Some("p") => 7,
            _ => 0,
        };
        let directory = kind == 2;
        mask[if directory { 3 } else { 2 }] = 0;
        let volume = mask[1] != 0;
        let returned = mask[0] & RETURNED != 0;
        if options & 8 != 0 && !returned
            || volume && (mask[1] & RETURNED == 0 || mask[2..].iter().any(|v| *v != 0))
        {
            return Ok(22);
        }
        let mut a = Attributes {
            mask,
            known: [RETURNED, 0, 0, 0, 0],
            actual: [if returned { RETURNED } else { 0 }, 0, 0, 0, 0],
            fixed: vec![0; if returned { 24 } else { 4 }],
            strings: vec![],
        };
        let data = self.pack.on_data_volume(&path);
        let mount = if data { "/private/var" } else { "/" };
        let label = if data { "Data" } else { "System" };
        let disk = if data { 2u32 } else { 1 };
        let parent = path
            .rsplit_once('/')
            .map(|p| p.0)
            .filter(|p| !p.is_empty())
            .unwrap_or("/");
        let parent = self.pack.file_id(if parent.is_empty() {"/"} else {parent}).unwrap_or(2);
        let mode = meta[2].as_u64().unwrap_or(0) as u32;
        let [access, modified, changed, created] =
            times.unwrap_or_else(|| crate::pack::file_times(&meta));
        let size = match kind {
            1 => meta[4].as_u64().unwrap_or(0),
            5 => meta[4].as_str().map_or(0, |v| v.len() as u64),
            _ => 0,
        };
        let basename = path
            .rsplit('/')
            .next()
            .filter(|p| !p.is_empty())
            .unwrap_or("/");
        a.string(0, 1, if volume { label } else { basename });
        for (bit, v) in [
            (2, disk.to_le_bytes().to_vec()),
            (4, [disk.to_le_bytes(), 17u32.to_le_bytes()].concat()),
            (8, (if volume { 0 } else { kind }).to_le_bytes().to_vec()),
            (16, 16u32.to_le_bytes().to_vec()),
            (32, ino.to_le_bytes().to_vec()),
            (64, ino.to_le_bytes().to_vec()),
            (128, parent.to_le_bytes().to_vec()),
            (256, vec![0; 4]),
        ] {
            a.field(0, bit, &v);
        }
        for (bit, time) in [
            (512, created),
            (1024, modified),
            (2048, changed),
            (4096, access),
        ] {
            a.field(0, bit, &time.to_le_bytes());
        }
        a.field(0, 8192, &[0; 8]);
        a.field(0, 16384, &[0; 32]);
        let (uid, gid) = self
            .threads
            .identity
            .unwrap_or((self.process.uid, self.process.gid));
        let user_access = if uid == 0 {
            if directory || mode & 0o111 != 0 {
                7
            } else {
                6
            }
        } else if uid == owner[0] {
            (mode >> 6) & 7
        } else if gid == owner[1] || self.process.groups.contains(&owner[1]) {
            (mode >> 3) & 7
        } else {
            mode & 7
        };
        for (bit, v) in [
            (32768, owner[0]),
            (65536, owner[1]),
            (0x20000, mode & 4095),
            (0x40000, flags),
            (0x200000, user_access),
        ] {
            a.field(0, bit, &v.to_le_bytes());
        }
        a.field(0, 0x2000000, &ino.to_le_bytes());
        a.field(0, 0x4000000, &parent.to_le_bytes());
        a.string(0, 0x8000000, &path);
        a.field(0, 0x10000000, &created.to_le_bytes());
        if volume {
            for (bit, v) in [(1, 17u32), (2, 0x482b)] {
                a.field(1, bit, &v.to_le_bytes());
            }
            for (bit, v) in [
                (4, 1u64 << 32),
                (8, 1 << 31),
                (16, 1 << 31),
                (32, 4096),
                (64, 4096),
            ] {
                a.field(1, bit, &v.to_le_bytes());
            }
            a.field(1, 128, &65536u32.to_le_bytes());
            if mask[1] & 0x700 != 0 {
                let (f, d) = self.pack.volume_counts(data);
                for (bit, v) in [(256, f + d), (512, f), (1024, d)] {
                    a.field(1, bit, &v.to_le_bytes());
                }
            }
            a.field(1, 2048, &u32::MAX.to_le_bytes());
            a.string(1, 4096, mount);
            a.string(1, 8192, label);
            a.field(1, 16384, &(if data { 0u32 } else { 0x4000 }).to_le_bytes());
            a.string(
                1,
                32768,
                if data {
                    "/dev/disk0s1s2"
                } else {
                    "/dev/disk0s1s1"
                },
            );
            a.field(1, 65536, &u64::MAX.to_le_bytes());
            let capabilities = [0x302u32, 0x4202, 0, 0, 0x302, 0x4202, 0, 0];
            a.field(1, 0x20000, &capabilities.map(u32::to_le_bytes).concat());
            let uuid = [
                126,
                17,
                161,
                222,
                0,
                5,
                78,
                0,
                128,
                0,
                0,
                0,
                0,
                0,
                0,
                if data { 3 } else { 2 },
            ];
            a.field(1, 0x40000, &uuid);
            let bitmap = [0x9e27ffffu32, 0xc007ffff, 7, 0x362f, 0]
                .map(u32::to_le_bytes)
                .concat();
            a.field(1, 0x40000000, &bitmap.repeat(2));
            a.field(1, RETURNED, &[]);
        }
        if directory {
            a.field(2, 1, &2u32.to_le_bytes());
            if mask[2] & 2 != 0 {
                a.field(2, 2, &(self.pack.list(&path).len() as u32).to_le_bytes());
            }
            a.field(2, 4, &u32::from(path == mount).to_le_bytes());
        } else {
            let alloc = size.next_multiple_of(4096);
            a.field(3, 1, &1u32.to_le_bytes());
            a.field(3, 2, &size.to_le_bytes());
            a.field(3, 4, &alloc.to_le_bytes());
            a.field(3, 8, &4096u32.to_le_bytes());
            a.field(3, 32, &0u32.to_le_bytes());
            for (bit, v) in [(512, size), (1024, alloc), (4096, 0), (8192, 0)] {
                a.field(3, bit, &v.to_le_bytes());
            }
        }
        let Some(bytes) = a.finish(options, cap as usize) else {
            return Ok(22);
        };
        self.put(out, &bytes)?;
        Ok(0)
    }
}

impl Machine {
    pub fn extended_attribute(
        &mut self,
        id: i32,
        [file, key, ptr, size, position, flags]: [u32; 6],
    ) -> Result<u32, u32> {
        let list = id >= 240;
        let remove = matches!(id, 238 | 239);
        let options = if list {
            size
        } else if remove {
            ptr
        } else {
            flags
        };
        if options & !7 != 0 || options & 6 == 6 {
            return Err(22);
        }
        let node = if id & 1 != 0 {
            self.files
                .open
                .get(&file)
                .ok_or(9u32)?
                .node
                .clone()
                .ok_or(45u32)?
        } else {
            let raw = self.string(file).map_err(|_| 14u32)?;
            let path = self.process.path(&raw);
            if options & 1 != 0 && path != "/" {
                self.pack.node_at(self.pack.leaf(&path)?)
            } else {
                self.pack.node(&path)
            }
            .ok_or(2u32)?
        };
        let mut vnode = node.borrow_mut();
        let attrs = &mut vnode.xattrs;
        if list {
            let names: Vec<u8> = attrs.keys().flat_map(|s| s.bytes().chain([0])).collect();
            if key != 0 {
                if (ptr as usize) < names.len() {
                    return Err(34);
                }
                self.put(key, &names).map_err(|_| 14u32)?;
            }
            return Ok(names.len() as u32);
        }
        let name = self.string(key).map_err(|_| 14u32)?;
        if name.is_empty() || name.len() > 127 || name.contains('/') {
            return Err(22);
        }
        if remove {
            return attrs.remove(&name).map(|_| 0).ok_or(93u32);
        }
        if position != 0 && name != "com.apple.ResourceFork" {
            return Err(22);
        }
        if id <= 235 {
            let value = attrs
                .get(&name)
                .ok_or(93u32)?
                .get(position as usize..)
                .unwrap_or_default();
            if ptr != 0 {
                if (size as usize) < value.len() {
                    return Err(34);
                }
                self.put(ptr, value).map_err(|_| 14u32)?;
            }
            return Ok(value.len() as u32);
        }
        let exists = attrs.contains_key(&name);
        if options & 2 != 0 && exists {
            return Err(17);
        }
        if options & 4 != 0 && !exists {
            return Err(93);
        }
        let end = position
            .checked_add(size)
            .filter(|n| *n <= 64 << 20)
            .ok_or(27u32)? as usize;
        let data = self.read(ptr, size as usize).map_err(|_| 14u32)?;
        if position == 0 {
            attrs.insert(name, data);
        } else {
            let dest = attrs.entry(name).or_default();
            dest.resize(dest.len().max(end), 0);
            dest[position as usize..end].copy_from_slice(&data);
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{macho::map, pack::Pack};
    use std::path::Path;

    #[test]
    fn getattrlist_useraccess_evaluates_vnode_owner_group_and_root_exec() -> Result<()> {
        let mut m = Machine::empty(
            Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            false,
        )?;
        map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        let dir = m.pack.create("/dir", "d", 0o700).unwrap();
        dir.borrow_mut().owner = [501, 501];
        let file = m.pack.create("/dir/file", "f", 0o640).unwrap();
        file.borrow_mut().owner = [501, 20];
        let attrlist = [5u32, 0x200000, 0, 0, 0, 0]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        m.put(0x2000, &attrlist)?;
        let query = |m: &mut Machine, path: &[u8]| -> Result<u32> {
            m.put(0x2100, path)?;
            assert_eq!(m.attributes(false, [0x2100, 0x2000, 0x2200, 64, 0])?, 0);
            assert_eq!(m.u32(0x2200)?, 8);
            m.u32(0x2204)
        };
        m.process.uid = 501;
        m.process.gid = 501;
        m.process.groups = vec![501];
        assert_eq!(query(&mut m, b"/dir\0")?, 7);
        assert_eq!(query(&mut m, b"/dir/file\0")?, 6);

        m.process.uid = 502;
        m.process.gid = 20;
        m.process.groups = vec![20];
        assert_eq!(query(&mut m, b"/dir/file\0")?, 4);

        m.process.gid = 502;
        m.process.groups = vec![502, 20];
        assert_eq!(query(&mut m, b"/dir/file\0")?, 4);

        m.process.groups = vec![502];
        assert_eq!(query(&mut m, b"/dir/file\0")?, 0);

        m.process.uid = 0;
        m.process.gid = 0;
        assert_eq!(query(&mut m, b"/dir\0")?, 7);
        assert_eq!(query(&mut m, b"/dir/file\0")?, 6);

        m.threads.identity = Some((502, 502));
        assert_eq!(query(&mut m, b"/dir/file\0")?, 0);
        Ok(())
    }
}
