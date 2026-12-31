//! Options the macOS interface keeps between launches.
use crate::pack::Device;
use anyhow::Result;
use std::{collections::BTreeMap, fs, io::Write, path::{Path, PathBuf}};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActivationMode {
    /// Synthetic virtual identity + in-memory lockdownd Hactivation short circuit.
    VirtualHactivate,
    /// Unmodified stock lockdownd + exported real donor identity and activation record.
    RealDonor,
}
impl ActivationMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::VirtualHactivate => "virtual",
            Self::RealDonor => "donor",
        }
    }
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "virtual" => Some(Self::VirtualHactivate),
            "donor" => Some(Self::RealDonor),
            _ => None,
        }
    }
}

/// Carrier (MCC + MNC) of the test card the virtual modem presents when a
/// real-identity profile carries no SIM information of its own. China
/// Unicom, the carrier of the packaged test card.
pub const DEFAULT_SIM_CARRIER: &str = "46001";

/// A carrier is MCC (3 digits) followed by a 2- or 3-digit MNC.
pub fn valid_sim_carrier(carrier: &str) -> bool {
    matches!(carrier.len(), 5 | 6) && carrier.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct DeviceSettings {
    pub active_profile: Option<String>,
    pub activation_mode: Option<ActivationMode>,
    pub identity: Option<PathBuf>,
    pub activation_records: Option<PathBuf>,
    pub sim_carrier: Option<String>,
}
impl DeviceSettings {
    fn is_empty(&self) -> bool {
        self.active_profile.is_none()
            && self.activation_mode.is_none()
            && self.identity.is_none()
            && self.activation_records.is_none()
            && self.sim_carrier.is_none()
    }
}

/// `None` means the interface has no choice for a field, so a launch keeps
/// the defaults of the selected system and any command-line environment.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Settings {
    pub offline_baseband: Option<bool>,
    pub cydia_overlay: bool,
    pub devices: BTreeMap<String, DeviceSettings>,
    pub storage_dir: Option<PathBuf>,
}
impl Settings {
    pub fn active_profile(&self, device: Device) -> Option<&str> {
        self.devices
            .get(device.product_type())
            .and_then(|entry| entry.active_profile.as_deref())
    }
    pub fn set_active_profile(&mut self, device: Device, profile_id: Option<String>) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        entry.active_profile = profile_id;
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    /// Effective activation mode for `device`. Devices with existing donor
    /// paths default to `RealDonor` for backward compatibility; devices without
    /// donor paths default to `VirtualHactivate` so they boot offline out of
    /// the box.
    pub fn activation_mode(&self, device: Device) -> ActivationMode {
        match self.devices.get(device.product_type()) {
            Some(entry) => entry.activation_mode.unwrap_or_else(|| {
                if entry.identity.is_some() || entry.activation_records.is_some() {
                    ActivationMode::RealDonor
                } else {
                    ActivationMode::VirtualHactivate
                }
            }),
            None => ActivationMode::VirtualHactivate,
        }
    }
    pub fn set_activation_mode(&mut self, device: Device, mode: ActivationMode) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key).or_default();
        entry.activation_mode = Some(mode);
    }
    pub fn identity(&self, device: Device) -> Option<&PathBuf> {
        self.devices.get(device.product_type()).and_then(|entry| entry.identity.as_ref())
    }
    pub fn set_identity(&mut self, device: Device, path: Option<PathBuf>) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        entry.identity = path;
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    /// The test card's carrier: the stored choice when it is well formed,
    /// else the default.
    pub fn sim_carrier(&self, device: Device) -> &str {
        self.devices
            .get(device.product_type())
            .and_then(|entry| entry.sim_carrier.as_deref())
            .filter(|carrier| valid_sim_carrier(carrier))
            .unwrap_or(DEFAULT_SIM_CARRIER)
    }
    pub fn set_sim_carrier(&mut self, device: Device, carrier: Option<String>) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        entry.sim_carrier = carrier.filter(|carrier| valid_sim_carrier(carrier) && carrier != DEFAULT_SIM_CARRIER);
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    pub fn activation_records(&self, device: Device) -> Option<&PathBuf> {
        self.devices.get(device.product_type()).and_then(|entry| entry.activation_records.as_ref())
    }
    pub fn set_activation_records(&mut self, device: Device, path: Option<PathBuf>) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        entry.activation_records = path;
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    pub fn load(root: &Path) -> Self {
        let Ok(text) = fs::read_to_string(root.join("settings.json")) else { return Self::default() };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { return Self::default() };
        let read_path = |obj: &serde_json::Value, key: &str| {
            obj.get(key).and_then(serde_json::Value::as_str).filter(|text| !text.is_empty()).map(PathBuf::from)
        };
        let mut devices = BTreeMap::new();
        if let Some(map) = value.get("devices").and_then(serde_json::Value::as_object) {
            for (name, raw) in map {
                let entry = DeviceSettings {
                    active_profile: raw
                        .get("active_profile")
                        .and_then(serde_json::Value::as_str)
                        .filter(|text| !text.is_empty())
                        .map(str::to_owned),
                    activation_mode: raw
                        .get("activation_mode")
                        .and_then(serde_json::Value::as_str)
                        .and_then(ActivationMode::parse),
                    identity: read_path(raw, "identity"),
                    activation_records: read_path(raw, "activation_records"),
                    sim_carrier: raw
                        .get("sim_carrier")
                        .and_then(serde_json::Value::as_str)
                        .filter(|carrier| valid_sim_carrier(carrier))
                        .map(str::to_owned),
                };
                if !entry.is_empty() {
                    devices.insert(name.clone(), entry);
                }
            }
        }
        // Migrate legacy top-level identity and activation_records into iPhone4,1.
        let legacy_identity = read_path(&value, "identity");
        let legacy_records = read_path(&value, "activation_records");
        if legacy_identity.is_some() || legacy_records.is_some() {
            let key = Device::IPhone4_1.product_type().to_owned();
            let entry = devices.entry(key).or_default();
            if entry.identity.is_none() {
                entry.identity = legacy_identity;
            }
            if entry.activation_records.is_none() {
                entry.activation_records = legacy_records;
            }
        }
        Self {
            offline_baseband: value.get("offline_baseband").and_then(serde_json::Value::as_bool),
            cydia_overlay: value.get("cydia_overlay").and_then(serde_json::Value::as_bool).unwrap_or(false),
            devices,
            storage_dir: read_path(&value, "storage_dir"),
        }
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        fs::create_dir_all(root)?;
        let devices: BTreeMap<&str, serde_json::Value> = self
            .devices
            .iter()
            .filter(|(_, entry)| !entry.is_empty())
            .map(|(name, entry)| {
                (
                    name.as_str(),
                    serde_json::json!({
                        "active_profile": entry.active_profile,
                        "activation_mode": entry.activation_mode.map(ActivationMode::as_str),
                        "identity": entry.identity,
                        "activation_records": entry.activation_records,
                        "sim_carrier": entry.sim_carrier,
                    }),
                )
            })
            .collect();
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "offline_baseband": self.offline_baseband,
            "cydia_overlay": self.cydia_overlay,
            "devices": devices,
            "storage_dir": self.storage_dir,
        }))?;
        let pending = root.join(format!("settings-{}.tmp", std::process::id()));
        let mut file = fs::File::create(&pending)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(pending, root.join("settings.json"))?;
        Ok(())
    }
}

/// Ask for one file or directory with the native open panel. The panel runs
/// on the calling thread, which the window framework keeps on the main thread.
pub fn choose_path(directories: bool) -> Option<PathBuf> {
    use std::{
        ffi::{CStr, OsStr},
        os::unix::ffi::OsStrExt,
    };
    unsafe extern "C" { fn alumina_choose_path(directories: i32) -> *mut std::ffi::c_char; }
    let pointer = unsafe { alumina_choose_path(directories as i32) };
    if pointer.is_null() { return None; }
    let bytes = unsafe { CStr::from_ptr(pointer) }.to_bytes();
    let path = PathBuf::from(OsStr::from_bytes(bytes));
    unsafe { libc::free(pointer.cast()) };
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_tolerate_a_damaged_file() -> Result<()> {
        let root = std::env::temp_dir().join(format!("alumina-settings-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            assert_eq!(Settings::load(&root), Settings::default());
            let mut settings = Settings {
                offline_baseband: Some(false),
                cydia_overlay: false,
                devices: BTreeMap::new(),
                storage_dir: Some(PathBuf::from("/tmp/alumina-data")),
            };
            settings.set_identity(Device::IPhone4_1, Some(PathBuf::from("/tmp/donor/identity.json")));
            settings.set_activation_records(Device::IPhone4_1, Some(PathBuf::from("/tmp/donor/Lockdown")));
            settings.set_identity(Device::IPod4_1, Some(PathBuf::from("/tmp/ipod/identity.json")));
            settings.set_sim_carrier(Device::IPhone4_1, Some("46000".into()));
            settings.save(&root)?;
            let loaded = Settings::load(&root);
            assert_eq!(loaded, settings);
            assert_eq!(loaded.sim_carrier(Device::IPhone4_1), "46000");
            assert_eq!(loaded.sim_carrier(Device::IPod4_1), DEFAULT_SIM_CARRIER);
            // A malformed choice and the default itself are not stored.
            settings.set_sim_carrier(Device::IPhone4_1, Some("46".into()));
            assert_eq!(settings.devices[Device::IPhone4_1.product_type()].sim_carrier, None);
            settings.set_sim_carrier(Device::IPhone4_1, Some(DEFAULT_SIM_CARRIER.into()));
            assert_eq!(settings.devices[Device::IPhone4_1.product_type()].sim_carrier, None);
            settings.set_sim_carrier(Device::IPhone4_1, Some("46000".into()));
            assert_eq!(loaded.identity(Device::IPhone4_1), Some(&PathBuf::from("/tmp/donor/identity.json")));
            assert_eq!(loaded.activation_records(Device::IPhone4_1), Some(&PathBuf::from("/tmp/donor/Lockdown")));
            assert_eq!(loaded.activation_mode(Device::IPhone4_1), ActivationMode::RealDonor);
            assert_eq!(loaded.identity(Device::IPod4_1), Some(&PathBuf::from("/tmp/ipod/identity.json")));
            assert_eq!(loaded.activation_records(Device::IPod4_1), None);
            assert_eq!(loaded.activation_mode(Device::IPod4_1), ActivationMode::RealDonor);
            settings.set_activation_mode(Device::IPhone4_1, ActivationMode::VirtualHactivate);
            settings.save(&root)?;
            let overridden = Settings::load(&root);
            assert_eq!(overridden.activation_mode(Device::IPhone4_1), ActivationMode::VirtualHactivate);
            // Switching back to empty device entry defaults to VirtualHactivate.
            settings.devices.remove(Device::IPhone4_1.product_type());
            settings.offline_baseband = None;
            settings.storage_dir = None;
            settings.set_identity(Device::IPod4_1, None);
            settings.save(&root)?;
            assert_eq!(Settings::load(&root), settings);
            assert_eq!(Settings::load(&root).identity(Device::IPod4_1), None);
            assert_eq!(Settings::load(&root).activation_mode(Device::IPod4_1), ActivationMode::VirtualHactivate);
            // Legacy top-level identity and activation_records load only for iPhone4,1 and default it to RealDonor.
            fs::write(
                root.join("settings.json"),
                r#"{"offline_baseband":true,"identity":"/tmp/old/id.json","activation_records":"/tmp/old/rec","storage_dir":null}"#,
            )?;
            let migrated = Settings::load(&root);
            assert_eq!(migrated.offline_baseband, Some(true));
            assert_eq!(migrated.identity(Device::IPhone4_1), Some(&PathBuf::from("/tmp/old/id.json")));
            assert_eq!(migrated.activation_records(Device::IPhone4_1), Some(&PathBuf::from("/tmp/old/rec")));
            assert_eq!(migrated.activation_mode(Device::IPhone4_1), ActivationMode::RealDonor);
            assert_eq!(migrated.identity(Device::IPod4_1), None);
            assert_eq!(migrated.activation_records(Device::IPod4_1), None);
            assert_eq!(migrated.activation_mode(Device::IPod4_1), ActivationMode::VirtualHactivate);
            fs::write(root.join("settings.json"), "{not json")?;
            assert_eq!(Settings::load(&root), Settings::default());
            fs::write(root.join("settings.json"), r#"{"offline_baseband":"yes","cydia_overlay":"yes","identity":5,"activation_records":"","storage_dir":""}"#)?;
            assert_eq!(Settings::load(&root), Settings::default());
            assert!(!Settings::load(&root).cydia_overlay);
            // Cydia overlay defaults to false and round-trips cleanly when toggled.
            let mut cydia = Settings::default();
            assert!(!cydia.cydia_overlay);
            cydia.cydia_overlay = true;
            cydia.save(&root)?;
            assert!(Settings::load(&root).cydia_overlay);
            cydia.cydia_overlay = false;
            cydia.save(&root)?;
            assert!(!Settings::load(&root).cydia_overlay);
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
