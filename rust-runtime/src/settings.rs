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

/// Controls whether a cellular launch automatically prefers a Donor profile's
/// exported SIM (`com.apple.commcenter.plist`) or explicitly overrides it with
/// the configured Test SIM MCC/MNC (without modifying any exported files).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum SimSourceMode {
    /// Default: use Donor exported SIM when present, else fall back to Test SIM.
    #[default]
    Auto,
    /// Explicitly force the configured Test SIM MCC/MNC even on a Donor profile.
    TestOverride,
}
impl SimSourceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::TestOverride => "test_override",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(Self::Auto),
            "test_override" => Some(Self::TestOverride),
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

#[derive(Clone, Default, PartialEq, Debug)]
pub struct DeviceSettings {
    pub active_profile: Option<String>,
    pub activation_mode: Option<ActivationMode>,
    pub identity: Option<PathBuf>,
    pub activation_records: Option<PathBuf>,
    pub sim_carrier: Option<String>,
    pub sim_source_mode: Option<SimSourceMode>,
    pub baseband: Option<crate::baseband::BasebandConfig>,
    pub wifi: Option<crate::wifi_config::WifiConfig>,
    pub location: Option<crate::location_config::LocationConfig>,
}
impl DeviceSettings {
    fn is_empty(&self) -> bool {
        self.active_profile.is_none()
            && self.activation_mode.is_none()
            && self.identity.is_none()
            && self.activation_records.is_none()
            && self.sim_carrier.is_none()
            && self.sim_source_mode.is_none()
            && self.baseband.is_none()
            && self.wifi.is_none()
            && self.location.is_none()
    }
}

/// `None` means the interface has no choice for a field, so a launch keeps
/// the defaults of the selected system and any command-line environment.
#[derive(Clone, Default, PartialEq, Debug)]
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
        let filtered = carrier.filter(|carrier| valid_sim_carrier(carrier) && carrier != DEFAULT_SIM_CARRIER);
        entry.sim_carrier = filtered.clone();
        if let Some(bb) = entry.baseband.as_mut() {
            let plmn = filtered.as_deref().unwrap_or(DEFAULT_SIM_CARRIER);
            if let Some((mcc, mnc)) = crate::baseband::split_carrier(plmn) {
                bb.carrier.mcc = mcc.to_owned();
                bb.carrier.mnc = mnc.to_owned();
            }
            if bb.is_default() {
                entry.baseband = None;
            }
        }
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    pub fn sim_source_mode(&self, device: Device) -> SimSourceMode {
        self.devices
            .get(device.product_type())
            .and_then(|entry| entry.sim_source_mode)
            .unwrap_or(SimSourceMode::Auto)
    }
    pub fn set_sim_source_mode(&mut self, device: Device, mode: SimSourceMode) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        entry.sim_source_mode = match mode {
            SimSourceMode::Auto => None,
            SimSourceMode::TestOverride => Some(SimSourceMode::TestOverride),
        };
        if let Some(bb) = entry.baseband.as_mut() {
            bb.sim_source = match mode {
                SimSourceMode::Auto => crate::baseband::SimCardSource::Donor,
                SimSourceMode::TestOverride => crate::baseband::SimCardSource::Virtual,
            };
            if bb.is_default() {
                entry.baseband = None;
            }
        }
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    /// Effective Baseband Emulation configuration for `device`, upgrading legacy
    /// `sim_carrier` / `sim_source_mode` fields seamlessly when no `baseband` block exists.
    pub fn baseband_config(&self, device: Device) -> crate::baseband::BasebandConfig {
        if let Some(entry) = self.devices.get(device.product_type()) {
            if let Some(bb) = entry.baseband.as_ref() {
                return bb.clone();
            }
            let mut cfg = crate::baseband::BasebandConfig::default();
            if let Some(plmn) = entry.sim_carrier.as_deref().filter(|c| valid_sim_carrier(c)) {
                cfg.carrier = crate::baseband::CarrierConfig::from_plmn(plmn);
                cfg.signal.region = crate::baseband::default_region_for_mcc(&cfg.carrier.mcc).to_owned();
            }
            if entry.sim_source_mode == Some(SimSourceMode::TestOverride) {
                cfg.sim_source = crate::baseband::SimCardSource::Virtual;
            }
            return cfg;
        }
        crate::baseband::BasebandConfig::default()
    }
    pub fn set_baseband_config(&mut self, device: Device, mut cfg: crate::baseband::BasebandConfig) {
        cfg.signal.clamp_fields();
        if let Some(rat) = cfg.rat
            && crate::baseband::validate_rat_for_device(device, rat).is_ok()
        {
            cfg.invalid_rat_raw = None;
        }
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        let plmn = cfg.carrier.plmn();
        entry.sim_carrier = (valid_sim_carrier(&plmn) && plmn != DEFAULT_SIM_CARRIER).then_some(plmn);
        entry.sim_source_mode = match cfg.sim_source {
            crate::baseband::SimCardSource::Donor => None,
            crate::baseband::SimCardSource::Virtual | crate::baseband::SimCardSource::Custom => {
                Some(SimSourceMode::TestOverride)
            }
        };
        entry.baseband = (!cfg.is_default()).then_some(cfg);
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    pub fn wifi_config(&self, device: Device) -> crate::wifi_config::WifiConfig {
        self.devices
            .get(device.product_type())
            .and_then(|entry| entry.wifi.clone())
            .unwrap_or_default()
    }
    pub fn set_wifi_config(&mut self, device: Device, cfg: crate::wifi_config::WifiConfig) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        entry.wifi = (!cfg.is_default()).then_some(cfg);
        if entry.is_empty() {
            self.devices.remove(&key);
        }
    }
    pub fn location_config(&self, device: Device) -> crate::location_config::LocationConfig {
        self.devices
            .get(device.product_type())
            .and_then(|entry| entry.location.clone())
            .unwrap_or_default()
    }
    pub fn set_location_config(&mut self, device: Device, cfg: crate::location_config::LocationConfig) {
        let key = device.product_type().to_owned();
        let entry = self.devices.entry(key.clone()).or_default();
        entry.location = (!cfg.is_default()).then_some(cfg);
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
                let parsed_device = Device::from_arg(name);
                let mut sim_carrier = raw
                    .get("sim_carrier")
                    .and_then(serde_json::Value::as_str)
                    .filter(|carrier| valid_sim_carrier(carrier))
                    .map(str::to_owned);
                let mut sim_source_mode = raw
                    .get("sim_source_mode")
                    .and_then(serde_json::Value::as_str)
                    .and_then(SimSourceMode::parse)
                    .filter(|&m| m != SimSourceMode::Auto);
                let baseband = raw.get("baseband").and_then(|bb_raw| {
                    if !bb_raw.is_object() {
                        return None;
                    }
                    let cfg = crate::baseband::BasebandConfig::from_json(bb_raw, parsed_device);
                    if cfg.is_default() { None } else { Some(cfg) }
                });
                let wifi = raw.get("wifi").and_then(|w_raw| {
                    if !w_raw.is_object() {
                        return None;
                    }
                    let cfg = crate::wifi_config::WifiConfig::from_json(w_raw);
                    if cfg.is_default() { None } else { Some(cfg) }
                });
                let location = raw.get("location").and_then(|l_raw| {
                    if !l_raw.is_object() {
                        return None;
                    }
                    let mut cfg = crate::location_config::LocationConfig::from_json(l_raw);
                    if let Some(dev) = parsed_device {
                        cfg.sanitize_for_device(dev);
                    }
                    if cfg.is_default() { None } else { Some(cfg) }
                });
                if let Some(bb) = baseband.as_ref() {
                    if sim_carrier.is_none() {
                        let plmn = bb.carrier.plmn();
                        if valid_sim_carrier(&plmn) && plmn != DEFAULT_SIM_CARRIER {
                            sim_carrier = Some(plmn);
                        }
                    }
                    if sim_source_mode.is_none() && bb.sim_source != crate::baseband::SimCardSource::Donor {
                        sim_source_mode = Some(SimSourceMode::TestOverride);
                    }
                }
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
                    sim_carrier,
                    sim_source_mode,
                    baseband,
                    wifi,
                    location,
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
        let offline_baseband = value
            .get("baseband_emulation")
            .and_then(serde_json::Value::as_bool)
            .or_else(|| value.get("offline_baseband").and_then(serde_json::Value::as_bool));
        Self {
            offline_baseband,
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
                let mut obj = serde_json::json!({
                    "active_profile": entry.active_profile,
                    "activation_mode": entry.activation_mode.map(ActivationMode::as_str),
                    "identity": entry.identity,
                    "activation_records": entry.activation_records,
                    "sim_carrier": entry.sim_carrier,
                });
                if let Some(mode) = entry.sim_source_mode {
                    obj["sim_source_mode"] = serde_json::Value::String(mode.as_str().to_owned());
                }
                if let Some(bb) = entry.baseband.as_ref().filter(|b| !b.is_default()) {
                    obj["baseband"] = bb.to_json();
                }
                if let Some(wifi) = entry.wifi.as_ref().filter(|w| !w.is_default()) {
                    obj["wifi"] = wifi.to_json();
                }
                if let Some(location) = entry.location.as_ref().filter(|l| !l.is_default()) {
                    obj["location"] = location.to_json();
                }
                (name.as_str(), obj)
            })
            .collect();
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "offline_baseband": self.offline_baseband,
            "baseband_emulation": self.offline_baseband,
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
            // SIM source mode defaults to Auto (omitted in JSON) and round-trips TestOverride cleanly.
            let mut sim_s = Settings::default();
            assert_eq!(sim_s.sim_source_mode(Device::IPhone4_1), SimSourceMode::Auto);
            sim_s.set_sim_source_mode(Device::IPhone4_1, SimSourceMode::TestOverride);
            sim_s.set_sim_carrier(Device::IPhone4_1, Some("46001".into()));
            sim_s.save(&root)?;
            let loaded_sim = Settings::load(&root);
            assert_eq!(loaded_sim.sim_source_mode(Device::IPhone4_1), SimSourceMode::TestOverride);
            assert_eq!(loaded_sim.sim_carrier(Device::IPhone4_1), "46001");
            assert_eq!(loaded_sim.sim_source_mode(Device::IPhone5_1), SimSourceMode::Auto);
            sim_s.set_sim_source_mode(Device::IPhone4_1, SimSourceMode::Auto);
            sim_s.save(&root)?;
            let raw_json = fs::read_to_string(root.join("settings.json"))?;
            assert!(!raw_json.contains("sim_source_mode"), "Auto mode should be omitted for rollback compatibility");
            assert_eq!(Settings::load(&root).sim_source_mode(Device::IPhone4_1), SimSourceMode::Auto);

            // Item 05: legacy upgrade (offline_baseband + sim_carrier + sim_source_mode -> BasebandConfig)
            // plus leading-zero 2/3-digit MNCs, full 5-group round-trip, and illegal RAT sanitization.
            fs::write(
                root.join("settings.json"),
                r#"{
                    "offline_baseband": true,
                    "devices": {
                        "iPhone4,1": {
                            "sim_carrier": "46000",
                            "sim_source_mode": "test_override"
                        }
                    }
                }"#,
            )?;
            let upgraded = Settings::load(&root);
            assert_eq!(upgraded.offline_baseband, Some(true));
            let bb_up = upgraded.baseband_config(Device::IPhone4_1);
            assert_eq!(bb_up.sim_source, crate::baseband::SimCardSource::Virtual);
            assert_eq!(bb_up.carrier.mcc, "460");
            assert_eq!(bb_up.carrier.mnc, "00");
            assert_eq!(bb_up.sim_state, crate::baseband::SimCardState::Inserted);

            // Full BasebandConfig round-trip with 3-digit leading-zero MNC, roaming, signal/cell, data.
            let mut full = Settings::default();
            full.offline_baseband = Some(true);
            let mut bb = crate::baseband::BasebandConfig::default();
            bb.sim_source = crate::baseband::SimCardSource::Custom;
            bb.sim_state = crate::baseband::SimCardState::PinLocked;
            bb.carrier.mcc = "310".into();
            bb.carrier.mnc = "004".into();
            bb.carrier.long_name = "TestRoam Long".into();
            bb.carrier.short_name = "TR".into();
            bb.carrier.spn = "TestSPN".into();
            bb.rat = Some(crate::baseband::RadioAccessTech::Hspa);
            bb.registration = crate::baseband::RegistrationState::Roaming;
            bb.signal.set_bars(3);
            bb.signal.lac = 0x2468;
            bb.signal.cell_id = 0x0013_579b;
            bb.signal.region = "US".into();
            bb.data.enabled = true;
            bb.data.apn = "custom.apn".into();
            bb.data.data_roaming = true;
            full.set_baseband_config(Device::IPhone4_1, bb.clone());
            full.save(&root)?;
            let reloaded = Settings::load(&root);
            assert_eq!(reloaded.offline_baseband, Some(true));
            assert_eq!(reloaded.sim_carrier(Device::IPhone4_1), "310004");
            assert_eq!(reloaded.baseband_config(Device::IPhone4_1), bb);

            // Illegal RAT ("lte" on iPhone4,1) is flagged and sanitized on load.
            fs::write(
                root.join("settings.json"),
                r#"{
                    "baseband_emulation": true,
                    "devices": {
                        "iPhone4,1": {
                            "baseband": {
                                "sim_source": "virtual",
                                "carrier": {"mcc": "310", "mnc": "410"},
                                "rat": "lte",
                                "registration": "roaming"
                            }
                        }
                    }
                }"#,
            )?;
            let illegal = Settings::load(&root);
            assert_eq!(illegal.offline_baseband, Some(true));
            let illegal_bb = illegal.baseband_config(Device::IPhone4_1);
            assert_eq!(illegal_bb.invalid_rat_raw.as_deref(), Some("lte"));
            let (eff_rat, warn) = illegal_bb.resolved_rat(Device::IPhone4_1);
            assert_eq!(eff_rat, Some(crate::baseband::RadioAccessTech::Umts));
            assert!(warn.is_some());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
