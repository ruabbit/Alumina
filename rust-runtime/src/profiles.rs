//! App-managed device identity profiles stored under `<config_dir>/profiles/<id>/`.
//!
//! Each profile is either:
//! - `ProfileKind::Virtual`: a synthetic random identity (`ALM4S*` / `ALMT4*`)
//!   strictly paired with in-memory Hactivation and no donor activation records.
//! - `ProfileKind::Donor`: a self-contained copy of a real device's exported
//!   `identity.json` and optional activation records (`records/`), strictly
//!   paired with stock unmodified `lockdownd`.
//!
//! Every profile owns its own isolated `user-volume.bin` directory so switching
//! between virtual and donor devices preserves apps and data independently.
use crate::{
    donor::{self, Records, VirtualIdentity},
    pack::{self, Device},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileKind {
    Virtual,
    Donor,
}

impl ProfileKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Virtual => "virtual",
            Self::Donor => "donor",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "virtual" => Some(Self::Virtual),
            "donor" => Some(Self::Donor),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub device: Device,
    pub kind: ProfileKind,
    pub created_at: u64,
    pub serial: String,
    pub udid: Option<String>,
}

impl Profile {
    pub fn is_default_virtual(&self) -> bool {
        self.id == default_virtual_id(self.device)
    }
}

pub fn default_virtual_id(device: Device) -> String {
    format!("virtual-{}", device.product_type())
}

pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b',' | b'.'))
}

pub fn profiles_root(config_dir: &Path) -> PathBuf {
    config_dir.join("profiles")
}

pub fn profile_dir(config_dir: &Path, id: &str) -> Result<PathBuf> {
    ensure!(is_valid_id(id), "invalid profile identifier {id:?}");
    Ok(profiles_root(config_dir).join(id))
}

pub fn identity_path(config_dir: &Path, id: &str) -> Result<PathBuf> {
    Ok(profile_dir(config_dir, id)?.join("identity.json"))
}

pub fn records_dir(config_dir: &Path, id: &str) -> Result<PathBuf> {
    Ok(profile_dir(config_dir, id)?.join("records"))
}

pub fn existing_records_dir(config_dir: &Path, id: &str) -> Result<Option<PathBuf>> {
    let dir = records_dir(config_dir, id)?;
    if dir.is_dir() && has_any_file(&dir)? {
        Ok(Some(dir))
    } else {
        Ok(None)
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn random_id(prefix: &str) -> Result<String> {
    let mut raw = [0u8; 6];
    getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("generate profile id: {e}"))?;
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{prefix}-{hex}"))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let pending = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut file = fs::File::create(&pending)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(pending, path)?;
    Ok(())
}

fn save_meta(config_dir: &Path, profile: &Profile) -> Result<()> {
    let dir = profile_dir(config_dir, &profile.id)?;
    fs::create_dir_all(&dir)?;
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "id": profile.id,
        "name": profile.name,
        "device": profile.device.product_type(),
        "kind": profile.kind.as_str(),
        "created_at": profile.created_at,
        "serial": profile.serial,
        "udid": profile.udid,
    }))?;
    atomic_write(&dir.join("profile.json"), text.as_bytes())
}

pub fn load(config_dir: &Path, id: &str) -> Result<Profile> {
    let dir = profile_dir(config_dir, id)?;
    let path = dir.join("profile.json");
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)
        .with_context(|| format!("read profile metadata {}", path.display()))?;
    let str_field = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .with_context(|| format!("missing {key} in {}", path.display()))
            .map(str::to_owned)
    };
    let stored_id = str_field("id")?;
    ensure!(stored_id == id, "profile id mismatch in {}", path.display());
    let device_str = str_field("device")?;
    let device = Device::from_arg(&device_str)
        .with_context(|| format!("unknown profile device {device_str}"))?;
    let kind_str = str_field("kind")?;
    let kind = ProfileKind::parse(&kind_str)
        .with_context(|| format!("unknown profile kind {kind_str}"))?;
    let name = str_field("name")?;
    let created_at = value
        .get("created_at")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let serial = value
        .get("serial")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    let udid = value
        .get("udid")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(Profile {
        id: stored_id,
        name,
        device,
        kind,
        created_at,
        serial,
        udid,
    })
}

fn save_virtual_identity_file(path: &Path, identity: &VirtualIdentity, device: Device) -> Result<()> {
    identity.validate(device)?;
    let text = serde_json::to_string_pretty(&serde_json::json!({
        "product_type": identity.product_type,
        "serial": identity.serial,
        "ecid": identity.ecid,
        "wifi_mac": VirtualIdentity::format_mac(identity.wifi_mac),
        "bt_mac": VirtualIdentity::format_mac(identity.bt_mac),
        "device_uuid": format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            identity.device_uuid[0], identity.device_uuid[1], identity.device_uuid[2], identity.device_uuid[3],
            identity.device_uuid[4], identity.device_uuid[5], identity.device_uuid[6], identity.device_uuid[7],
            identity.device_uuid[8], identity.device_uuid[9], identity.device_uuid[10], identity.device_uuid[11],
            identity.device_uuid[12], identity.device_uuid[13], identity.device_uuid[14], identity.device_uuid[15],
        ),
        "model_number": identity.model_number,
        "region_info": identity.region_info,
    }))?;
    atomic_write(path, text.as_bytes())
}

pub fn load_virtual_identity(config_dir: &Path, id: &str, device: Device) -> Result<VirtualIdentity> {
    let path = identity_path(config_dir, id)?;
    VirtualIdentity::load_from_file(&path, device)
}

/// Ensure the built-in default virtual profile exists for `device`.
/// Migrates an existing Phase 1 `virtual-identities/<product_type>.json` if present.
pub fn ensure_default_virtual(config_dir: &Path, device: Device) -> Result<Profile> {
    let id = default_virtual_id(device);
    if let Ok(profile) = load(config_dir, &id) {
        if profile.device == device && profile.kind == ProfileKind::Virtual {
            if load_virtual_identity(config_dir, &id, device).is_ok() {
                return Ok(profile);
            }
            // Repair damaged/tampered virtual identity file by regenerating.
            return regenerate_virtual(config_dir, &id);
        }
    }
    let virtual_id = VirtualIdentity::load(config_dir, device)
        .or_else(|_| VirtualIdentity::generate(device))?;
    let id_file = identity_path(config_dir, &id)?;
    save_virtual_identity_file(&id_file, &virtual_id, device)?;
    let profile = Profile {
        id,
        name: format!("Virtual {}", device.display_name()),
        device,
        kind: ProfileKind::Virtual,
        created_at: now_secs(),
        serial: virtual_id.serial.clone(),
        udid: Some(virtual_id.udid()),
    };
    save_meta(config_dir, &profile)?;
    Ok(profile)
}

pub fn list(config_dir: &Path, device: Device) -> Result<Vec<Profile>> {
    ensure_default_virtual(config_dir, device)?;
    let root = profiles_root(config_dir);
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if !kind.is_dir() {
                continue;
            }
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !is_valid_id(&id) {
                continue;
            }
            if let Ok(profile) = load(config_dir, &id)
                && profile.device == device
            {
                out.push(profile);
            }
        }
    }
    let default_id = default_virtual_id(device);
    out.sort_by(|a, b| {
        (a.id != default_id)
            .cmp(&(b.id != default_id))
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

pub fn create_virtual(config_dir: &Path, device: Device, name: Option<&str>) -> Result<Profile> {
    let existing = list(config_dir, device)?;
    let label = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let count = existing
                .iter()
                .filter(|p| p.kind == ProfileKind::Virtual)
                .count();
            format!("Virtual {} {}", device.display_name(), count + 1)
        });
    let id = random_id("virtual")?;
    let virtual_id = VirtualIdentity::generate(device)?;
    let id_file = identity_path(config_dir, &id)?;
    save_virtual_identity_file(&id_file, &virtual_id, device)?;
    let profile = Profile {
        id,
        name: label,
        device,
        kind: ProfileKind::Virtual,
        created_at: now_secs(),
        serial: virtual_id.serial.clone(),
        udid: Some(virtual_id.udid()),
    };
    save_meta(config_dir, &profile)?;
    Ok(profile)
}

pub fn regenerate_virtual(config_dir: &Path, id: &str) -> Result<Profile> {
    let mut profile = load(config_dir, id)?;
    ensure!(
        profile.kind == ProfileKind::Virtual,
        "only virtual profiles can regenerate synthetic identities"
    );
    let virtual_id = VirtualIdentity::generate(profile.device)?;
    let id_file = identity_path(config_dir, id)?;
    save_virtual_identity_file(&id_file, &virtual_id, profile.device)?;
    profile.serial = virtual_id.serial.clone();
    profile.udid = Some(virtual_id.udid());
    save_meta(config_dir, &profile)?;
    Ok(profile)
}

pub fn rename(config_dir: &Path, id: &str, new_name: &str) -> Result<Profile> {
    let trimmed = new_name.trim();
    ensure!(!trimmed.is_empty(), "profile name cannot be empty");
    let mut profile = load(config_dir, id)?;
    profile.name = trimmed.to_owned();
    save_meta(config_dir, &profile)?;
    Ok(profile)
}

fn has_any_file(dir: &Path) -> Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|s| s == ".DS_Store" || s.starts_with("._"))
        {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_file() {
            return Ok(true);
        }
        if ft.is_dir() && has_any_file(&entry.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn copy_tree_no_symlinks(src: &Path, dst: &Path, depth: usize) -> Result<()> {
    ensure!(depth < 16, "directory is nested too deeply");
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|s| s == ".DS_Store" || s.starts_with("._"))
        {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let target = dst.join(&name);
        if ft.is_dir() {
            copy_tree_no_symlinks(&entry.path(), &target, depth + 1)?;
        } else if ft.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Copy an exported activation record file or bundle into `dst_records_dir`,
/// normalizing its relative layout so `pack::activation_prefix(&dst_records_dir)`
/// always resolves cleanly.
fn copy_activation_records(src: &Path, dst_records_dir: &Path) -> Result<()> {
    let prefix = pack::activation_prefix(src)?;
    if dst_records_dir.exists() {
        fs::remove_dir_all(dst_records_dir)?;
    }
    let rel_prefix = prefix.trim_start_matches('/');
    let target_base = if rel_prefix.is_empty() {
        dst_records_dir.to_path_buf()
    } else {
        dst_records_dir.join(rel_prefix)
    };
    // Flat export bundle (identity.json beside activation_record.plist):
    // lay the files out into the Lockdown tree the guest expects and leave
    // bundle-only files (identity.json, meta.json) out of the guest tree.
    if src.is_dir()
        && src.join("activation_record.plist").is_file()
        && !src.join("activation_records").is_dir()
    {
        let records_dir = target_base.join("activation_records");
        fs::create_dir_all(&records_dir)?;
        for entry in fs::read_dir(src)?.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "activation_record.plist" || name.ends_with("_record.plist") {
                fs::copy(&path, records_dir.join(&name))?;
            } else if matches!(
                name.as_str(),
                "data_ark.plist"
                    | "device_private_key.pem"
                    | "device_public_key.pem"
                    | "IC-Info.sidv"
                    | "IC-Info.sisv"
                    | "com.apple.commcenter.plist"
            ) {
                fs::copy(&path, target_base.join(&name))?;
            }
        }
        return Ok(());
    }
    if src.is_file() {
        fs::create_dir_all(&target_base)?;
        let file_name = src.file_name().context("activation record file name missing")?;
        fs::copy(src, target_base.join(file_name))?;
    } else {
        copy_tree_no_symlinks(src, &target_base, 0)?;
    }
    Ok(())
}

/// Import a real donor device's `identity.json` and optional activation records
/// into a self-contained managed profile directory.
pub fn import_donor(
    config_dir: &Path,
    device: Device,
    name: Option<&str>,
    identity_src: &Path,
    records_src: Option<&Path>,
) -> Result<Profile> {
    let parsed = donor::identity(identity_src)?;
    if let Some(rec_src) = records_src {
        pack::activation_prefix(rec_src)?;
        if matches!(
            donor::records(rec_src, parsed.udid.as_deref())?,
            Records::Foreign
        ) {
            bail!("the selected activation record belongs to another device");
        }
    }
    let id = random_id("donor")?;
    let dir = profile_dir(config_dir, &id)?;
    fs::create_dir_all(&dir)?;
    let result = (|| -> Result<Profile> {
        let raw_identity = fs::read(identity_src)
            .with_context(|| format!("read {}", identity_src.display()))?;
        atomic_write(&dir.join("identity.json"), &raw_identity)?;
        if let Some(rec_src) = records_src {
            copy_activation_records(rec_src, &dir.join("records"))?;
        }
        let default_name = if !parsed.serial.is_empty() {
            format!("{} ({})", device.display_name(), parsed.serial)
        } else {
            format!("Imported {}", device.display_name())
        };
        let label = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(default_name);
        let profile = Profile {
            id: id.clone(),
            name: label,
            device,
            kind: ProfileKind::Donor,
            created_at: now_secs(),
            serial: parsed.serial,
            udid: parsed.udid,
        };
        save_meta(config_dir, &profile)?;
        Ok(profile)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    result
}

pub fn replace_donor_identity(config_dir: &Path, id: &str, identity_src: &Path) -> Result<Profile> {
    let mut profile = load(config_dir, id)?;
    ensure!(
        profile.kind == ProfileKind::Donor,
        "only donor profiles accept an exported device identity"
    );
    let parsed = donor::identity(identity_src)?;
    let raw_identity = fs::read(identity_src)
        .with_context(|| format!("read {}", identity_src.display()))?;
    atomic_write(&identity_path(config_dir, id)?, &raw_identity)?;
    profile.serial = parsed.serial;
    profile.udid = parsed.udid;
    save_meta(config_dir, &profile)?;
    Ok(profile)
}

pub fn replace_donor_records(
    config_dir: &Path,
    id: &str,
    records_src: Option<&Path>,
) -> Result<Profile> {
    let profile = load(config_dir, id)?;
    ensure!(
        profile.kind == ProfileKind::Donor,
        "only donor profiles accept activation records"
    );
    let dst = records_dir(config_dir, id)?;
    match records_src {
        Some(src) => {
            pack::activation_prefix(src)?;
            if matches!(
                donor::records(src, profile.udid.as_deref())?,
                Records::Foreign
            ) {
                bail!("the selected activation record belongs to another device");
            }
            copy_activation_records(src, &dst)?;
        }
        None => {
            if dst.exists() {
                fs::remove_dir_all(&dst)?;
            }
        }
    }
    Ok(profile)
}

pub fn export_backup(config_dir: &Path, id: &str, dest_parent: &Path) -> Result<PathBuf> {
    let profile = load(config_dir, id)?;
    let src = profile_dir(config_dir, id)?;
    let slug: String = profile
        .name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let folder_name = if slug.is_empty() {
        format!("alumina-profile-{}", profile.id)
    } else {
        format!("{slug}-{}", profile.id)
    };
    let dst = dest_parent.join(folder_name);
    ensure!(!dst.exists(), "export destination {} already exists", dst.display());
    copy_tree_no_symlinks(&src, &dst, 0)?;
    Ok(dst)
}

/// Delete a non-default profile and any isolated data volumes owned by it under `storage_dir`.
pub fn delete(config_dir: &Path, storage_dir: Option<&Path>, id: &str) -> Result<()> {
    let profile = load(config_dir, id)?;
    ensure!(
        !profile.is_default_virtual(),
        "the default virtual profile cannot be deleted"
    );
    let dir = profile_dir(config_dir, id)?;
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    if let Some(storage) = storage_dir {
        let volumes = storage.join("volumes");
        if let Ok(entries) = fs::read_dir(&volumes) {
            for entry in entries.flatten() {
                let candidate = entry.path().join(id);
                if candidate.is_dir() {
                    let _ = fs::remove_dir_all(candidate);
                }
            }
        }
    }
    Ok(())
}

/// Migrate a legacy flat `volumes/<device>-<build>/user-volume.bin` into
/// `volumes/<device>-<build>/<profile_id>/user-volume.bin` on first use so
/// upgrading users keep their saved data volume seamlessly.
pub fn migrate_legacy_volume_if_needed(
    legacy_dir: &Path,
    profile_vol_dir: &Path,
) -> Result<bool> {
    let legacy_bin = legacy_dir.join("user-volume.bin");
    let target_bin = profile_vol_dir.join("user-volume.bin");
    if target_bin.is_file() || !legacy_bin.is_file() {
        return Ok(false);
    }
    fs::create_dir_all(profile_vol_dir)?;
    fs::rename(&legacy_bin, &target_bin)
        .with_context(|| format!("migrate legacy volume {}", legacy_bin.display()))?;
    let legacy_lock = legacy_dir.join("user-volume.lock");
    let _ = fs::remove_file(legacy_lock);
    Ok(true)
}

/// Migrate legacy external `identity` / `activation_records` entries in
/// `Settings` into managed donor profiles under `<config_dir>/profiles/`.
/// Safe and idempotent: runs only when a device has no `active_profile` yet.
#[cfg(target_os = "macos")]
pub fn migrate_legacy_settings(config_dir: &Path, settings: &mut crate::settings::Settings) -> bool {
    let mut changed = false;
    for device in Device::ALL {
        let _ = ensure_default_virtual(config_dir, device);
        if settings.active_profile(device).is_some() {
            continue;
        }
        let legacy_identity = settings.identity(device).cloned();
        let legacy_records = settings.activation_records(device).cloned();
        if legacy_identity.is_none() && legacy_records.is_none() {
            continue;
        }
        let want_donor = settings.activation_mode(device) == crate::settings::ActivationMode::RealDonor;
        let imported = match legacy_identity.as_deref() {
            Some(id_path) if id_path.is_file() => {
                let rec = legacy_records.as_deref().filter(|p| p.exists());
                import_donor(config_dir, device, None, id_path, rec)
                    .or_else(|_| import_donor(config_dir, device, None, id_path, None))
                    .ok()
            }
            _ => None,
        };
        if let Some(profile) = imported {
            let chosen = if want_donor {
                profile.id
            } else {
                default_virtual_id(device)
            };
            settings.set_active_profile(device, Some(chosen));
            settings.set_identity(device, None);
            settings.set_activation_records(device, None);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("alumina-profiles-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn default_virtual_profile_creates_persists_regenerates_and_migrates_legacy_virtual() -> Result<()> {
        let root = temp_root("virtual")?;
        let result = (|| -> Result<()> {
            // Seed a Phase 1 legacy virtual identity and verify default profile inherits it.
            let legacy = VirtualIdentity::load_or_create(&root, Device::IPhone4_1)?;
            let def = ensure_default_virtual(&root, Device::IPhone4_1)?;
            assert!(def.is_default_virtual());
            assert_eq!(def.serial, legacy.serial);
            assert_eq!(def.udid, Some(legacy.udid()));
            assert_eq!(load_virtual_identity(&root, &def.id, Device::IPhone4_1)?, legacy);

            // Creating a second virtual profile gives a distinct synthetic identity.
            let second = create_virtual(&root, Device::IPhone4_1, Some("Test Sandbox"))?;
            assert_eq!(second.name, "Test Sandbox");
            assert_ne!(second.serial, def.serial);
            let all = list(&root, Device::IPhone4_1)?;
            assert_eq!(all.len(), 2);
            assert_eq!(all[0].id, def.id);
            assert_eq!(all[1].id, second.id);

            // Regenerate updates both identity.json and profile.json metadata.
            let regen = regenerate_virtual(&root, &second.id)?;
            assert_ne!(regen.serial, second.serial);
            assert_eq!(load(&root, &second.id)?.serial, regen.serial);

            // Rename and export backup.
            let renamed = rename(&root, &second.id, "Sandbox Renamed")?;
            assert_eq!(renamed.name, "Sandbox Renamed");
            let backup_parent = root.join("backups");
            fs::create_dir_all(&backup_parent)?;
            let exported = export_backup(&root, &second.id, &backup_parent)?;
            assert!(exported.join("profile.json").is_file());
            assert!(exported.join("identity.json").is_file());

            // Default virtual profile cannot be deleted; custom one can and cleans its volumes.
            assert!(delete(&root, Some(&root), &def.id).is_err());
            let vol_dir = root.join("volumes/iPhone4,1-10B329").join(&second.id);
            fs::create_dir_all(&vol_dir)?;
            fs::write(vol_dir.join("user-volume.bin"), b"vol")?;
            delete(&root, Some(&root), &second.id)?;
            assert!(!vol_dir.exists());
            assert_eq!(list(&root, Device::IPhone4_1)?.len(), 1);
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn donor_import_copies_files_validates_udid_and_survives_source_removal() -> Result<()> {
        let root = temp_root("donor")?;
        let result = (|| -> Result<()> {
            let src = root.join("external-donor");
            let lockdown = src.join("Lockdown");
            fs::create_dir_all(lockdown.join("activation_records"))?;
            let id_json = serde_json::json!({
                "IODeviceTree:/": {"serial-number": "C39SAMPLE001"},
                "IODeviceTree:/chosen": {"unique-chip-id": 4003045371145u64},
                "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": "44:d8:84:39:78:0c"},
                "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": "44:d8:84:39:78:0d"}
            });
            let id_src = src.join("identity.json");
            fs::write(&id_src, serde_json::to_vec(&id_json)?)?;
            let udid = donor::udid("C39SAMPLE001", 4003045371145, "44:d8:84:39:78:0c", "44:d8:84:39:78:0d");

            // Reject foreign record on import.
            let foreign_record = [b"bplist00AccountToken".as_slice(), b"0000000000000000000000000000000000000000"].concat();
            fs::write(lockdown.join("activation_records/activation_record.plist"), &foreign_record)?;
            assert!(import_donor(&root, Device::IPhone4_1, Some("Bad"), &id_src, Some(&lockdown)).is_err());

            // Matching record imports cleanly and survives deleting the original external directory.
            let good_record = [b"bplist00AccountToken".as_slice(), udid.as_bytes()].concat();
            fs::write(lockdown.join("activation_records/activation_record.plist"), &good_record)?;
            let imported = import_donor(&root, Device::IPhone4_1, Some("My 4s"), &id_src, Some(&lockdown))?;
            assert_eq!(imported.kind, ProfileKind::Donor);
            assert_eq!(imported.serial, "C39SAMPLE001");
            assert_eq!(imported.udid.as_deref(), Some(udid.as_str()));

            fs::remove_dir_all(&src)?;
            let managed_id = identity_path(&root, &imported.id)?;
            assert_eq!(donor::identity(&managed_id)?.udid.as_deref(), Some(udid.as_str()));
            let managed_rec = existing_records_dir(&root, &imported.id)?.expect("managed records");
            assert_eq!(pack::activation_prefix(&managed_rec)?, "");
            assert_eq!(donor::records(&managed_rec, Some(&udid))?, Records::Matching(1));
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn legacy_flat_volume_migrates_once_into_active_profile_dir() -> Result<()> {
        let root = temp_root("vol-migrate")?;
        let result = (|| -> Result<()> {
            let legacy = root.join("volumes/iPhone4,1-10B329");
            let prof_a = legacy.join("donor-111111");
            let prof_b = legacy.join("virtual-iPhone4,1");
            fs::create_dir_all(&legacy)?;
            fs::write(legacy.join("user-volume.bin"), b"N94DATA1legacy")?;

            assert!(migrate_legacy_volume_if_needed(&legacy, &prof_a)?);
            assert!(!legacy.join("user-volume.bin").exists());
            assert_eq!(fs::read(prof_a.join("user-volume.bin"))?, b"N94DATA1legacy");

            // Second profile does not receive the migrated volume and starts fresh.
            assert!(!migrate_legacy_volume_if_needed(&legacy, &prof_b)?);
            assert!(!prof_b.join("user-volume.bin").exists());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
