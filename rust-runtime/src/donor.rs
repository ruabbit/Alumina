//! Read donor device identities and activation records, and manage synthetic
//! per-device virtual identities for offline Hactivation mode.
use crate::pack::Device;
use anyhow::{Context, Result, ensure};
use sha1::{Digest, Sha1};
use std::{fs, io::Write, path::{Path, PathBuf}};

/// Synthetic virtual identity bound to Virtual Hactivation mode.
///
/// The serial prefix (`ALM4S` / `ALMT4`) never collides with real Apple factory
/// prefixes, ECID carries a synthetic tag in its high bits and is non-zero, and
/// both MAC addresses are IEEE 802 locally-administered unicast addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualIdentity {
    pub product_type: String,
    pub serial: String,
    pub ecid: u64,
    pub wifi_mac: [u8; 6],
    pub bt_mac: [u8; 6],
    pub device_uuid: [u8; 16],
    pub model_number: String,
    pub region_info: String,
}

const VIRTUAL_SERIAL_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// High-byte synthetic tag (0x0A10...) keeps ECID non-zero and clearly synthetic.
const VIRTUAL_ECID_TAG: u64 = 0x0A10_0000_0000_0000;
const VIRTUAL_ECID_MASK: u64 = 0xFFFF_0000_0000_0000;

impl VirtualIdentity {
    pub fn serial_prefix(device: Device) -> &'static str {
        match device {
            Device::IPhone4_1 => "ALM4S",
            Device::IPhone3_1 => "ALM4G",
            Device::IPhone3_2 => "ALM4B",
            Device::IPhone3_3 => "ALM4C",
            Device::IPod4_1 => "ALMT4",
            Device::IPhone5_1 => "ALM5G",
            Device::IPhone5_2 => "ALM5C",
            Device::IPod5_1 => "ALMT5",
        }
    }

    fn defaults(device: Device) -> (&'static str, &'static str) {
        match device {
            Device::IPhone4_1 => ("MD234", "LL/A"),
            Device::IPhone3_1 => ("MC603", "LL/A"),
            Device::IPhone3_2 => ("MD128", "LL/A"),
            Device::IPhone3_3 => ("MC676", "LL/A"),
            Device::IPod4_1 => ("MC540", "LL/A"),
            Device::IPhone5_1 => ("MD634", "LL/A"),
            Device::IPhone5_2 => ("MD654", "LL/A"),
            Device::IPod5_1 => ("MD723", "LL/A"),
        }
    }

    pub fn generate(device: Device) -> Result<Self> {
        let mut raw = [0u8; 40];
        getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("generate random virtual identity: {e}"))?;
        let prefix = Self::serial_prefix(device);
        let mut serial = String::with_capacity(12);
        serial.push_str(prefix);
        for &byte in &raw[0..7] {
            serial.push(VIRTUAL_SERIAL_ALPHABET[(byte as usize) % VIRTUAL_SERIAL_ALPHABET.len()] as char);
        }
        let mut low = u64::from_le_bytes(raw[7..15].try_into().unwrap()) & !VIRTUAL_ECID_MASK;
        if low == 0 {
            low = 1;
        }
        let ecid = VIRTUAL_ECID_TAG | low;
        let mut wifi_mac: [u8; 6] = raw[15..21].try_into().unwrap();
        wifi_mac[0] = (wifi_mac[0] & 0xfc) | 0x02; // locally administered, unicast
        let mut bt_mac: [u8; 6] = raw[21..27].try_into().unwrap();
        bt_mac[0] = (bt_mac[0] & 0xfc) | 0x02;
        if bt_mac == wifi_mac {
            bt_mac[5] ^= 0x01;
        }
        let mut device_uuid: [u8; 16] = raw[24..40].try_into().unwrap();
        device_uuid[6] = (device_uuid[6] & 0x0f) | 0x40; // UUIDv4
        device_uuid[8] = (device_uuid[8] & 0x3f) | 0x80; // RFC 4122 variant
        let (model, region) = Self::defaults(device);
        Ok(Self {
            product_type: device.product_type().to_owned(),
            serial,
            ecid,
            wifi_mac,
            bt_mac,
            device_uuid,
            model_number: model.to_owned(),
            region_info: region.to_owned(),
        })
    }

    pub fn format_mac(mac: [u8; 6]) -> String {
        format!(
            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
        )
    }

    fn parse_mac(text: &str) -> Option<[u8; 6]> {
        let parts: Vec<&str> = text.split(':').collect();
        if parts.len() != 6 {
            return None;
        }
        let mut out = [0u8; 6];
        for (slot, part) in out.iter_mut().zip(parts) {
            if part.len() != 2 {
                return None;
            }
            *slot = u8::from_str_radix(part, 16).ok()?;
        }
        Some(out)
    }

    fn format_uuid(uuid: [u8; 16]) -> String {
        format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            uuid[0], uuid[1], uuid[2], uuid[3],
            uuid[4], uuid[5], uuid[6], uuid[7],
            uuid[8], uuid[9], uuid[10], uuid[11],
            uuid[12], uuid[13], uuid[14], uuid[15],
        )
    }

    fn parse_uuid(text: &str) -> Option<[u8; 16]> {
        let hex: String = text.chars().filter(|&c| c != '-').collect();
        if hex.len() != 32 {
            return None;
        }
        let mut out = [0u8; 16];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(out)
    }

    pub fn udid(&self) -> String {
        udid(
            &self.serial,
            self.ecid,
            &Self::format_mac(self.wifi_mac),
            &Self::format_mac(self.bt_mac),
        )
    }

    pub fn validate(&self, device: Device) -> Result<()> {
        let prefix = Self::serial_prefix(device);
        ensure!(self.product_type == device.product_type(), "virtual identity device mismatch");
        ensure!(
            self.serial.len() == 12
                && self.serial.starts_with(prefix)
                && self.serial.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            "virtual serial must be 12 uppercase alphanumeric characters starting with {prefix}"
        );
        ensure!(
            self.ecid != 0 && (self.ecid & VIRTUAL_ECID_MASK) == VIRTUAL_ECID_TAG,
            "virtual ECID must be non-zero and carry the synthetic tag"
        );
        ensure!(self.wifi_mac[0] & 0x03 == 0x02, "virtual Wi-Fi MAC must be locally administered unicast");
        ensure!(self.bt_mac[0] & 0x03 == 0x02, "virtual Bluetooth MAC must be locally administered unicast");
        ensure!(self.wifi_mac != self.bt_mac, "virtual Wi-Fi and Bluetooth MAC addresses must differ");
        ensure!(!self.model_number.is_empty() && !self.region_info.is_empty(), "missing virtual model metadata");
        Ok(())
    }

    pub fn storage_path(config_dir: &Path, device: Device) -> PathBuf {
        config_dir
            .join("virtual-identities")
            .join(format!("{}.json", device.product_type()))
    }

    pub fn load(config_dir: &Path, device: Device) -> Result<Self> {
        let path = Self::storage_path(config_dir, device);
        Self::load_from_file(&path, device)
    }

    pub fn load_from_file(path: &Path, device: Device) -> Result<Self> {
        let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)
            .with_context(|| format!("read virtual identity {}", path.display()))?;
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .with_context(|| format!("missing {key} in virtual identity"))
                .map(str::to_owned)
        };
        let identity = Self {
            product_type: str_field("product_type")?,
            serial: str_field("serial")?,
            ecid: value
                .get("ecid")
                .and_then(serde_json::Value::as_u64)
                .context("missing ecid in virtual identity")?,
            wifi_mac: Self::parse_mac(&str_field("wifi_mac")?).context("invalid wifi_mac")?,
            bt_mac: Self::parse_mac(&str_field("bt_mac")?).context("invalid bt_mac")?,
            device_uuid: Self::parse_uuid(&str_field("device_uuid")?).context("invalid device_uuid")?,
            model_number: str_field("model_number")?,
            region_info: str_field("region_info")?,
        };
        identity.validate(device)?;
        Ok(identity)
    }

    pub fn save(&self, config_dir: &Path, device: Device) -> Result<()> {
        self.validate(device)?;
        let path = Self::storage_path(config_dir, device);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(&serde_json::json!({
            "product_type": self.product_type,
            "serial": self.serial,
            "ecid": self.ecid,
            "wifi_mac": Self::format_mac(self.wifi_mac),
            "bt_mac": Self::format_mac(self.bt_mac),
            "device_uuid": Self::format_uuid(self.device_uuid),
            "model_number": self.model_number,
            "region_info": self.region_info,
        }))?;
        let pending = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let mut file = fs::File::create(&pending)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(pending, path)?;
        Ok(())
    }

    pub fn load_or_create(config_dir: &Path, device: Device) -> Result<Self> {
        if let Ok(existing) = Self::load(config_dir, device) {
            return Ok(existing);
        }
        Self::regenerate(config_dir, device)
    }

    pub fn regenerate(config_dir: &Path, device: Device) -> Result<Self> {
        let generated = Self::generate(device)?;
        generated.save(config_dir, device)?;
        Ok(generated)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub serial: String,
    /// Absent when the export lacks one of the four properties it needs.
    pub udid: Option<String>,
    pub missing: Vec<&'static str>,
}

/// UDID as iOS derives it: SHA-1 over the serial number, the decimal chip id
/// and both Wi-Fi and Bluetooth addresses, in that order, addresses kept as
/// written.
pub fn udid(serial: &str, chip: u64, wifi: &str, bluetooth: &str) -> String {
    format!("{:x}", Sha1::digest(format!("{serial}{chip}{wifi}{bluetooth}").as_bytes()))
}

pub fn identity(path: &Path) -> Result<Identity> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)
        .with_context(|| format!("read device identity {}", path.display()))?;
    ensure!(value.is_object(), "device identity {} must map tree paths to properties", path.display());
    let text = |path: &str, key: &str| value[path][key].as_str().filter(|text| !text.is_empty()).map(str::to_owned);
    let serial = text("IODeviceTree:/", "serial-number");
    let chip = value["IODeviceTree:/chosen"]["unique-chip-id"].as_u64();
    let wifi = text("IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan", "local-mac-address")
        .or_else(|| text("IODeviceTree:/hsic/wlan", "local-mac-address"))
        .or_else(|| text("IODeviceTree:/arm-io/sdio", "local-mac-address"));
    let bluetooth = text("IODeviceTree:/arm-io/uart3/bluetooth", "local-mac-address")
        .or_else(|| text("IODeviceTree:/arm-io/uart1/bluetooth", "local-mac-address"));
    let mut missing = Vec::new();
    for (present, name) in [
        (serial.is_some(), "serial-number"),
        (chip.is_some(), "unique-chip-id"),
        (wifi.is_some(), "Wi-Fi address"),
        (bluetooth.is_some(), "Bluetooth address"),
    ] {
        if !present { missing.push(name); }
    }
    let udid = match (serial, chip, wifi, bluetooth) {
        (Some(serial), Some(chip), Some(wifi), Some(bluetooth)) => Some(udid(&serial, chip, &wifi, &bluetooth)),
        _ => None,
    };
    Ok(Identity { serial: text("IODeviceTree:/", "serial-number").unwrap_or_default(), udid, missing })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Records {
    /// The chosen location holds no activation record.
    Missing,
    /// Records exist but none states which device it belongs to.
    Unverified,
    /// This many records carry this device's UDID.
    Matching(usize),
    /// Every record found states another device's UDID.
    Foreign,
}

/// Classify the activation records in an exported bundle against a UDID.
/// A record's `AccountToken` data embeds the device UDID as plain bytes,
/// so a match needs no certificate or key material.
pub fn records(root: &Path, udid: Option<&str>) -> Result<Records> {
    let mut files = Vec::new();
    if root.is_file() {
        ensure!(root.file_name().is_some_and(|name| name == "activation_record.plist"), "{} is not an activation record", root.display());
        files.push(root.to_owned());
    } else {
        collect_records(root, 0, &mut files)?;
        let flat = root.join("activation_record.plist");
        if flat.is_file() && !files.iter().any(|file| file == &flat) {
            files.push(flat);
        }
    }
    if files.is_empty() { return Ok(Records::Missing); }
    let Some(udid) = udid else { return Ok(Records::Unverified) };
    let (mut matching, mut foreign, mut unverified) = (0, false, false);
    for file in &files {
        let bytes = fs::read(file)?;
        if bytes.windows(udid.len()).any(|window| window == udid.as_bytes()) {
            matching += 1;
        } else if bytes.starts_with(b"bplist00") && bytes.windows(12).any(|window| window == b"AccountToken") {
            foreign = true;
        } else {
            unverified = true;
        }
    }
    Ok(if matching > 0 { Records::Matching(matching) } else if foreign { Records::Foreign } else { Records::Unverified })
}

/// Activation records sit in an `activation_records` directory. Symbolic
/// links are not followed.
fn collect_records(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) -> Result<()> {
    ensure!(depth < 12, "activation record bundle is nested too deeply");
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| name == ".DS_Store" || name.starts_with("._")) {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_records(&path, depth + 1, files)?;
        } else if kind.is_file()
            && path.extension().is_some_and(|extension| extension == "plist")
            && path.parent().is_some_and(|parent| parent.file_name().is_some_and(|name| name == "activation_records"))
        {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "9c1ca071c6ed53d44665ca22714ca08a3fbd1a0c";

    /// A fresh temp root with a Legacy iOS Kit style "Lockdown" folder.
    fn bundle(name: &str) -> Result<(PathBuf, PathBuf)> {
        let root = std::env::temp_dir().join(format!("alumina-donor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let lockdown = root.join("private/var/root/Library/Lockdown");
        fs::create_dir_all(lockdown.join("activation_records"))?;
        Ok((root, lockdown))
    }

    #[test]
    fn udid_follows_the_ios_device_identity_derivation() {
        // Checked independently with `shasum` over the same concatenation.
        assert_eq!(udid("C39SAMPLE001", 4003045371145, "44:d8:84:39:78:0c", "44:d8:84:39:78:0d"), UDID);
    }

    #[test]
    fn identity_needs_the_four_properties_and_reports_what_is_missing() -> Result<()> {
        let (root, _) = bundle("identity")?;
        let result = (|| -> Result<()> {
            let file = root.join("identity.json");
            let complete = serde_json::json!({
                "IODeviceTree:/": {"serial-number": "C39SAMPLE001"},
                "IODeviceTree:/chosen": {"unique-chip-id": 4003045371145u64},
                "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": "44:d8:84:39:78:0c"},
                "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": "44:d8:84:39:78:0d"}
            });
            fs::write(&file, serde_json::to_vec(&complete)?)?;
            let read = identity(&file)?;
            assert_eq!((read.serial.as_str(), read.udid.as_deref(), read.missing.as_slice()),
                ("C39SAMPLE001", Some(UDID), [].as_slice()));
            let mut partial = complete;
            partial["IODeviceTree:/chosen"]["unique-chip-id"] = serde_json::Value::Null;
            fs::write(&file, serde_json::to_vec(&partial)?)?;
            let read = identity(&file)?;
            assert_eq!((read.udid.is_none(), read.missing.as_slice()), (true, ["unique-chip-id"].as_slice()));
            fs::write(&file, b"[]")?;
            assert!(identity(&file).is_err());
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn records_match_the_device_that_owns_them() -> Result<()> {
        let (root, lockdown) = bundle("records")?;
        let result = (|| -> Result<()> {
            let folder = lockdown.join("activation_records");
            let record = |udid: &str| [b"bplist00AccountToken".as_slice(), udid.as_bytes()].concat();
            let other = record("0000000000000000000000000000000000000000");
            let plain = b"<plist>no device information</plist>";
            assert_eq!(records(&lockdown, Some(UDID))?, Records::Missing);
            fs::write(folder.join("activation_record.plist"), &other)?;
            assert_eq!(records(&lockdown, Some(UDID))?, Records::Foreign);
            assert_eq!(records(&lockdown, None)?, Records::Unverified);
            fs::write(folder.join("other.plist"), plain)?;
            assert_eq!(records(&lockdown, Some(UDID))?, Records::Foreign);
            fs::write(folder.join("activation_record.plist"), record(UDID))?;
            fs::write(folder.join("._activation_record.plist"), b"appledouble")?;
            assert_eq!(records(&folder, Some(UDID))?, Records::Matching(1));
            assert_eq!(records(&folder.join("activation_record.plist"), Some(UDID))?, Records::Matching(1));
            assert_eq!(records(&folder, None)?, Records::Unverified);
            assert!(records(&folder.join("other.plist"), Some(UDID)).is_err());
            fs::write(folder.join("activation_record.plist"), plain)?;
            assert_eq!(records(&folder, Some(UDID))?, Records::Unverified);
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn virtual_identity_generates_synthetic_fields_persists_and_rejects_spoofed_serials() -> Result<()> {
        let root = std::env::temp_dir().join(format!("alumina-virtual-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let result = (|| -> Result<()> {
            let a = VirtualIdentity::load_or_create(&root, Device::IPhone4_1)?;
            a.validate(Device::IPhone4_1)?;
            assert!(a.serial.starts_with("ALM4S"));
            assert_eq!(a.serial.len(), 12);
            assert_eq!(a.udid().len(), 40);
            // Reload returns the exact persisted identity.
            let loaded = VirtualIdentity::load_or_create(&root, Device::IPhone4_1)?;
            assert_eq!(loaded, a);
            // Separate device gets its own prefix and file.
            let ipod = VirtualIdentity::load_or_create(&root, Device::IPod4_1)?;
            ipod.validate(Device::IPod4_1)?;
            assert!(ipod.serial.starts_with("ALMT4"));
            assert_ne!(ipod.serial, a.serial);
            // Regenerate replaces with a fresh synthetic identity.
            let b = VirtualIdentity::regenerate(&root, Device::IPhone4_1)?;
            b.validate(Device::IPhone4_1)?;
            assert_ne!(b.ecid, a.ecid);
            // Spoofing a real Apple factory prefix on disk must be rejected on load
            // and replaced when load_or_create is called.
            let mut spoofed = b.clone();
            spoofed.serial = "C39H3N3NDTC0".into();
            assert!(spoofed.validate(Device::IPhone4_1).is_err());
            let path = VirtualIdentity::storage_path(&root, Device::IPhone4_1);
            let mut raw: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            raw["serial"] = serde_json::json!("C39H3N3NDTC0");
            fs::write(&path, serde_json::to_vec(&raw)?)?;
            assert!(VirtualIdentity::load(&root, Device::IPhone4_1).is_err());
            let healed = VirtualIdentity::load_or_create(&root, Device::IPhone4_1)?;
            assert!(healed.serial.starts_with("ALM4S"));
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }
}
