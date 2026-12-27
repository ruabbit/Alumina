use crate::machine::Machine;

// Both N94 iOS 6 releases ship the same compiled com.apple.tccd profile.
// Its file-write and mach-lookup branches end in deny outside these matches.
fn writable(path: &str) -> bool {
    ["/private/var/mobile/Library/TCC", "/private/var/tmp/com.apple.tccd"]
        .iter().any(|base| path == *base || path.strip_prefix(base).is_some_and(|rest| rest.starts_with('/')))
}

fn permits(operation: &str, value: &str) -> bool {
    match operation {
        "file-read*" | "file-read-data" | "file-read-metadata" | "file-read-xattr" |
        "mach-bootstrap" | "signal" | "sysctl-read" => true,
        "mach-lookup" => matches!(value, "com.apple.SBUserNotification" | "com.apple.system.notification_center" |
            "com.apple.system.logger" | "com.apple.springboard.services" | "com.apple.springboard.backgroundappservices" |
            "com.apple.mobile.installd" | "com.apple.librariand"),
        "ipc-posix-shm" => value == "apple.shm.notification_center",
        "iokit-open" => value == "AppleMobileFileIntegrityUserClient",
        "network-outbound" => value == "/private/var/tmp/launchd/sock",
        "file-write*" | "file-write-create" | "file-write-data" | "file-write-flags" |
        "file-write-mode" | "file-write-mount" | "file-write-owner" | "file-write-setugid" |
        "file-write-times" | "file-write-unlink" | "file-write-unmount" | "file-write-xattr" => writable(value),
        _ => false,
    }
}

impl Machine {
    pub(crate) fn apply_named_profile(&mut self, args: u32) -> Result<(), u32> {
        let ptr = self.read(args, 8).map_err(|_| 14u32)?;
        let name = u32::try_from(u64::from_le_bytes(ptr.try_into().unwrap())).map_err(|_| 22u32)?;
        let name = self.copy_path(name)?;
        if self.process.tcc_profile || self.process.resolver_profile.is_some() { return Err(1); }
        if name == "mDNSResponder" {
            self.process.resolver_profile = Some(crate::mdns_profile::ResolverProfile::load(&mut self.pack)?);
            return Ok(());
        }
        if name != "com.apple.tccd" { return Err(78); }
        self.process.tcc_profile = true;
        Ok(())
    }

    // Guests exchange opaque, boot-local bearer tokens through TCC's XPC reply.
    // The class represents a privacy service, never a host or guest filesystem grant.
    pub(crate) fn privacy_extension(&mut self, operation: u32, args: u32) -> Result<(), u32> {
        use sha2::{Digest, Sha256};
        let count = match operation { 5 => 5, 6 | 7 => 3, _ => return Err(78) };
        let words = self.read(args, count * 8).map_err(|_| 14u32)?;
        let number = |i: usize| u64::from_le_bytes(words[i*8..i*8+8].try_into().unwrap());
        let address = |i| u32::try_from(number(i)).map_err(|_| 22u32);
        if operation == 7 {
            if number(1) != 0 || number(2) != 0 { return Err(22); }
            return self.process.tcc_handles.remove(&number(0)).map(|_| ()).ok_or(22);
        }
        if operation == 5 {
            const TCCD: &str = "/System/Library/PrivateFrameworks/TCC.framework/tccd";
            if !self.process.tcc_profile || self.program != TCCD { return Err(1); }
            let image = self.pack.file(TCCD).map_err(|_| 1u32)?;
            let expected = match self.pack.build {
                "10A403" | "10A406" => "81d94f9946878bc0e10a7f52a7595f593140ffb94dc6482c7d4cddfded89955b",
                "10A405" if self.pack.device.is_armv7s() => "82cfb7695ddb4189f6f570327841470bb2201fe6fbea1b6f374678abc530d30f",
                "10B329" if self.pack.device.is_armv7s() => "448359f353ffb418e3147d8bab588c022dbe7ab9f02d5222d587424149ae312b",
                "10B329" => "b6003fb5f4735089233ff92f9f5ca5ebcb1bcaf05f9a336e69607f92df79c432",
                _ => return Err(78),
            };
            if format!("{:x}", Sha256::digest(&*image)) != expected { return Err(1); }
            let class = self.copy_path(address(0)?)?;
            if !matches!(class.as_str(), "com.apple.tcc.kTCCServicePhotos" | "com.apple.tcc.kTCCServiceAddressBook") || number(1) != 0 || self.copy_path(address(2)?)? != "/" || number(3) != 0 { return Err(22); }
            let mut nonce = [0u8; 16];
            getrandom::fill(&mut nonce).map_err(|_| 5u32)?;
            let token = format!("alumina-tcc-{:032x}", u128::from_le_bytes(nonce));
            let mut bytes = token.as_bytes().to_vec();
            bytes.push(0);
            self.put(address(4)?, &bytes).map_err(|_| 14u32)?;
            self.world.tcc_tokens.borrow_mut().insert(token, class);
            return Ok(());
        }
        let token = self.copy_path(address(0)?)?;
        if number(1) != (token.len() + 1) as u64 { return Err(22); }
        let grants = self.world.tcc_tokens.borrow();
        let class = grants.get(&token).cloned().ok_or(1u32)?;
        drop(grants);
        let handle = self.process.tcc_handles.keys().next_back().copied().unwrap_or(0).checked_add(1).ok_or(12u32)?;
        self.put(address(2)?, &handle.to_le_bytes()).map_err(|_| 14u32)?;
        self.process.tcc_handles.insert(handle, class);
        self.world.tcc_tokens.borrow_mut().remove(&token);
        Ok(())
    }

    pub(crate) fn query_ios6_profile(&mut self, args: u32) -> Result<(), u32> {
        let data = self.read(args, 48).map_err(|_| 14u32)?;
        let slot = |offset| u32::try_from(u64::from_le_bytes(data[offset..offset+8].try_into().unwrap())).map_err(|_| 22u32);
        let pid = slot(8)?;
        let subject = if pid == self.process.pid { self.process.clone() } else {
            self.world.records.borrow().get(&pid).map(|(p, _)| p.clone()).ok_or(3u32)?
        };
        let op = slot(16)?;
        let denied = if !subject.tcc_profile && subject.resolver_profile.is_none() { false } else if op == 0 { true } else {
            let operation = self.copy_path(op)?;
            let kind = slot(24)?;
            let mut operand = if kind == 0 { String::new() } else { self.copy_path(slot(32)?)? };
            if kind == 1 { operand = self.pack.resolve(&subject.path(&operand)).map_err(|_| 62u32)?; }
            if let Some(profile) = &subject.resolver_profile {
                let kind = self.pack.stat(&operand);
                let vnode = match kind.as_ref().and_then(|n| n[1].as_str()) { Some("f") => 1, Some("d") => 2, Some("c") => 4, Some("s") => 6, _ => 0 };
                !profile.permits(&operation, &operand, vnode, false)
            } else { !permits(&operation, &operand) }
        };
        self.put(slot(0)?, &u64::from(denied).to_le_bytes()).map_err(|_| 14u32)
    }

    pub(crate) fn tcc_syscall(&mut self, id: i32, a: u32, b: u32, c: u32, d: u32, e: u32) -> Result<(), u32> {
        let path = |m: &mut Self, ptr, follow| {
            let name = m.copy_path(ptr)?;
            let name = m.process.path(&name);
            let key = if follow { m.pack.resolve(&name).map_err(|_| 62u32)? } else { m.pack.leaf(&name)? };
            writable(&key).then_some(()).ok_or(1u32)
        };
        match id {
            5 | 398 if b & 0x603 != 0 => path(self, a, true),
            441 if d & 0x603 != 0 => path(self, a, true),
            10 | 136 | 137 | 364 => path(self, a, false),
            15 | 16 | 34 | 138 | 200 | 236 | 238 => path(self, a, true),
            57 => path(self, b, false),
            128 => { path(self, a, false)?; path(self, b, false) }
            4 | 397 | 121 | 412 | 35 | 123 | 124 | 139 | 154 | 415 | 201 | 237 | 239 => {
                let fd = self.files.open.get(&a).ok_or(9u32)?;
                if let Some(node) = &fd.node && !writable(node.borrow().meta[0].as_str().unwrap_or("")) { return Err(1); }
                Ok(())
            }
            197 if d & 1 != 0 && c & 2 != 0 && d & 0x1000 == 0 => {
                let fd = self.files.open.get(&e).ok_or(9u32)?;
                if let Some(node) = &fd.node && !writable(node.borrow().meta[0].as_str().unwrap_or("")) { return Err(1); }
                Ok(())
            }
            97 if a != 1 => Err(1),
            104 | 106 | 2 | 66 | 59 | 244 | 26 | 159 | 167 | 242 => Err(1),
            202 if e != 0 => Err(1),
            266 | 267 => {
                let name = self.copy_path(a)?;
                permits("ipc-posix-shm", name.trim_start_matches('/')).then_some(()).ok_or(1)
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_issued_privacy_tokens_can_be_consumed_and_released() -> anyhow::Result<()> {
        let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &spec, "/probe", false)?;
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        m.put(0x2200, b"known-token\0")?;
        m.put(0x2000, &[0x2200u64, 12, 0x2300].map(u64::to_le_bytes).concat())?;
        assert_eq!(m.privacy_extension(6, 0x2000), Err(1));
        m.world.tcc_tokens.borrow_mut().insert("known-token".into(), "com.apple.tcc.kTCCServicePhotos".into());
        assert_eq!(m.privacy_extension(6, 0x2000), Ok(()));
        assert_eq!(m.privacy_extension(6, 0x2000), Err(1));
        let handle = u64::from_le_bytes(m.read(0x2300, 8)?.try_into().unwrap());
        m.put(0x2000, &[handle, 0, 0].map(u64::to_le_bytes).concat())?;
        assert_eq!(m.privacy_extension(7, 0x2000), Ok(()));
        assert_eq!(m.privacy_extension(7, 0x2000), Err(22));
        Ok(())
    }

    #[test]
    fn tcc_confines_writes_after_named_profile_entry() -> anyhow::Result<()> {
        let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &spec, "/probe", false)?;
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        m.put(0x2000, &0x2100u64.to_le_bytes())?;
        m.put(0x2100, b"missing\0")?;
        assert_eq!(m.apply_named_profile(0x2000), Err(78));
        assert!(!m.process.tcc_profile);
        m.put(0x2100, b"com.apple.tccd\0")?;
        assert_eq!(m.apply_named_profile(0x2000), Ok(()));
        assert_eq!(m.apply_named_profile(0x2000), Err(1));
        for (name, result) in [("/private/var/mobile/Library/TCC/TCC.db",Ok(())), ("/private/var/mobile/Library/TCC/../foo",Err(1)), ("/private/var/mobile/Library/TCC2", Err(1))] {
            m.put(0x2200, name.as_bytes())?;
            m.put(0x2200+name.len() as u32, &[0])?;
            assert_eq!(m.tcc_syscall(5, 0x2200, 0x202, 0, 0, 0),result);
        }
        Ok(())
    }
}
