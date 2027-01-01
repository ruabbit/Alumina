#[cfg(target_os="macos")]
pub(crate) mod user_volume;
use anyhow::{Context, Result, anyhow, bail, ensure};
use brotli::{BrotliDecompressStream, BrotliResult, BrotliState, HeapAlloc};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::{cell::RefCell, rc::Rc};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

fn num(v: &Value) -> Result<usize> {
    usize::try_from(v.as_u64().context("invalid unsigned pack integer")?)
        .context("pack integer overflow")
}
fn string(v: &Value) -> Result<&str> {
    v.as_str().context("invalid pack string")
}
fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().context("invalid pack list")
}
fn asset(dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && name != "."
            && name != ".."
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
        "invalid pack asset"
    );
    Ok(dir.join(name))
}
fn unpack(data: &[u8], size: usize) -> Result<Vec<u8>> {
    ensure!(size <= 512 << 20, "pack asset exceeds 512 MiB");
    let mut out = vec![0; size];
    let (mut src, mut dst) = (0, 0);
    while src < data.len() {
        let old = src;
        let (mut avail_in, mut avail_out, mut total) = (data.len() - src, size - dst, 0);
        let mut state = BrotliState::new(
            HeapAlloc::default(),
            HeapAlloc::default(),
            HeapAlloc::default(),
        );
        ensure!(
            matches!(
                BrotliDecompressStream(
                    &mut avail_in,
                    &mut src,
                    data,
                    &mut avail_out,
                    &mut dst,
                    &mut out,
                    &mut total,
                    &mut state
                ),
                BrotliResult::ResultSuccess
            ) && src > old,
            "invalid or oversized Brotli stream"
        );
    }
    ensure!(dst == size, "incomplete pack asset");
    Ok(out)
}


const PURPLEBUDDY_PREFERENCES: &str = "/private/var/mobile/Library/Preferences/com.apple.purplebuddy.plist";

/// Read one file out of an installed system image (index.json + raw shard),
/// the same layout the pack loads, without opening a second pack.
#[cfg(target_os = "macos")]
fn system_file(dir: &Path, path: &str) -> Result<Vec<u8>> {
    let index: Value = serde_json::from_reader(File::open(dir.join("index.json")).with_context(|| format!("index in {}", dir.display()))?)?;
    for tree in array(&index["trees"])? {
        for entry in array(&tree["entries"])? {
            if entry[0].as_str() != Some(path) { continue; }
            let size = num(&entry[4])?;
            let location = entry.as_array().and_then(|fields| fields.last()).and_then(Value::as_array).context("file without a location")?;
            let url = array(&index["shards"])?[num(&location[0])?]["url"].as_str().context("shard without a url")?;
            let mut file = File::open(dir.join(url))?;
            file.seek(SeekFrom::Start(num(&location[1])? as u64))?;
            let mut out = vec![0; size];
            file.read_exact(&mut out)?;
            return Ok(out);
        }
    }
    bail!("guest file missing in {}: {path}", dir.display())
}

/// Unpacks a Mav5 release archive into the files a restore leaves behind, as
/// (guest path, contents). Real hardware personalizes the images on the way.
#[cfg(target_os = "macos")]
pub(crate) fn personalized_mav5(source: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    use std::os::unix::fs::DirBuilderExt;
    use crate::modem_mdm9615::{MEMBERS, PERSONALIZED_ARCHIVE};
    let scratch = std::env::temp_dir().join(format!("alumina-mav5-{:032x}", getrandom::u64().map_err(|e| anyhow!("temporary directory name: {e}"))?));
    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
    let collect = || -> Result<Vec<(&'static str, Vec<u8>)>> {
        fs::write(scratch.join("release.zip"), source)?;
        let unpack = std::process::Command::new("/usr/bin/unzip").current_dir(&scratch)
            .env_remove("UNZIP").env_remove("UNZIPOPT")
            .args(["-qq", "release.zip"]).args(MEMBERS).output()?;
        ensure!(unpack.status.success(), "unable to extract installed Mav5 components");
        MEMBERS.into_iter().map(|name| Ok((name, fs::read(scratch.join(name))?))).collect()
    };
    let images = collect();
    fs::remove_dir_all(&scratch)?;
    let images = images?;
    let mut members: Vec<(&str, &[u8])> = images.iter().map(|(name, bytes)| (*name, bytes.as_slice())).collect();
    members.push(("Options.plist", &[]));
    let archive = store_zip(&members);
    let (directory, _) = PERSONALIZED_ARCHIVE.rsplit_once('/').expect("absolute path");
    let mut files: Vec<_> = images.into_iter().filter(|(name, _)| *name != "restoresbl1.mbn")
        .map(|(name, bytes)| (format!("{directory}/{name}"), bytes)).collect();
    files.push((PERSONALIZED_ARCHIVE.to_owned(), archive));
    Ok(files)
}

/// Store-only ZIP (method 0, no extra fields) for the firmware package: the
/// retail reader only scans the last 64 KiB for the end-of-central-directory
/// record, and nothing in the package is compressed.
#[cfg(target_os = "macos")]
pub(crate) fn store_zip(members: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
        let table = TABLE.get_or_init(|| {
            let mut table = [0u32; 256];
            for (n, slot) in table.iter_mut().enumerate() {
                let mut crc = n as u32;
                for _ in 0..8 { crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 }; }
                *slot = crc;
            }
            table
        });
        let mut crc = !0u32;
        for &byte in data { crc = table[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8); }
        !crc
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in members {
        let offset = out.len() as u32;
        let crc = crc32(data);
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        // flags, method, mod time, mod date
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        // flags, method, mod time, mod date
        central.extend_from_slice(&[0u8; 8]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0u8; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let directory_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&directory_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}


pub(crate) fn asset_digest(data: &[u8]) -> String {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        unsafe extern "C" {
            fn CC_SHA256(data: *const u8, len: u32, digest: *mut u8) -> *mut u8;
        }
        if let Ok(len) = u32::try_from(data.len()) {
            let mut digest = [0u8; 32];
            // Both slices remain valid for this synchronous system digest call.
            unsafe { CC_SHA256(data.as_ptr(), len, digest.as_mut_ptr()); }
            return digest.iter().map(|v| format!("{v:02x}")).collect();
        }
    }
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(data))
}
fn read_asset(dir: &Path, descriptor: &Value) -> Result<(Vec<u8>, String)> {
    let path = asset(dir, string(&descriptor["url"])?)?;
    let size = num(&descriptor["size"])?;
    let raw = num(&descriptor["raw"])?;
    ensure!(raw <= 512 << 20 && size <= 512 << 20, "pack asset exceeds 512 MiB");
    ensure!(fs::metadata(&path)?.len() == size as u64, "pack asset size mismatch");
    let bytes = fs::read(path)?;
    ensure!(bytes.len() == size, "pack asset size changed");
    let digest = asset_digest(&bytes);
    let content = match descriptor.get("encoding") {
        None => unpack(&bytes, raw)?,
        Some(encoding) if encoding == "raw" && size == raw => bytes,
        _ => anyhow::bail!("unsupported pack encoding or inconsistent raw size"),
    };
    Ok((content, digest))
}

pub fn expand_initial(dir: &Path, output: &Path) -> Result<()> {
    use std::io::Write;
    let manifest: Value = serde_json::from_slice(&fs::read(dir.join("pack.json"))?)?;
    ensure!(manifest["version"] == 1, "unsupported pack version");
    let (data, _) = read_asset(dir, &manifest["initial"])?;
    File::create_new(output)?.write_all(&data)?;
    Ok(())
}

/// Materialize the same guest-visible bytes as a normal first read of the shared cache.
pub fn prepare_shared_cache(dir: &Path, output: &Path) -> Result<Value> {
    use std::io::Write;
    let mut pack = Pack::open(dir)?;
    let dyld_cache = pack.device.dyld_cache();
    let Some(entry) = pack.entries.get(dyld_cache) else { return Ok(Value::Null); };
    let shard_index = entry.value[6].as_array().and_then(|extent| extent.first())
        .and_then(|index| index.as_u64());
    let bytes = pack.file(dyld_cache)?;
    File::create_new(output)?.write_all(&bytes)?;
    let mut result = serde_json::json!({
        "asset": {"size": bytes.len(), "raw": bytes.len(), "encoding": "raw", "sha256": asset_digest(&bytes)}
    });
    if let Some(shard_index) = shard_index {
        let manifest: Value = serde_json::from_slice(&fs::read(dir.join("pack.json"))?)?;
        let (index, _) = read_asset(dir, &manifest["index"])?;
        let index: Value = serde_json::from_slice(&index)?;
        let references = array(&index["trees"])?.iter().filter(|tree| tree["packed"] == true)
            .filter_map(|tree| tree["entries"].as_array()).flatten()
            .filter(|entry| entry[6][0].as_u64() == Some(shard_index)).count();
        if references == 1 {
            let url = string(&pack.shards[usize::try_from(shard_index)?]["url"])?;
            asset(dir, url)?;
            result["unusedShard"] = url.into();
        }
    }
    Ok(result)
}
#[derive(Clone)]
struct Entry {
    owner: [u32; 2],
    inode: u64,
    value: Value,
    packed: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Device {
    IPhone4_1,
    IPhone3_1,
    IPhone3_2,
    IPhone3_3,
    IPod4_1,
    IPhone5_1,
    IPhone5_2,
    IPod5_1,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModemNode { Ice3, Phoenix, Mdm9615Uart }
impl Device {
    pub const ALL: [Self; 8] = [
        Self::IPhone5_1, Self::IPhone5_2, Self::IPhone4_1, Self::IPhone3_1, Self::IPhone3_2, Self::IPhone3_3,
        Self::IPod5_1, Self::IPod4_1,
    ];
    pub const fn product_type(self) -> &'static str {
        match self {
            Self::IPhone4_1 => "iPhone4,1",
            Self::IPhone3_1 => "iPhone3,1",
            Self::IPhone3_2 => "iPhone3,2",
            Self::IPhone3_3 => "iPhone3,3",
            Self::IPod4_1 => "iPod4,1",
            Self::IPhone5_1 => "iPhone5,1",
            Self::IPhone5_2 => "iPhone5,2",
            Self::IPod5_1 => "iPod5,1",
        }
    }
    /// Host-side name for menus and status text; unique for every model.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::IPhone4_1 => "iPhone 4s",
            Self::IPhone3_1 => "iPhone 4 (GSM)",
            Self::IPhone3_2 => "iPhone 4 (GSM, Rev A)",
            Self::IPhone3_3 => "iPhone 4 (CDMA)",
            Self::IPod4_1 => "iPod touch 4",
            Self::IPhone5_1 => "iPhone 5 (GSM)",
            Self::IPhone5_2 => "iPhone 5 (Global)",
            Self::IPod5_1 => "iPod touch 5",
        }
    }
    pub const fn short_name(self) -> &'static str {
        match self {
            Self::IPhone5_1 | Self::IPhone5_2 | Self::IPhone4_1 | Self::IPhone3_1 | Self::IPhone3_2 | Self::IPhone3_3 => "iPhone",
            Self::IPod4_1 | Self::IPod5_1 => "iPod touch",
        }
    }
    pub const fn hostname(self) -> &'static str {
        match self {
            Self::IPhone5_1 | Self::IPhone5_2 | Self::IPhone4_1 | Self::IPhone3_1 | Self::IPhone3_2 | Self::IPhone3_3 => "iPhone",
            Self::IPod4_1 | Self::IPod5_1 => "iPod",
        }
    }
    pub const fn board(self, dev: bool) -> &'static str {
        match (self, dev) {
            (Self::IPhone4_1, false) => "N94AP",
            (Self::IPhone4_1, true) => "N94DEV",
            (Self::IPhone3_1, false) => "N90AP",
            (Self::IPhone3_1, true) => "N90DEV",
            (Self::IPhone3_2, false) => "N90bAP",
            (Self::IPhone3_2, true) => "N90bDEV",
            (Self::IPhone3_3, false) => "N92AP",
            (Self::IPhone3_3, true) => "N92DEV",
            (Self::IPod4_1, false) => "N81AP",
            (Self::IPod4_1, true) => "N81DEV",
            (Self::IPhone5_1, false) => "N41AP",
            (Self::IPhone5_1, true) => "N41DEV",
            (Self::IPhone5_2, false) => "N42AP",
            (Self::IPhone5_2, true) => "N42DEV",
            (Self::IPod5_1, false) => "N78AP",
            (Self::IPod5_1, true) => "N78DEV",
        }
    }
    pub const fn has_baseband(self) -> bool { !matches!(self, Self::IPod4_1 | Self::IPod5_1) }
    /// Apple A6 (S5L8950X): the armv7s models.
    pub const fn is_armv7s(self) -> bool { matches!(self, Self::IPhone5_1 | Self::IPhone5_2) }
    /// The shared cache this model's dyld maps.
    pub const fn dyld_cache(self) -> &'static str {
        if self.is_armv7s() { "/System/Library/Caches/com.apple.dyld/dyld_shared_cache_armv7s" }
        else { "/System/Library/Caches/com.apple.dyld/dyld_shared_cache_armv7" }
    }
    /// Instruction definitions under the bundled `resources` directory.
    pub fn instruction_set(self, resources: &Path) -> PathBuf {
        if self.is_armv7s() { resources.join("armv7s") } else { resources.to_owned() }
    }
    /// Qualcomm MDM9615 ("Mav5") over HSIC USB.
    pub const fn is_mdm9615_baseband(self) -> bool { matches!(self, Self::IPhone5_1 | Self::IPhone5_2) }
    pub const fn is_ice3_baseband(self) -> bool { matches!(self, Self::IPhone3_1 | Self::IPhone3_2) }
    pub const fn is_phoenix_baseband(self) -> bool { matches!(self, Self::IPhone3_3) }
    /// Whether the iOS 5 adapter answers CoreTelephony calls itself: only on an
    /// iPhone 4s running without its USB modem (`usb_modem`). An iPhone 4 always
    /// asks the real CommCenter. With its modem on the answers come from the
    /// modem, and with it off there is no carrier or firmware version to report.
    pub const fn telephony_stubs(self, usb_modem: bool) -> bool {
        matches!(self, Self::IPhone4_1) && !usb_modem
    }
    /// iOS 5.0 on an iPhone 4 or iPod touch 4 must not start with the installer's `SetupDone`.
    /// SpringBoard (9A334, 0xcf120) runs Setup when that key is unset or the device is
    /// not activated, and asks again once Setup has launched before it removes the
    /// Apple logo window. A new volume is not activated yet at the first question and
    /// is at the second, so with the key set the logo stays on top for good. Setup
    /// writes the key itself when the user finishes it.
    pub fn boots_into_setup(self, build: &str) -> bool {
        build == "9A334"
            && (self.is_ice3_baseband() || self.is_phoenix_baseband() || matches!(self, Self::IPod4_1))
    }
    /// Which virtual modem owns a guest device node. `None` for every path
    /// while the baseband switch is off, so a disabled modem has no nodes.
    pub fn modem_node(self, path: &str, enabled: bool) -> Option<ModemNode> {
        if !enabled { return None; }
        if self.is_ice3_baseband() && crate::modem_ice3::is_ice3_device_path(path) { return Some(ModemNode::Ice3); }
        if self.is_phoenix_baseband() && crate::modem_phoenix::is_phoenix_device_path(path) { return Some(ModemNode::Phoenix); }
        if self.is_mdm9615_baseband() && path == crate::modem_uart::PATH { return Some(ModemNode::Mdm9615Uart); }
        None
    }
    pub fn from_arg(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "iphone4,1" | "iphone4s" | "n94" | "n94ap" | "4s" => Some(Self::IPhone4_1),
            "iphone3,1" | "iphone4" | "n90" | "n90ap" => Some(Self::IPhone3_1),
            "iphone3,2" | "n90b" | "n90bap" => Some(Self::IPhone3_2),
            "iphone3,3" | "n92" | "n92ap" => Some(Self::IPhone3_3),
            "ipod4,1" | "ipod4" | "ipodtouch4" | "n81" | "n81ap" => Some(Self::IPod4_1),
            "iphone5,1" | "iphone5" | "n41" | "n41ap" => Some(Self::IPhone5_1),
            "iphone5,2" | "n42" | "n42ap" => Some(Self::IPhone5_2),
            "ipod5,1" | "ipod5" | "ipodtouch5" | "n78" | "n78ap" => Some(Self::IPod5_1),
            _ => None,
        }
    }
}

// The guest helpers call straight into the firmware's shared cache, so each
// device and build carries a copy bound against that firmware's cache.
fn input_forwarder(device: Device, build: &str) -> Result<&'static [u8]> {
    match (device, build) {
        (Device::IPhone4_1, "10A403") => Ok(include_bytes!("../resources/10A403/inputd.macho")),
        (Device::IPhone4_1, "10B329") => Ok(include_bytes!("../resources/10B329/inputd.macho")),
        (Device::IPhone4_1, "9B206") => Ok(include_bytes!("../resources/9B206/inputd.macho")),
        (Device::IPhone4_1, "9A334") => Ok(include_bytes!("../resources/inputd.macho")),
        (Device::IPod5_1, "10B329") => Ok(include_bytes!("../resources/iPod5,1/10B329/inputd.macho")),
        (Device::IPod5_1, "10A406") => Ok(include_bytes!("../resources/iPod5,1/10A406/inputd.macho")),
        (Device::IPod4_1, "10B329") => Ok(include_bytes!("../resources/iPod4,1/10B329/inputd.macho")),
        (Device::IPhone3_1, "10B329") => Ok(include_bytes!("../resources/iPhone3,1/10B329/inputd.macho")),
        (Device::IPhone3_2, "10B329") => Ok(include_bytes!("../resources/iPhone3,2/10B329/inputd.macho")),
        (Device::IPhone3_3, "10B329") => Ok(include_bytes!("../resources/iPhone3,3/10B329/inputd.macho")),
        (Device::IPhone3_1, "10A403") => Ok(include_bytes!("../resources/iPhone3,1/10A403/inputd.macho")),
        (Device::IPhone3_1, "9B206") => Ok(include_bytes!("../resources/iPhone3,1/9B206/inputd.macho")),
        (Device::IPhone3_1, "9A334") => Ok(include_bytes!("../resources/iPhone3,1/9A334/inputd.macho")),
        (Device::IPhone3_2, "10A403") => Ok(include_bytes!("../resources/iPhone3,2/10A403/inputd.macho")),
        (Device::IPhone3_3, "10A403") => Ok(include_bytes!("../resources/iPhone3,3/10A403/inputd.macho")),
        (Device::IPhone3_3, "9B206") => Ok(include_bytes!("../resources/iPhone3,3/9B206/inputd.macho")),
        (Device::IPhone3_3, "9A334") => Ok(include_bytes!("../resources/iPhone3,3/9A334/inputd.macho")),
        (Device::IPod4_1, "10A403") => Ok(include_bytes!("../resources/iPod4,1/10A403/inputd.macho")),
        (Device::IPod4_1, "9B206") => Ok(include_bytes!("../resources/iPod4,1/9B206/inputd.macho")),
        (Device::IPod4_1, "9A334") => Ok(include_bytes!("../resources/iPod4,1/9A334/inputd.macho")),
        (Device::IPod4_1, "8L1") => Ok(include_bytes!("../resources/iPod4,1/8L1/inputd.macho")),
        (Device::IPod4_1, "8B118") => Ok(include_bytes!("../resources/iPod4,1/8B118/inputd.macho")),
        (Device::IPhone5_1, "10A405") => Ok(include_bytes!("../resources/iPhone5,1/10A405/inputd.macho")),
        (Device::IPhone5_1, "10B329") => Ok(include_bytes!("../resources/iPhone5,1/10B329/inputd.macho")),
        (Device::IPhone5_2, "10A405") => Ok(include_bytes!("../resources/iPhone5,2/10A405/inputd.macho")),
        (Device::IPhone5_2, "10B329") => Ok(include_bytes!("../resources/iPhone5,2/10B329/inputd.macho")),
        _ => bail!("missing input forwarder for {} {build}", device.product_type()),
    }
}

fn network_helper(device: Device, build: &str) -> Result<&'static [u8]> {
    match (device, build) {
        (Device::IPhone4_1, "10A403") => Ok(include_bytes!("../resources/10A403/netconfig.macho")),
        (Device::IPhone4_1, "10B329") => Ok(include_bytes!("../resources/10B329/netconfig.macho")),
        (Device::IPhone4_1, "9B206") => Ok(include_bytes!("../resources/9B206/netconfig.macho")),
        (Device::IPhone4_1, "9A334") => Ok(include_bytes!("../resources/netconfig.macho")),
        (Device::IPod5_1, "10B329") => Ok(include_bytes!("../resources/iPod5,1/10B329/netconfig.macho")),
        (Device::IPod5_1, "10A406") => Ok(include_bytes!("../resources/iPod5,1/10A406/netconfig.macho")),
        (Device::IPod4_1, "10B329") => Ok(include_bytes!("../resources/iPod4,1/10B329/netconfig.macho")),
        (Device::IPhone3_1, "10B329") => Ok(include_bytes!("../resources/iPhone3,1/10B329/netconfig.macho")),
        (Device::IPhone3_2, "10B329") => Ok(include_bytes!("../resources/iPhone3,2/10B329/netconfig.macho")),
        (Device::IPhone3_3, "10B329") => Ok(include_bytes!("../resources/iPhone3,3/10B329/netconfig.macho")),
        (Device::IPhone3_1, "10A403") => Ok(include_bytes!("../resources/iPhone3,1/10A403/netconfig.macho")),
        (Device::IPhone3_1, "9B206") => Ok(include_bytes!("../resources/iPhone3,1/9B206/netconfig.macho")),
        (Device::IPhone3_1, "9A334") => Ok(include_bytes!("../resources/iPhone3,1/9A334/netconfig.macho")),
        (Device::IPhone3_2, "10A403") => Ok(include_bytes!("../resources/iPhone3,2/10A403/netconfig.macho")),
        (Device::IPhone3_3, "10A403") => Ok(include_bytes!("../resources/iPhone3,3/10A403/netconfig.macho")),
        (Device::IPhone3_3, "9B206") => Ok(include_bytes!("../resources/iPhone3,3/9B206/netconfig.macho")),
        (Device::IPhone3_3, "9A334") => Ok(include_bytes!("../resources/iPhone3,3/9A334/netconfig.macho")),
        (Device::IPod4_1, "10A403") => Ok(include_bytes!("../resources/iPod4,1/10A403/netconfig.macho")),
        (Device::IPod4_1, "9B206") => Ok(include_bytes!("../resources/iPod4,1/9B206/netconfig.macho")),
        (Device::IPod4_1, "9A334") => Ok(include_bytes!("../resources/iPod4,1/9A334/netconfig.macho")),
        (Device::IPod4_1, "8L1") => Ok(include_bytes!("../resources/iPod4,1/8L1/netconfig.macho")),
        (Device::IPod4_1, "8B118") => Ok(include_bytes!("../resources/iPod4,1/8B118/netconfig.macho")),
        (Device::IPhone5_1, "10A405") => Ok(include_bytes!("../resources/iPhone5,1/10A405/netconfig.macho")),
        (Device::IPhone5_1, "10B329") => Ok(include_bytes!("../resources/iPhone5,1/10B329/netconfig.macho")),
        (Device::IPhone5_2, "10A405") => Ok(include_bytes!("../resources/iPhone5,2/10A405/netconfig.macho")),
        (Device::IPhone5_2, "10B329") => Ok(include_bytes!("../resources/iPhone5,2/10B329/netconfig.macho")),
        _ => bail!("missing network helper for {} {build}", device.product_type()),
    }
}

/// Relocate the IPv4 address, subnet mask, router, and router-signature strings
/// inside a prebuilt `netconfig.macho` into the unused zero padding at the end
/// of its `__TEXT` segment so `SCDynamicStore`, `SCPreferences`, and iOS
/// Settings reflect custom per-environment IPv4 / Gateway settings on all
/// supported firmwares without modifying the bundled static binary.
pub(crate) fn patch_network_helper(
    raw: &[u8],
    ip: [u8; 4],
    mask: [u8; 4],
    router: [u8; 4],
) -> Result<Vec<u8>> {
    use crate::wifi_config::{DEFAULT_GATEWAY, DEFAULT_IPV4, DEFAULT_ROUTER_MAC, DEFAULT_SUBNET_MASK};
    if ip == DEFAULT_IPV4 && mask == DEFAULT_SUBNET_MASK && router == DEFAULT_GATEWAY {
        return Ok(raw.to_vec());
    }
    let mut out = raw.to_vec();
    ensure!(out.len() >= 0x1000, "network helper truncated");
    let ncmds = u32::from_le_bytes(out[16..20].try_into()?) as usize;
    let mut off = 28usize;
    let mut text_vm = 0u32;
    let mut text_vmsize = 0usize;
    let mut sec_size = 0usize;
    let mut sec_off = 0usize;
    for _ in 0..ncmds {
        ensure!(off + 8 <= out.len(), "network helper load command truncated");
        let cmd = u32::from_le_bytes(out[off..off + 4].try_into()?);
        let cmdsize = u32::from_le_bytes(out[off + 4..off + 8].try_into()?) as usize;
        if cmd == 1 && off + 56 <= out.len() {
            let name = &out[off + 8..off + 24];
            if name.starts_with(b"__TEXT\0") {
                text_vm = u32::from_le_bytes(out[off + 24..off + 28].try_into()?);
                text_vmsize = u32::from_le_bytes(out[off + 28..off + 32].try_into()?) as usize;
                let nsects = u32::from_le_bytes(out[off + 48..off + 52].try_into()?) as usize;
                if nsects >= 1 && off + 56 + 44 <= out.len() {
                    sec_size = u32::from_le_bytes(out[off + 56 + 36..off + 56 + 40].try_into()?) as usize;
                    sec_off = u32::from_le_bytes(out[off + 56 + 40..off + 56 + 44].try_into()?) as usize;
                }
                break;
            }
        }
        off += cmdsize;
    }
    ensure!(
        text_vm != 0 && sec_off >= 0x1000 && sec_off + sec_size <= text_vmsize && text_vmsize <= out.len(),
        "network helper __TEXT layout unrecognized"
    );
    let mut cursor = (sec_off + sec_size).next_multiple_of(4);
    let ip_str = format!("{}.{}.{}.{}\0", ip[0], ip[1], ip[2], ip[3]);
    let mask_str = format!("{}.{}.{}.{}\0", mask[0], mask[1], mask[2], mask[3]);
    let router_str = format!("{}.{}.{}.{}\0", router[0], router[1], router[2], router[3]);
    let sig_str = format!(
        "IPv4.Router={}.{}.{}.{};IPv4.RouterHardwareAddress={DEFAULT_ROUTER_MAC}\0",
        router[0], router[1], router[2], router[3]
    );
    let replacements: &[(&[u8], &[u8])] = &[
        (b"10.0.2.15\0", ip_str.as_bytes()),
        (b"10.0.2.2\0", router_str.as_bytes()),
        (b"255.255.255.0\0", mask_str.as_bytes()),
        (
            b"IPv4.Router=10.0.2.2;IPv4.RouterHardwareAddress=02:00:00:00:02:02\0",
            sig_str.as_bytes(),
        ),
    ];
    for &(needle, replacement) in replacements {
        let Some(rel) = raw[sec_off..sec_off + sec_size]
            .windows(needle.len())
            .position(|w| w == needle)
        else {
            bail!("network helper missing literal {:?}", String::from_utf8_lossy(needle));
        };
        let old_va = text_vm + (sec_off + rel) as u32;
        let new_off = cursor;
        let new_end = new_off + replacement.len();
        ensure!(new_end <= text_vmsize, "network helper __TEXT tail out of space");
        out[new_off..new_end].copy_from_slice(replacement);
        cursor = new_end.next_multiple_of(4);
        let new_va = text_vm + new_off as u32;
        let old_bytes = old_va.to_le_bytes();
        let new_bytes = new_va.to_le_bytes();
        let mut patched = 0usize;
        for pos in (sec_off..sec_off + sec_size).step_by(4) {
            if pos + 4 <= sec_off + sec_size && out[pos..pos + 4] == old_bytes {
                out[pos..pos + 4].copy_from_slice(&new_bytes);
                patched += 1;
            }
        }
        ensure!(patched > 0, "network helper missing literal pool pointer for {old_va:#x}");
    }
    Ok(out)
}

#[cfg(test)]
mod helper_tests {
    use super::*;

    #[test]
    fn every_device_has_a_distinct_display_name() {
        let names: std::collections::HashSet<_> = Device::ALL.iter().map(|device| device.display_name()).collect();
        assert_eq!(names.len(), Device::ALL.len());
    }

    #[test]
    fn only_an_iphone_4s_without_its_modem_uses_the_telephony_stubs() {
        for device in Device::ALL {
            assert_eq!(device.telephony_stubs(false), device == Device::IPhone4_1, "{device:?}");
            assert!(!device.telephony_stubs(true), "{device:?} with a USB modem");
        }
    }

    #[test]
    fn ios_5_0_on_iphone_4_and_ipod_4_drops_the_preset_setup_state() {
        for device in Device::ALL {
            for build in ["8B118", "9A334", "9B206", "10A403", "10A405", "10A406", "10B329"] {
                let needs_setup = matches!(
                    device,
                    Device::IPhone3_1 | Device::IPhone3_2 | Device::IPhone3_3 | Device::IPod4_1
                );
                assert_eq!(device.boots_into_setup(build), needs_setup && build == "9A334", "{device:?} {build}");
            }
        }
    }

    #[test]
    fn a_disabled_modem_has_no_device_nodes() {
        let paths = [crate::modem_ice3::MUX_PATH, crate::modem_ice3::GPS_PATH, "/dev/dlci.spi-baseband.reg",
            "/dev/mux.log", "/dev/uart.umts", "/dev/uart.debug", "/dev/bbcdc.eureka.0", crate::modem_uart::PATH];
        for device in Device::ALL {
            for path in paths {
                assert_eq!(device.modem_node(path, false), None, "{device:?} {path}");
            }
            // Exhaustive on purpose: a new model has to state its modem here.
            let expected = match device {
                Device::IPhone3_1 | Device::IPhone3_2 => Some(ModemNode::Ice3),
                Device::IPhone3_3 => Some(ModemNode::Phoenix),
                Device::IPhone4_1 | Device::IPod4_1 | Device::IPhone5_1 | Device::IPhone5_2 | Device::IPod5_1 => None,
            };
            assert_eq!(device.modem_node(crate::modem_ice3::MUX_PATH, true), expected, "{device:?}");
            let uart = matches!(device, Device::IPhone5_1 | Device::IPhone5_2).then_some(ModemNode::Mdm9615Uart);
            assert_eq!(device.modem_node(crate::modem_uart::PATH, true), uart, "{device:?}");
        }
    }

    // IPConfiguration publishes the router identity once the gateway answers
    // ARP. CaptiveNetworkSupport only ranks an interface as a candidate
    // network when its service carries this signature.
    const ROUTER_SIGNATURE: &[u8] =
        b"IPv4.Router=10.0.2.2;IPv4.RouterHardwareAddress=02:00:00:00:02:02";

    // Every firmware the simulator boots, as product type and build.
    const SUPPORTED: [(&str, &[&str]); 8] = [
        ("iPhone5,1", &["10A405", "10B329"]),
        ("iPhone5,2", &["10A405", "10B329"]),
        ("iPhone4,1", &["9A334", "9B206", "10A403", "10B329"]),
        ("iPhone3,1", &["9A334", "9B206", "10A403", "10B329"]),
        ("iPhone3,2", &["10A403", "10B329"]),
        ("iPhone3,3", &["9A334", "9B206", "10A403", "10B329"]),
        ("iPod5,1", &["10A406", "10B329"]),
        ("iPod4,1", &["8B118", "8L1", "9A334", "9B206", "10A403", "10B329"]),
    ];

    #[test]
    fn every_network_helper_names_the_router_of_the_virtual_interface() -> Result<()> {
        let occurrences = |bytes: &[u8]| {
            bytes
                .windows(ROUTER_SIGNATURE.len())
                .filter(|window| *window == ROUTER_SIGNATURE)
                .count()
        };
        for (product, builds) in SUPPORTED {
            let device = Device::from_arg(product).context("known product type")?;
            for build in builds {
                let helper = network_helper(device, build)?;
                assert_eq!(
                    occurrences(helper),
                    1,
                    "one router signature in the {product} {build} network helper"
                );
                assert!(!input_forwarder(device, build)?.is_empty());
            }
        }
        // Each firmware has its own shared cache, so a helper bound for one
        // device cannot be reused for another at the same build.
        for build in ["9A334", "9B206", "10A403", "10B329"] {
            assert_ne!(
                network_helper(Device::IPhone4_1, build)?,
                network_helper(Device::IPod4_1, build)?,
                "helpers differ between devices on {build}"
            );
        }
        assert!(network_helper(Device::IPhone4_1, "8B118").is_err());
        assert!(input_forwarder(Device::IPhone4_1, "8L1").is_err());
        assert!(network_helper(Device::IPod4_1, "8B117").is_err());
        Ok(())
    }

    #[test]
    fn network_helper_patching_relocates_custom_ipv4_and_gateway_across_all_firmwares() -> Result<()> {
        for (product, builds) in SUPPORTED {
            let device = Device::from_arg(product).context("known product type")?;
            for build in builds {
                let raw = network_helper(device, build)?;
                // Default config returns byte-identical binary.
                assert_eq!(
                    patch_network_helper(raw, [10, 0, 2, 15], [255, 255, 255, 0], [10, 0, 2, 2])?,
                    raw
                );
                // Longest 15-char IPv4 and router strings relocate cleanly on every build.
                let patched = patch_network_helper(
                    raw,
                    [192, 168, 123, 234],
                    [255, 255, 255, 0],
                    [192, 168, 123, 254],
                )?;
                assert_eq!(patched.len(), raw.len(), "{product} {build}");
                assert!(patched.windows(b"192.168.123.234\0".len()).any(|w| w == b"192.168.123.234\0"));
                assert!(patched.windows(b"192.168.123.254\0".len()).any(|w| w == b"192.168.123.254\0"));
                let sig = b"IPv4.Router=192.168.123.254;IPv4.RouterHardwareAddress=02:00:00:00:02:02\0";
                assert!(patched.windows(sig.len()).any(|w| w == sig));
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Pack {
    pub(crate) clock: Rc<crate::clock::GuestClock>,
    next_inode: Rc<std::cell::Cell<u64>>,
    data_mounted: Rc<std::cell::Cell<bool>>,
    data_nodes: Rc<RefCell<Vec<std::rc::Weak<RefCell<Vnode>>>>>,
    pub n94_snapshot: bool,
    pub device: Device,
    pub build: &'static str,
    pub tree: Rc<crate::iokit::DeviceTree>,
    overlay: Rc<RefCell<HashMap<String, Option<Node>>>>,
    dir: PathBuf,
    firmware_image: Option<Rc<RefCell<File>>>,
    prepared_cache: Option<Value>,
    initial: Arc<[u8]>,
    entries: Arc<HashMap<String, Entry>>,
    dir_children: Rc<RefCell<Option<HashMap<String, Vec<String>>>>>,
    shards: Arc<[Value]>,
    block: usize,
    files: Rc<RefCell<HashMap<String, Arc<[u8]>>>>,
}
// Guest files a data volume may keep. They never become host paths, and a
// saved or injected volume cannot override system paths or hardware identity.
pub(crate) fn persistent(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/private/var/") else {
        return false;
    };
    !rest.is_empty()
        && !rest.ends_with('/')
        && rest.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && ![
            "/private/var/run",
            "/private/var/tmp",
            "/private/var/lib/dpkg",
            "/private/var/lib/cydia",
            "/private/var/lib/apt",
            "/private/var/cache/apt",
            "/private/var/log/apt",
            "/private/var/root/Media/Cydia",
        ]
        .iter()
        .any(|base| {
            path == *base || path.strip_prefix(base).is_some_and(|tail| tail.starts_with('/'))
        })
}
fn ensure_new_data_path(path: &str) -> Result<()> {
    ensure!(persistent(path), "injected guest path {path} is outside the persistent data volume");
    Ok(())
}
/// Guest directory an exported activation record bundle is relative to.
/// A bundle that already spells out "private/var/…" lands at the volume
/// root, while a "Lockdown" folder, an "activation_records" folder or a
/// single "activation_record.plist" needs the guest path that precedes it.
pub fn activation_prefix(root: &Path) -> Result<&'static str> {
    const LOCKDOWN: &str = "/private/var/root/Library/Lockdown";
    const RECORDS: &str = "/private/var/root/Library/Lockdown/activation_records";
    if root.join("activation_records").is_dir() {
        return Ok(LOCKDOWN);
    }
    // Flat export bundle: the record file sits beside identity.json at the
    // root instead of under activation_records/; treat the root as the
    // Lockdown directory and let the copy lay out the guest tree.
    if root.is_dir() && root.join("activation_record.plist").is_file() {
        return Ok(LOCKDOWN);
    }
    match root.file_name().and_then(|name| name.to_str()) {
        Some("activation_records") => Ok(RECORDS),
        Some("activation_record.plist") if root.is_file() => Ok(RECORDS),
        Some(_) if root.is_dir() => Ok(""),
        _ => bail!("choose a Lockdown folder, an activation_records folder or an activation_record.plist"),
    }
}
/// How the guest's factory hardware identity is populated into `IODeviceTree`.
#[derive(Clone, Copy)]
pub enum IdentitySource<'a> {
    /// Built-in static placeholders (`SIMN94000001` / `SIMN81000001`).
    Default,
    /// Real donor device JSON exported from physical hardware.
    DonorFile(&'a Path),
    /// Per-device synthetic random identity bound to Virtual Hactivation mode.
    Virtual(&'a crate::donor::VirtualIdentity),
}

impl Pack {
    pub(crate) fn ios_major(&self) -> u8 {
        match self.build {
            "10A403" | "10A405" | "10A406" | "10B329" => 6,
            "9A334" | "9B206" => 5,
            "8L1" | "8B118" => 4,
            _ => 5,
        }
    }
    pub(crate) fn ios6(&self) -> bool { self.ios_major() == 6 }
    pub(crate) fn ios4(&self) -> bool { self.ios_major() == 4 }
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with_image(dir, None)
    }
    pub fn open_with_image(dir: &Path, image: Option<File>) -> Result<Self> {
        Self::open_with_identity(dir, image, std::env::var_os("ALUMINA_DEVICE_IDENTITY").as_deref().map(Path::new))
    }
    /// `identity` replaces the `ALUMINA_DEVICE_IDENTITY` bundle the plain
    /// opener reads; the macOS interface passes the choice made in its panel.
    pub fn open_with_identity(dir: &Path, image: Option<File>, identity: Option<&Path>) -> Result<Self> {
        let source = match identity {
            Some(path) => IdentitySource::DonorFile(path),
            None => IdentitySource::Default,
        };
        Self::open_with_identity_source(dir, image, source)
    }
    pub fn open_with_identity_source(dir: &Path, image: Option<File>, identity: IdentitySource<'_>) -> Result<Self> {
        let manifest: Value = serde_json::from_slice(&fs::read(dir.join("pack.json"))?)?;
        ensure!(manifest["version"] == 1, "unsupported pack version");
        let (index_bytes, index_hash) = read_asset(dir, &manifest["index"])?;
        let index: Value = serde_json::from_slice(&index_bytes)?;
        let (initial, initial_hash) = read_asset(dir, &manifest["initial"])?;
        let initial_digest = if manifest["initial"]["encoding"] == "raw" {
            "b283c094f08aa0d894ce9a3dacfb9665427173d6ee33500ba2879123d72ba2c8"
        } else {
            "7f3ea15ce60e6d0e4155fc1bbabb97a4dc2943923935069740a227aeb7c5acd7"
        };
        let installed_firmware = image.is_some()
            && index_hash == "bbf7c80301c5bbf52dd636f442e1c64149d9d2b0a2e875daf5e7cc3fbaf88116"
            && initial_hash == "45449825245513ecaa1614b3e42f0e2bdd273b215c783b391d1a0999edd2ee89";

        let ios6_build = match (index_hash.as_str(), initial_hash.as_str()) {
            ("b78ced35da6b6c1b8c22214fc8e7bbb2cfd359b073aa7a41fc3020ac9e0c11f6",
             "74cff934cb57add33e726635af3aa6bc249b2f1334487e6156d264d35f6d8835") if image.is_some() => Some("10A403"),
            ("cdb51203096b1c422cc7b309e0f33d2b04027be2c52b970babef0f5e725f9bde",
             "aef2f3f1aa8f8392bb2943034f6099c56d14295984cf9f8c70c699c32ce298eb") if image.is_some() => Some("10B329"),
            _ => None,
        };
        let ipod4_build = match (index_hash.as_str(), initial_hash.as_str()) {
            ("96df53984cf715b036f5a2faaf31a6f237e29832f69fdc0a942d31b66b5b874a",
             "7047d3a33f2ab7fa5bde5bbf7b827822452b0ec0c055255c55847acfa3648f4d") if image.is_some() => Some("10B329"),
            ("b02db4a9e6b4aa3f6b58eac9d6a1bc0e305a18a8a6d1b6c5b50a4d842d373930",
             "f9f8338998bd3c46913fdb723a80ea9290ce67a90e37230b6ce9aaae1bbbc121") if image.is_some() => Some("10A403"),
            ("e1dea543e576702e174036b895af3d77ac1754c824ff353e03af9e0e36ae3f19",
             "51aa79d277a610d3de4772f932c4b7ba055f62c3e28b1c1acd3e287c4091ec28") if image.is_some() => Some("9B206"),
            ("2f1ae31a2c5110804cccb41faf4cbb4952a153f9fd9255e70fb8eb3f83f4e801",
             "abcaf219927dec017e1f88cf4ad425c0fdd32379353b3f6b38a2f6d1953ae6b1") if image.is_some() => Some("9A334"),
            ("8311a1c0e48e6248cf7ab7d03e09ecc5e8cc9ea7dcf2c45c0a594877093bad73",
             "7c611f13b2ef6fc5ff93358f73c380b6cf3d9de23516b122e547da8646a8c335") if image.is_some() => Some("8L1"),
            ("5620bf3668e0f56771381302f007be60186bc8761645f257247dcc6ce6a4fdd7",
             "b672758c967bee8428382a23cfd203f0dffc6c1248d252ea2c67963632cb6411") if image.is_some() => Some("8B118"),
            _ => None,
        };
        let installed_511 = image.is_some() && index_hash == "b03ad6ab42efd6e02530504ff3241d60b34ebbb4842f07b466123f9daa3471ac";
        let trial_511 = (installed_511 || image.is_none() && index_hash == "3d9a25fe6027e433475c96c24104ce1d4e421b90ab60c45e5d45125e173e2a87")
            && initial_hash == "14cb7f9fdbe894caa02b3e57b226e94aea0c8d3bf364ba2b897debb2d3e96dfb";
        let generated_device = manifest
            .get("device")
            .and_then(|v| v.as_str())
            .and_then(Device::from_arg);
        let generated_build: Option<&'static str> = manifest
            .get("build")
            .and_then(|v| v.as_str())
            .and_then(|b| match b {
                "8B118" => Some("8B118"),
                "8L1" => Some("8L1"),
                "9A334" => Some("9A334"),
                "9B206" => Some("9B206"),
                "10A403" => Some("10A403"),
                "10A405" => Some("10A405"),
                "10A406" => Some("10A406"),
                "10B329" => Some("10B329"),
                _ => None,
            });
        let runtime_pack = image.is_some() && generated_device.is_some() && generated_build.is_some();
        ensure!(
            image.is_none() || runtime_pack || installed_firmware || trial_511 || ios6_build.is_some() || ipod4_build.is_some(),
            "firmware layout checksum mismatch"
        );
        let device = generated_device.unwrap_or(if ipod4_build.is_some() { Device::IPod4_1 } else { Device::IPhone4_1 });
        let build = generated_build.or(ipod4_build).or(ios6_build).unwrap_or(if trial_511 { "9B206" } else { "9A334" });
        let is_ios6 = matches!(build, "10A403" | "10A405" | "10A406" | "10B329");
        let is_ios5 = matches!(build, "9A334" | "9B206");
        let n94_snapshot = runtime_pack || ipod4_build.is_some() || ios6_build.is_some() || trial_511 || installed_firmware || index_hash
            == "547900152a0cf53189c3dbf179b8253924b52b275c7df81b3bc40654b6349f10"
            && initial_hash == initial_digest;
        let mut device_tree = crate::iokit::DeviceTree::default();
        let mut entries = HashMap::<String, Entry>::new();
        // Half-open root-index ranges from this build's original HFS catalog.
        // Each record contains start/end (u32) and effective UID/GID (u16).
        let dynamic_owners = fs::read(dir.join("owners.bin")).ok();
        let owners: &[u8] = match dynamic_owners.as_deref() {
            Some(bytes) => bytes,
            None => match (device, build) {
                (Device::IPhone4_1, "10A403") => include_bytes!("../resources/10A403/owners.bin"),
                (Device::IPhone4_1, "10B329") => include_bytes!("../resources/10B329/owners.bin"),
                (Device::IPod4_1, "10A403") => include_bytes!("../resources/iPod4,1/10A403/owners.bin"),
                (Device::IPod4_1, "10B329") => include_bytes!("../resources/iPod4,1/10B329/owners.bin"),
                (Device::IPod4_1, "9B206") => include_bytes!("../resources/iPod4,1/9B206/owners.bin"),
                (Device::IPod4_1, "9A334") => include_bytes!("../resources/iPod4,1/9A334/owners.bin"),
                (Device::IPod4_1, "8L1") => include_bytes!("../resources/iPod4,1/8L1/owners.bin"),
                (Device::IPod4_1, "8B118") => include_bytes!("../resources/iPod4,1/8B118/owners.bin"),
                _ => &[],
            },
        };
        let mut ranges = owners.chunks_exact(12).peekable();
        let mut next_inode = 3u64;
        for tree in array(&index["trees"])? {
            if tree["file"] == true {
                if tree["name"] == "devtree" && tree["packed"] != true {
                    let entry = &tree["entries"][0];
                    let off = num(&entry[5])?;
                    let len = num(&entry[4])?;
                    device_tree = crate::iokit::DeviceTree::parse(
                        initial
                            .get(off..off.checked_add(len).context("tree length overflow")?)
                            .context("missing device tree")?,
                    )?;
                    if n94_snapshot { device_tree.populate_device_identity(device); }
                    if n94_snapshot {
                        match identity {
                            IdentitySource::Default => {}
                            IdentitySource::DonorFile(path) => {
                                let identity: Value = serde_json::from_slice(&fs::read(path)?)
                                    .with_context(|| format!("read device identity {}", path.display()))?;
                                device_tree.apply_identity(&identity)
                                    .with_context(|| format!("apply device identity {}", path.display()))?;
                            }
                            IdentitySource::Virtual(virtual_id) => {
                                device_tree.apply_virtual_identity(virtual_id)
                                    .context("apply synthetic virtual identity")?;
                            }
                        }
                    }
                    if n94_snapshot { device_tree.populate_n94_display(); }
                }
                continue;
            }
            let name = string(&tree["name"])?;
            let mount = array(&manifest["trees"])?
                .iter()
                .find(|t| t["name"] == name)
                .and_then(|t| t["mount"].as_str())
                .unwrap_or("");
            if !mount.is_empty() {
                let prefix = format!("{mount}/");
                entries.retain(|k, _| {
                    !k.starts_with(&prefix)
                        || mount == "/System/Library/LaunchDaemons"
                            && ((is_ios6 && matches!(k.rsplit('/').next(), Some("com.apple.accountsd.plist" | "com.apple.xpcd.plist" | "com.apple.CommCenterMobileHelper.plist" | "com.apple.CommCenterLite.plist" | "com.apple.backupd.plist" | "com.apple.fseventsd.plist" | "com.apple.networkd_privileged.plist" | "com.apple.datamigrator.plist" | "com.apple.distnoted.xpc.daemon.plist" | "com.apple.tccd.plist" | "com.apple.WebBookmarks.webbookmarksd.plist"))) || (cfg!(target_os="macos") && n94_snapshot && matches!(k.rsplit('/').next(), Some(
                                "com.apple.wifid.plist" | "com.apple.mDNSResponder.plist" | "com.apple.SCHelper-embedded.plist"
                                | "com.apple.mDNSResponderHelper.plist" | "com.apple.CommCenterRootHelper.plist"
                                | "com.apple.managedconfiguration.profiled.plist" | "com.apple.voiced.plist" | "com.apple.sandboxd.plist"
                                | "com.apple.locationd.plist" | "com.apple.imagent.plist" | "com.apple.aggregated.plist" | "com.apple.mediaremoted.plist"
                                | "com.apple.apsd.plist" | "com.apple.gamed.plist" | "com.apple.mediastream.mstreamd.plist"
                                | "com.apple.spd.plist" | "com.apple.gmmd.plist" | "com.apple.itdbprep.server.plist"
                                | "com.apple.iapd.plist" | "com.apple.itunesstored.plist" | "com.apple.MobileInternetSharing.plist"
                                | "com.apple.ReportCrash.SimulateCrash.plist"
                            ))) || (n94_snapshot && k.ends_with("/com.apple.mediaserverd.plist")) || (!device.has_baseband() && !is_ios6 && k.ends_with("/com.apple.CommCenterClassic.plist")) || (device.is_ice3_baseband() && k.ends_with("/com.apple.CommCenterClassic.plist")) || (n94_snapshot && device.has_baseband() && crate::modem_usb::enabled() && matches!(k.rsplit('/').next(), Some("com.apple.CommCenterRootHelper.plist" | "com.apple.CommCenterMobileHelper.plist"))) || matches!(
                                k.rsplit('/').next(),
                                Some(
                                    "com.apple.AddressBook.plist"
                                        | "com.apple.calaccessd.plist"
                                        | "com.apple.networkd.plist"
                                        | "com.apple.vsassetd.plist"
                                        | "com.apple.mobile.lockdown.plist"
                                        | "com.apple.mobile.lockbot.plist"
                                        | "com.apple.fairplayd.N94.plist"
                                        | "com.apple.fairplayd.N81.plist"
                                        | "com.apple.fairplayd.N90.plist"
                                        | "com.apple.fairplayd.N90b.plist"
                                        | "com.apple.fairplayd.N92.plist"
                                        | "com.apple.fairplayd.N41.plist"
                                        | "com.apple.fairplayd.N42.plist"
                                        | "com.apple.fairplayd.N78.plist"
                                        | "com.apple.fairplayd.default.plist"
                                        | "com.apple.securityd.plist"
                                        | "com.apple.powerd.plist"
                                        | "com.apple.CommCenter.plist"
                                        | "com.apple.UIKit.pasteboardd.plist"
                                        // iOS 5 Setup.app resolves com.apple.backupd through
                                        // launchd (MobileBackup's MBManagerClient) as soon as it
                                        // leaves the activation-only path; the job is OnDemand with
                                        // RunAtLoad, exactly like MobileInternetSharing above.
                                        | "com.apple.backupd.plist"
                                )
                            ))
                });
            }
            for (row, ent) in array(&tree["entries"])?.iter().enumerate() {
                let k = format!("{mount}{}", string(&ent[0])?);
                if name == "overlay" && device.boots_into_setup(build) && k == PURPLEBUDDY_PREFERENCES { continue; }
                if n94_snapshot
                    && mount == "/System/Library/LaunchDaemons"
                    && k.ends_with("/com.apple.mobile.lockdown.plist")
                    && entries.contains_key(&k)
                {
                    continue;
                }
                let owner = if name == "root" {
                    let row = row as u32;
                    while ranges.peek().is_some_and(|r| row >= u32::from_le_bytes(r[4..8].try_into().unwrap())) { ranges.next(); }
                    ranges.peek().filter(|r| row >= u32::from_le_bytes(r[..4].try_into().unwrap())).map_or([0, 0], |r| {
                        [u16::from_le_bytes([r[8], r[9]]) as u32, u16::from_le_bytes([r[10], r[11]]) as u32]
                    })
                } else {
                    entries.get(&k).map_or([0, 0], |entry| entry.owner)
                };
                entries.insert(
                    k,
                    Entry {
                        owner,
                        inode: next_inode,
                        value: ent.clone(),
                        packed: tree["packed"] == true,
                    },
                );
                next_inode += 1;
            }
        }
        let probe = "/Developer/host/gles2";
        let bytes: &[u8] = include_bytes!("../resources/gles2.macho");
        entries.insert(
            probe.into(),
            Entry {
                owner: [0,0],
                inode: next_inode,
                value: serde_json::json!([probe, "f", 493, 0, bytes.len()]),
                packed: false,
            },
        );
        let mut files = HashMap::from([(probe.into(), Arc::<[u8]>::from(bytes))]);
        #[cfg(target_os = "macos")]
        if n94_snapshot {
            let path = "/Developer/host/inputd";
            let input = input_forwarder(device, build)?;
            next_inode += 1;
            entries.insert(path.into(), Entry { owner: [0,0], inode: next_inode, value: serde_json::json!([path, "f", 0o755, 0, input.len()]), packed: false });
            files.insert(path.into(), Arc::from(input));
        }
        #[cfg(target_os = "macos")]
        if n94_snapshot {
            // profiled watches marker files inside this directory on the data volume.
            if !is_ios6 {
                let profiles = "/private/var/mobile/Library/ConfigurationProfiles";
                entries.entry(profiles.into()).or_insert_with(|| {
                    next_inode += 1;
                    Entry { owner: [0,0], inode: next_inode, value: serde_json::json!([profiles,"d",0o755,0,0]), packed:false }
                });
            }
            let config = patch_network_helper(
                network_helper(device, build)?,
                crate::wireless::ipv4_address(),
                crate::wireless::ipv4_mask(),
                crate::wireless::ipv4_router(),
            )?;
            for (path, mode, data) in [
                ("/Developer/host/netconfig", 0o755, config.as_slice()),
                ("/System/Library/LaunchDaemons/dev.armv7.netconfig.plist", 0o644, include_bytes!("../guest-network/netconfig.plist").as_slice()),
            ] {
                next_inode += 1;
                entries.insert(path.into(), Entry { owner: [0,0], inode: next_inode, value: serde_json::json!([path, "f", mode, 0, data.len()]), packed: false });
                files.insert(path.into(), Arc::from(data));
            }
        }
        #[cfg(target_os = "macos")]
        if n94_snapshot && is_ios5 {
            // Declare the services that these firmware jobs check in at runtime.
            // Availability probes for running-only endpoints stay hidden until check-in.
            let jobs: &[(&str, &[u8])] = if build == "9B206" { &[
                ("/System/Library/LaunchDaemons/com.apple.configd.plist", include_bytes!("../guest-services/9B206/com.apple.configd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.mediaserverd.plist", include_bytes!("../guest-services/9B206/com.apple.mediaserverd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.SpringBoard.plist", include_bytes!("../guest-services/9B206/com.apple.SpringBoard.plist")),
                ("/System/Library/LaunchDaemons/com.apple.wifid.plist", include_bytes!("../guest-services/9B206/com.apple.wifid.plist")),
                ("/System/Library/LaunchDaemons/com.apple.iapd.plist", include_bytes!("../guest-services/9B206/com.apple.iapd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.mediaremoted.plist", include_bytes!("../guest-services/9B206/com.apple.mediaremoted.plist")),
                ("/System/Library/LaunchDaemons/com.apple.itunesstored.plist", include_bytes!("../guest-services/9B206/com.apple.itunesstored.plist")),
            ] } else { &[
                ("/Applications/MobileNotes.app/Info.plist", include_bytes!("../guest-services/MobileNotes-Info.plist")),
                ("/Applications/MobileSMS.app/Info.plist", include_bytes!("../guest-services/MobileSMS-Info.plist")),
                ("/Applications/Music~iphone.app/Info.plist", include_bytes!("../guest-services/Music-Info.plist")),
                ("/Applications/Reminders.app/Info.plist", include_bytes!("../guest-services/Reminders-Info.plist")),
                ("/System/Library/LaunchDaemons/com.apple.syslogd.plist", include_bytes!("../guest-services/com.apple.syslogd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.apsd.plist", include_bytes!("../guest-services/com.apple.apsd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.mediaremoted.plist", include_bytes!("../guest-services/com.apple.mediaremoted.plist")),
                ("/System/Library/LaunchDaemons/com.apple.locationd.plist", include_bytes!("../guest-services/com.apple.locationd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.imagent.plist", include_bytes!("../guest-services/com.apple.imagent.plist")),
                ("/System/Library/LaunchDaemons/com.apple.MobileInternetSharing.plist", include_bytes!("../guest-services/com.apple.MobileInternetSharing.plist")),
                ("/System/Library/LaunchDaemons/com.apple.configd.plist", include_bytes!("../guest-services/com.apple.configd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.mediaserverd.plist", include_bytes!("../guest-services/com.apple.mediaserverd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.SpringBoard.plist", include_bytes!("../guest-services/com.apple.SpringBoard.plist")),
                ("/System/Library/LaunchDaemons/com.apple.wifid.plist", include_bytes!("../guest-services/com.apple.wifid.plist")),
                ("/System/Library/LaunchDaemons/com.apple.iapd.plist", include_bytes!("../guest-services/com.apple.iapd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.itunesstored.plist", include_bytes!("../guest-services/com.apple.itunesstored.plist")),
            ] };
            for &(path, plist) in jobs {
                if let Some(job) = entries.get_mut(path) {
                    job.value[4] = plist.len().into();
                    files.insert(path.into(), Arc::from(plist));
                }
            }
        }
        if is_ios6 {
            // PhotoLibraryServices falls back to this legacy location when the
            // device property is unavailable. Use the matching firmware's table.
            let checkpoint = "/System/Library/CoreServices/Checkpoint.xml";
            let legacy = "/System/Library/Lockdown/Checkpoint.xml";
            if entries.contains_key(checkpoint) && !entries.contains_key(legacy) {
                next_inode += 1;
                entries.insert(legacy.into(), Entry { owner: [0,0], inode: next_inode,
                    value: serde_json::json!([legacy, "l", 0o777, 0, checkpoint]), packed: false });
            }
        }
        if is_ios6 {
            let mut jobs: Vec<(&str, &[u8])> = vec![
                ("/System/Library/LaunchDaemons/com.apple.backboardd.plist", include_bytes!("../guest-services/ios6/com.apple.backboardd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.configd.plist", include_bytes!("../guest-services/ios6/com.apple.configd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.mediaserverd.plist", include_bytes!("../guest-services/ios6/com.apple.mediaserverd.plist")),
                ("/System/Library/LaunchDaemons/com.apple.wifid.plist", include_bytes!("../guest-services/ios6/com.apple.wifid.plist")),
            ];
            if device.has_baseband() {
                // CommCenter's hardware lists differ between these builds.
                let commcenter: &[u8] = match build {
                    "10A403" | "10A405" => include_bytes!("../guest-services/ios6/10A403/com.apple.CommCenter.plist"),
                    "10B329" => include_bytes!("../guest-services/ios6/10B329/com.apple.CommCenter.plist"),
                    _ => unreachable!(),
                };
                jobs.push(("/System/Library/LaunchDaemons/com.apple.CommCenter.plist", commcenter));
            }
            for (path, data) in jobs {
                let job = entries.get_mut(path).with_context(|| format!("missing iOS 6 job {path}"))?;
                job.value[4] = data.len().into();
                files.insert(path.into(), Arc::from(data));
            }
        }
        if n94_snapshot && let Some(job)=entries.get_mut("/System/Library/LaunchDaemons/com.telluride.inputd.plist") {
            let plist=include_bytes!("../input-only.plist");
            job.value[4]=plist.len().into();
            files.insert("/System/Library/LaunchDaemons/com.telluride.inputd.plist".into(),Arc::from(&plist[..]));
        }
        #[cfg(target_os="macos")]
        {
            let path="/private/etc/resolv.conf";
            let custom_dns = crate::wireless::dns_servers();
            let bytes = if !custom_dns.is_empty() {
                custom_dns
                    .into_iter()
                    .map(|ip| format!("nameserver {}.{}.{}.{}\n", ip[0], ip[1], ip[2], ip[3]))
                    .collect::<String>()
            } else {
                let config=std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
                config.lines().filter_map(|l| {let mut w=l.split_whitespace();if w.next()? != "nameserver" {return None;}let ip=w.next()?.parse::<std::net::IpAddr>().ok()?;(!ip.is_loopback()&&!ip.is_unspecified()).then(||format!("nameserver {ip}\n"))}).collect::<String>()
            };
            if !bytes.is_empty(){next_inode+=1;entries.insert(path.into(),Entry{owner:[0,0],inode:next_inode,value:serde_json::json!([path,"f",420,0,bytes.len()]),packed:false});files.insert(path.into(),Arc::from(bytes.into_bytes()));}
        }
        let block = num(&index["block"])?;
        ensure!(block > 0 && block <= 16 << 20, "invalid shard block size");
        let mut pack = Self {
            clock: Default::default(),
            next_inode: Rc::new((next_inode + 1).into()),
            data_mounted: Rc::new(true.into()),
            data_nodes: Default::default(),
            n94_snapshot,
            device,
            build,
            dir: dir.into(),
            firmware_image: image.map(|f| Rc::new(RefCell::new(f))),
            prepared_cache: manifest.get("dyldCache").cloned(),
            overlay: Default::default(),
            initial: initial.into(),
            tree: Rc::new(device_tree),
            entries: Arc::new(entries),
            dir_children: Default::default(),
            shards: array(&index["shards"])?.clone().into(),
            block,
            files: Rc::new(RefCell::new(files)),
        };
        #[cfg(target_os = "macos")]
        if device == Device::IPhone4_1 && crate::modem_usb::enabled() && is_ios6 {
            pack.install_trek(build)?;
        }
        #[cfg(target_os = "macos")]
        if device == Device::IPhone4_1 && crate::modem_usb::enabled() && build == "9B206" && crate::modem_usb::loader_stage_enabled() {
            pack.install_ios5_trek()?;
        }
        #[cfg(target_os = "macos")]
        if device.is_mdm9615_baseband() && crate::modem_usb::enabled() {
            pack.install_mav5(build)?;
        }
        Ok(pack)
    }

    #[cfg(target_os = "macos")]
    fn install_trek(&mut self, build: &str) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        use std::process::Command;

        let source = self.file("/usr/standalone/update/Trek.Release.bbfw")?;
        let expected = match build {
            "10A403" => "8717888294071726838598b5fff64b6478c0c877316f47078c071036e1405374",
            "10B329" => "c9e5f2bd91b9e8563eda2fd861788a1c24a6c41de23328cb52159e83a59504ed",
            _ => anyhow::bail!("unknown Trek build {build}"),
        };
        ensure!(asset_digest(&source) == expected, "Trek archive mismatch for {build}");
        // Restore-time layout for the virtual board, using the release MBNs.
        // Real hardware personalizes these files during restore.
        let scratch = std::env::temp_dir().join(format!("alumina-trek-{:032x}", getrandom::u64().map_err(|e| anyhow!("temporary directory name: {e}"))?));
        fs::DirBuilder::new().mode(0o700).create(&scratch)?;
        let collect = || -> Result<Vec<(&'static str, Vec<u8>)>> {
            const MBNS: [&str; 4] = ["restoredbl.mbn", "dbl.mbn", "osbl.mbn", "amss.mbn"];
            fs::write(scratch.join("release.zip"), &source)?;
            let unpack = Command::new("/usr/bin/unzip").current_dir(&scratch)
                .env_remove("UNZIP").env_remove("UNZIPOPT")
                .args(["-qq", "release.zip"]).args(MBNS).output()?;
            ensure!(unpack.status.success(), "unable to extract installed Trek components");
            fs::write(scratch.join("Options.plist"), [])?;
            let pack = Command::new("/usr/bin/zip").current_dir(&scratch).env_remove("ZIPOPT")
                .args(["-0", "-q", "-X", "Trek-personalized.zip"]).args(MBNS).arg("Options.plist").output()?;
            ensure!(pack.status.success(), "unable to package installed Trek components");
            ["dbl.mbn", "osbl.mbn", "amss.mbn", "Trek-personalized.zip"].into_iter()
                .map(|name| Ok((name, fs::read(scratch.join(name))?))).collect()
        };
        let loose = collect();
        fs::remove_dir_all(&scratch)?;
        let loose = loose?;

        let entries = Arc::make_mut(&mut self.entries);
        let mut add = |path: &str, kind: &str, mode: u32, size: usize| {
            entries.entry(path.to_owned()).or_insert_with(|| {
                let inode = self.next_inode.get();
                self.next_inode.set(inode + 1);
                Entry { owner: [0, 0], inode, value: serde_json::json!([path, kind, mode, 0, size]), packed: false }
            });
        };
        let mut parent = String::from("/usr");
        for component in ["local", "standalone", "firmware", "Baseband", "Trek"] {
            parent.push('/');
            parent.push_str(component);
            add(&parent, "d", 0o755, 0);
        }
        for (name, bytes) in loose {
            let path = format!("{parent}/{name}");
            add(&path, "f", 0o644, bytes.len());
            self.files.borrow_mut().insert(path, bytes.into());
        }
        Ok(())
    }

    /// The iPhone 5 counterpart of `install_trek`: the package RadioBootController
    /// opens (`<firmware path>/Mav5-personalized.zip`) and its loose images.
    #[cfg(target_os = "macos")]
    fn install_mav5(&mut self, build: &str) -> Result<()> {
        let source = self.file(crate::modem_mdm9615::RELEASE_ARCHIVE)?;
        let expected = crate::modem_mdm9615::archive_sha256(build).with_context(|| format!("unknown Mav5 build {build}"))?;
        ensure!(asset_digest(&source) == expected, "Mav5 archive mismatch for {build}");
        let files = personalized_mav5(&source)?;
        let entries = Arc::make_mut(&mut self.entries);
        let mut add = |path: &str, kind: &str, mode: u32, size: usize| {
            entries.entry(path.to_owned()).or_insert_with(|| {
                let inode = self.next_inode.get();
                self.next_inode.set(inode + 1);
                Entry { owner: [0, 0], inode, value: serde_json::json!([path, kind, mode, 0, size]), packed: false }
            });
        };
        let (directory, _) = crate::modem_mdm9615::PERSONALIZED_ARCHIVE.rsplit_once('/').expect("absolute path");
        for (at, _) in directory.match_indices('/').skip(2) {
            add(&directory[..at], "d", 0o755, 0);
        }
        add(directory, "d", 0o755, 0);
        for (path, bytes) in files {
            add(&path, "f", 0o644, bytes.len());
            self.files.borrow_mut().insert(path, bytes.into());
        }
        Ok(())
    }

    /// iOS 5.1.1 ships no baseband package of its own: RadioBootController's
    /// lookup wants /usr/standalone/firmware/Trek-*.zip and the updater opens
    /// it as a ZIP of the same members the iOS 6 package carries (install_trek).
    /// Build that package from the iOS 5.1.1 radio boot image (as osbl.mbn) plus
    /// the iOS 6 release members for the rest, so the user-approved loader
    /// handshake has the shape CommCenter expects. The DBL/AMSS members are not
    /// the 9B206 ones (fidelity gap, recorded in perf-opt/progress.md §30.112);
    /// the virtual baseband never executes them.
    #[cfg(target_os = "macos")]
    fn install_ios5_trek(&mut self) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        use std::process::Command;

        let osbl: Arc<[u8]> = self.file("/usr/standalone/firmware/HighlandPark/N94/gsm/nb/firmware.bin")?;
        let six = self.dir.parent().map(|parent| parent.join("iPhone4,1-10B329")).context("system directory without a sibling")?;
        let source = system_file(&six, "/usr/standalone/update/Trek.Release.bbfw")?;
        ensure!(asset_digest(&source) == "c9e5f2bd91b9e8563eda2fd861788a1c24a6c41de23328cb52159e83a59504ed", "Trek archive mismatch for 10B329");
        let scratch = std::env::temp_dir().join(format!("alumina-trek5-{:032x}", getrandom::u64().map_err(|e| anyhow!("temporary directory name: {e}"))?));
        fs::DirBuilder::new().mode(0o700).create(&scratch)?;
        let collect = || -> Result<Vec<(&'static str, Vec<u8>)>> {
            const MBNS: [&str; 3] = ["restoredbl.mbn", "dbl.mbn", "amss.mbn"];
            fs::write(scratch.join("release.zip"), &source)?;
            let unpack = Command::new("/usr/bin/unzip").current_dir(&scratch)
                .env_remove("UNZIP").env_remove("UNZIPOPT")
                .args(["-qq", "release.zip"]).args(MBNS).output()?;
            ensure!(unpack.status.success(), "unable to extract the iOS 6 Trek components");
            MBNS.into_iter().map(|name| Ok((name, fs::read(scratch.join(name))?))).collect()
        };
        let loose = collect();
        fs::remove_dir_all(&scratch)?;
        let loose = loose?;
        let member = |name: &str| -> Arc<[u8]> { loose.iter().find(|(n, _)| *n == name).map(|(_, b)| Arc::from(&b[..])).expect("extracted Trek member") };
        let restoredbl = member("restoredbl.mbn");
        let dbl = member("dbl.mbn");
        let amss = member("amss.mbn");
        let zip = store_zip(&[("restoredbl.mbn", &restoredbl), ("dbl.mbn", &dbl), ("osbl.mbn", &osbl), ("amss.mbn", &amss), ("Options.plist", &[])]);

        let entries = Arc::make_mut(&mut self.entries);
        let mut add = |path: &str, kind: &str, mode: u32, size: usize| {
            entries.entry(path.to_owned()).or_insert_with(|| {
                let inode = self.next_inode.get();
                self.next_inode.set(inode + 1);
                Entry { owner: [0, 0], inode, value: serde_json::json!([path, kind, mode, 0, size]), packed: false }
            });
        };
        add("/usr/standalone/firmware/Trek-personalized.zip", "f", 0o644, zip.len());
        self.files.borrow_mut().insert("/usr/standalone/firmware/Trek-personalized.zip".into(), zip.into());
        let mut parent = String::from("/usr");
        for component in ["local", "standalone", "firmware", "Baseband", "Trek"] {
            parent.push('/');
            parent.push_str(component);
            add(&parent, "d", 0o755, 0);
        }
        for (name, bytes) in [("dbl.mbn", dbl), ("osbl.mbn", osbl), ("amss.mbn", amss)] {
            let path = format!("{parent}/{name}");
            add(&path, "f", 0o644, bytes.len());
            self.files.borrow_mut().insert(path, bytes);
        }
        Ok(())
    }

    pub fn resolve(&self, path: &str) -> Result<String> {
        ensure!(path.starts_with('/'), "expected absolute guest path");
        let mut parts: VecDeque<String> = path.split('/').map(str::to_owned).collect();
        let mut done = Vec::new();
        let mut links = 0;
        while let Some(p) = parts.pop_front() {
            match p.as_str() {
                "" | "." => continue,
                ".." => {
                    done.pop();
                    continue;
                }
                _ => {}
            }
            done.push(p);
            let k = format!("/{}", done.join("/"));
            if let Some(v) = self.lookup(&k) {
                if v[1] == "l" {
                    links += 1;
                    ensure!(links <= 32, "guest symlink loop");
                    done.pop();
                    let target = string(&v[4])?;
                    if target.starts_with('/') {
                        done.clear()
                    }
                    for v in target.split('/').rev() {
                        parts.push_front(v.to_owned());
                    }
                }
            }
        }
        Ok(format!("/{}", done.join("/")))
    }
    fn lookup(&self, path: &str) -> Option<Value> {
        if let Some(node) = self.overlay.borrow().get(path) {
            return node.as_ref().map(|n| n.borrow().meta.clone());
        }
        self.entries
            .get(path)
            .map(|e| e.value.clone())
            .or_else(|| (path == "/").then(|| serde_json::json!(["/", "d", 493, 0, 0])))
    }
    pub fn stat(&self, path: &str) -> Option<Value> {
        self.lookup(&self.resolve(path).ok()?)
    }
    pub fn leaf(&self, path: &str) -> Result<String, u32> {
        let (dir, leaf) = path.trim_end_matches('/').rsplit_once('/').ok_or(22u32)?;
        if leaf == "." || leaf == ".." || leaf.is_empty() {
            return Err(22);
        }
        let parent = self
            .resolve(if dir.is_empty() { "/" } else { dir })
            .map_err(|_| 40u32)?;
        Ok(format!("{}/{leaf}", parent.trim_end_matches('/')))
    }
    pub fn raw(&self, path: &str) -> Option<Value> {
        self.lookup(path)
    }
    pub fn hard_link(&mut self, old: &str, new: &str) -> Result<(), u32> {
        if old == "/" || new == "/" {
            return Err(1);
        }
        let src = self.leaf(old)?;
        let dst = self.leaf(new)?;
        let meta = self.lookup(&src).ok_or(2u32)?;
        if meta[1] == "d" {
            return Err(1); // EPERM: cannot hard-link a directory
        }
        if self.on_data_volume(&src) != self.on_data_volume(&dst) {
            return Err(18); // EXDEV
        }
        if self.lookup(&dst).is_some() {
            return Err(17); // EEXIST
        }
        let parent = dst.rsplit_once('/').unwrap().0;
        let pstat = self
            .lookup(if parent.is_empty() { "/" } else { parent })
            .ok_or(2u32)?;
        if pstat[1] != "d" {
            return Err(20); // ENOTDIR
        }
        let kind = meta[1].as_str().unwrap_or("f").to_owned();
        let mode = meta[2].as_u64().unwrap_or(0o644) as u32;
        let src_node = self.overlay.borrow().get(&src).and_then(|o| o.clone());
        let fallback_data = if kind != "l"
            && src_node
                .as_ref()
                .is_none_or(|n| n.borrow().bytes.is_none())
        {
            Some(self.file(&src).map_err(|_| 5u32)?.to_vec())
        } else {
            None
        };
        let node = self.create(&dst, &kind, mode)?;
        if let Some(src_node) = src_node {
            let s = src_node.borrow();
            let mut d = node.borrow_mut();
            d.owner = s.owner;
            d.flags = s.flags;
            d.times = s.times;
            d.protection_class = s.protection_class;
            d.xattrs = s.xattrs.clone();
            if kind == "l" {
                d.meta[4] = s.meta[4].clone();
                d.bytes = None;
            } else if let Some(shared) = &s.bytes {
                // Share backing bytes while keeping distinct meta[0] == dst for UserVolume.
                let size = s.meta[4].as_u64().unwrap_or(0);
                d.meta[4] = size.into();
                d.bytes = Some(shared.clone());
            } else if let Some(data) = fallback_data {
                drop(d);
                drop(s);
                self.write_node(&node, 0, &data).map_err(|_| 5u32)?;
            }
        } else if kind == "l" {
            let mut d = node.borrow_mut();
            d.meta[4] = meta[4].clone();
            d.bytes = None;
        } else if let Some(data) = fallback_data {
            self.write_node(&node, 0, &data).map_err(|_| 5u32)?;
        }
        Ok(())
    }
    pub fn rename(&self, old: &str, new: &str) -> Result<(), u32> {
        if old == "/" || new == "/" {
            return Err(16);
        }
        let src = self.leaf(old)?;
        let dst = self.leaf(new)?;
        let meta = self.lookup(&src).ok_or(2u32)?;
        if self.data_mounted.get() && (src == "/private/var" || dst == "/private/var") { return Err(16); }
        if self.on_data_volume(&src) != self.on_data_volume(&dst) { return Err(18); }
        if src == dst {
            return Ok(());
        }
        let parent = dst.rsplit_once('/').unwrap().0;
        let stat = self
            .lookup(if parent.is_empty() { "/" } else { parent })
            .ok_or(2u32)?;
        if stat[1] != "d" {
            return Err(20);
        }
        let from_dir = meta[1] == "d";
        let prefix = format!("{src}/");
        if from_dir && dst.starts_with(&prefix) {
            return Err(22);
        }
        if let Some(v) = self.lookup(&dst) {
            if from_dir && v[1] != "d" {
                return Err(20);
            }
            if !from_dir && v[1] == "d" {
                return Err(21);
            }
            if from_dir && !self.list(&dst).is_empty() {
                return Err(66);
            }
        }
        let mut paths = std::collections::BTreeSet::from([src.clone()]);
        if from_dir {
            let table = self.overlay.borrow();
            paths.extend(
                self.entries
                    .keys()
                    .chain(table.keys())
                    .filter(|k| k.starts_with(&prefix))
                    .cloned(),
            );
        }
        let mut moves = Vec::new();
        for path in paths {
            if let Some(n) = self.node_at(path.clone()) {
                moves.push((format!("{dst}{}", &path[src.len()..]), path, n));
            }
        }
        self.note_parent_write(&src);
        self.note_parent_write(&dst);
        let mut table = self.overlay.borrow_mut();
        for (new, old, n) in moves {
            if old == src {n.borrow_mut().changes[5] += 1;}
            table.insert(old, None);
            n.borrow_mut().meta[0] = new.clone().into();
            if let Some(Some(old)) = table.insert(new, Some(n)) { let mut old = old.borrow_mut(); old.linked = false; old.changes[0] += 1; }
        }
        Ok(())
    }
    pub fn file_id(&self, key: &str) -> Option<u64> {
        if let Some(entry) = self.overlay.borrow().get(key) {
            return entry.as_ref().map(|node| node.borrow().inode);
        }
        if key == "/" { return Some(2); }
        self.entries.get(key).map(|entry| entry.inode)
    }
    pub fn node(&self, path: &str) -> Option<Node> {
        self.node_at(self.resolve(path).ok()?)
    }
    pub(crate) fn node_at(&self, key: String) -> Option<Node> {
        let mut table = self.overlay.borrow_mut();
        if let Some(n) = table.get(&key) {
            return n.clone();
        }
        let mut meta = if key == "/" {
            serde_json::json!(["/", "d", 493, 0, 0])
        } else {
            self.entries.get(&key)?.value.clone()
        };
        meta[0] = key.clone().into();
        let inode = if key == "/" { 2 } else { self.entries.get(&key)?.inode };
        let data = self.on_data_volume(&key);
        let node = Rc::new(RefCell::new(Vnode {
            inode, changes: [0; 7], linked: true,
            mount: data.then(|| self.data_mounted.clone()),
            xattrs: Default::default(),
            meta,
            original: Some(key.clone()),
            bytes: None,
            flags: 0,
            locks: vec![],
            record_locks: vec![],
            protection_class: 4,
            owner: self.entries.get(&key).map_or([0, 0], |entry| entry.owner),
            times: None,
        }));
        if data { self.data_nodes.borrow_mut().push(Rc::downgrade(&node)); }
        table.insert(key, Some(node.clone()));
        Some(node)
    }
    fn timestamp(&self) -> u64 {
        let elapsed = self.clock.calendar().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        u64::from(elapsed.as_secs() as u32) | (u64::from(elapsed.subsec_nanos()) << 32)
    }
    pub fn create(&self, path: &str, kind: &str, mode: u32) -> Result<Node, u32> {
        let key = if kind == "l" { self.leaf(path)? } else { self.resolve(path).map_err(|_| 40u32)? };
        if self.lookup(&key).is_some() {
            return Err(17);
        }
        let parent = key.rsplit_once('/').unwrap().0;
        let parent = if parent.is_empty() { "/" } else { parent };
        let stat = self.lookup(parent).ok_or(2u32)?;
        if stat[1] != "d" {
            return Err(20);
        }
        let inode = self.next_inode.get();
        self.next_inode.set(inode.checked_add(1).ok_or(28u32)?);
        let data = self.on_data_volume(&key);
        let node = Rc::new(RefCell::new(Vnode {
            inode, changes: [0; 7], linked: true,
            mount: data.then(|| self.data_mounted.clone()),
            xattrs: Default::default(),
            meta: serde_json::json!([key, kind, mode, 0, 0]),
            original: None,
            bytes: Some(Default::default()),
            flags: 0,
            locks: vec![],
            record_locks: vec![],
            protection_class: 4,
            owner: [0,0],
            times: Some([self.timestamp(); 4]),
        }));
        if data { self.data_nodes.borrow_mut().push(Rc::downgrade(&node)); }
        self.note_parent_write(&key);
        self.overlay.borrow_mut().insert(key, Some(node.clone()));
        Ok(node)
    }
    fn note_parent_write(&self, path: &str) {
        let parent = path.rsplit_once('/').map_or("/", |(parent, _)| if parent.is_empty() {"/"} else {parent});
        if let Some(node) = self.node(parent) {
            let mut dir = node.borrow_mut();
            dir.changes[1] += 1;
            dir.mark_modified(self.timestamp());
        }
    }
    pub fn unlink(&self, path: &str, dir: bool) -> Result<(), u32> {
        if path.trim_end_matches('/').is_empty() {
            return Err(16);
        }
        if !dir && path.ends_with('/') {
            let resolved = self.resolve(path).map_err(|_| 40u32)?;
            let stat = self.lookup(&resolved).ok_or(2u32)?;
            return Err(if stat[1] == "d" { 1 } else { 20 });
        }
        let key = self.leaf(path)?;
        if key == "/" || self.data_mounted.get() && key == "/private/var" {
            return Err(16);
        }
        let stat = self.lookup(&key).ok_or(2u32)?;
        if dir && stat[1] != "d" {
            return Err(20);
        }
        if !dir && stat[1] == "d" {
            return Err(1);
        }
        if dir && !self.list(&key).is_empty() {
            return Err(66);
        }
        self.note_parent_write(&key);
        if let Some(Some(node)) = self.overlay.borrow_mut().insert(key, None) {let mut n = node.borrow_mut(); n.linked = false; n.changes[0] += 1;}
        Ok(())
    }
    pub fn on_data_volume(&self, path: &str) -> bool {
        self.data_mounted.get() && (path == "/private/var" || path.starts_with("/private/var/"))
    }
    /// Seed guest files from a host directory, for example a donor's activation
    /// record bundle. A host path "private/var/x" lands at "/private/var/x";
    /// nothing outside the data volume is accepted, so a bundle can neither
    /// replace system files nor change hardware identity. Files and permission
    /// bits come from the host; anything the guest already has is kept.
    pub fn inject_files(&mut self, root: &Path) -> Result<()> {
        self.inject_files_at(root, "")
    }
    /// Place a bundle under a guest directory instead of the volume root.
    /// `activation_prefix` names that directory for an exported record bundle.
    pub fn inject_files_at(&mut self, root: &Path, guest: &str) -> Result<()> {
        fn walk(pack: &mut Pack, root: &Path, guest: &str) -> Result<()> {
            let mut entries = fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let name = entry.file_name();
                let name = name.to_str().context("injected file name is not UTF-8")?;
                if name == ".DS_Store" || name.starts_with("._") {
                    continue;
                }
                ensure!(
                    !name.is_empty() && name != "." && name != ".." && !name.contains('/'),
                    "invalid injected file name {name:?}"
                );
                let path = format!("{guest}/{name}");
                let meta = entry.metadata()?;
                let mode = meta.permissions().mode() & 0o777;
                let existing = pack.stat(&path).is_some();
                if meta.is_dir() {
                    if !existing {
                        ensure_new_data_path(&path)?;
                        pack.create(&path, "d", mode).map_err(|e| anyhow!("create {path}: errno {e}"))?;
                    }
                    walk(pack, &entry.path(), &path)?;
                } else if meta.is_file() {
                    if existing {
                        continue;
                    }
                    ensure_new_data_path(&path)?;
                    let node = pack.create(&path, "f", mode).map_err(|e| anyhow!("create {path}: errno {e}"))?;
                    pack.write_node(&node, 0, &fs::read(entry.path())?)?;
                } else {
                    bail!("injected path {} is not a regular file or directory", entry.path().display());
                }
            }
            Ok(())
        }
        if root.is_file() {
            let name = root.file_name().and_then(|name| name.to_str()).context("injected file name is not UTF-8")?;
            let path = format!("{guest}/{name}");
            ensure_new_data_path(&path)?;
            if self.stat(&path).is_none() {
                // A record exported on its own has no bundle folders around it.
                let mut directory = String::new();
                for component in guest.split('/').filter(|part| !part.is_empty()) {
                    directory.push('/');
                    directory.push_str(component);
                    if self.stat(&directory).is_none() {
                        self.create(&directory, "d", 0o755).map_err(|e| anyhow!("create {directory}: errno {e}"))?;
                    }
                }
                let mode = root.metadata()?.permissions().mode() & 0o777;
                let node = self.create(&path, "f", mode).map_err(|e| anyhow!("create {path}: errno {e}"))?;
                self.write_node(&node, 0, &fs::read(root)?)?;
            }
            return Ok(());
        }
        walk(self, root, guest)
    }
    /// Ensure a directory path and all its ancestors exist in the in-memory overlay.
    pub fn ensure_dev_dir(&mut self, guest: &str, mode: u32) -> Result<()> {
        self.ensure_dev_dir_owned(guest, mode, [0, 0])
    }
    pub fn ensure_dev_dir_owned(&mut self, guest: &str, mode: u32, owner: [u32; 2]) -> Result<()> {
        let mut cur = String::new();
        for part in guest.split('/').filter(|p| !p.is_empty()) {
            cur.push('/');
            cur.push_str(part);
            if self.stat(&cur).is_none() {
                let node = self
                    .create(&cur, "d", mode)
                    .map_err(|e| anyhow!("create dir {cur}: errno {e}"))?;
                node.borrow_mut().owner = owner;
            }
        }
        Ok(())
    }
    /// Inject or replace a regular file in the in-memory overlay (never touches `system.raw`).
    pub fn inject_dev_file(&mut self, guest: &str, bytes: &[u8], mode: u32) -> Result<()> {
        self.inject_dev_file_owned(guest, bytes, mode, [0, 0])
    }
    pub fn inject_dev_file_owned(
        &mut self,
        guest: &str,
        bytes: &[u8],
        mode: u32,
        owner: [u32; 2],
    ) -> Result<()> {
        if let Some((parent, _)) = guest.rsplit_once('/')
            && !parent.is_empty()
        {
            self.ensure_dev_dir_owned(parent, 0o755, owner)?;
        }
        if let Ok(key) = self.leaf(guest)
            && self.lookup(&key).is_some()
        {
            let _ = self.unlink(&key, false);
        }
        let node = self
            .create(guest, "f", mode)
            .map_err(|e| anyhow!("create file {guest}: errno {e}"))?;
        node.borrow_mut().owner = owner;
        self.write_node(&node, 0, bytes)?;
        Ok(())
    }
    /// Inject or replace a symlink in the in-memory overlay.
    pub fn inject_dev_symlink(&mut self, guest: &str, target: &str) -> Result<()> {
        self.inject_dev_symlink_owned(guest, target, [0, 0])
    }
    pub fn inject_dev_symlink_owned(
        &mut self,
        guest: &str,
        target: &str,
        owner: [u32; 2],
    ) -> Result<()> {
        if let Some((parent, _)) = guest.rsplit_once('/')
            && !parent.is_empty()
        {
            self.ensure_dev_dir_owned(parent, 0o755, owner)?;
        }
        if let Ok(key) = self.leaf(guest)
            && self.lookup(&key).is_some()
        {
            let _ = self.unlink(&key, false);
        }
        let node = self
            .create(guest, "l", 0o777)
            .map_err(|e| anyhow!("create symlink {guest}: errno {e}"))?;
        {
            let mut n = node.borrow_mut();
            n.meta[4] = target.into();
            n.owner = owner;
        }
        Ok(())
    }
    /// Recursively remove a directory or file tree from the overlay.
    pub fn remove_tree(&mut self, guest: &str) {
        let Ok(key) = self.resolve(guest) else { return; };
        let Some(meta) = self.lookup(&key) else { return; };
        if meta[1] == "d" {
            for (name, _) in self.list(&key) {
                self.remove_tree(&format!("{key}/{name}"));
            }
            let _ = self.unlink(&key, true);
        } else {
            let _ = self.unlink(&key, false);
        }
    }
    pub fn unmount(&self, path: &str, uid: u32, flags: u32, busy_cwd: bool) -> Result<(), u32> {
        if path.is_empty() { return Err(2); }
        let key = self.resolve(path).map_err(|_| 62u32)?;
        self.lookup(&key).ok_or(2u32)?;
        if key != "/" && !(key == "/private/var" && self.data_mounted.get()) { return Err(22); }
        if uid != 0 { return Err(1); }
        if key == "/" { return Err(16); }
        let mut table = self.overlay.borrow_mut();
        if flags & 0x80000 == 0 {
            let busy = self.data_nodes.borrow().iter().filter_map(std::rc::Weak::upgrade).any(|node| {
                let vnode = node.borrow();
                let path = vnode.meta[0].as_str().unwrap_or("");
                let linked = table.get(path).and_then(Option::as_ref).is_some_and(|n| Rc::ptr_eq(n, &node));
                Rc::strong_count(&node) > 1 + usize::from(linked)
            });
            if busy || busy_cwd { return Err(16); }
        }
        // Whiteouts hide immutable image entries. The covered directory remains
        // visible on the root volume and can acquire new children independently.
        table.retain(|k, _| !self.on_data_volume(k));
        for k in self.entries.keys().filter(|k| k.starts_with("/private/var/")) {
            table.insert(k.clone(), None);
        }
        self.data_mounted.set(false);
        self.data_nodes.borrow_mut().clear();
        drop(table);
        if self.lookup(&key).is_none() { self.create(&key, "d", 0o755)?; }
        Ok(())
    }
    pub fn volume_counts(&self, data: bool) -> (u32, u32) {
        let table = self.overlay.borrow();
        let paths: std::collections::BTreeSet<_> =
            self.entries.keys().chain(table.keys()).collect();
        let mut files = 0;
        let mut dirs = 0;
        for p in paths {
            if self.on_data_volume(p) == data
                && let Some(v) = self.lookup(p)
            {
                if v[1] == "d" {
                    dirs += 1;
                } else {
                    files += 1;
                }
            }
        }
        (files, dirs)
    }
    pub fn list(&self, dir: &str) -> Vec<(String, Value)> {
        let norm = dir.trim_end_matches('/');
        let norm_dir = if norm.is_empty() { "/" } else { norm };
        let prefix = if norm_dir == "/" { "/".to_owned() } else { format!("{norm_dir}/") };
        let mut index_slot = self.dir_children.borrow_mut();
        let index = index_slot.get_or_insert_with(|| {
            let mut map: HashMap<String, Vec<String>> = HashMap::new();
            for key in self.entries.keys() {
                if key == "/" {
                    continue;
                }
                let trimmed = key.trim_end_matches('/');
                if let Some(slash) = trimmed.rfind('/') {
                    let parent = if slash == 0 { "/" } else { &trimmed[..slash] };
                    map.entry(parent.to_owned()).or_default().push(key.clone());
                }
            }
            map
        });
        let table = self.overlay.borrow();
        let mut keys = std::collections::BTreeSet::<String>::new();
        if let Some(children) = index.get(norm_dir) {
            for k in children {
                keys.insert(k.clone());
            }
        }
        for k in table.keys() {
            if k.strip_prefix(&prefix)
                .is_some_and(|tail| !tail.is_empty() && !tail.contains('/'))
            {
                keys.insert(k.clone());
            }
        }
        drop(table);
        drop(index_slot);
        keys.into_iter()
            .filter_map(|k| {
                let name = k[prefix.len()..].to_owned();
                self.lookup(&k).map(|v| (name, v))
            })
            .collect()
    }
    // File descriptors and MAP_SHARED views reference the same vnode, including
    // after rename or unlink. Page padding is visible only to memory mappings.
    pub(crate) fn file_backing(&mut self, node: &Node) -> Result<crate::shared::Backing> {
        let mut n = node.borrow_mut();
        if let Some(backing) = &n.bytes {return Ok(backing.clone());}
        let source = self.original(n.original.clone().context("missing file contents")?)?;
        let mut bytes = source.to_vec();
        bytes.resize(bytes.len().next_multiple_of(4096), 0);
        let backing = crate::shared::SharedBytes::new(bytes);
        n.bytes = Some(backing.clone());
        Ok(backing)
    }
    pub fn read_node(&mut self, node: &Node, pos: usize, len: usize) -> Result<Vec<u8>> {
        let n = node.borrow();
        let size = num(&n.meta[4])?;
        let range = pos.min(size)..pos.saturating_add(len).min(size);
        if let Some(b) = &n.bytes {return Ok(b.borrow()[range].to_vec());}
        Ok(self.original(n.original.clone().context("missing file contents")?)?[range].to_vec())
    }
    pub(crate) fn truncate_node(&mut self, node: &Node, size: usize) -> Result<()> {
        ensure!(size <= 512 << 20, "file too large");
        if size == 0 {
            let mut n = node.borrow_mut();
            if n.meta[4].as_u64() != Some(0) {n.changes[1] += 1; n.mark_modified(self.timestamp());}
            n.bytes.get_or_insert_with(Default::default).borrow_mut().clear();
            n.meta[4] = 0.into();
            return Ok(());
        }
        let backing = self.file_backing(node)?;
        let mut bytes = backing.borrow_mut();
        let mut n = node.borrow_mut();
        let old = num(&n.meta[4])?;
        if old != size {n.changes[1] += 1; n.mark_modified(self.timestamp());}
        if old < size {n.changes[2] += 1;}
        let valid = old.min(size);
        bytes.resize(size.next_multiple_of(4096), 0);
        bytes[valid..].fill(0);
        n.meta[4] = size.into();
        Ok(())
    }
    /// Rewrites RadioBootController::Path=<value> in the data volume's
    /// /var/wireless/Library/Preferences/csidata (experiment hook).
    pub fn seed_csidata_path(&mut self, value: &str) -> Result<()> {
        const PATH: &str = "/private/var/wireless/Library/Preferences/csidata";
        let key = "RadioBootController::Path=";
        let Some(node) = self.node(PATH) else { anyhow::bail!("csidata not present in this volume") };
        let size = num(&node.borrow().meta[4])?;
        let bytes = self.read_node(&node, 0, size)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let mut out = String::with_capacity(text.len() + value.len());
        let mut hits = 0usize;
        for line in text.split_inclusive('\n') {
            if let Some(_rest) = line.strip_prefix(key) {
                out.push_str(key);
                out.push_str(value.trim());
                out.push('\n');
                hits += 1;
            } else {
                out.push_str(line);
            }
        }
        ensure!(hits == 1, "csidata has {hits} RadioBootController::Path lines");
        self.write_node(&node, 0, out.as_bytes())?;
        eprintln!("csidata-path seeded {value:?} ({size} -> {} bytes)", out.len());
        Ok(())
    }

    /// Places a guest file ahead of any packed entry; the firmware installer
    /// and tests use it for members the loader handshake reads back.
    pub(crate) fn seed_file(&mut self, path: &str, bytes: std::sync::Arc<[u8]>) {
        self.files.borrow_mut().insert(path.to_owned(), bytes);
    }
    pub fn write_node(&mut self, node: &Node, pos: usize, data: &[u8]) -> Result<()> {
        if data.is_empty() {return Ok(());}
        let end = pos.checked_add(data.len()).context("file position overflow")?;
        if end > num(&node.borrow().meta[4])? {self.truncate_node(node, end)?;}
        self.file_backing(node)?.borrow_mut()[pos..end].copy_from_slice(data);
        let mut n = node.borrow_mut();
        n.changes[1] += 1;
        n.mark_modified(self.timestamp());
        Ok(())
    }
    pub fn file(&mut self, path: &str) -> Result<Arc<[u8]>> {
        let k = self.resolve(path)?;
        let existing = self.overlay.borrow().get(&k).cloned();
        if let Some(v) = existing {
            let n = v.as_ref().context("guest file removed")?.borrow();
            if let Some(b) = &n.bytes {
                ensure!(n.meta[1] == "f", "not a file");
                return Ok(Arc::from(&b.borrow()[..num(&n.meta[4])?]));
            }
            if let Some(original) = &n.original {
                return self.original(original.clone());
            }
        }
        self.original(k)
    }
    fn original(&mut self, k: String) -> Result<Arc<[u8]>> {
        if let Some(b) = self.files.borrow().get(&k) {
            return Ok(b.clone());
        }
        let e = self
            .entries
            .get(&k)
            .with_context(|| format!("guest file missing: {k}"))?;
        let v = &e.value;
        ensure!(v[1] == "f", "not a guest file: {k}");
        let size = num(&v[4])?;
        ensure!(size <= 512 << 20, "guest file too large");
        if k == self.device.dyld_cache() && let Some(desc) = &self.prepared_cache {
            ensure!(desc["encoding"] == "raw" && num(&desc["raw"])? == size, "invalid prepared dyld cache");
            let (data, hash) = read_asset(&self.dir, desc)?;
            ensure!(desc["sha256"] == hash, "prepared dyld cache checksum mismatch");
            let bytes: Arc<[u8]> = data.into();
            self.files.borrow_mut().insert(k, bytes.clone());
            return Ok(bytes);
        }
        let mut out = vec![0; size];
        if e.packed {
            if let Some(ext) = v[6].as_array() {
                ensure!(ext.len() == 2, "invalid shard extent");
                let shard = self.shards.get(num(&ext[0])?).context("invalid shard")?;
                let offset = num(&ext[1])?;
                if shard["encoding"] == "raw" {
                    let image = self.firmware_image.as_ref().context("installed IPSW data missing")?;
                    let mut f = image.borrow_mut();
                    f.seek(SeekFrom::Start(offset as u64))?;
                    f.read_exact(&mut out)?;
                    let bytes: Arc<[u8]> = out.into();
                    self.files.borrow_mut().insert(k, bytes.clone());
                    return Ok(bytes);
                }
                let mut f = File::open(asset(&self.dir, string(&shard["url"])?)?)?;
                let blocks = array(&shard["blocks"])?;
                let mut dst = 0;
                while dst < size {
                    let pos = offset.checked_add(dst).context("extent overflow")?;
                    let index = pos / self.block;
                    let lo = num(blocks.get(index).context("shard block missing")?)?;
                    let hi = num(blocks.get(index + 1).context("shard end missing")?)?;
                    ensure!(lo < hi && hi - lo <= 2 * self.block, "bad compressed block");
                    let mut bytes = vec![0; hi - lo];
                    f.seek(SeekFrom::Start(lo as u64))?;
                    f.read_exact(&mut bytes)?;
                    let mut raw = Vec::new();
                    brotli::Decompressor::new(&*bytes, 16384)
                        .take((self.block + 1) as u64)
                        .read_to_end(&mut raw)?;
                    ensure!(raw.len() <= self.block, "oversized block");
                    let available = raw.get(pos % self.block..).context("short shard block")?;
                    let n = (size - dst).min(available.len());
                    ensure!(n > 0, "empty shard block");
                    out[dst..dst + n].copy_from_slice(&available[..n]);
                    dst += n;
                }
            }
            for range in array(&v[5])? {
                let dst = num(&range[0])?
                    .checked_mul(4096)
                    .context("invalid page offset")?;
                let n = num(&range[1])?
                    .checked_mul(4096)
                    .context("invalid extent")?
                    .min(size.checked_sub(dst).context("invalid warm page")?);
                let off = num(&range[2])?;
                out[dst..dst + n].copy_from_slice(
                    self.initial
                        .get(off..off.checked_add(n).context("warm extent overflow")?)
                        .context("short warm extent")?,
                );
            }
        } else {
            let off = num(&v[5])?;
            out.copy_from_slice(
                self.initial
                    .get(
                        off..off
                            .checked_add(size)
                            .ok_or_else(|| anyhow!("file size overflow"))?,
                    )
                    .context("short initial asset")?,
            )
        }
        let bytes: Arc<[u8]> = out.into();
        self.files.borrow_mut().insert(k, bytes.clone());
        Ok(bytes)
    }
}

pub fn file_times(meta: &Value) -> [u64; 4] {
    let ms = meta[3].as_i64().unwrap_or(0);
    let time = (ms.div_euclid(1000) as u32 as u64) | ((ms.rem_euclid(1000) as u64 * 1_000_000) << 32);
    [time; 4]
}

pub type Node = Rc<RefCell<Vnode>>;
impl Vnode {
    fn mark_modified(&mut self, now: u64) {
        let times = self.times.get_or_insert_with(|| file_times(&self.meta));
        times[1] = now;
        times[2] = now;
        self.meta[3] = (i64::from(now as i32) * 1000 + (now >> 32) as i64 / 1_000_000).into();
    }
    pub fn is_data(&self) -> bool { self.mount.is_some() }
    pub fn revoked(&self) -> bool { self.mount.as_ref().is_some_and(|m| !m.get()) }
}
pub struct Vnode {
    pub inode: u64,
    pub changes: [u64; 7],
    pub linked: bool,
    mount: Option<Rc<std::cell::Cell<bool>>>,
    pub xattrs: std::collections::BTreeMap<String, Vec<u8>>,
    pub meta: Value,
    original: Option<String>,
    bytes: Option<crate::shared::Backing>,
    pub flags: u32,
    pub times: Option<[u64; 4]>,
    pub protection_class: u32,
    pub owner: [u32;2],
    pub record_locks: Vec<crate::record_locks::RecordLock>,
    pub locks: Vec<std::rc::Weak<crate::files::OpenFile>>,
}

#[cfg(test)]
mod inject_tests {
    use super::*;

    #[test]
    fn exported_lockdown_folder_and_single_record_land_in_the_guest_lockdown_directory() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("n94-inject-lockdown-{}", std::process::id()));
        let result = (|| -> Result<()> {
            let lockdown = dir.join("export/Lockdown");
            fs::create_dir_all(lockdown.join("activation_records"))?;
            let record = lockdown.join("activation_records/activation_record.plist");
            fs::write(&record, b"bplist00record")?;
            fs::write(dir.join(".DS_Store"), b"finder")?;
            fs::write(lockdown.join("activation_records/._activation_record.plist"), b"appledouble")?;
            assert_eq!(activation_prefix(&lockdown)?, "/private/var/root/Library/Lockdown");
            assert_eq!(activation_prefix(&record)?, "/private/var/root/Library/Lockdown/activation_records");
            assert_eq!(activation_prefix(&dir)?, "");
            assert!(activation_prefix(&dir.join("missing")).is_err());
            assert!(activation_prefix(&lockdown.join("activation_records/notes.txt")).is_err());
            let mut pack = Pack::empty();
            pack.inject_files_at(&record, activation_prefix(&record)?)?;
            assert_eq!(&*pack.file("/private/var/root/Library/Lockdown/activation_records/activation_record.plist")?, b"bplist00record");
            pack.inject_files_at(&lockdown, activation_prefix(&lockdown)?)?;
            assert_eq!(&*pack.file("/private/var/root/Library/Lockdown/activation_records/activation_record.plist")?, b"bplist00record");
            assert!(pack.stat("/private/var/root/Library/Lockdown/activation_records/._activation_record.plist").is_none());
            assert!(pack.stat("/private/var/root/Library").unwrap()[1] == "d");
            let mut root_bundle = Pack::empty();
            for path in ["/private", "/private/var", "/private/var/root", "/private/var/root/Library"] {
                root_bundle.create(path, "d", 0o755).map_err(|e| anyhow!("mkdir {path}: errno {e}"))?;
            }
            let full = dir.join("full");
            fs::create_dir_all(full.join("private/var/root/Library/Lockdown/activation_records"))?;
            fs::write(full.join(".DS_Store"), b"finder")?;
            fs::write(full.join("private/var/root/Library/Lockdown/activation_records/activation_record.plist"), b"bplist00record")?;
            root_bundle.inject_files_at(&full, activation_prefix(&full)?)?;
            assert!(root_bundle.stat("/.DS_Store").is_none());
            assert_eq!(&*root_bundle.file("/private/var/root/Library/Lockdown/activation_records/activation_record.plist")?, b"bplist00record");
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn record_bundle_lands_only_in_the_data_volume_and_never_replaces_guest_files() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("n94-inject-{}", std::process::id()));
        let bundle = dir.join("bundle");
        let lockdown = bundle.join("private/var/root/Library/Lockdown");
        let records = lockdown.join("activation_records");
        fs::create_dir_all(&records)?;
        let set_mode = |path: &Path, mode: u32| -> Result<()> {
            let mut permissions = fs::metadata(path)?.permissions();
            permissions.set_mode(mode);
            fs::set_permissions(path, permissions)?;
            Ok(())
        };
        set_mode(&lockdown, 0o700)?;
        set_mode(&records, 0o755)?;
        let record = records.join("activation_record.plist");
        fs::write(&record, b"<plist>donor record</plist>")?;
        set_mode(&record, 0o644)?;
        let key = lockdown.join("device_private_key.pem");
        fs::write(&key, b"-----BEGIN RSA PRIVATE KEY-----")?;
        set_mode(&key, 0o600)?;

        let result = (|| -> Result<()> {
            let mut pack = Pack::empty();
            for path in ["/private", "/private/var", "/private/var/root"] {
                pack.create(path, "d", 0o755).map_err(|e| anyhow!("mkdir {path}: errno {e}"))?;
            }
            pack.inject_files(&bundle)?;
            let record_path = "/private/var/root/Library/Lockdown/activation_records/activation_record.plist";
            assert_eq!(&*pack.file(record_path)?, b"<plist>donor record</plist>");
            assert_eq!(pack.stat(record_path).unwrap()[2], 0o644);
            assert_eq!(pack.stat("/private/var/root/Library/Lockdown").unwrap()[2], 0o700);
            assert_eq!(
                pack.stat("/private/var/root/Library/Lockdown/activation_records").unwrap()[2],
                0o755
            );
            assert!(pack.on_data_volume(record_path));
            assert_eq!(&*pack.file("/private/var/root/Library/Lockdown/device_private_key.pem")?, b"-----BEGIN RSA PRIVATE KEY-----");
            assert_eq!(pack.stat("/private/var/root/Library/Lockdown/device_private_key.pem").unwrap()[2], 0o600);

            // A changed host copy must not overwrite what the guest already has.
            fs::write(&record, b"<plist>changed</plist>")?;
            pack.inject_files(&bundle)?;
            assert_eq!(&*pack.file(record_path)?, b"<plist>donor record</plist>");

            // Bundles cannot touch system paths or live sockets.
            let system = bundle.join("System/Library/CoreServices");
            fs::create_dir_all(&system)?;
            fs::write(system.join("x"), b"x")?;
            assert!(pack.inject_files(&bundle).is_err());
            fs::remove_dir_all(bundle.join("System"))?;
            let live = bundle.join("private/var/run");
            fs::create_dir(&live)?;
            fs::write(live.join("x"), b"x")?;
            assert!(pack.inject_files(&bundle).is_err());
            Ok(())
        })();
        fs::remove_dir_all(&dir)?;
        result
    }
}

#[cfg(test)]
impl Pack {
    pub(crate) fn empty() -> Self {
        Self {
            clock: Default::default(),
            next_inode: Rc::new(3.into()),
            data_mounted: Rc::new(true.into()),
            data_nodes: Default::default(),
            n94_snapshot: false,
            device: Device::IPhone4_1,
            build: "9A334",
            dir: PathBuf::new(),
            firmware_image: None,
            prepared_cache: None,
            initial: Arc::default(),
            entries: Arc::default(),
            dir_children: Default::default(),
            shards: Arc::default(),
            block: 4096,
            files: Default::default(),
            overlay: Default::default(),
            tree: Default::default(),
        }
    }
}

#[cfg(test)]
#[test]
fn indexed_directory_listing_matches_entries_and_overlay() -> Result<()> {
    let mut pack = Pack::empty();
    let entries = Arc::make_mut(&mut pack.entries);
    for (i, (path, kind)) in [
        ("/var", "d"),
        ("/var/mobile", "d"),
        ("/var/mobile/a.txt", "f"),
        ("/var/mobile/b.txt", "f"),
        ("/var/mobile/sub", "d"),
        ("/var/mobile/sub/deep.txt", "f"),
        ("/etc", "d"),
    ]
    .into_iter()
    .enumerate()
    {
        entries.insert(
            path.to_owned(),
            Entry {
                owner: [0, 0],
                inode: 10 + i as u64,
                value: serde_json::json!([path, kind, 0o755, 0, 0]),
                packed: false,
            },
        );
    }
    let names = |p: &Pack, d: &str| -> Vec<String> { p.list(d).into_iter().map(|(n, _)| n).collect() };
    assert_eq!(names(&pack, "/"), vec!["etc", "var"]);
    assert_eq!(names(&pack, "/var/mobile"), vec!["a.txt", "b.txt", "sub"]);
    assert_eq!(names(&pack, "/var/mobile/"), vec!["a.txt", "b.txt", "sub"]);
    pack.create("/var/mobile/c.txt", "f", 0o644).unwrap();
    pack.unlink("/var/mobile/a.txt", false).unwrap();
    assert_eq!(names(&pack, "/var/mobile"), vec!["b.txt", "c.txt", "sub"]);
    Ok(())
}

#[cfg(test)]
#[test]
fn hard_link_duplicates_regular_file_and_enforces_posix_errors() -> Result<()> {
    let mut pack = Pack::empty();
    pack.ensure_dev_dir("/private/var/lib/dpkg", 0o755)?;
    pack.inject_dev_file("/private/var/lib/dpkg/status", b"Package: base\n", 0o644)?;
    pack.hard_link("/private/var/lib/dpkg/status", "/private/var/lib/dpkg/status-old")
        .map_err(|e| anyhow!("hard_link failed: {e}"))?;
    assert_eq!(&*pack.file("/private/var/lib/dpkg/status-old")?, b"Package: base\n");
    assert_eq!(
        pack.hard_link("/private/var/lib/dpkg/status", "/private/var/lib/dpkg/status-old"),
        Err(17)
    );
    assert_eq!(
        pack.hard_link("/private/var/lib/dpkg", "/private/var/lib/dpkg-copy"),
        Err(1)
    );
    assert_eq!(
        pack.hard_link("/private/var/lib/dpkg/missing", "/private/var/lib/dpkg/dst"),
        Err(2)
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn network_helpers_publish_commcenter_wwan_entity_and_patch_cleanly() -> Result<()> {
    let targets: &[(Device, &str)] = &[
        (Device::IPhone4_1, "10A403"),
        (Device::IPhone4_1, "10B329"),
        (Device::IPhone4_1, "9B206"),
        (Device::IPhone4_1, "9A334"),
        (Device::IPod5_1, "10B329"),
        (Device::IPod5_1, "10A406"),
        (Device::IPod4_1, "10B329"),
        (Device::IPhone3_1, "10B329"),
        (Device::IPhone3_2, "10B329"),
        (Device::IPhone3_3, "10B329"),
        (Device::IPhone3_1, "10A403"),
        (Device::IPhone3_1, "9B206"),
        (Device::IPhone3_1, "9A334"),
        (Device::IPhone3_2, "10A403"),
        (Device::IPhone3_3, "10A403"),
        (Device::IPhone3_3, "9B206"),
        (Device::IPhone3_3, "9A334"),
        (Device::IPod4_1, "10A403"),
        (Device::IPod4_1, "9B206"),
        (Device::IPod4_1, "9A334"),
        (Device::IPod4_1, "8L1"),
        (Device::IPod4_1, "8B118"),
        (Device::IPhone5_1, "10A405"),
        (Device::IPhone5_1, "10B329"),
        (Device::IPhone5_2, "10A405"),
        (Device::IPhone5_2, "10B329"),
    ];
    let wwan_key =
        b"Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/com.apple.CommCenter\0";
    let iface_key =
        b"Setup:/Network/Service/A1740000-0000-4000-8000-000000000003/Interface\0";
    let legacy_ppp = b"PPPSerial\0";
    for &(device, build) in targets {
        let raw = network_helper(device, build)?;
        assert!(
            raw.windows(wwan_key.len()).any(|w| w == wwan_key),
            "{} {build} missing CommCenter WWAN DynamicStore key",
            device.product_type()
        );
        assert!(
            raw.windows(iface_key.len()).any(|w| w == iface_key),
            "{} {build} missing cellular Interface DynamicStore key",
            device.product_type()
        );
        assert!(
            !raw.windows(legacy_ppp.len()).any(|w| w == legacy_ppp),
            "{} {build} still contains legacy PPPSerial marker",
            device.product_type()
        );
        let patched = patch_network_helper(raw, [192, 168, 50, 22], [255, 255, 255, 0], [192, 168, 50, 1])?;
        assert!(
            patched.windows(b"192.168.50.22\0".len()).any(|w| w == b"192.168.50.22\0"),
            "{} {build} patch_network_helper failed to relocate IP",
            device.product_type()
        );
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore = "boots the iOS 5 guest; requires ARMV7_PACK"]
fn stock_crash_reporter_checks_in_when_requested() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let paths = crate::paths(None)?;
    let mut pack = Pack::open(&paths.pack)?;
    ensure!(pack.n94_snapshot, "expected the N94 system pack");
    // Ask the original launchctl to start the diagnostic job. Insert only the
    // request in this test's in-memory filesystem; the provider comes from the pack.
    let request = pack.create("/System/Library/LaunchDaemons/dev.armv7.qa.reporter.plist", "f", 0o644)
        .map_err(|e| anyhow::anyhow!("could not install test request: errno {e}"))?;
    pack.write_node(&request, 0, br#"<?xml version="1.0"?><plist version="1.0"><dict>
        <key>Label</key><string>dev.armv7.qa.reporter</string>
        <key>ProgramArguments</key><array><string>/bin/launchctl</string><string>start</string>
        <string>com.apple.ReportCrash.SimulateCrash</string></array>
        <key>RunAtLoad</key><true/></dict></plist>"#)?;
    let mut machine = Box::new(crate::machine::Machine::new(pack, &paths.spec, "/sbin/launchd", true)?);
    let stop = Arc::new(AtomicBool::new(false));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    let mut executed = false;
    let mut registered = false;
    let run = machine.run(2_000_000_000, &stop, |line| {
        for message in line.lines() {
            if message.ends_with(" exec /System/Library/CoreServices/ReportCrash") { executed = true; }
            if message == "Check-in of service: com.apple.ReportCrash.SimulateCrash" { registered = true; }
            if message.contains("ReportCrash") || message.contains("reporter") { println!("{message}"); }
        }
        if (executed && registered) || std::time::Instant::now() > deadline { stop.store(true, Ordering::Relaxed); }
    });
    ensure!(executed && registered, "stock reporter exec={executed} check-in={registered}: {run:?}");
    Ok(())
}


