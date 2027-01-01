use super::*;
use std::io::{BufReader, BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

type Attributes = (Value, u64, Option<String>, u32, [u32; 2], Option<[u64; 4]>, u32,
                   std::collections::BTreeMap<String, Vec<u8>>, Option<usize>);

pub(crate) struct UserVolume {
    dir: PathBuf,
    _lock: File,
    // True when no saved volume existed, i.e. this boot creates it.
    pub(crate) fresh: bool,
}
impl UserVolume {
    pub(crate) fn open(dir: PathBuf, pack: &Pack) -> Result<Self> {
        Self::open_with_owner(dir, pack, None, None)
    }

    pub(crate) fn open_with_owner(
        dir: PathBuf,
        pack: &Pack,
        instance_label: Option<&str>,
        profile_id: Option<&str>,
    ) -> Result<Self> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let lock_path = dir.join("user-volume.lock");
        let mut lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&lock_path)?;
        if let Err(err) = lock.try_lock() {
            let holder = fs::read_to_string(&lock_path)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if let Some(info) = holder {
                anyhow::bail!(
                    "data volume {} is already locked by another running instance ({info}); select a different Profile or create a volume copy to run in parallel ({err})",
                    dir.display()
                );
            }
            return Err(anyhow::Error::new(err)).with_context(|| {
                format!(
                    "cannot acquire this iPhone's data volume {} for writing (already in use by another instance; select another Profile or create a volume copy)",
                    dir.display()
                )
            });
        }
        let _ = lock.set_len(0);
        let owner_line = format!(
            "pid={} instance={} profile={}",
            std::process::id(),
            instance_label.unwrap_or("default"),
            profile_id.unwrap_or("default"),
        );
        let _ = writeln!(lock, "{owner_line}");
        let _ = lock.flush();
        let mut volume = Self { dir, _lock: lock, fresh: true };
        match File::open(volume.dir.join("user-volume.bin")) {
            Ok(file) => {
                Self::restore(BufReader::new(file), pack).context("read iPhone data volume")?;
                volume.fresh = false;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        Ok(volume)
    }

    /// Non-destructively probe whether a volume directory is currently locked by
    /// another running instance. Returns `Some(owner_summary)` when locked.
    pub(crate) fn active_lock_owner(dir: &Path) -> Option<String> {
        let lock_path = dir.join("user-volume.lock");
        let file = File::options().read(true).write(true).open(&lock_path).ok()?;
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                None
            }
            Err(_) => Some(
                fs::read_to_string(&lock_path)
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "running instance".to_owned()),
            ),
        }
    }
    fn restore(mut input: impl Read, pack: &Pack) -> Result<()> {
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        ensure!(&magic == b"N94DATA1", "unknown data volume format");
        loop {
            let mut len = [0; 4];
            input.read_exact(&mut len)?;
            let len = u32::from_le_bytes(len) as usize;
            if len == 0 { break; }
            ensure!(len <= 16 << 20, "oversized vnode metadata");
            let mut raw = vec![0; len];
            input.read_exact(&mut raw)?;
            let (path, record): (String, Option<Attributes>) = serde_json::from_slice(&raw)?;
            ensure!(persistent(&path), "invalid data volume path");
            let node = if let Some((meta, inode, original, flags, owner, times, protection_class, xattrs, size)) = record {
                ensure!(meta[0] == path && (meta[1] == "f" || meta[1] == "d" || meta[1] == "l"), "invalid vnode");
                let bytes = if let Some(size) = size {
                    ensure!(meta[1] == "f" && num(&meta[4])? == size && size <= 512 << 20, "invalid file size");
                    let mut bytes = vec![0; size.next_multiple_of(4096)];
                    input.read_exact(&mut bytes[..size])?;
                    Some(crate::shared::SharedBytes::new(bytes))
                } else { None };
                pack.next_inode.set(pack.next_inode.get().max(inode.checked_add(1).context("invalid inode")?));
                let node = Rc::new(RefCell::new(Vnode { meta, inode, changes: [0; 7], original, flags, owner, times, protection_class, xattrs, bytes,
                    mount: Some(pack.data_mounted.clone()), linked: true, locks: vec![], record_locks: vec![] }));
                pack.data_nodes.borrow_mut().push(Rc::downgrade(&node));
                Some(node)
            } else { None };
            pack.overlay.borrow_mut().insert(path, node);
        }
        ensure!(input.read(&mut [0])? == 0, "extra data after volume");
        Ok(())
    }
    pub(crate) fn save(&self, pack: &Pack) -> Result<()> {
        self.save_with_progress(pack, |_, _| {})
    }

    pub(crate) fn save_with_progress(
        &self,
        pack: &Pack,
        mut on_progress: impl FnMut(usize, usize),
    ) -> Result<()> {
        if !pack.data_mounted.get() { return Ok(()); }
        let overlay = pack.overlay.borrow();
        let total = overlay
            .iter()
            .filter(|(p, node)| {
                persistent(p)
                    && !node
                        .as_ref()
                        .is_some_and(|n| !matches!(n.borrow().meta[1].as_str(), Some("f" | "l" | "d")))
            })
            .count();
        on_progress(0, total);
        let pending = self.dir.join(format!("user-volume.{}.pending", std::process::id()));
        let file = File::options().create(true).truncate(true).write(true).mode(0o600).open(&pending)?;
        let mut writer = BufWriter::new(file);
        writer.write_all(b"N94DATA1")?;
        let mut written = 0usize;
        for (path, node) in overlay.iter().filter(|(p, _)| persistent(p)) {
            let borrowed = node.as_ref().map(|n| n.borrow());
            if borrowed.as_ref().is_some_and(|n| !matches!(n.meta[1].as_str(), Some("f" | "l" | "d"))) { continue; }
            let bytes = borrowed.as_ref().filter(|n| n.meta[1] == "f").and_then(|n| n.bytes.as_ref())
                .map(|b| b.borrow());
            let record = borrowed.as_ref().map(|n| -> Result<_> {
                let size = bytes.as_ref().map(|_| num(&n.meta[4])).transpose()?;
                Ok((&n.meta, n.inode, &n.original, n.flags, n.owner, n.times, n.protection_class, &n.xattrs, size))
            }).transpose()?;
            let meta = serde_json::to_vec(&(path, record))?;
            ensure!(meta.len() <= 16 << 20, "oversized vnode metadata");
            writer.write_all(&(meta.len() as u32).to_le_bytes())?;
            writer.write_all(&meta)?;
            if let Some(bytes) = bytes {
                let size = num(&borrowed.as_ref().unwrap().meta[4])?;
                writer.write_all(bytes.get(..size).context("incomplete file backing")?)?;
            }
            written += 1;
            if written == total || written % 64 == 0 {
                on_progress(written, total);
            }
        }
        writer.write_all(&0u32.to_le_bytes())?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        fs::rename(pending, self.dir.join("user-volume.bin"))?;
        File::open(&self.dir)?.sync_all()?;
        if written != total {
            on_progress(total, total);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reopen_preserves_private_files_and_excludes_live_sockets() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("n94-volume-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| -> Result<()> {
            let mut pack = Pack::empty();
            let volume = UserVolume::open(dir.clone(), &pack)?;
            ensure!(UserVolume::open(dir.clone(), &pack).is_err());
            for path in ["/private", "/private/var", "/private/var/mobile"] { pack.create(path,"d",0o755).unwrap(); }
            let node = pack.create("/private/var/mobile/test", "f", 0o600).unwrap();
            pack.write_node(&node, 0, b"roundtrip")?;
            pack.rename("/private/var/mobile/test", "/private/var/mobile/renamed").unwrap();
            pack.create("/private/var/mobile/socket", "s", 0o600).unwrap();
            volume.save(&pack)?;
            drop(volume);
            let mut next = Pack::empty();
            let _opened = UserVolume::open(dir.clone(), &next)?;
            assert_eq!(&*next.file("/private/var/mobile/renamed")?, b"roundtrip");
            assert!(next.stat("/private/var/mobile/socket").is_none());
            assert!(next.stat("/private/var/mobile/test").is_none());
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn save_with_progress_reports_real_entry_counts() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("n94-volume-progress-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir)?;
        let result = (|| -> Result<()> {
            let mut pack = Pack::empty();
            let volume = UserVolume::open(dir.clone(), &pack)?;
            for path in ["/private", "/private/var", "/private/var/mobile", "/private/var/mobile/bulk"] {
                pack.create(path, "d", 0o755).unwrap();
            }
            for i in 0..80 {
                let p = format!("/private/var/mobile/bulk/file_{i:03}");
                let node = pack.create(&p, "f", 0o600).unwrap();
                pack.write_node(&node, 0, format!("payload-{i}").as_bytes())?;
            }
            let mut steps = Vec::new();
            volume.save_with_progress(&pack, |written, total| steps.push((written, total)))?;
            assert!(steps.len() >= 3, "expected start, intermediate, and final progress, got {steps:?}");
            let total = steps[0].1;
            assert!(total >= 80, "expected >=80 persistent entries, got {total}");
            assert_eq!(steps.first().copied(), Some((0, total)));
            assert!(steps.iter().any(|&(w, t)| w == 64 && t == total));
            assert_eq!(steps.last().copied(), Some((total, total)));
            drop(volume);
            let mut next = Pack::empty();
            let _opened = UserVolume::open(dir.clone(), &next)?;
            assert_eq!(&*next.file("/private/var/mobile/bulk/file_079")?, b"payload-79");
            Ok(())
        })();
        let _ = fs::remove_dir_all(dir);
        result
    }

    #[test]
    fn volume_rejects_system_identity_paths_and_preserves_preferences_and_lockdown() -> Result<()> {
        for rejected in [
            "/System/Library/CoreServices/SpringBoard.app/N94DEV.plist",
            "/System/Library/CoreServices/SpringBoard.app/N94AP.plist",
            "/private/var/../System/Library/CoreServices/SpringBoard.app/N94DEV.plist",
            "/private/var/mobile/../run/lockdown.sock",
            "/private/var/run/lockdown.sock",
            "/private/var/tmp/x",
            "/private/var/mobile/",
            "/private/var//mobile/a",
        ] {
            assert!(!persistent(rejected), "unexpectedly accepted {rejected}");
        }
        for bad_path in [
            "/System/Library/CoreServices/SpringBoard.app/N94DEV.plist",
            "/private/var/../System/Library/CoreServices/SpringBoard.app/N94DEV.plist",
        ] {
            let mut blob = b"N94DATA1".to_vec();
            let meta = serde_json::to_vec(&(bad_path, Option::<Attributes>::None))?;
            blob.extend((meta.len() as u32).to_le_bytes());
            blob.extend(meta);
            blob.extend(0u32.to_le_bytes());
            assert!(UserVolume::restore(blob.as_slice(), &Pack::empty()).is_err());
        }

        let dir = std::env::temp_dir().join(format!("n94-volume-identity-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| -> Result<()> {
            let mut pack = Pack::empty();
            let volume = UserVolume::open(dir.clone(), &pack)?;
            for path in [
                "/private",
                "/private/var",
                "/private/var/mobile",
                "/private/var/mobile/Library",
                "/private/var/mobile/Library/Preferences",
                "/private/var/root",
                "/private/var/root/Library",
                "/private/var/root/Library/Lockdown",
                "/private/var/root/Library/Lockdown/activation_records",
            ] {
                pack.create(path, "d", 0o755).unwrap();
            }
            let pref = pack
                .create("/private/var/mobile/Library/Preferences/com.apple.preferences.plist", "f", 0o600)
                .unwrap();
            pref.borrow_mut().owner = [501, 501];
            pack.write_node(&pref, 0, b"guest-pref")?;

            let ark = pack
                .create("/private/var/root/Library/Lockdown/data_ark.plist", "f", 0o644)
                .unwrap();
            pack.write_node(&ark, 0, b"lockdown-ark")?;

            let record = pack
                .create("/private/var/root/Library/Lockdown/activation_records/activation_record.plist", "f", 0o600)
                .unwrap();
            {
                let mut v = record.borrow_mut();
                v.owner = [0, 0];
                v.protection_class = 3;
                v.xattrs.insert("com.apple.test".into(), b"meta".to_vec());
            }
            pack.write_node(&record, 0, b"valid-record")?;

            volume.save(&pack)?;
            drop(volume);

            let mut next = Pack::empty();
            let _opened = UserVolume::open(dir.clone(), &next)?;
            assert_eq!(
                &*next.file("/private/var/mobile/Library/Preferences/com.apple.preferences.plist")?,
                b"guest-pref"
            );
            assert_eq!(
                next.node("/private/var/mobile/Library/Preferences/com.apple.preferences.plist")
                    .unwrap()
                    .borrow()
                    .owner,
                [501, 501]
            );
            assert_eq!(&*next.file("/private/var/root/Library/Lockdown/data_ark.plist")?, b"lockdown-ark");
            assert_eq!(
                &*next.file("/private/var/root/Library/Lockdown/activation_records/activation_record.plist")?,
                b"valid-record"
            );
            let restored = next
                .node("/private/var/root/Library/Lockdown/activation_records/activation_record.plist")
                .unwrap();
            assert_eq!(restored.borrow().protection_class, 3);
            assert_eq!(
                restored.borrow().xattrs.get("com.apple.test").map(Vec::as_slice),
                Some(b"meta".as_slice())
            );
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn open_with_owner_reports_lock_holder_and_active_lock_owner_probes_truthfully() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("n94-volume-owner-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let result = (|| -> Result<()> {
            assert!(UserVolume::active_lock_owner(&dir).is_none());
            let pack = Pack::empty();
            let vol = UserVolume::open_with_owner(
                dir.clone(),
                &pack,
                Some("alpha-inst"),
                Some("virtual-iPhone4,1"),
            )?;
            let owner = UserVolume::active_lock_owner(&dir).expect("lock should be reported active");
            assert!(owner.contains("alpha-inst"), "unexpected owner string: {owner}");
            assert!(owner.contains("virtual-iPhone4,1"), "unexpected owner string: {owner}");

            let err = UserVolume::open_with_owner(
                dir.clone(),
                &pack,
                Some("beta-inst"),
                Some("virtual-iPhone4,1"),
            )
            .err()
            .expect("second open on locked volume must fail");
            let msg = format!("{err:#}");
            assert!(msg.contains("alpha-inst"), "conflict error must name lock holder: {msg}");
            assert!(
                msg.contains("volume copy") || msg.contains("different Profile"),
                "conflict error must guide recovery: {msg}"
            );

            drop(vol);
            assert!(UserVolume::active_lock_owner(&dir).is_none());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }
}
