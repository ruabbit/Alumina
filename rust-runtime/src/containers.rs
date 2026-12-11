use crate::{machine::Machine, process::ProcessFields};

impl ProcessFields {
    fn manages_containers(&self) -> bool {
        let Some(xml) = self
            .firmware_entitlements
            .as_deref()
            .and_then(|x| std::str::from_utf8(x).ok())
        else {
            return false;
        };
        let Ok(doc) = roxmltree::Document::parse(xml) else {
            return false;
        };
        let dict = doc.root_element();
        dict.has_tag_name("dict")
            && dict
                .children()
                .filter(|node| node.has_tag_name("key"))
                .any(|key| {
                    key.text() == Some("com.apple.private.security.container-manager")
                        && key
                            .next_sibling_element()
                            .is_some_and(|node| node.has_tag_name("true"))
                })
    }
}

impl Machine {
    // Each user argument occupies a 64-bit slot, even for 32-bit guest pointers.
    pub(crate) fn container_call(
        &mut self,
        operation: u32,
        args: u32,
        uid: u32,
    ) -> Result<(), u32> {
        let slot = |bytes: &[u8]| {
            u32::try_from(u64::from_le_bytes(bytes.try_into().unwrap())).map_err(|_| 22u32)
        };
        if operation == 13 {
            if !self.process.manages_containers() {
                return Err(1);
            }
            let data = self.read(args, 16).map_err(|_| 14u32)?;
            let id = self.string(slot(&data[..8])?).map_err(|_| 14u32)?;
            if id.is_empty() {
                return Err(22);
            }
            let path = slot(&data[8..])?;
            if path == 0 {
                self.world.container_paths.borrow_mut().remove(&id);
                return Ok(());
            }
            let path = self.string(path).map_err(|_| 14u32)?;
            if !path.starts_with('/') {
                return Err(22);
            }
            let path = self.pack.resolve(&path).map_err(|_| 40u32)?;
            let node = self.pack.stat(&path).ok_or(2u32)?;
            if node[1] != "d" {
                return Err(20);
            }
            self.world.container_paths.borrow_mut().insert(id, path);
            return Ok(());
        }
        let data = self.read(args, 24).map_err(|_| 14u32)?;
        let pid = slot(&data[..8])?;
        let buffer = slot(&data[8..16])?;
        let capacity = slot(&data[16..])? as usize;
        let subject = if pid == self.process.pid {
            self.process.clone()
        } else {
            self.world
                .records
                .borrow()
                .get(&pid)
                .map(|(p, _)| p.clone())
                .ok_or(3u32)?
        };
        if pid != self.process.pid
            && uid != 0
            && !self.process.manages_containers()
            && uid != subject.uid
        {
            return Err(1);
        }
        let id = subject.signing_id.as_deref().ok_or(2u32)?;
        let mut path = self
            .world
            .container_paths
            .borrow()
            .get(id)
            .ok_or(2u32)?
            .as_bytes()
            .to_vec();
        path.push(0);
        if capacity < path.len() {
            return Err(34);
        }
        self.put(buffer, &path).map_err(|_| 14u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, rc::Rc};
    #[test]
    fn verified_manager_registers_directory_and_process_reads_its_own_path() -> anyhow::Result<()> {
        let mut m = Machine::empty(
            crate::pack::Pack::empty(),
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/probe",
            false,
        )?;
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        m.pack.create("/container", "d", 0o700).unwrap();
        m.put(0x2200, b"app.id\0")?;
        m.put(0x2280, b"/container\0")?;
        m.put(0x2000, &[0x2200u64, 0x2280].map(u64::to_le_bytes).concat())?;
        assert_eq!(m.container_call(13, 0x2000, 0), Err(1));
        m.process.firmware_entitlements = Some(Rc::from(
            b"<dict><key>com.apple.private.security.container-manager</key><true/></dict>"
                .as_slice(),
        ));
        assert_eq!(m.container_call(13, 0x2000, 501), Ok(()));
        m.process.firmware_entitlements = None;
        let pid = m.process.pid;
        m.put(
            0x2000,
            &[u64::from(pid), 0x2300, 8].map(u64::to_le_bytes).concat(),
        )?;
        assert_eq!(m.container_call(4, 0x2000, 501), Err(2));
        m.process.signing_id = Some(Rc::from("app.id"));
        assert_eq!(m.container_call(4, 0x2000, 501), Err(34));
        m.put(0x2010, &128u64.to_le_bytes())?;
        assert_eq!(m.container_call(4, 0x2000, 501), Ok(()));
        assert_eq!(m.string(0x2300)?, "/container");
        Ok(())
    }
}
