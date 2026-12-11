//! Options the macOS interface keeps between launches.
use crate::pack::Device;
use anyhow::Result;
use std::{collections::BTreeMap, fs, io::Write, path::{Path, PathBuf}};

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct DeviceSettings {
    pub identity: Option<PathBuf>,
    pub activation_records: Option<PathBuf>,
}
impl DeviceSettings {
    fn is_empty(&self) -> bool {
        self.identity.is_none() && self.activation_records.is_none()
    }
}

/// `None` means the interface has no choice for a field, so a launch keeps
/// the defaults of the selected system and any command-line environment.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Settings {
    pub offline_baseband: Option<bool>,
    pub devices: BTreeMap<String, DeviceSettings>,
    pub storage_dir: Option<PathBuf>,
}
impl Settings {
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
                    identity: read_path(raw, "identity"),
                    activation_records: read_path(raw, "activation_records"),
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
                        "identity": entry.identity,
                        "activation_records": entry.activation_records,
                    }),
                )
            })
            .collect();
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "offline_baseband": self.offline_baseband,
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
                devices: BTreeMap::new(),
                storage_dir: Some(PathBuf::from("/tmp/alumina-data")),
            };
            settings.set_identity(Device::IPhone4_1, Some(PathBuf::from("/tmp/donor/identity.json")));
            settings.set_activation_records(Device::IPhone4_1, Some(PathBuf::from("/tmp/donor/Lockdown")));
            settings.set_identity(Device::IPod4_1, Some(PathBuf::from("/tmp/ipod/identity.json")));
            settings.save(&root)?;
            let loaded = Settings::load(&root);
            assert_eq!(loaded, settings);
            assert_eq!(loaded.identity(Device::IPhone4_1), Some(&PathBuf::from("/tmp/donor/identity.json")));
            assert_eq!(loaded.activation_records(Device::IPhone4_1), Some(&PathBuf::from("/tmp/donor/Lockdown")));
            assert_eq!(loaded.identity(Device::IPod4_1), Some(&PathBuf::from("/tmp/ipod/identity.json")));
            assert_eq!(loaded.activation_records(Device::IPod4_1), None);
            settings.offline_baseband = None;
            settings.storage_dir = None;
            settings.set_identity(Device::IPod4_1, None);
            settings.save(&root)?;
            assert_eq!(Settings::load(&root), settings);
            assert_eq!(Settings::load(&root).identity(Device::IPod4_1), None);
            // Legacy top-level identity and activation_records load only for iPhone4,1.
            fs::write(
                root.join("settings.json"),
                r#"{"offline_baseband":true,"identity":"/tmp/old/id.json","activation_records":"/tmp/old/rec","storage_dir":null}"#,
            )?;
            let migrated = Settings::load(&root);
            assert_eq!(migrated.offline_baseband, Some(true));
            assert_eq!(migrated.identity(Device::IPhone4_1), Some(&PathBuf::from("/tmp/old/id.json")));
            assert_eq!(migrated.activation_records(Device::IPhone4_1), Some(&PathBuf::from("/tmp/old/rec")));
            assert_eq!(migrated.identity(Device::IPod4_1), None);
            assert_eq!(migrated.activation_records(Device::IPod4_1), None);
            fs::write(root.join("settings.json"), "{not json")?;
            assert_eq!(Settings::load(&root), Settings::default());
            fs::write(root.join("settings.json"), r#"{"offline_baseband":"yes","identity":5,"activation_records":"","storage_dir":""}"#)?;
            assert_eq!(Settings::load(&root), Settings::default());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
