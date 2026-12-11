//! Read the identity and activation record a real iPhone exported, so the
//! interface can show whether they belong together before a data volume is
//! created from them.
use anyhow::{Context, Result, ensure};
use sha1::{Digest, Sha1};
use std::{fs, path::{Path, PathBuf}};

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
}
