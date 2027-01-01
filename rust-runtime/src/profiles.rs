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
    firmware::Release,
    pack::{self, Device},
};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdentityKey {
    /// Canonical lowercase 40-char UDID (preferred identity grouping key).
    Udid(String),
    /// Uppercase serial fallback ONLY when UDID is absent; never used to auto-merge or overwrite.
    Serial(String),
    /// Standalone fallback keyed by profile ID.
    Unique(String),
}

impl IdentityKey {
    pub fn stable_id(&self) -> String {
        match self {
            Self::Udid(u) => format!("udid:{u}"),
            Self::Serial(s) => format!("serial:{s}"),
            Self::Unique(id) => format!("id:{id}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeSummary {
    pub build: String,
    pub ios_version: String,
    pub path: PathBuf,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ActivationSummary {
    pub has_records: bool,
    /// True whenever `records/` exists and contains any entry (even unrecognized files,
    /// symlinks, or subdirectories), preventing reuse from overwriting or deleting it.
    pub has_any_entries: bool,
    pub file_count: usize,
    /// Short deterministic SHA-256 prefix over sorted relative paths + bytes of `records/`.
    pub fingerprint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileEnvironment {
    pub profile: Profile,
    pub volumes: Vec<VolumeSummary>,
    pub activation: ActivationSummary,
}

impl ProfileEnvironment {
    pub fn volume_for_build(&self, build: &str) -> Option<&VolumeSummary> {
        self.volumes.iter().find(|v| v.build == build)
    }

    /// Human-friendly environment label with redundant serial stripped.
    /// When sibling environments in the same identity group share the same cleaned base name
    /// (for example, two historical imports named `iPhone 4s (<SERIAL>)`), disambiguates them
    /// cleanly using their saved OS versions or short profile ID suffix.
    pub fn display_label(&self, has_sibling_name_collision: bool) -> String {
        let base = strip_redundant_serial(&self.profile.name, &self.profile.serial);
        if !has_sibling_name_collision {
            return base;
        }
        if !self.volumes.is_empty() {
            let versions: Vec<&str> = self.volumes.iter().map(|v| v.ios_version.as_str()).collect();
            return format!("{base} · iOS {}", versions.join(" / "));
        }
        let short_id = self
            .profile
            .id
            .rsplit('-')
            .next()
            .unwrap_or(&self.profile.id);
        let tag = &short_id[..short_id.len().min(6)];
        format!("{base} · #{tag}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityGroup {
    pub key: IdentityKey,
    pub device: Device,
    pub kind: ProfileKind,
    /// Clean display title for the device identity (never duplicates the serial number).
    pub title: String,
    /// Canonical serial number for this identity, displayed once in the group header.
    pub serial: String,
    pub udid: Option<String>,
    pub environments: Vec<ProfileEnvironment>,
}

impl IdentityGroup {
    pub fn stable_id(&self) -> String {
        format!("{}:{}:{}", self.device.product_type(), self.kind.as_str(), self.key.stable_id())
    }

    pub fn contains(&self, profile_id: &str) -> bool {
        self.environments.iter().any(|e| e.profile.id == profile_id)
    }

    /// Returns true if sibling environments in this group hold differing activation record sets
    /// (e.g. one has 3 files and another has 6 files or a different fingerprint).
    pub fn has_distinct_activation_sets(&self) -> bool {
        let Some(first) = self.environments.first() else {
            return false;
        };
        self.environments.iter().skip(1).any(|env| {
            env.activation.has_records != first.activation.has_records
                || env.activation.fingerprint != first.activation.fingerprint
        })
    }

    /// Whether multiple environments in this group share the exact same cleaned name
    /// and therefore benefit from automatic OS-version / short-ID disambiguation.
    pub fn has_environment_name_collision(&self, profile: &Profile) -> bool {
        if self.environments.len() <= 1 {
            return false;
        }
        let cleaned = strip_redundant_serial(&profile.name, &profile.serial).to_ascii_lowercase();
        self.environments
            .iter()
            .filter(|e| strip_redundant_serial(&e.profile.name, &e.profile.serial).to_ascii_lowercase() == cleaned)
            .count()
            > 1
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportInspection {
    pub serial: String,
    pub udid: Option<String>,
    pub records_file_count: usize,
    pub records_fingerprint: Option<String>,
    /// Existing donor environments for `device` with an exact matching UDID.
    pub matching_environments: Vec<ProfileEnvironment>,
    /// Existing donor environments sharing the serial number ONLY (different or missing UDID).
    /// Never eligible for reuse or auto-merge.
    pub serial_only_matches: Vec<ProfileEnvironment>,
}

impl ImportInspection {
    pub fn has_exact_identity_match(&self) -> bool {
        !self.matching_environments.is_empty()
    }

    /// True if `env` already holds activation records whose content differs from the incoming records.
    pub fn records_differ_from(&self, env: &ProfileEnvironment) -> bool {
        if self.records_fingerprint.is_none() || !env.activation.has_records {
            return false;
        }
        self.records_fingerprint != env.activation.fingerprint
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DuplicateImportPolicy {
    /// Always create a brand-new independent environment under the same identity group,
    /// leaving all existing environments, volumes, and activation records untouched.
    CreateNewEnvironment { name: Option<String> },
    /// Reuse an existing environment that has the EXACT same UDID.
    /// Never overwrites existing volumes or existing non-empty activation records;
    /// only fills missing activation records if the target currently has none.
    ReuseExistingEnvironment { target_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportOutcome {
    CreatedNew,
    ReusedPreservedExistingRecords,
    ReusedFilledMissingRecords,
}

/// Remove redundant trailing serial decorations like `" (SERIAL)"`, `" - SERIAL"`,
/// `" · SERIAL"`, or `" SERIAL"` from a profile display name so the serial is never
/// rendered twice on the same row.
pub fn strip_redundant_serial(name: &str, serial: &str) -> String {
    let trimmed = name.trim();
    let ser = serial.trim();
    if trimmed.is_empty() || ser.is_empty() {
        return trimmed.to_owned();
    }
    let lower_name = trimmed.to_ascii_lowercase();
    let lower_ser = ser.to_ascii_lowercase();
    let suffixes = [
        format!(" ({lower_ser})"),
        format!("({lower_ser})"),
        format!(" - {lower_ser}"),
        format!(" · {lower_ser}"),
        format!(" {lower_ser}"),
    ];
    for suf in &suffixes {
        if lower_name.ends_with(suf) && trimmed.len() > suf.len() {
            let cut = trimmed[..trimmed.len() - suf.len()].trim_end();
            if !cut.is_empty() {
                return cut.to_owned();
            }
        }
    }
    trimmed.to_owned()
}

impl Profile {
    pub fn is_default_virtual(&self) -> bool {
        self.id == default_virtual_id(self.device)
    }

    pub fn identity_key(&self) -> IdentityKey {
        if let Some(udid) = self.udid.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            IdentityKey::Udid(udid.to_ascii_lowercase())
        } else if !self.serial.trim().is_empty() {
            IdentityKey::Serial(self.serial.trim().to_ascii_uppercase())
        } else {
            IdentityKey::Unique(self.id.clone())
        }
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

pub fn wifi_config_path(config_dir: &Path, id: &str) -> Result<PathBuf> {
    Ok(profile_dir(config_dir, id)?.join("wifi.json"))
}

/// Load a profile's isolated Wi-Fi configuration (`<profile>/wifi.json`),
/// falling back to defaults when absent or damaged. Never touches `identity.json`
/// or `records/`.
pub fn load_wifi_config(config_dir: &Path, id: &str) -> crate::wifi_config::WifiConfig {
    let Ok(path) = wifi_config_path(config_dir, id) else {
        return crate::wifi_config::WifiConfig::default();
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return crate::wifi_config::WifiConfig::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return crate::wifi_config::WifiConfig::default();
    };
    crate::wifi_config::WifiConfig::from_json(&value)
}

/// Persist a profile's isolated Wi-Fi configuration (`<profile>/wifi.json`).
/// Removes the file when reset to default so uncustomized profiles stay clean.
pub fn save_wifi_config(
    config_dir: &Path,
    id: &str,
    cfg: &crate::wifi_config::WifiConfig,
) -> Result<()> {
    let path = wifi_config_path(config_dir, id)?;
    if cfg.is_default() {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        return Ok(());
    }
    let normalized = cfg.validate().map_err(|errs| {
        anyhow::anyhow!(
            "invalid Wi-Fi config: {}",
            errs.into_iter()
                .map(|(f, m)| format!("{f}: {m}"))
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;
    let text = serde_json::to_string_pretty(&normalized.to_json())?;
    atomic_write(&path, text.as_bytes())
}

pub fn location_config_path(config_dir: &Path, id: &str) -> Result<PathBuf> {
    Ok(profile_dir(config_dir, id)?.join("location.json"))
}

pub fn baseband_config_path(config_dir: &Path, id: &str) -> Result<PathBuf> {
    Ok(profile_dir(config_dir, id)?.join("baseband.json"))
}

/// Load a profile's isolated Baseband & Cellular Data configuration (`<profile>/baseband.json`).
/// Returns `None` when absent so callers can fall back to the device-level default in `settings.json`.
/// Never touches `identity.json` or `records/`.
pub fn load_baseband_config(
    config_dir: &Path,
    id: &str,
    device: Device,
) -> Option<crate::baseband::BasebandConfig> {
    let path = baseband_config_path(config_dir, id).ok()?;
    let text = fs::read_to_string(&path).ok()?;
    let value = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    Some(crate::baseband::BasebandConfig::from_json(&value, Some(device)))
}

/// Persist a profile's isolated Baseband & Cellular Data configuration (`<profile>/baseband.json`).
/// Removes the file when reset to default so uncustomized profiles stay clean.
pub fn save_baseband_config(
    config_dir: &Path,
    id: &str,
    cfg: &crate::baseband::BasebandConfig,
) -> Result<()> {
    let path = baseband_config_path(config_dir, id)?;
    if cfg.is_default() {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&cfg.to_json())?;
    atomic_write(&path, text.as_bytes())
}

/// Load a profile's isolated Location & GPS configuration (`<profile>/location.json`),
/// falling back to defaults when absent or damaged. Never touches `identity.json`
/// or `records/`.
pub fn load_location_config(config_dir: &Path, id: &str) -> crate::location_config::LocationConfig {
    let Ok(path) = location_config_path(config_dir, id) else {
        return crate::location_config::LocationConfig::default();
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return crate::location_config::LocationConfig::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return crate::location_config::LocationConfig::default();
    };
    crate::location_config::LocationConfig::from_json(&value)
}

/// Persist a profile's isolated Location & GPS configuration (`<profile>/location.json`).
/// Removes the file when reset to default so uncustomized profiles stay clean.
pub fn save_location_config(
    config_dir: &Path,
    id: &str,
    cfg: &crate::location_config::LocationConfig,
) -> Result<()> {
    let path = location_config_path(config_dir, id)?;
    if cfg.is_default() {
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        return Ok(());
    }
    cfg.validate()?;
    let text = serde_json::to_string_pretty(&cfg.to_json())?;
    atomic_write(&path, text.as_bytes())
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

/// Copy an exported activation record file or bundle into a brand-new empty
/// directory `dst_records_dir`, normalizing its relative layout so
/// `pack::activation_prefix(&dst_records_dir)` always resolves cleanly.
/// Never deletes an existing `dst_records_dir`.
fn copy_activation_records_into_empty(src: &Path, dst_records_dir: &Path) -> Result<()> {
    let prefix = pack::activation_prefix(src)?;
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
        for entry in fs::read_dir(src)? {
            let entry = entry?;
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

/// Copy an exported activation record file or bundle into `dst_records_dir`,
/// normalizing its relative layout so `pack::activation_prefix(&dst_records_dir)`
/// always resolves cleanly. Used only for brand-new profiles or explicit replacement.
fn copy_activation_records(src: &Path, dst_records_dir: &Path) -> Result<()> {
    let parent = dst_records_dir
        .parent()
        .context("records destination has no parent directory")?;
    let staging = parent.join(random_id("records-staging")?);
    let staged = (|| -> Result<()> {
        fs::create_dir_all(&staging)?;
        copy_activation_records_into_empty(src, &staging)?;
        Ok(())
    })();
    if let Err(err) = staged {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    if dst_records_dir.exists() {
        fs::remove_dir_all(dst_records_dir)?;
    }
    if let Err(err) = fs::rename(&staging, dst_records_dir) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err.into());
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecordsDirState {
    Absent,
    EmptyDir,
    Occupied(ActivationSummary),
}

/// Strictly inspect a managed profile's `records/` directory without swallowing any I/O error.
/// Any existing non-empty directory (including unrecognized files, symlinks, or subdirectories)
/// is reported as `Occupied` so reuse can never overwrite or clear it.
fn records_dir_state(dir: &Path) -> Result<RecordsDirState> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(RecordsDirState::Absent),
        Err(e) => return Err(e).with_context(|| format!("inspect activation records {}", dir.display())),
    };
    if !meta.is_dir() {
        return Ok(RecordsDirState::Occupied(ActivationSummary {
            has_records: false,
            has_any_entries: true,
            file_count: 0,
            fingerprint: None,
        }));
    }
    let mut entry_count = 0usize;
    for entry in fs::read_dir(dir).with_context(|| format!("read activation records {}", dir.display()))? {
        let _ = entry.with_context(|| format!("iterate activation records {}", dir.display()))?;
        entry_count += 1;
    }
    if entry_count == 0 {
        return Ok(RecordsDirState::EmptyDir);
    }
    let mut summary = inspect_activation_source(dir)?;
    summary.has_any_entries = true;
    Ok(RecordsDirState::Occupied(summary))
}

/// Non-destructive staged fill for missing activation records during environment reuse.
/// Strictly refuses to overwrite or delete any existing non-empty `dst_records_dir`,
/// and never calls `remove_dir_all` on `dst_records_dir`.
fn fill_missing_activation_records_staged(src: &Path, dst_records_dir: &Path) -> Result<bool> {
    let state = records_dir_state(dst_records_dir)?;
    if matches!(state, RecordsDirState::Occupied(_)) {
        return Ok(false);
    }
    let parent = dst_records_dir
        .parent()
        .context("records destination has no parent directory")?;
    let staging = parent.join(random_id("records-staging")?);
    let stage_res = (|| -> Result<()> {
        fs::create_dir_all(&staging)?;
        copy_activation_records_into_empty(src, &staging)?;
        Ok(())
    })();
    if let Err(err) = stage_res {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    // Re-check and commit without ever calling `remove_dir_all` on `dst_records_dir`:
    // if `dst_records_dir` is an existing empty directory, `fs::remove_dir` atomically
    // refuses with ENOTEMPTY if any entry appeared concurrently.
    let commit_res = (|| -> Result<()> {
        if matches!(state, RecordsDirState::EmptyDir) {
            fs::remove_dir(dst_records_dir).with_context(|| {
                format!(
                    "refusing to replace non-empty activation records directory {}",
                    dst_records_dir.display()
                )
            })?;
        } else if fs::symlink_metadata(dst_records_dir).is_ok() {
            bail!(
                "refusing to overwrite existing activation records path {}",
                dst_records_dir.display()
            );
        }
        fs::rename(&staging, dst_records_dir)
            .with_context(|| format!("commit staged activation records to {}", dst_records_dir.display()))?;
        Ok(())
    })();
    if let Err(err) = commit_res {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    Ok(true)
}

fn collect_tree_files(root: &Path, dir: &Path, depth: usize, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    ensure!(depth < 16, "directory is nested too deeply");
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
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_tree_files(root, &path, depth + 1, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

/// Compute a read-only deterministic fingerprint and file count for a directory or single activation file.
fn inspect_activation_source(src: &Path) -> Result<ActivationSummary> {
    if !src.exists() {
        return Ok(ActivationSummary::default());
    }
    let mut files = Vec::new();
    if src.is_file() {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "activation_record.plist".into());
        files.push((name, src.to_path_buf()));
    } else if src.is_dir() {
        // Match copy_activation_records filtering for flat export bundles so inspection
        // compares the exact activation material that would be stored in `records/`.
        if src.join("activation_record.plist").is_file() && !src.join("activation_records").is_dir() {
            for entry in fs::read_dir(src)?.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == "activation_record.plist" || name.ends_with("_record.plist") {
                    files.push((format!("activation_records/{name}"), path));
                } else if matches!(
                    name.as_str(),
                    "data_ark.plist"
                        | "device_private_key.pem"
                        | "device_public_key.pem"
                        | "IC-Info.sidv"
                        | "IC-Info.sisv"
                        | "com.apple.commcenter.plist"
                ) {
                    files.push((name, path));
                }
            }
        } else {
            collect_tree_files(src, src, 0, &mut files)?;
            // Strip any leading `private/var/root/Library/Lockdown/` so flat vs full-tree
            // exports of identical files produce the same fingerprint!
            for (rel, _) in &mut files {
                if let Some(stripped) = rel.strip_prefix("private/var/root/Library/Lockdown/") {
                    *rel = stripped.to_owned();
                } else if let Some(stripped) = rel.strip_prefix("var/root/Library/Lockdown/") {
                    *rel = stripped.to_owned();
                }
            }
        }
    }
    if files.is_empty() {
        return Ok(ActivationSummary::default());
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (rel, path) in &files {
        let bytes = fs::read(path)?;
        hasher.update((rel.len() as u64).to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    let digest = format!("{:x}", hasher.finalize());
    Ok(ActivationSummary {
        has_records: true,
        has_any_entries: true,
        file_count: files.len(),
        fingerprint: Some(digest[..8].to_owned()),
    })
}

pub fn inspect_profile_activation(config_dir: &Path, id: &str) -> Result<ActivationSummary> {
    let dir = records_dir(config_dir, id)?;
    match records_dir_state(&dir)? {
        RecordsDirState::Absent | RecordsDirState::EmptyDir => Ok(ActivationSummary::default()),
        RecordsDirState::Occupied(summary) => Ok(summary),
    }
}

/// Scan `storage_dir/volumes/<device>-<build>/<profile_id>/user-volume.bin` read-only
/// for every saved data volume owned by `profile_id`.
pub fn list_profile_volumes(
    storage_dir: Option<&Path>,
    device: Device,
    profile_id: &str,
) -> Vec<VolumeSummary> {
    let Some(storage) = storage_dir else {
        return Vec::new();
    };
    let volumes_root = storage.join("volumes");
    let Ok(entries) = fs::read_dir(&volumes_root) else {
        return Vec::new();
    };
    let prefix = format!("{}-", device.product_type());
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let Some(build) = dir_name.strip_prefix(&prefix) else {
            continue;
        };
        if build.is_empty() {
            continue;
        }
        let vol_bin = entry.path().join(profile_id).join("user-volume.bin");
        let Ok(meta) = fs::metadata(&vol_bin) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let ios_version = Release::for_device(device)
            .find(|r| r.build == build)
            .map(|r| r.version.to_owned())
            .unwrap_or_else(|| build.to_owned());
        out.push(VolumeSummary {
            build: build.to_owned(),
            ios_version,
            path: vol_bin,
            bytes: meta.len(),
        });
    }
    out.sort_by(|a, b| a.ios_version.cmp(&b.ios_version).then_with(|| a.build.cmp(&b.build)));
    out
}

/// Group all profiles for `device` by `(kind, identity_key)` strictly read-only,
/// preserving every individual environment, its saved OS volumes, and its activation
/// record summary without mutating or merging any on-disk files.
pub fn group_profiles(
    config_dir: &Path,
    storage_dir: Option<&Path>,
    device: Device,
) -> Result<Vec<IdentityGroup>> {
    let profiles = list(config_dir, device)?;
    let mut groups: Vec<IdentityGroup> = Vec::new();
    let mut index_by_key: HashMap<(u8, IdentityKey), usize> = HashMap::new();

    for profile in profiles {
        let key = profile.identity_key();
        let kind_tag = match profile.kind {
            ProfileKind::Virtual => 0u8,
            ProfileKind::Donor => 1u8,
        };
        let env = ProfileEnvironment {
            volumes: list_profile_volumes(storage_dir, device, &profile.id),
            activation: if profile.kind == ProfileKind::Donor {
                inspect_profile_activation(config_dir, &profile.id).unwrap_or_default()
            } else {
                ActivationSummary::default()
            },
            profile,
        };
        if let Some(&idx) = index_by_key.get(&(kind_tag, key.clone())) {
            let group = &mut groups[idx];
            if group.serial.is_empty() && !env.profile.serial.is_empty() {
                group.serial = env.profile.serial.clone();
            }
            if group.udid.is_none() && env.profile.udid.is_some() {
                group.udid = env.profile.udid.clone();
            }
            group.environments.push(env);
        } else {
            let title = {
                let cleaned = strip_redundant_serial(&env.profile.name, &env.profile.serial);
                if cleaned.is_empty() {
                    env.profile.device.display_name().to_owned()
                } else {
                    cleaned
                }
            };
            let idx = groups.len();
            index_by_key.insert((kind_tag, key.clone()), idx);
            groups.push(IdentityGroup {
                key,
                device,
                kind: env.profile.kind,
                title,
                serial: env.profile.serial.clone(),
                udid: env.profile.udid.clone(),
                environments: vec![env],
            });
        }
    }
    Ok(groups)
}

/// Inspect a donor import before writing anything to disk so callers can detect
/// duplicate identities (exact UDID match) separately from serial-only collisions.
pub fn inspect_donor_import(
    config_dir: &Path,
    storage_dir: Option<&Path>,
    device: Device,
    identity_src: &Path,
    records_src: Option<&Path>,
) -> Result<ImportInspection> {
    let parsed = donor::identity(identity_src)?;
    let rec_summary = if let Some(rec_src) = records_src {
        pack::activation_prefix(rec_src)?;
        if matches!(
            donor::records(rec_src, parsed.udid.as_deref())?,
            Records::Foreign
        ) {
            bail!("the selected activation record belongs to another device");
        }
        inspect_activation_source(rec_src)?
    } else {
        ActivationSummary::default()
    };

    let existing = list(config_dir, device)?;
    let mut matching_environments = Vec::new();
    let mut serial_only_matches = Vec::new();

    for profile in existing {
        if profile.kind != ProfileKind::Donor {
            continue;
        }
        let udid_match = match (parsed.udid.as_deref(), profile.udid.as_deref()) {
            (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => a.eq_ignore_ascii_case(b),
            _ => false,
        };
        let serial_match = !parsed.serial.is_empty()
            && !profile.serial.is_empty()
            && parsed.serial.eq_ignore_ascii_case(&profile.serial);
        if udid_match {
            let activation = inspect_profile_activation(config_dir, &profile.id).with_context(|| {
                format!(
                    "failed to inspect existing activation records for profile {}; aborting import to protect existing data",
                    profile.id
                )
            })?;
            matching_environments.push(ProfileEnvironment {
                volumes: list_profile_volumes(storage_dir, device, &profile.id),
                activation,
                profile,
            });
        } else if serial_match {
            let activation = inspect_profile_activation(config_dir, &profile.id).unwrap_or_default();
            serial_only_matches.push(ProfileEnvironment {
                volumes: list_profile_volumes(storage_dir, device, &profile.id),
                activation,
                profile,
            });
        }
    }

    Ok(ImportInspection {
        serial: parsed.serial,
        udid: parsed.udid,
        records_file_count: rec_summary.file_count,
        records_fingerprint: rec_summary.fingerprint,
        matching_environments,
        serial_only_matches,
    })
}

/// Import a donor dump using an explicit duplicate-handling policy.
/// Never auto-merges or overwrites records based solely on serial number.
pub fn import_donor_with_policy(
    config_dir: &Path,
    storage_dir: Option<&Path>,
    device: Device,
    identity_src: &Path,
    records_src: Option<&Path>,
    policy: DuplicateImportPolicy,
) -> Result<(Profile, ImportOutcome)> {
    match policy {
        DuplicateImportPolicy::CreateNewEnvironment { name } => {
            let created = import_donor(config_dir, device, name.as_deref(), identity_src, records_src)?;
            Ok((created, ImportOutcome::CreatedNew))
        }
        DuplicateImportPolicy::ReuseExistingEnvironment { target_id } => {
            let inspection = inspect_donor_import(config_dir, storage_dir, device, identity_src, records_src)?;
            let target_env = inspection
                .matching_environments
                .into_iter()
                .find(|e| e.profile.id == target_id)
                .with_context(|| {
                    format!(
                        "cannot reuse profile {target_id}: exact UDID match is required (never merged by serial alone)"
                    )
                })?;
            // Strictly verify target records directory state without swallowing any I/O error.
            // Never overwrite or clear existing records or any non-empty unrecognized directory;
            // only fill missing records via staged, non-destructive commit.
            let target_records = records_dir(config_dir, &target_id)?;
            match records_dir_state(&target_records)? {
                RecordsDirState::Occupied(_) => {
                    return Ok((target_env.profile, ImportOutcome::ReusedPreservedExistingRecords));
                }
                RecordsDirState::Absent | RecordsDirState::EmptyDir => {
                    if let Some(rec_src) = records_src {
                        let filled = fill_missing_activation_records_staged(rec_src, &target_records)?;
                        if filled {
                            return Ok((target_env.profile, ImportOutcome::ReusedFilledMissingRecords));
                        }
                    }
                    Ok((target_env.profile, ImportOutcome::ReusedPreservedExistingRecords))
                }
            }
        }
    }
}

/// Create a new independent test environment that shares the exact same device identity
/// (`identity.json` and, for Donor profiles, `records/`) as `source_id`, with its own
/// isolated `profile_id` and fresh data volume. Leaves `source_id` and all its volumes untouched.
pub fn clone_identity_environment(
    config_dir: &Path,
    source_id: &str,
    name: Option<&str>,
) -> Result<Profile> {
    let source = load(config_dir, source_id)?;
    let prefix = match source.kind {
        ProfileKind::Virtual => "virtual",
        ProfileKind::Donor => "donor",
    };
    let existing = list(config_dir, source.device)?;
    let source_key = source.identity_key();
    let same_identity_count = existing
        .iter()
        .filter(|p| p.kind == source.kind && p.identity_key() == source_key)
        .count();
    let base_title = strip_redundant_serial(&source.name, &source.serial);
    let label = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{base_title} Env {}", same_identity_count + 1));

    let new_id = random_id(prefix)?;
    let dst_dir = profile_dir(config_dir, &new_id)?;
    fs::create_dir_all(&dst_dir)?;
    let result = (|| -> Result<Profile> {
        let src_identity = identity_path(config_dir, source_id)?;
        let raw_identity = fs::read(&src_identity)
            .with_context(|| format!("read source identity {}", src_identity.display()))?;
        atomic_write(&dst_dir.join("identity.json"), &raw_identity)?;
        if source.kind == ProfileKind::Donor
            && let Some(src_records) = existing_records_dir(config_dir, source_id)?
        {
            copy_tree_no_symlinks(&src_records, &dst_dir.join("records"), 0)?;
        }
        // Preserve per-profile Wi-Fi, Location, and Baseband/Cellular settings on the new copy.
        for cfg_name in ["wifi.json", "location.json", "baseband.json"] {
            let src_cfg = profile_dir(config_dir, source_id)?.join(cfg_name);
            if src_cfg.is_file() {
                let bytes = fs::read(&src_cfg)
                    .with_context(|| format!("read source {cfg_name} {}", src_cfg.display()))?;
                atomic_write(&dst_dir.join(cfg_name), &bytes)?;
            }
        }
        let cloned = Profile {
            id: new_id.clone(),
            name: label,
            device: source.device,
            kind: source.kind,
            created_at: now_secs(),
            serial: source.serial.clone(),
            udid: source.udid.clone(),
        };
        save_meta(config_dir, &cloned)?;
        Ok(cloned)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&dst_dir);
    }
    result
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloneEnvironmentResult {
    pub profile: Profile,
    pub volume_copied: bool,
    pub copied_volume_bytes: u64,
    /// True when the source profile's volume directory was actively locked by a
    /// running instance while copying; in that case only the last saved on-disk
    /// snapshot (`user-volume.bin`) is copied read-only without touching the live lock.
    pub source_locked: bool,
}

/// Clone an existing profile into a new sibling environment (same device identity,
/// independent profile ID and directory) and optionally copy its saved data volume
/// (`user-volume.bin`) for `release` via an atomic PID-scoped temp file.
/// Never modifies or unlocks the source profile or source volume directory.
#[cfg(target_os = "macos")]
pub fn clone_environment_with_volume(
    config_dir: &Path,
    storage_dir: Option<&Path>,
    source_id: &str,
    release: &Release,
    name: Option<&str>,
    copy_volume: bool,
) -> Result<CloneEnvironmentResult> {
    let source = load(config_dir, source_id)?;
    ensure!(
        source.device == release.device,
        "profile {source_id} belongs to {}, not {}",
        source.device.product_type(),
        release.device.product_type()
    );
    let profile = clone_identity_environment(config_dir, source_id, name)?;
    let mut volume_copied = false;
    let mut copied_volume_bytes = 0u64;
    let mut source_locked = false;

    if copy_volume
        && let Some(storage) = storage_dir
    {
        let src_vol_dir = release.profile_volume_dir(storage, source_id);
        source_locked = crate::pack::user_volume::UserVolume::active_lock_owner(&src_vol_dir).is_some();
        let src_bin = src_vol_dir.join("user-volume.bin");
        if src_bin.is_file() {
            let dst_vol_dir = release.profile_volume_dir(storage, &profile.id);
            fs::create_dir_all(&dst_vol_dir)
                .with_context(|| format!("create volume copy dir {}", dst_vol_dir.display()))?;
            let tmp_bin = dst_vol_dir.join(format!("user-volume.{}.copy.tmp", std::process::id()));
            let copy_res = (|| -> Result<u64> {
                let copied = fs::copy(&src_bin, &tmp_bin).with_context(|| {
                    format!(
                        "copy volume snapshot {} -> {}",
                        src_bin.display(),
                        tmp_bin.display()
                    )
                })?;
                let dst_bin = dst_vol_dir.join("user-volume.bin");
                fs::rename(&tmp_bin, &dst_bin)
                    .with_context(|| format!("commit copied volume {}", dst_bin.display()))?;
                Ok(copied)
            })();
            match copy_res {
                Ok(bytes) => {
                    volume_copied = true;
                    copied_volume_bytes = bytes;
                }
                Err(err) => {
                    let _ = fs::remove_file(&tmp_bin);
                    let _ = delete(config_dir, storage_dir, &profile.id);
                    return Err(err);
                }
            }
        }
    }

    Ok(CloneEnvironmentResult {
        profile,
        volume_copied,
        copied_volume_bytes,
        source_locked,
    })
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
    let existing = list(config_dir, device).unwrap_or_default();
    let incoming_key = if let Some(u) = parsed.udid.as_deref().filter(|s| !s.is_empty()) {
        Some(IdentityKey::Udid(u.to_ascii_lowercase()))
    } else {
        None
    };
    let same_identity_count = incoming_key
        .as_ref()
        .map(|k| {
            existing
                .iter()
                .filter(|p| p.kind == ProfileKind::Donor && &p.identity_key() == k)
                .count()
        })
        .unwrap_or(0);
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
        // Keep the default display name serial-free so the serial is shown only once
        // in the identity group header and never collides in narrow sidebars.
        let default_name = if same_identity_count == 0 {
            format!("{} Donor", device.display_name())
        } else {
            format!("{} Donor Env {}", device.display_name(), same_identity_count + 1)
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

    fn write_synthetic_donor_bundle(
        dir: &Path,
        serial: &str,
        ecid: u64,
        wifi_mac: &str,
        bt_mac: &str,
        extra_files: &[(&str, &[u8])],
    ) -> Result<(PathBuf, PathBuf, String)> {
        let lockdown = dir.join("Lockdown");
        fs::create_dir_all(lockdown.join("activation_records"))?;
        let id_json = serde_json::json!({
            "IODeviceTree:/": {"serial-number": serial, "model-number": "MD235", "region-info": "LL/A"},
            "IODeviceTree:/chosen": {"unique-chip-id": ecid},
            "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": wifi_mac},
            "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": bt_mac}
        });
        let id_src = dir.join("identity.json");
        fs::write(&id_src, serde_json::to_vec_pretty(&id_json)?)?;
        let udid = donor::udid(serial, ecid, wifi_mac, bt_mac);
        let good_record = [b"bplist00AccountToken".as_slice(), udid.as_bytes()].concat();
        fs::write(lockdown.join("activation_records/activation_record.plist"), &good_record)?;
        for (rel, bytes) in extra_files {
            let p = lockdown.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&p, bytes)?;
        }
        Ok((id_src, lockdown, udid))
    }

    #[test]
    fn identity_grouping_preserves_distinct_volumes_and_activation_records_without_merging() -> Result<()> {
        let root = temp_root("grouping")?;
        let result = (|| -> Result<()> {
            // Replicate real-world scenario: two donor profiles for the SAME physical iPhone 4s
            // sharing UDID + serial, both carrying legacy "<Device> (<SERIAL>)" names,
            // with different OS volumes (5.0+6.0 vs 5.1.1) and different activation record sets.
            let (id_a, rec_a, udid) = write_synthetic_donor_bundle(
                &root.join("src-a"),
                "C39TEST00001",
                4003045371145,
                "44:d8:84:00:00:01",
                "44:d8:84:00:00:02",
                &[("device_private_key.pem", b"KEY_A")],
            )?;
            let (id_b, rec_b, udid_b) = write_synthetic_donor_bundle(
                &root.join("src-b"),
                "C39TEST00001",
                4003045371145,
                "44:d8:84:00:00:01",
                "44:d8:84:00:00:02",
                &[
                    ("device_private_key.pem", b"KEY_A"),
                    ("IC-Info.sidv", b"SIDV_EXTRA"),
                    ("data_ark.plist", b"DATA_ARK_EXTRA"),
                ],
            )?;
            assert_eq!(udid, udid_b);

            let prof_a = import_donor(&root, Device::IPhone4_1, Some("iPhone 4s (C39TEST00001)"), &id_a, Some(&rec_a))?;
            let prof_b = import_donor(&root, Device::IPhone4_1, Some("iPhone 4s (C39TEST00001)"), &id_b, Some(&rec_b))?;

            // Seed volumes: prof_a has 9A334 (5.0) + 10A403 (6.0) + lock-only 9B206; prof_b has 9B206 (5.1.1).
            for (build, pid, data) in [
                ("9A334", prof_a.id.as_str(), b"VOL_50_A".as_slice()),
                ("10A403", prof_a.id.as_str(), b"VOL_60_A".as_slice()),
                ("9B206", prof_b.id.as_str(), b"VOL_511_B".as_slice()),
            ] {
                let d = root.join(format!("volumes/iPhone4,1-{build}/{pid}"));
                fs::create_dir_all(&d)?;
                fs::write(d.join("user-volume.bin"), data)?;
            }
            // Empty lock-only dir must NOT be miscounted as a saved volume.
            let lock_only = root.join(format!("volumes/iPhone4,1-9B206/{}", prof_a.id));
            fs::create_dir_all(&lock_only)?;
            fs::write(lock_only.join("user-volume.lock"), b"")?;

            let groups = group_profiles(&root, Some(&root), Device::IPhone4_1)?;
            // 1 default virtual group + 1 grouped donor identity containing BOTH environments.
            assert_eq!(groups.len(), 2);
            let donor_group = groups.iter().find(|g| g.kind == ProfileKind::Donor).expect("donor group");
            assert_eq!(donor_group.title, "iPhone 4s");
            assert_eq!(donor_group.serial, "C39TEST00001");
            assert_eq!(donor_group.udid.as_deref(), Some(udid.as_str()));
            assert_eq!(donor_group.environments.len(), 2);
            assert!(donor_group.has_distinct_activation_sets());

            let env_a = donor_group.environments.iter().find(|e| e.profile.id == prof_a.id).unwrap();
            let env_b = donor_group.environments.iter().find(|e| e.profile.id == prof_b.id).unwrap();
            assert_eq!(env_a.volumes.len(), 2);
            assert_eq!(env_a.volumes.iter().map(|v| v.ios_version.as_str()).collect::<Vec<_>>(), vec!["5.0", "6.0"]);
            assert_eq!(env_a.activation.file_count, 2);
            assert_eq!(env_b.volumes.len(), 1);
            assert_eq!(env_b.volumes[0].ios_version, "5.1.1");
            assert_eq!(env_b.activation.file_count, 4);
            assert_ne!(env_a.activation.fingerprint, env_b.activation.fingerprint);

            // Disambiguated display labels contain NO duplicated serial.
            let label_a = env_a.display_label(donor_group.has_environment_name_collision(&env_a.profile));
            let label_b = env_b.display_label(donor_group.has_environment_name_collision(&env_b.profile));
            assert!(!label_a.contains("C39TEST00001"), "label_a must not repeat serial: {label_a}");
            assert!(!label_b.contains("C39TEST00001"), "label_b must not repeat serial: {label_b}");
            assert_ne!(label_a, label_b);

            // Non-destructive check: both profile dirs, records, and volume bytes are 100% untouched.
            assert_eq!(fs::read(root.join(format!("volumes/iPhone4,1-9A334/{}/user-volume.bin", prof_a.id)))?, b"VOL_50_A");
            assert_eq!(fs::read(root.join(format!("volumes/iPhone4,1-10A403/{}/user-volume.bin", prof_a.id)))?, b"VOL_60_A");
            assert_eq!(fs::read(root.join(format!("volumes/iPhone4,1-9B206/{}/user-volume.bin", prof_b.id)))?, b"VOL_511_B");
            assert!(records_dir(&root, &prof_b.id)?.join("private/var/root/Library/Lockdown/IC-Info.sidv").is_file());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn duplicate_donor_import_supports_reuse_and_new_env_and_never_merges_by_serial_only() -> Result<()> {
        let root = temp_root("dup-import")?;
        let result = (|| -> Result<()> {
            let (id1, rec1, udid1) = write_synthetic_donor_bundle(
                &root.join("dump1"),
                "C39TEST00002",
                4003045371146,
                "44:d8:84:00:00:11",
                "44:d8:84:00:00:12",
                &[("device_private_key.pem", b"ORIG_KEY")],
            )?;
            let first = import_donor(&root, Device::IPhone4_1, None, &id1, None)?;
            assert!(!first.name.contains("C39TEST00002"), "default donor name must not bake in serial: {}", first.name);
            let vol1 = root.join(format!("volumes/iPhone4,1-10B329/{}", first.id));
            fs::create_dir_all(&vol1)?;
            fs::write(vol1.join("user-volume.bin"), b"KEEP_MY_VOLUME")?;

            // Re-importing the exact same identity with activation records detects exact UDID match.
            let insp = inspect_donor_import(&root, Some(&root), Device::IPhone4_1, &id1, Some(&rec1))?;
            assert!(insp.has_exact_identity_match());
            assert_eq!(insp.matching_environments.len(), 1);
            assert!(insp.serial_only_matches.is_empty());

            // Choice 1: Reuse existing environment fills missing records while preserving its volume untouched.
            let (reused, outcome) = import_donor_with_policy(
                &root,
                Some(&root),
                Device::IPhone4_1,
                &id1,
                Some(&rec1),
                DuplicateImportPolicy::ReuseExistingEnvironment { target_id: first.id.clone() },
            )?;
            assert_eq!(reused.id, first.id);
            assert_eq!(outcome, ImportOutcome::ReusedFilledMissingRecords);
            assert_eq!(fs::read(vol1.join("user-volume.bin"))?, b"KEEP_MY_VOLUME");
            let fp_after_fill = inspect_profile_activation(&root, &first.id)?.fingerprint;
            assert!(fp_after_fill.is_some());

            // Re-importing with DIFFERENT activation records: Reuse MUST NOT overwrite existing records!
            let (id2, rec2, _) = write_synthetic_donor_bundle(
                &root.join("dump2"),
                "C39TEST00002",
                4003045371146,
                "44:d8:84:00:00:11",
                "44:d8:84:00:00:12",
                &[("device_private_key.pem", b"ORIG_KEY"), ("IC-Info.sidv", b"NEW_SIDV")],
            )?;
            let insp2 = inspect_donor_import(&root, Some(&root), Device::IPhone4_1, &id2, Some(&rec2))?;
            assert!(insp2.records_differ_from(&insp2.matching_environments[0]));
            let (_, outcome_keep) = import_donor_with_policy(
                &root,
                Some(&root),
                Device::IPhone4_1,
                &id2,
                Some(&rec2),
                DuplicateImportPolicy::ReuseExistingEnvironment { target_id: first.id.clone() },
            )?;
            assert_eq!(outcome_keep, ImportOutcome::ReusedPreservedExistingRecords);
            assert_eq!(inspect_profile_activation(&root, &first.id)?.fingerprint, fp_after_fill);

            // Choice 2: CreateNewEnvironment preserves both record sets independently inside the same identity group.
            let (second, outcome_new) = import_donor_with_policy(
                &root,
                Some(&root),
                Device::IPhone4_1,
                &id2,
                Some(&rec2),
                DuplicateImportPolicy::CreateNewEnvironment { name: Some("5.1.1 Full Records".into()) },
            )?;
            assert_eq!(outcome_new, ImportOutcome::CreatedNew);
            assert_ne!(second.id, first.id);
            assert_eq!(second.udid.as_deref(), Some(udid1.as_str()));
            assert_ne!(
                inspect_profile_activation(&root, &second.id)?.fingerprint,
                fp_after_fill
            );

            // Serial-only collision (SAME serial, DIFFERENT ECID/UDID): MUST NOT appear as exact match & reuse MUST fail!
            let (id_other, rec_other, udid_other) = write_synthetic_donor_bundle(
                &root.join("dump-other-udid"),
                "C39TEST00002",
                9999999999999,
                "44:d8:84:00:00:99",
                "44:d8:84:00:00:9a",
                &[],
            )?;
            assert_ne!(udid_other, udid1);
            let insp_other = inspect_donor_import(&root, Some(&root), Device::IPhone4_1, &id_other, Some(&rec_other))?;
            assert!(!insp_other.has_exact_identity_match());
            assert_eq!(insp_other.serial_only_matches.len(), 2);
            assert!(
                import_donor_with_policy(
                    &root,
                    Some(&root),
                    Device::IPhone4_1,
                    &id_other,
                    Some(&rec_other),
                    DuplicateImportPolicy::ReuseExistingEnvironment { target_id: first.id.clone() },
                )
                .is_err()
            );
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn same_version_multi_environment_clone_and_rollback_schema_compatibility() -> Result<()> {
        let root = temp_root("multi-env-rollback")?;
        let result = (|| -> Result<()> {
            let (id1, rec1, _) = write_synthetic_donor_bundle(
                &root.join("dump"),
                "C39TEST00003",
                4003045371147,
                "44:d8:84:00:00:21",
                "44:d8:84:00:00:22",
                &[("device_private_key.pem", b"KEY_ROLLBACK")],
            )?;
            let env1 = import_donor(&root, Device::IPhone4_1, Some("Base Env"), &id1, Some(&rec1))?;
            let env2 = clone_identity_environment(&root, &env1.id, Some("Clean Test Env"))?;
            assert_ne!(env1.id, env2.id);
            assert_eq!(env1.udid, env2.udid);
            assert_eq!(env1.serial, env2.serial);

            // Both environments hold independent user-volume.bin files on the SAME iOS 6.1.3 (10B329) build!
            let v1 = root.join(format!("volumes/iPhone4,1-10B329/{}", env1.id));
            let v2 = root.join(format!("volumes/iPhone4,1-10B329/{}", env2.id));
            fs::create_dir_all(&v1)?;
            fs::create_dir_all(&v2)?;
            fs::write(v1.join("user-volume.bin"), b"ENV1_DATA_PAYLOAD")?;
            fs::write(v2.join("user-volume.bin"), b"ENV2_DATA_PAYLOAD")?;

            let groups = group_profiles(&root, Some(&root), Device::IPhone4_1)?;
            let dg = groups.iter().find(|g| g.kind == ProfileKind::Donor).unwrap();
            assert_eq!(dg.environments.len(), 2);
            assert!(dg.environments.iter().all(|e| e.volume_for_build("10B329").is_some()));

            // Verify rollback compatibility: every profile.json has exact legacy schema keys
            // and both original volumes & activation records remain readable & unmodified.
            for pid in [&env1.id, &env2.id] {
                let raw: serde_json::Value = serde_json::from_slice(&fs::read(profile_dir(&root, pid)?.join("profile.json"))?)?;
                for key in ["id", "name", "device", "kind", "created_at", "serial", "udid"] {
                    assert!(raw.get(key).is_some(), "missing legacy key {key}");
                }
                assert!(load(&root, pid).is_ok());
                assert!(existing_records_dir(&root, pid)?.is_some());
            }
            assert_eq!(fs::read(v1.join("user-volume.bin"))?, b"ENV1_DATA_PAYLOAD");
            assert_eq!(fs::read(v2.join("user-volume.bin"))?, b"ENV2_DATA_PAYLOAD");
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[cfg(unix)]
    #[test]
    fn reuse_aborts_on_activation_inspection_error_and_preserves_existing_files_and_volumes() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("inspect-err-preserve")?;
        let mut locked_dir: Option<PathBuf> = None;
        let result = (|| -> Result<()> {
            let (id_a, rec_a, _) = write_synthetic_donor_bundle(
                &root.join("src-a"),
                "C39INSPECT01",
                4003045371201,
                "44:d8:84:10:00:01",
                "44:d8:84:10:00:02",
                &[("device_private_key.pem", b"ORIGINAL_PRIVATE_KEY")],
            )?;
            let (id_b, rec_b, _) = write_synthetic_donor_bundle(
                &root.join("src-b"),
                "C39INSPECT01",
                4003045371201,
                "44:d8:84:10:00:01",
                "44:d8:84:10:00:02",
                &[("device_private_key.pem", b"INCOMING_KEY"), ("IC-Info.sidv", b"INCOMING_SIDV")],
            )?;

            let prof = import_donor(&root, Device::IPhone4_1, Some("Locked Records Env"), &id_a, Some(&rec_a))?;
            let vol_path = root.join(format!("volumes/iPhone4,1-10B329/{}/user-volume.bin", prof.id));
            fs::create_dir_all(vol_path.parent().unwrap())?;
            fs::write(&vol_path, b"CRITICAL_VOLUME_DATA")?;

            let target_records = records_dir(&root, &prof.id)?;
            let key_file = target_records.join("private/var/root/Library/Lockdown/device_private_key.pem");
            assert_eq!(fs::read(&key_file)?, b"ORIGINAL_PRIVATE_KEY");

            // Make records/ unreadable so activation inspection fails deterministically.
            fs::set_permissions(&target_records, fs::Permissions::from_mode(0o000))?;
            locked_dir = Some(target_records.clone());

            // 1. inspect_donor_import MUST propagate the error instead of treating it as empty.
            let insp_err = inspect_donor_import(&root, Some(&root), Device::IPhone4_1, &id_b, Some(&rec_b));
            assert!(
                insp_err.is_err(),
                "inspect_donor_import must abort on unreadable existing records directory"
            );

            // 2. ReuseExistingEnvironment MUST abort without removing or replacing records/.
            let reuse_err = import_donor_with_policy(
                &root,
                Some(&root),
                Device::IPhone4_1,
                &id_b,
                Some(&rec_b),
                DuplicateImportPolicy::ReuseExistingEnvironment {
                    target_id: prof.id.clone(),
                },
            );
            assert!(
                reuse_err.is_err(),
                "reuse must abort when existing records inspection fails"
            );

            // Restore permissions and confirm original activation files & volume are 100% intact.
            fs::set_permissions(&target_records, fs::Permissions::from_mode(0o700))?;
            locked_dir = None;
            assert_eq!(fs::read(&key_file)?, b"ORIGINAL_PRIVATE_KEY");
            assert!(!target_records.join("private/var/root/Library/Lockdown/IC-Info.sidv").exists());
            assert_eq!(fs::read(&vol_path)?, b"CRITICAL_VOLUME_DATA");
            Ok(())
        })();
        if let Some(dir) = locked_dir {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn reuse_preserves_non_empty_unrecognized_records_directory_without_overwriting() -> Result<()> {
        let root = temp_root("unrecognized-records")?;
        let result = (|| -> Result<()> {
            let (id_a, rec_a, _) = write_synthetic_donor_bundle(
                &root.join("src-a"),
                "C39CUSTOM001",
                4003045371202,
                "44:d8:84:10:00:11",
                "44:d8:84:10:00:12",
                &[("device_private_key.pem", b"INCOMING_KEY")],
            )?;
            let prof = import_donor(&root, Device::IPhone4_1, Some("Custom Dir Env"), &id_a, None)?;
            let vol_path = root.join(format!("volumes/iPhone4,1-10B329/{}/user-volume.bin", prof.id));
            fs::create_dir_all(vol_path.parent().unwrap())?;
            fs::write(&vol_path, b"VOLUME_MUST_STAY")?;

            // Subcase 1: records/ contains ONLY an unrecognized empty subdirectory (file_count == 0, has_records == false).
            // Reuse MUST still treat it as occupied and preserve it without deleting or overwriting.
            let target_records = records_dir(&root, &prof.id)?;
            let custom_empty_sub = target_records.join("unrecognized_empty_dir");
            fs::create_dir_all(&custom_empty_sub)?;
            let empty_sub_summary = inspect_profile_activation(&root, &prof.id)?;
            assert!(empty_sub_summary.has_any_entries);
            assert!(!empty_sub_summary.has_records);
            assert_eq!(empty_sub_summary.file_count, 0);

            let (reused_empty_sub, outcome_empty_sub) = import_donor_with_policy(
                &root,
                Some(&root),
                Device::IPhone4_1,
                &id_a,
                Some(&rec_a),
                DuplicateImportPolicy::ReuseExistingEnvironment {
                    target_id: prof.id.clone(),
                },
            )?;
            assert_eq!(reused_empty_sub.id, prof.id);
            assert_eq!(outcome_empty_sub, ImportOutcome::ReusedPreservedExistingRecords);
            assert!(custom_empty_sub.is_dir());
            assert!(!target_records.join("private/var/root/Library/Lockdown").exists());
            assert_eq!(fs::read(&vol_path)?, b"VOLUME_MUST_STAY");

            // Subcase 2: Place unrecognized files and a subdirectory inside records/ (not standard Lockdown layout).
            let custom_sub = target_records.join("custom_backup");
            fs::create_dir_all(&custom_sub)?;
            let custom_note = custom_sub.join("notes.txt");
            let custom_blob = target_records.join("raw_ticket.bin");
            fs::write(&custom_note, b"USER_CUSTOM_BACKUP")?;
            fs::write(&custom_blob, b"RAW_BLOB_DO_NOT_DELETE")?;

            let summary = inspect_profile_activation(&root, &prof.id)?;
            assert!(summary.has_any_entries);
            assert_eq!(summary.file_count, 2);

            // Reuse MUST treat the non-empty unrecognized directory as occupied and preserve it untouched.
            let (reused, outcome) = import_donor_with_policy(
                &root,
                Some(&root),
                Device::IPhone4_1,
                &id_a,
                Some(&rec_a),
                DuplicateImportPolicy::ReuseExistingEnvironment {
                    target_id: prof.id.clone(),
                },
            )?;
            assert_eq!(reused.id, prof.id);
            assert_eq!(outcome, ImportOutcome::ReusedPreservedExistingRecords);
            assert!(custom_empty_sub.is_dir());
            assert_eq!(fs::read(&custom_note)?, b"USER_CUSTOM_BACKUP");
            assert_eq!(fs::read(&custom_blob)?, b"RAW_BLOB_DO_NOT_DELETE");
            assert!(!target_records.join("private/var/root/Library/Lockdown").exists());
            assert_eq!(fs::read(&vol_path)?, b"VOLUME_MUST_STAY");
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[cfg(unix)]
    #[test]
    fn reuse_staged_fill_copy_failure_preserves_profile_and_volumes_without_staging_residue() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("staged-copy-fail")?;
        let mut locked_src_file: Option<PathBuf> = None;
        let result = (|| -> Result<()> {
            let (id_a, rec_a, _) = write_synthetic_donor_bundle(
                &root.join("src-a"),
                "C39COPYFAIL1",
                4003045371203,
                "44:d8:84:10:00:21",
                "44:d8:84:10:00:22",
                &[("device_private_key.pem", b"UNREADABLE_SOURCE_FILE")],
            )?;
            let prof = import_donor(&root, Device::IPhone4_1, Some("Empty Records Env"), &id_a, None)?;
            let prof_dir = profile_dir(&root, &prof.id)?;
            let orig_meta = fs::read(prof_dir.join("profile.json"))?;
            let orig_identity = fs::read(prof_dir.join("identity.json"))?;
            let vol_path = root.join(format!("volumes/iPhone4,1-10B329/{}/user-volume.bin", prof.id));
            fs::create_dir_all(vol_path.parent().unwrap())?;
            fs::write(&vol_path, b"PRESERVED_VOL_BYTES")?;

            // Pre-create an empty records/ dir to verify even the empty-dir replacement path leaves it intact on failure.
            let target_records = records_dir(&root, &prof.id)?;
            fs::create_dir_all(&target_records)?;

            // Make a source file unreadable so copying into the staging directory fails mid-copy.
            let src_key = rec_a.join("device_private_key.pem");
            fs::set_permissions(&src_key, fs::Permissions::from_mode(0o000))?;
            locked_src_file = Some(src_key.clone());

            let err = import_donor_with_policy(
                &root,
                Some(&root),
                Device::IPhone4_1,
                &id_a,
                Some(&rec_a),
                DuplicateImportPolicy::ReuseExistingEnvironment {
                    target_id: prof.id.clone(),
                },
            );
            assert!(err.is_err(), "reuse must fail cleanly when source record copy fails");

            fs::set_permissions(&src_key, fs::Permissions::from_mode(0o644))?;
            locked_src_file = None;

            // Target records/ remains an intact empty dir (no partial files written),
            // zero staging residue remains in profile dir, and profile/identity/volume are byte-identical.
            assert!(target_records.is_dir());
            assert_eq!(fs::read_dir(&target_records)?.count(), 0);
            for entry in fs::read_dir(&prof_dir)? {
                let name = entry?.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.starts_with("records-staging-"),
                    "leftover staging directory found: {name}"
                );
            }
            assert_eq!(fs::read(prof_dir.join("profile.json"))?, orig_meta);
            assert_eq!(fs::read(prof_dir.join("identity.json"))?, orig_identity);
            assert_eq!(fs::read(&vol_path)?, b"PRESERVED_VOL_BYTES");
            Ok(())
        })();
        if let Some(f) = locked_src_file {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&f, fs::Permissions::from_mode(0o644));
        }
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn wifi_configs_are_isolated_per_profile_environment_without_touching_identity() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "alumina-profiles-wifi-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let result = (|| -> Result<()> {
            let env_a = create_virtual(&root, Device::IPhone4_1, Some("Env A"))?;
            let env_b = create_virtual(&root, Device::IPhone4_1, Some("Env B"))?;
            let id_a_before = fs::read(identity_path(&root, &env_a.id)?)?;
            let id_b_before = fs::read(identity_path(&root, &env_b.id)?)?;

            let cfg_a = crate::wifi_config::WifiConfig {
                ssid: "测试环境A".into(),
                bssid: "02:11:11:11:11:11".into(),
                device_mac: Some("02:aa:aa:aa:aa:01".into()),
                rssi_dbm: -42,
                channel: 6,
                security: crate::wifi_config::WifiSecurity::Wpa2,
                state: crate::wifi_config::WifiConnectionState::Connected,
                ipv4: Some("10.0.50.11".into()),
                gateway: Some("10.0.50.1".into()),
                dns: Some("1.1.1.1".into()),
                source: crate::wifi_config::WifiSourceMode::Simulated,
            };
            let cfg_b = crate::wifi_config::WifiConfig {
                ssid: "测试环境B".into(),
                bssid: "02:22:22:22:22:22".into(),
                device_mac: Some("02:bb:bb:bb:bb:02".into()),
                rssi_dbm: -70,
                channel: 36,
                security: crate::wifi_config::WifiSecurity::Wep,
                state: crate::wifi_config::WifiConnectionState::Disconnected,
                ipv4: Some("10.0.60.22".into()),
                gateway: Some("10.0.60.1".into()),
                dns: Some("8.8.8.8".into()),
                source: crate::wifi_config::WifiSourceMode::Simulated,
            };

            save_wifi_config(&root, &env_a.id, &cfg_a)?;
            save_wifi_config(&root, &env_b.id, &cfg_b)?;

            assert_eq!(load_wifi_config(&root, &env_a.id), cfg_a);
            assert_eq!(load_wifi_config(&root, &env_b.id), cfg_b);

            // Modifying env_a's BSSID never touches env_a's device_mac or env_b's config.
            let mut cfg_a2 = cfg_a.clone();
            cfg_a2.bssid = "02:11:11:11:11:99".into();
            save_wifi_config(&root, &env_a.id, &cfg_a2)?;
            let loaded_a2 = load_wifi_config(&root, &env_a.id);
            assert_eq!(loaded_a2.bssid, "02:11:11:11:11:99");
            assert_eq!(loaded_a2.device_mac.as_deref(), Some("02:aa:aa:aa:aa:01"));
            assert_eq!(load_wifi_config(&root, &env_b.id), cfg_b);

            // Identity files remain byte-identical.
            assert_eq!(fs::read(identity_path(&root, &env_a.id)?)?, id_a_before);
            assert_eq!(fs::read(identity_path(&root, &env_b.id)?)?, id_b_before);

            // Resetting env_a to default cleans up its wifi.json without affecting env_b.
            save_wifi_config(&root, &env_a.id, &crate::wifi_config::WifiConfig::default())?;
            assert!(!wifi_config_path(&root, &env_a.id)?.exists());
            assert_eq!(load_wifi_config(&root, &env_b.id), cfg_b);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn location_configs_are_isolated_per_profile_environment_without_touching_identity() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "alumina-profiles-loc-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let result = (|| -> Result<()> {
            let env_a = create_virtual(&root, Device::IPhone4_1, Some("Loc A"))?;
            let env_b = create_virtual(&root, Device::IPod5_1, Some("Loc B"))?;
            let id_a_before = fs::read(identity_path(&root, &env_a.id)?)?;
            let id_b_before = fs::read(identity_path(&root, &env_b.id)?)?;

            let mut cfg_a = crate::location_config::LocationConfig::default();
            cfg_a.mode = crate::location_config::LocationMode::Fixed;
            cfg_a.source = crate::location_config::LocationSource::Gps;
            cfg_a.latitude = 39.9042;
            cfg_a.longitude = 116.4074;
            cfg_a.altitude = 43.0;

            let mut cfg_b = crate::location_config::LocationConfig::default();
            cfg_b.mode = crate::location_config::LocationMode::Fixed;
            cfg_b.source = crate::location_config::LocationSource::Wifi;
            cfg_b.latitude = 35.68124;
            cfg_b.longitude = 139.76712;
            cfg_b.altitude = 12.0;

            save_location_config(&root, &env_a.id, &cfg_a)?;
            save_location_config(&root, &env_b.id, &cfg_b)?;

            assert_eq!(load_location_config(&root, &env_a.id), cfg_a);
            assert_eq!(load_location_config(&root, &env_b.id), cfg_b);
            assert_eq!(fs::read(identity_path(&root, &env_a.id)?)?, id_a_before);
            assert_eq!(fs::read(identity_path(&root, &env_b.id)?)?, id_b_before);

            // Resetting env_a cleans up its location.json without affecting env_b.
            save_location_config(&root, &env_a.id, &crate::location_config::LocationConfig::default())?;
            assert!(!location_config_path(&root, &env_a.id)?.exists());
            assert_eq!(load_location_config(&root, &env_b.id), cfg_b);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn clone_environment_with_volume_copies_snapshot_and_configs_without_mutating_source() -> Result<()> {
        let root = temp_root("clone-vol")?;
        let result = (|| -> Result<()> {
            let src = create_virtual(&root, Device::IPhone4_1, Some("Base Env"))?;
            let release = crate::firmware::Release::find_by_device_and_version(Device::IPhone4_1, "6.1.3")
                .expect("iPhone4,1 6.1.3 release");
            let mut wifi = crate::wifi_config::WifiConfig::default();
            wifi.ssid = "CloneAP".into();
            save_wifi_config(&root, &src.id, &wifi)?;

            let src_vol_dir = release.profile_volume_dir(&root, &src.id);
            fs::create_dir_all(&src_vol_dir)?;
            let payload = b"N94DATA1SNAPSHOT_BYTES";
            fs::write(src_vol_dir.join("user-volume.bin"), payload)?;

            // Clone with volume copy while unlocked.
            let res = clone_environment_with_volume(
                &root,
                Some(&root),
                &src.id,
                release,
                Some("Parallel Copy"),
                true,
            )?;
            assert_ne!(res.profile.id, src.id);
            assert_eq!(res.profile.name, "Parallel Copy");
            assert_eq!(res.profile.udid, src.udid);
            assert!(res.volume_copied);
            assert_eq!(res.copied_volume_bytes, payload.len() as u64);
            assert!(!res.source_locked);
            assert_eq!(load_wifi_config(&root, &res.profile.id).ssid, "CloneAP");

            let dst_vol_bin = release.profile_volume_dir(&root, &res.profile.id).join("user-volume.bin");
            assert_eq!(fs::read(&dst_vol_bin)?, payload);
            // Mutating copy does not affect source.
            fs::write(&dst_vol_bin, b"MUTATED_COPY")?;
            assert_eq!(fs::read(src_vol_dir.join("user-volume.bin"))?, payload);

            // Clone without volume copy produces fresh volume dir (no user-volume.bin).
            let fresh = clone_environment_with_volume(
                &root,
                Some(&root),
                &src.id,
                release,
                Some("Fresh Sibling"),
                false,
            )?;
            assert!(!fresh.volume_copied);
            assert!(!release.profile_volume_dir(&root, &fresh.profile.id).join("user-volume.bin").exists());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn baseband_and_cellular_data_configs_are_isolated_per_profile() -> Result<()> {
        let root = temp_root("bb-iso")?;
        let result = (|| -> Result<()> {
            let env_a = create_virtual(&root, Device::IPhone4_1, Some("Cell Env A"))?;
            let env_b = create_virtual(&root, Device::IPhone4_1, Some("Cell Env B"))?;
            let id_a_before = fs::read(identity_path(&root, &env_a.id)?)?;
            let id_b_before = fs::read(identity_path(&root, &env_b.id)?)?;

            let mut cfg_a = crate::baseband::BasebandConfig::default();
            cfg_a.rat = Some(crate::baseband::RadioAccessTech::Edge);
            cfg_a.data.enabled = true;
            cfg_a.data.apn = "cmnet".into();
            cfg_a.data.downlink_kbps = Some(256);
            cfg_a.data.latency_ms = Some(250);

            let mut cfg_b = crate::baseband::BasebandConfig::default();
            cfg_b.rat = Some(crate::baseband::RadioAccessTech::Hspa);
            cfg_b.data.enabled = false;
            cfg_b.data.apn = "3gnet".into();
            cfg_b.data.data_roaming = true;

            save_baseband_config(&root, &env_a.id, &cfg_a)?;
            save_baseband_config(&root, &env_b.id, &cfg_b)?;

            assert_eq!(load_baseband_config(&root, &env_a.id, Device::IPhone4_1), Some(cfg_a.clone()));
            assert_eq!(load_baseband_config(&root, &env_b.id, Device::IPhone4_1), Some(cfg_b.clone()));
            assert_eq!(fs::read(identity_path(&root, &env_a.id)?)?, id_a_before);
            assert_eq!(fs::read(identity_path(&root, &env_b.id)?)?, id_b_before);

            // Cloning env_a preserves its baseband.json without mutating source.
            let cloned = clone_identity_environment(&root, &env_a.id, Some("Cell Clone"))?;
            assert_eq!(load_baseband_config(&root, &cloned.id, Device::IPhone4_1), Some(cfg_a));

            // Resetting env_a removes baseband.json without touching env_b.
            save_baseband_config(&root, &env_a.id, &crate::baseband::BasebandConfig::default())?;
            assert!(!baseband_config_path(&root, &env_a.id)?.exists());
            assert_eq!(load_baseband_config(&root, &env_b.id, Device::IPhone4_1), Some(cfg_b));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }
}
