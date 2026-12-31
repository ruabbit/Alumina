//! Host-side `.app` / `.ipa` installer for Alumina user data volumes.
//!
//! Unpacks an `.ipa` (or reads a `.app` directory directly), parses `Info.plist`
//! (both binary `bplist00` and XML), validates that the declared
//! `CFBundleExecutable` contains an ARM/ARMv7 Mach-O slice, installs the bundle
//! into `/private/var/mobile/Applications/<UUID>/<Name>.app` with standard iOS
//! sandbox directories (`Documents`, `Library/Caches`, `Library/Preferences`,
//! `tmp`) owned by `501:501`, and clears stale MobileInstallation/LaunchServices
//! caches so `installd` and `SpringBoard` register the app cleanly on boot.
use crate::pack::Pack;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppBundleInfo {
    pub bundle_id: String,
    pub executable: String,
    pub display_name: String,
}

#[derive(Clone, Debug)]
pub struct InstallOutcome {
    pub bundle_id: String,
    pub display_name: String,
    pub app_dir_name: String,
    pub uuid: String,
    pub guest_app_path: String,
    pub replaced_existing: bool,
    pub files_installed: usize,
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Parse `CFBundleIdentifier`, `CFBundleExecutable`, and display name from
/// either binary plist (`bplist00`) or XML plist bytes.
pub fn parse_info_plist(bytes: &[u8]) -> Result<AppBundleInfo> {
    if bytes.starts_with(b"bplist00") {
        let root = crate::bplist::parse(bytes).context("parse binary Info.plist")?;
        let bundle_id = root
            .get("CFBundleIdentifier")
            .and_then(crate::bplist::Value::as_str)
            .context("Info.plist missing CFBundleIdentifier")?
            .to_owned();
        let executable = root
            .get("CFBundleExecutable")
            .and_then(crate::bplist::Value::as_str)
            .context("Info.plist missing CFBundleExecutable")?
            .to_owned();
        let display_name = root
            .get("CFBundleDisplayName")
            .and_then(crate::bplist::Value::as_str)
            .or_else(|| root.get("CFBundleName").and_then(crate::bplist::Value::as_str))
            .unwrap_or(&executable)
            .to_owned();
        ensure!(!bundle_id.is_empty(), "empty CFBundleIdentifier");
        ensure!(!executable.is_empty(), "empty CFBundleExecutable");
        return Ok(AppBundleInfo {
            bundle_id,
            executable,
            display_name,
        });
    }

    let text = std::str::from_utf8(bytes).context("Info.plist is neither bplist00 nor UTF-8 XML")?;
    let doc = roxmltree::Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .context("parse XML Info.plist")?;
    let dict = doc
        .descendants()
        .find(|n| n.has_tag_name("dict"))
        .context("XML Info.plist missing root <dict>")?;
    let mut bundle_id = None;
    let mut executable = None;
    let mut display_name = None;
    let mut bundle_name = None;
    let mut children = dict.children().filter(|n| n.is_element());
    while let Some(node) = children.next() {
        if node.has_tag_name("key") {
            let key = node.text().unwrap_or_default().trim();
            if let Some(val_node) = children.next() {
                if val_node.has_tag_name("string") {
                    let val = val_node.text().unwrap_or_default().trim().to_owned();
                    match key {
                        "CFBundleIdentifier" => bundle_id = Some(val),
                        "CFBundleExecutable" => executable = Some(val),
                        "CFBundleDisplayName" => display_name = Some(val),
                        "CFBundleName" => bundle_name = Some(val),
                        _ => {}
                    }
                }
            }
        }
    }
    let bundle_id = bundle_id.context("XML Info.plist missing CFBundleIdentifier")?;
    let executable = executable.context("XML Info.plist missing CFBundleExecutable")?;
    ensure!(!bundle_id.is_empty(), "empty CFBundleIdentifier");
    ensure!(!executable.is_empty(), "empty CFBundleExecutable");
    let display_name = display_name
        .or(bundle_name)
        .unwrap_or_else(|| executable.clone());
    Ok(AppBundleInfo {
        bundle_id,
        executable,
        display_name,
    })
}

fn generate_uuid_v4() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("random uuid: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Ok(format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    ))
}

fn resolve_app_bundle(input: &Path) -> Result<(PathBuf, Option<TempDirGuard>)> {
    ensure!(input.exists(), "app path does not exist: {}", input.display());
    if input.is_dir() {
        ensure!(
            input.extension().and_then(|s| s.to_str()) == Some("app")
                || input.join("Info.plist").is_file(),
            "directory {} does not look like an iOS .app bundle (missing Info.plist)",
            input.display()
        );
        return Ok((input.to_path_buf(), None));
    }

    // Treat regular file as .ipa (ZIP archive containing Payload/<Name>.app).
    let mut rand = [0u8; 8];
    let _ = getrandom::fill(&mut rand);
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    let staging = std::env::temp_dir().join(format!("alumina-ipa-install-{suffix}"));
    fs::create_dir_all(&staging)?;
    let guard = TempDirGuard(staging.clone());

    let output = Command::new("/usr/bin/unzip")
        .args(["-q", "-o"])
        .arg(input)
        .arg("-d")
        .arg(&staging)
        .output()
        .with_context(|| format!("extract .ipa {}", input.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("unzip {} failed: {}", input.display(), stderr.trim());
    }

    let payload = staging.join("Payload");
    ensure!(payload.is_dir(), "{} is not a valid .ipa (missing Payload/)", input.display());
    let mut apps = Vec::new();
    for entry in fs::read_dir(&payload)? {
        let p = entry?.path();
        if p.is_dir() && p.extension().and_then(|s| s.to_str()) == Some("app") {
            apps.push(p);
        }
    }
    apps.sort();
    let app_dir = apps
        .into_iter()
        .next()
        .with_context(|| format!("no .app bundle found under Payload/ in {}", input.display()))?;
    Ok((app_dir, Some(guard)))
}

fn find_existing_uuid(pack: &mut Pack, target_bundle_id: &str) -> Option<(String, String)> {
    let apps_root = "/private/var/mobile/Applications";
    for (uuid_name, meta) in pack.list(apps_root) {
        if meta[1] != "d" {
            continue;
        }
        let container = format!("{apps_root}/{uuid_name}");
        for (entry_name, entry_meta) in pack.list(&container) {
            if entry_meta[1] == "d" && entry_name.ends_with(".app") {
                let plist_path = format!("{container}/{entry_name}/Info.plist");
                if let Ok(bytes) = pack.file(&plist_path)
                    && let Ok(info) = parse_info_plist(&bytes)
                    && info.bundle_id == target_bundle_id
                {
                    return Some((uuid_name, format!("{container}/{entry_name}")));
                }
            }
        }
    }
    None
}

fn copy_bundle_dir(
    pack: &mut Pack,
    src_dir: &Path,
    guest_dir: &str,
    main_exe_name: &str,
    is_root: bool,
    files_installed: &mut usize,
) -> Result<()> {
    pack.ensure_dev_dir_owned(guest_dir, 0o755, [501, 501])?;
    let mut entries: Vec<_> = fs::read_dir(src_dir)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name.to_str().context("non-UTF8 bundle entry")?;
        if name == ".DS_Store" || name.starts_with("._") {
            continue;
        }
        let path = entry.path();
        let guest_path = format!("{guest_dir}/{name}");
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let target = target.to_str().context("non-UTF8 symlink target")?;
            pack.inject_dev_symlink_owned(&guest_path, target, [501, 501])?;
        } else if meta.is_dir() {
            copy_bundle_dir(pack, &path, &guest_path, main_exe_name, false, files_installed)?;
        } else if meta.is_file() {
            let bytes = fs::read(&path)?;
            let mut mode = meta.permissions().mode() & 0o777;
            if is_root && name == main_exe_name {
                mode = 0o755;
            } else if mode == 0 {
                mode = 0o644;
            }
            pack.inject_dev_file_owned(&guest_path, &bytes, mode, [501, 501])?;
            *files_installed += 1;
        }
    }
    Ok(())
}

/// Install a host `.app` directory or `.ipa` archive into `pack`'s persistent
/// `/private/var/mobile/Applications/<UUID>/` container and invalidate stale
/// installation caches so `installd` + `SpringBoard` pick it up on next boot.
pub fn install_app_into_pack(pack: &mut Pack, input: &Path) -> Result<InstallOutcome> {
    let (app_dir, _guard) = resolve_app_bundle(input)?;
    let app_dir_name = app_dir
        .file_name()
        .and_then(|s| s.to_str())
        .context("invalid .app directory name")?
        .to_owned();
    let info_bytes = fs::read(app_dir.join("Info.plist"))
        .with_context(|| format!("read Info.plist in {}", app_dir.display()))?;
    let info = parse_info_plist(&info_bytes)?;

    let exe_path = app_dir.join(&info.executable);
    ensure!(
        exe_path.is_file(),
        "declared CFBundleExecutable {:?} missing in {}",
        info.executable,
        app_dir.display()
    );
    let exe_bytes = fs::read(&exe_path)?;
    crate::macho::arm_slice(&exe_bytes).with_context(|| {
        format!(
            "executable {} does not contain a 32-bit ARM/ARMv7 Mach-O slice",
            exe_path.display()
        )
    })?;

    pack.ensure_dev_dir_owned("/private/var/mobile/Applications", 0o755, [501, 501])?;
    let (uuid, replaced_existing) = if let Some((old_uuid, old_app_path)) =
        find_existing_uuid(pack, &info.bundle_id)
    {
        pack.remove_tree(&old_app_path);
        (old_uuid, true)
    } else {
        (generate_uuid_v4()?, false)
    };

    let container = format!("/private/var/mobile/Applications/{uuid}");
    let guest_app_path = format!("{container}/{app_dir_name}");
    pack.ensure_dev_dir_owned(&container, 0o755, [501, 501])?;
    for sub in ["Documents", "Library", "Library/Caches", "Library/Preferences", "tmp"] {
        pack.ensure_dev_dir_owned(&format!("{container}/{sub}"), 0o755, [501, 501])?;
    }

    let mut files_installed = 0usize;
    copy_bundle_dir(
        pack,
        &app_dir,
        &guest_app_path,
        &info.executable,
        true,
        &mut files_installed,
    )?;

    // Invalidate MobileInstallation & LaunchServices caches so installd rebuilds them on boot.
    let caches_dir = "/private/var/mobile/Library/Caches";
    let _ = pack.unlink(&format!("{caches_dir}/com.apple.mobile.installation.plist"), false);
    for (name, _) in pack.list(caches_dir) {
        if name.starts_with("com.apple.LaunchServices-") && name.ends_with(".csstore") {
            let _ = pack.unlink(&format!("{caches_dir}/{name}"), false);
        }
    }

    Ok(InstallOutcome {
        bundle_id: info.bundle_id,
        display_name: info.display_name,
        app_dir_name,
        uuid,
        guest_app_path,
        replaced_existing,
        files_installed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_arm_macho() -> Vec<u8> {
        let mut buf = vec![0u8; 64];
        // MH_MAGIC (0xfeedface), CPU_TYPE_ARM (12), CPU_SUBTYPE_ARM_V7 (9), MH_EXECUTE (2)
        buf[0..4].copy_from_slice(&0xfeed_faceu32.to_le_bytes());
        buf[4..8].copy_from_slice(&12u32.to_le_bytes());
        buf[8..12].copy_from_slice(&9u32.to_le_bytes());
        buf[12..16].copy_from_slice(&2u32.to_le_bytes());
        buf
    }

    #[test]
    fn parses_xml_info_plist() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.alumina.hello</string>
  <key>CFBundleExecutable</key><string>Hello</string>
  <key>CFBundleDisplayName</key><string>Hello Alumina</string>
</dict></plist>"#;
        let info = parse_info_plist(xml).unwrap();
        assert_eq!(info.bundle_id, "dev.alumina.hello");
        assert_eq!(info.executable, "Hello");
        assert_eq!(info.display_name, "Hello Alumina");
    }

    #[test]
    fn installs_and_upgrades_app_bundle_and_persists_in_user_volume() -> Result<()> {
        let mut rand = [0u8; 6];
        let _ = getrandom::fill(&mut rand);
        let tag: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let root = std::env::temp_dir().join(format!("alumina-app-test-{tag}"));
        let app = root.join("Hello.app");
        let vol_dir = root.join("vol");
        fs::create_dir_all(&app)?;
        fs::write(
            app.join("Info.plist"),
            br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.alumina.hello</string>
  <key>CFBundleExecutable</key><string>Hello</string>
  <key>CFBundleDisplayName</key><string>Hello</string>
</dict></plist>"#,
        )?;
        fs::write(app.join("Hello"), minimal_arm_macho())?;
        let _guard = TempDirGuard(root);

        let mut pack = Pack::empty();
        for d in [
            "/private",
            "/private/var",
            "/private/var/mobile",
            "/private/var/mobile/Library",
            "/private/var/mobile/Library/Caches",
        ] {
            pack.create(d, "d", 0o755).unwrap();
        }
        let stale = pack
            .create(
                "/private/var/mobile/Library/Caches/com.apple.mobile.installation.plist",
                "f",
                0o644,
            )
            .unwrap();
        pack.write_node(&stale, 0, b"stale")?;

        let volume = crate::pack::user_volume::UserVolume::open(vol_dir.clone(), &pack)?;
        let first = install_app_into_pack(&mut pack, &app)?;
        assert_eq!(first.bundle_id, "dev.alumina.hello");
        assert!(!first.replaced_existing);
        assert_eq!(first.files_installed, 2);
        assert!(
            pack.stat("/private/var/mobile/Library/Caches/com.apple.mobile.installation.plist")
                .is_none(),
            "stale MobileInstallation cache must be removed"
        );
        // Re-install upgrades the same UUID container.
        let second = install_app_into_pack(&mut pack, &app)?;
        assert!(second.replaced_existing);
        assert_eq!(second.uuid, first.uuid);

        volume.save(&pack)?;
        drop(volume);

        // Reload from UserVolume and verify installed binary persisted cleanly.
        let mut reloaded = Pack::empty();
        let _v2 = crate::pack::user_volume::UserVolume::open(vol_dir, &reloaded)?;
        let persisted = reloaded.file(&format!("{}/Hello", second.guest_app_path))?;
        assert_eq!(&*persisted, &minimal_arm_macho());
        Ok(())
    }
}
