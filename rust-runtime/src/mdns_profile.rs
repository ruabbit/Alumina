//! Evaluate the N94 resolver's named policy from its installed firmware.
use std::{collections::HashSet, rc::Rc};
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub(crate) struct ResolverProfile(Rc<[u8]>);

impl ResolverProfile {
    pub(crate) fn load(pack: &mut crate::pack::Pack) -> Result<Self, u32> {
        let offset = match pack.build { "10A403" | "10A405" | "10A406" => 0x25190, "10B329" => 0x25a10, _ => return Err(78) };
        let image = pack.file("/usr/libexec/sandboxd").map_err(|_| 2u32)?;
        let bytes = image.get(offset..offset + 5474).ok_or(22u32)?;
        if format!("{:x}", Sha256::digest(bytes)) != "12242790f12479872427ac0d439be0724cb8bea3daec33181b3f5c32aa75ceb5" { return Err(22); }
        Ok(Self(bytes.into()))
    }

    pub(crate) fn permits(&self, op: &str, value: &str, vnode: u16, own_process: bool) -> bool {
        let Some(index) = OPERATIONS.iter().position(|&name| name == op) else { return false; };
        // The digest above authenticates every node, edge, and operand offset.
        let blob = &self.0;
        let half = |at| u16::from_le_bytes([blob[at], blob[at + 1]]);
        let mut node = half(6 + index * 2);
        loop {
            let at = usize::from(node) * 8;
            let arg = half(at + 2);
            if blob[at] == 1 { return arg & 1 == 0; }
            let matches = match blob[at + 1] {
                1 | 6 | 17 => {
                    let start = usize::from(arg) * 8;
                    let len = u32::from_le_bytes(blob[start..start+4].try_into().unwrap()) as usize;
                    let text = &blob[start+5..start+5+len];
                    value.as_bytes() == text || (blob[start+4] == 1 && value.as_bytes().strip_prefix(text).is_some_and(|s| s.starts_with(b"/")))
                }
                4 => vnode == arg,
                14 => own_process && arg == 1,
                129 => {
                    let base = usize::from(half(99 * 8 + usize::from(arg) * 2)) * 8;
                    let size = u32::from_le_bytes(blob[base..base+4].try_into().unwrap()) as usize;
                    regex_matches(&blob[base+4..base+4+size], value.as_bytes())
                }
                _ => return false,
            };
            node = half(at + if matches {4} else {6});
        }
    }
}

// All six expressions use format 2 and are anchored at the beginning. A visited
// set also bounds repetitions that can match an empty string.
fn regex_matches(program: &[u8], input: &[u8]) -> bool {
    let word = |at: usize| u32::from_le_bytes(program[at..at+4].try_into().unwrap()) as usize;
    let nodes = word(8);
    let mut pending = vec![(word(12), 0usize)];
    let mut visited = HashSet::new();
    while let Some((node, pos)) = pending.pop() {
        if !visited.insert((node, pos)) { continue; }
        let at = 24 + node * 8;
        let opcode = program[at];
        let next = u16::from_le_bytes([program[at+1], program[at+2]]) as usize;
        let arg = word(at + 4);
        match opcode {
            0x22 => return true,
            0x25..=0x28 => { pending.push((next, pos)); pending.push((arg, pos)); }
            0x31 => pending.push((next, pos)),
            0x32 if pos == 0 => pending.push((next, pos)),
            0x33 if pos == input.len() => pending.push((next, pos)),
            0x10 if input.get(pos) == Some(&(arg as u8)) => pending.push((next, pos + 1)),
            0x30 if pos < input.len() => pending.push((next, pos + 1)),
            0x34 | 0x35 if pos < input.len() => {
                let classes = word(20);
                let table = 24 + nodes * 8 + 8;
                let lengths = table + classes * 4;
                let start = lengths + classes + word(table + arg * 4);
                let end = start + usize::from(program[lengths + arg]);
                let contains = program[start..end].chunks_exact(2).any(|r| (r[0]..=r[1]).contains(&input[pos]));
                if contains == (opcode == 0x34) { pending.push((next, pos+1)); }
            }
            _ => {}
        }
    }
    false
}

const OPERATIONS: &[&str] = &[
    "default", "appleevent-send", "authorization-right-obtain", "device*",
    "device-camera", "device-microphone", "distributed-notification-post", "file*",
    "file-chroot", "file-ioctl", "file-issue-extension", "file-mknod",
    "file-read*", "file-read-data", "file-read-metadata", "file-read-xattr",
    "file-revoke", "file-search", "file-write*", "file-write-create",
    "file-write-data", "file-write-flags", "file-write-mode", "file-write-mount",
    "file-write-owner", "file-write-setugid", "file-write-times", "file-write-unlink",
    "file-write-unmount", "file-write-xattr", "qtn-user", "qtn-download",
    "qtn-sandbox", "hid-control", "iokit*", "iokit-open",
    "iokit-set-properties", "ipc*", "ipc-posix*", "ipc-posix-sem",
    "ipc-posix-shm", "ipc-sysv*", "ipc-sysv-msg", "ipc-sysv-sem",
    "ipc-sysv-shm", "job-creation", "mach*", "mach-bootstrap",
    "mach-issue-extension", "mach-lookup", "mach-priv*", "mach-priv-host-port",
    "mach-priv-task-port", "mach-task-name", "network*", "network-inbound",
    "network-bind", "network-outbound", "user-preference*", "user-preference-read",
    "user-preference-write", "priv*", "priv-adjtime", "priv-netinet*",
    "priv-netinet-reservedport", "process*", "process-exec", "process-fork",
    "signal", "sysctl*", "sysctl-read", "sysctl-write",
    "system*", "system-acct", "system-audit", "system-chud",
    "system-fsctl", "system-lcid", "system-mac-label", "system-nfssvc",
    "system-reboot", "system-sched", "system-set-time", "system-socket",
    "system-suspend-resume", "system-swap", "system-write-bootstrap", "mach-per-user-lookup",
];

impl crate::machine::Machine {
    fn resolver_path(&self, profile: &ResolverProfile, operation: &str, path: &str) -> Result<(), u32> {
        let kind = self.pack.stat(path);
        let vnode = match kind.as_ref().and_then(|n| n[1].as_str()) {
            Some("f") => 1, Some("d") => 2, Some("c") => 4, Some("l") => 5, Some("s") => 6, _ => 0,
        };
        profile.permits(operation, path, vnode, false).then_some(()).ok_or(1)
    }

    pub(crate) fn resolver_syscall(&mut self, rules: &ResolverProfile, id: i32, [a,b,c,d,e]: [u32;5]) -> Result<(),u32> {
        let by_name = |m: &mut Self, op: &str, ptr, follow| {
            let raw = m.copy_path(ptr)?;
            let path = m.process.path(&raw);
            let canonical = if follow { m.pack.resolve(&path).map_err(|_| 62u32)? } else { m.pack.leaf(&path)? };
            m.resolver_path(rules, op, &canonical)
        };
        let by_fd = |m: &Self, op: &str, num| {
            let file = m.files.open.get(&num).ok_or(9u32)?;
            if file.socket_family != 0 || !file.name.starts_with('/') { return Ok(()); }
            let path = file.node.as_ref().and_then(|n| n.borrow().meta[0].as_str().map(str::to_owned));
            m.resolver_path(rules, op, path.as_deref().unwrap_or(&file.name))
        };
        match id {
            5 | 398 | 441 => {
                let flags = if id == 441 { d } else { b };
                if flags & 3 != 1 { by_name(self, "file-read-data", a, true)?; }
                if flags & 0x200 != 0 { by_name(self,"file-write-create",a,true)?; }
                if flags & 0x403 != 0 { by_name(self,"file-write-data",a,true)?; }
                Ok(())
            }
            3 | 396 | 120 | 411 | 153 | 414 => by_fd(self,"file-read-data",a),
            4 | 397 | 121 | 412 | 154 | 415 => by_fd(self,"file-write-data",a),
            10 | 137 => by_name(self,"file-write-unlink",a,false),
            136 | 167 => by_name(self,"file-write-create",a,false),
            57 => by_name(self,"file-write-create",b,false),
            128 => { by_name(self,"file-write-unlink",a,false)?; by_name(self,"file-write-create",b,false) }
            15 | 16 | 34 | 138 | 200 | 236 | 238 | 364 => by_name(self,"file-write*",a,true),
            35 | 123 | 124 | 139 | 201 | 237 | 239 => by_fd(self,"file-write*",a),
            197 if d & 0x1000 == 0 => {
                if c & 5 != 0 { by_fd(self,"file-read-data",e)?; }
                if d & 1 != 0 && c & 2 != 0 { by_fd(self,"file-write-data",e)?; }
                Ok(())
            }
            37 if !rules.permits("signal", "", 0, a == self.process.pid) => Err(1),
            2 | 66 | 59 | 244 | 26 | 159 | 242 => Err(1),
            202 if e != 0 => Err(1),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the two locally installed iPhone 4s firmware volumes"]
    fn installed_resolver_profiles_enforce_firmware_rules() -> anyhow::Result<()> {
        let root = std::path::PathBuf::from(std::env::var("ALUMINA_QA_FIRMWARE_ROOT")?);
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("firmware");
        for build in ["10A403", "10B329"] {
            let raw = root.join(format!("iPhone4,1-{build}/system.raw"));
            let mut pack = crate::pack::Pack::open_with_image(&fixture.join(build),Some(std::fs::File::open(raw)?))?;
            let policy = ResolverProfile::load(&mut pack).map_err(|code| anyhow::anyhow!("{build} errno {code}"))?;
            for (op, arg, vnode, allowed) in [
                ("mach-lookup","com.apple.SystemConfiguration.configd",0,true),
                ("mach-lookup","com.apple.unknown",0,false),
                ("file-read-data","/private/etc/hosts",1,true),
                ("file-read-data","/private/etc/hosts.bak",1,false),
                ("file-write-create","/private/var/run/mDNSResponder",6,true),
                ("file-write-create","/private/var/run/mDNSResponder2",6,false),
                ("network-outbound","/private/var/tmp/launchd/sock",6,false),
                ("network-outbound","/private/tmp/launchd-12.test/sock",6,false),
                ("network-outbound","/private/tmp/other/sock",6,true),
            ] { assert_eq!(policy.permits(op,arg,vnode,false),allowed,"{build} {op} {arg}"); }
        }
        Ok(())
    }
}
