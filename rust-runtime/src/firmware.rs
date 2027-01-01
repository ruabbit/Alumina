//! Install verified restore filesystems for the macOS guest.
use crate::pack::Device;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

pub struct Release {
    pub device: Device,
    pub version: &'static str,
    pub build: &'static str,
    url: &'static str,
    ipsw_bytes: u64,
    ipsw_hash: &'static str,
    member: &'static str,
    devtree_member: &'static str,
}

pub static IOS_50: Release = Release {
    device: Device::IPhone4_1,
    version: "5.0", build: "9A334",
    url: "https://secure-appldnld.apple.com/iPhone4/041-1317.20111012.UVTgr/iPhone4,1_5.0_9A334_Restore.ipsw",
    ipsw_bytes: 835490060, ipsw_hash: "71d1f75821518dcd4cb0bcd7ad7efa183169b7c6014bd236668e7bfb2ff29da4",
    member: "038-2711-006.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n94ap.production/DeviceTree.n94ap.img3",
};
pub static IOS_511: Release = Release {
    device: Device::IPhone4_1,
    version: "5.1.1", build: "9B206",
    url: "https://secure-appldnld.apple.com/iOS5.1.1/041-4346.20120427.1RuDG/iPhone4,1_5.1.1_9B206_Restore.ipsw",
    ipsw_bytes: 841767623, ipsw_hash: "b6870acf127a58e2775f93b9314cc678ac39caed7f0cbd13699f5f3a09c6f277",
    member: "038-4356-009.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n94ap.production/DeviceTree.n94ap.img3",
};
pub static IOS_60: Release = Release {
    device: Device::IPhone4_1,
    version: "6.0", build: "10A403",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-7181.20120919.lEuOK/iPhone4,1_6.0_10A403_Restore.ipsw",
    ipsw_bytes: 957042795, ipsw_hash: "927ac5e4ec1ffc2c99dfe6e1ece452dd87758428930f433edf64ad8c276e9fd9",
    member: "038-6503-001.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n94ap.production/DeviceTree.n94ap.img3",
};
pub static IOS_613: Release = Release {
    device: Device::IPhone4_1,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2611.20130319.Fr54r/iPhone4,1_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 965016471, ipsw_hash: "601d51123257da0e678816e95d50a21f74b53864d2ed6d310b765eb3e8aa56d2",
    member: "048-2613-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n94ap.production/DeviceTree.n94ap.img3",
};
pub static IPOD4_41: Release = Release {
    device: Device::IPod4_1,
    version: "4.1", build: "8B118",
    url: "https://secure-appldnld.apple.com/iPhone4/061-9344.20100922.Urgt43/iPod4,1_4.1_8B118_Restore.ipsw",
    ipsw_bytes: 608360927, ipsw_hash: "1b114a3abeacaa0face5c0d63ef8593a2bcc5f31d93da47005f57b9dfa7c2df5",
    member: "018-9391-001.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n81ap.production/DeviceTree.n81ap.img3",
};
pub static IPOD4_435: Release = Release {
    device: Device::IPod4_1,
    version: "4.3.5", build: "8L1",
    url: "https://secure-appldnld.apple.com/iPhone4/041-1963.20110721.Huant/iPod4,1_4.3.5_8L1_Restore.ipsw",
    ipsw_bytes: 682069297, ipsw_hash: "f028f020eb4659cd6df426ae5e2445f45c7dd2c9fc64e78b5559d166acc70490",
    member: "038-2284-002.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n81ap.production/DeviceTree.n81ap.img3",
};
pub static IPOD4_50: Release = Release {
    device: Device::IPod4_1,
    version: "5.0", build: "9A334",
    url: "https://secure-appldnld.apple.com/iPhone4/061-9622.20111012.Evry3/iPod4,1_5.0_9A334_Restore.ipsw",
    ipsw_bytes: 798571862, ipsw_hash: "575a61c4a3718e1ad06acef6138b09c5442bd0091de5e8aeca1a436000d36327",
    member: "038-2707-006.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n81ap.production/DeviceTree.n81ap.img3",
};
pub static IPOD4_511: Release = Release {
    device: Device::IPod4_1,
    version: "5.1.1", build: "9B206",
    url: "https://secure-appldnld.apple.com/iOS5.1.1/041-4298.20120427.Tzr8w/iPod4,1_5.1.1_9B206_Restore.ipsw",
    ipsw_bytes: 786429365, ipsw_hash: "1c2cbfac547696858200d7dce64709e9d8aaa45758aead346cee2567dc956d5d",
    member: "038-4290-006.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n81ap.production/DeviceTree.n81ap.img3",
};
pub static IPOD4_60: Release = Release {
    device: Device::IPod4_1,
    version: "6.0", build: "10A403",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-0807.20120919.soT6X/iPod4,1_6.0_10A403_Restore.ipsw",
    ipsw_bytes: 880768875, ipsw_hash: "e7d79e03bcc8dd2d9c8836d555ff7ecb7739392ea754e138d572d94fb751ced6",
    member: "038-1142-304.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n81ap.production/DeviceTree.n81ap.img3",
};
pub static IPOD4_613: Release = Release {
    device: Device::IPod4_1,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2655.20130319.Wyt54/iPod4,1_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 888906964, ipsw_hash: "3aef9596ecd6a025f716c0af995c07299d65b6d646a96df904aba616c3ebcf13",
    member: "048-2642-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n81ap.production/DeviceTree.n81ap.img3",
};
pub static IPHONE4_613: Release = Release {
    device: Device::IPhone3_1,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2610.20130319.Bedr4/iPhone3,1_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 938891219, ipsw_hash: "6bcce44ca93851cecfc87e932f6272ff84bf73b9bab0c2f0c8aeb30eedfda6fa",
    member: "048-2748-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n90ap.production/DeviceTree.n90ap.img3",
};
pub static IPHONE4_32_613: Release = Release {
    device: Device::IPhone3_2,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2444.20130319.exFqm/iPhone3,2_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 938612166, ipsw_hash: "449c14b58e57068ba2d6d3abe0c0796b77605aab1af0373619c170872be91689",
    member: "048-2727-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n90bap.production/DeviceTree.n90bap.img3",
};
pub static IPHONE4_33_613: Release = Release {
    device: Device::IPhone3_3,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2351.20130319.Fe431/iPhone3,3_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 936050758, ipsw_hash: "987af91243af4c6fa89a125250ce4a2b2c7413e678e06431a11e3700273ab6e1",
    member: "048-2443-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n92ap.production/DeviceTree.n92ap.img3",
};
pub static IPHONE4_50: Release = Release {
    device: Device::IPhone3_1,
    version: "5.0", build: "9A334",
    url: "https://secure-appldnld.apple.com/iPhone4/041-8358.20111012.FFc34/iPhone3,1_5.0_9A334_Restore.ipsw",
    ipsw_bytes: 811948143, ipsw_hash: "fce4fa81e1fe34c0f6af301168a18f89e1922fa9055fb5a4b190075e51a36c8e",
    member: "018-7879-364.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n90ap.production/DeviceTree.n90ap.img3",
};
pub static IPHONE4_511: Release = Release {
    device: Device::IPhone3_1,
    version: "5.1.1", build: "9B206",
    url: "https://secure-appldnld.apple.com/iOS5.1.1/041-4293.20120427.3DRyb/iPhone3,1_5.1.1_9B206_Restore.ipsw",
    ipsw_bytes: 821442817, ipsw_hash: "a3703857bc978bb94886dbe68dedd8fa447552209898d9dff6ecb19db233c195",
    member: "038-4292-008.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n90ap.production/DeviceTree.n90ap.img3",
};
pub static IPHONE4_60: Release = Release {
    device: Device::IPhone3_1,
    version: "6.0", build: "10A403",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-7175.20120919.wvv7Y/iPhone3,1_6.0_10A403_Restore.ipsw",
    ipsw_bytes: 930637985, ipsw_hash: "f1c3cfc30f626a60ccbf98495f2670cc247b16095978f38d75fce09986e13cff",
    member: "038-6494-001.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n90ap.production/DeviceTree.n90ap.img3",
};
pub static IPHONE4_32_60: Release = Release {
    device: Device::IPhone3_2,
    version: "6.0", build: "10A403",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-7177.20120919.xqoqs/iPhone3,2_6.0_10A403_Restore.ipsw",
    ipsw_bytes: 930555533, ipsw_hash: "d628037b4c86fedf1733f883efa481277bb6cbafc6dac267d4ca8827d6d4c451",
    member: "038-6497-001.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n90bap.production/DeviceTree.n90bap.img3",
};
pub static IPHONE4_33_50: Release = Release {
    device: Device::IPhone3_3,
    version: "5.0", build: "9A334",
    url: "https://secure-appldnld.apple.com/iPhone4/041-9743.20111012.vjhfp/iPhone3,3_5.0_9A334_Restore.ipsw",
    ipsw_bytes: 819821067, ipsw_hash: "976e37b516de8f8fe7d0d6915e8c3cc30b3691c240233333efc8d4a5b42c1fc1",
    member: "018-9768-361.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n92ap.production/DeviceTree.n92ap.img3",
};
pub static IPHONE4_33_511: Release = Release {
    device: Device::IPhone3_3,
    version: "5.1.1", build: "9B206",
    url: "https://secure-appldnld.apple.com/iOS5.1.1/041-4291.20120427.Zs8F0/iPhone3,3_5.1.1_9B206_Restore.ipsw",
    ipsw_bytes: 829725323, ipsw_hash: "9858070c6e36dd013474223a38359d03f4cb60dfb0215c730ef1e0ed536f6404",
    member: "038-4297-008.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n92ap.production/DeviceTree.n92ap.img3",
};
pub static IPHONE4_33_60: Release = Release {
    device: Device::IPhone3_3,
    version: "6.0", build: "10A403",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-7179.20120919.bDw4g/iPhone3,3_6.0_10A403_Restore.ipsw",
    ipsw_bytes: 927983821, ipsw_hash: "34cb027eff52e287bb582ae6f86538032721246481317be346032c111e6b9454",
    member: "038-6500-001.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n92ap.production/DeviceTree.n92ap.img3",
};
pub static IPHONE5_60: Release = Release {
    device: Device::IPhone5_1,
    version: "6.0", build: "10A405",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-7169.20120919.5Mial/iPhone5,1_6.0_10A405_Restore.ipsw",
    ipsw_bytes: 1030720411, ipsw_hash: "dcd8bb200796ad7fc98e529ca26dcdf41c9ea56a77fb5a415ad2e4b0ce3559e0",
    member: "038-6485-002.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n41ap.production/DeviceTree.n41ap.img3",
};
pub static IPHONE5_613: Release = Release {
    device: Device::IPhone5_1,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2341.20130319.C24tg/iPhone5,1_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 1037540044, ipsw_hash: "1128ca371623fc2bdbc5e3d705dda890de73271d4667eb49926495815a08ccd5",
    member: "048-2670-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n41ap.production/DeviceTree.n41ap.img3",
};
pub static IPHONE5_2_60: Release = Release {
    device: Device::IPhone5_2,
    version: "6.0", build: "10A405",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-7171.20120919.doJ1e/iPhone5,2_6.0_10A405_Restore.ipsw",
    ipsw_bytes: 1030868962, ipsw_hash: "07208d48552f6bfe3c74d43b770fc9e01679d7a07b3d070f90da25b5aa9d9235",
    member: "038-6488-002.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n42ap.production/DeviceTree.n42ap.img3",
};
pub static IPHONE5_2_613: Release = Release {
    device: Device::IPhone5_2,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2516.20130319.7164R/iPhone5,2_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 1037889939, ipsw_hash: "e704280a907ba4fd1b0ded4227282428582047c376436f526f5b5f420d861320",
    member: "048-2681-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n42ap.production/DeviceTree.n42ap.img3",
};
pub static IPOD5_60: Release = Release {
    device: Device::IPod5_1,
    version: "6.0", build: "10A406",
    url: "https://secure-appldnld.apple.com/iOS6/Restore/041-3517.20120919.9ln3Q/iPod5,1_6.0_10A406_Restore.ipsw",
    ipsw_bytes: 930354630, ipsw_hash: "556ce06f454f16c81d75738616337f4df1db41d9dc7d36e4c8f226921c0652ac",
    member: "038-3851-234.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n78ap.production/DeviceTree.n78ap.img3",
};
pub static IPOD5_613: Release = Release {
    device: Device::IPod5_1,
    version: "6.1.3", build: "10B329",
    url: "https://secure-appldnld.apple.com/iOS6.1/091-2520.20130319.5gty7/iPod5,1_6.1.3_10B329_Restore.ipsw",
    ipsw_bytes: 936891855, ipsw_hash: "5f89884a98dd51ab08d9e91edb31e2852f391403e16ca897e55a4b4da13cdc1a",
    member: "048-2630-005.dmg",
    devtree_member: "Firmware/all_flash/all_flash.n78ap.production/DeviceTree.n78ap.img3",
};
pub const DEVELOPMENT_RELEASES: [&Release; 2] = [&IOS_60, &IOS_613];
pub const RELEASES: [&Release; 2] = [&IOS_50, &IOS_511];
pub const IPHONE4_RELEASES: [&Release; 10] = [
    &IPHONE4_50, &IPHONE4_511, &IPHONE4_60, &IPHONE4_613,
    &IPHONE4_32_60, &IPHONE4_32_613,
    &IPHONE4_33_50, &IPHONE4_33_511, &IPHONE4_33_60, &IPHONE4_33_613,
];
pub const IPHONE5_RELEASES: [&Release; 4] = [&IPHONE5_60, &IPHONE5_613, &IPHONE5_2_60, &IPHONE5_2_613];
pub const IPOD4_RELEASES: [&Release; 6] = [
    &IPOD4_41, &IPOD4_435, &IPOD4_50, &IPOD4_511, &IPOD4_60, &IPOD4_613,
];
pub const IPOD5_RELEASES: [&Release; 2] = [&IPOD5_60, &IPOD5_613];

/// Bootable with `--device`/`--ios`, but not offered in the interface until
/// the target has passed acceptance on its own. All supported releases have
/// passed acceptance and are offered in the interface.
const UNDER_ACCEPTANCE: [&Release; 0] = [];

impl Release {
    /// The releases the interface lists for a device.
    pub fn offered(device: Device) -> impl Iterator<Item = &'static Release> {
        Self::for_device(device)
            .filter(|release| !UNDER_ACCEPTANCE.iter().any(|pending| std::ptr::eq(*pending, *release)))
    }

    pub fn ipsw_name(&self) -> &'static str {
        self.url.rsplit('/').next().unwrap_or(self.build)
    }

    pub fn selected_id(&self) -> String {
        format!("{}-{}", self.device.product_type(), self.build)
    }

    pub fn system_dir(&self, storage: &Path) -> PathBuf {
        storage.join("systems").join(self.selected_id())
    }

    pub fn volume_dir(&self, storage: &Path) -> PathBuf {
        storage.join("volumes").join(self.selected_id())
    }

    pub fn profile_volume_dir(&self, storage: &Path, profile_id: &str) -> PathBuf {
        self.volume_dir(storage).join(profile_id)
    }

    pub fn jit_cache_dir(&self, storage: &Path) -> PathBuf {
        storage.join("jit-cache").join(self.selected_id())
    }

    pub fn fingerprint(&self) -> String {
        format!("{}:{}:{}", self.selected_id(), self.ipsw_bytes, self.ipsw_hash)
    }

    pub fn ipsw_dir(storage: &Path) -> PathBuf {
        storage.join("ipsw")
    }

    pub fn ipsw_path(&self, storage: &Path) -> PathBuf {
        Self::ipsw_dir(storage).join(self.ipsw_name())
    }

    pub fn has_system_image(&self, storage: &Path) -> bool {
        let dir = self.system_dir(storage);
        dir.join("pack.json").is_file()
            && fs::metadata(dir.join("system.raw"))
                .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    }

    pub fn has_cached_ipsw(&self, storage: &Path) -> bool {
        if fs::metadata(self.ipsw_path(storage))
            .is_ok_and(|meta| meta.is_file() && meta.len() == self.ipsw_bytes)
        {
            return true;
        }
        let Ok(entries) = fs::read_dir(Self::ipsw_dir(storage)) else { return false };
        entries.flatten().any(|entry| {
            let path = entry.path();
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ipsw"))
                && entry
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() == self.ipsw_bytes)
        })
    }

    /// Every system the interface can select, oldest first.
    pub fn all() -> impl Iterator<Item = &'static Release> {
        RELEASES.into_iter().chain(DEVELOPMENT_RELEASES).chain(IPHONE4_RELEASES).chain(IPHONE5_RELEASES).chain(IPOD4_RELEASES).chain(IPOD5_RELEASES)
    }

    pub fn for_device(device: Device) -> impl Iterator<Item = &'static Release> {
        Self::all().filter(move |release| release.device == device)
    }

    /// `None` until a model has a bootable release.
    pub fn default_for_device(device: Device) -> Option<&'static Release> {
        Some(match device {
            Device::IPhone4_1 => &IOS_50,
            Device::IPhone3_1 => &IPHONE4_613,
            Device::IPhone3_2 => &IPHONE4_32_613,
            Device::IPhone3_3 => &IPHONE4_33_613,
            Device::IPod4_1 => &IPOD4_613,
            Device::IPhone5_1 => &IPHONE5_613,
            Device::IPhone5_2 => &IPHONE5_2_613,
            Device::IPod5_1 => &IPOD5_613,
        })
    }

    pub fn find(key: &str) -> Option<&'static Release> {
        Self::all()
            .find(|release| release.selected_id() == key)
            .or_else(|| Self::for_device(Device::IPhone4_1).find(|release| release.build == key))
    }

    pub fn find_by_device_and_version(device: Device, version: &str) -> Option<&'static Release> {
        Self::for_device(device)
            .find(|release| release.version == version || release.build == version)
    }

    /// The packaged iPhone 4s baseband is the only modem these guests can
    /// drive, so iOS 6 uses it unless the interface turns it off. iOS 5 keeps
    /// its recorded session unless the user opts in. iPhone 4 models start
    /// their virtual baseband only on request (`--offline-baseband` or the
    /// Device panel).
    pub fn offline_baseband_default(&self) -> bool {
        self.device == Device::IPhone4_1
            && DEVELOPMENT_RELEASES
                .iter()
                .any(|release| std::ptr::eq(*release, self))
    }
}

#[derive(Clone, Copy)]
pub struct Progress {
    pub stage: &'static str,
    pub completed: u64,
    pub total: Option<u64>,
}

#[derive(Clone, Default)]
pub struct Monitor(Arc<Mutex<Option<Progress>>>);

impl Monitor {
    pub fn snapshot(&self) -> Option<Progress> {
        *self.0.lock().unwrap()
    }
    pub fn clear(&self) {
        *self.0.lock().unwrap() = None;
        crate::ui::request_redraw();
    }
    fn update(&self, stage: &'static str, completed: u64, total: Option<u64>) {
        *self.0.lock().unwrap() = Some(Progress {
            stage,
            completed,
            total,
        });
        crate::ui::request_redraw();
    }
}

pub fn config_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("macOS user home is unavailable")?;
    Ok(PathBuf::from(home).join("Library/Application Support/Alumina"))
}

pub fn legacy_cache_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("macOS user home is unavailable")?;
    Ok(PathBuf::from(home).join("Library/Application Support/ARMv7 Runtime/Firmware"))
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    Ok(())
}

fn move_if_missing(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_file() || dst.exists() {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        ensure_private_dir(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {
            let pending = dst.with_extension(format!("migrating-{}", std::process::id()));
            fs::copy(src, &pending)?;
            fs::rename(&pending, dst)?;
            fs::remove_file(src)?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

pub fn migrate_legacy(legacy: &Path, target: &Path) -> Result<()> {
    if !legacy.is_dir() {
        return Ok(());
    }
    ensure_private_dir(target)?;
    for name in ["settings.json", "selected-build"] {
        move_if_missing(&legacy.join(name), &target.join(name))?;
    }
    for release in Release::for_device(Device::IPhone4_1) {
        let old_dir = legacy.join(format!("iPhone4,1-{}", release.build));
        if !old_dir.is_dir() {
            continue;
        }
        move_if_missing(
            &old_dir.join("system.raw"),
            &release.system_dir(target).join("system.raw"),
        )?;
        move_if_missing(
            &old_dir.join("user-volume.bin"),
            &release.volume_dir(target).join("user-volume.bin"),
        )?;
        let canonical_ipsw = release.ipsw_path(target);
        if !canonical_ipsw.exists() {
            let part_dst = Release::ipsw_dir(target).join(format!("{}.part", release.ipsw_name()));
            move_if_missing(&old_dir.join("restore.ipsw.part"), &part_dst)?;
        }
    }
    Ok(())
}

fn find_cached_ipsw(
    release: &Release,
    ipsw_dir: &Path,
    stop: &AtomicBool,
    progress: &Monitor,
) -> Result<Option<PathBuf>> {
    let canonical = ipsw_dir.join(release.ipsw_name());
    if digest(
        &canonical,
        release.ipsw_bytes,
        "Checking cached IPSW",
        progress,
        stop,
    )?
    .as_deref()
        == Some(release.ipsw_hash)
    {
        return Ok(Some(canonical));
    }
    let Ok(entries) = fs::read_dir(ipsw_dir) else { return Ok(None) };
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            *path != canonical
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("ipsw"))
        })
        .collect();
    candidates.sort();
    for candidate in candidates {
        if digest(
            &candidate,
            release.ipsw_bytes,
            "Checking cached IPSW",
            progress,
            stop,
        )?
        .as_deref()
            == Some(release.ipsw_hash)
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn ensure_ipsw(
    release: &Release,
    storage: &Path,
    stop: &AtomicBool,
    progress: &Monitor,
    report: &mut impl FnMut(String),
) -> Result<PathBuf> {
    let ipsw_dir = Release::ipsw_dir(storage);
    ensure_private_dir(&ipsw_dir)?;
    if let Some(cached) = find_cached_ipsw(release, &ipsw_dir, stop, progress)? {
        report(format!("Using cached IPSW {}", cached.display()));
        return Ok(cached);
    }
    let canonical = release.ipsw_path(storage);
    let part = ipsw_dir.join(format!("{}.part", release.ipsw_name()));
    download(release, &part, stop, progress, report)?;
    fs::rename(&part, &canonical)?;
    Ok(canonical)
}

pub(crate) const STOPPED_MESSAGE: &str = "Firmware installation stopped. Run to resume.";

fn check_stop(stop: &AtomicBool) -> Result<()> {
    ensure!(!stop.load(Ordering::Relaxed), "{STOPPED_MESSAGE}");
    Ok(())
}

fn digest(
    file: &Path,
    expected_size: u64,
    stage: &'static str,
    progress: &Monitor,
    stop: &AtomicBool,
) -> Result<Option<String>> {
    let mut f = match File::open(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        r => r?,
    };
    if f.metadata()?.len() != expected_size {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    let mut bytes = 0;
    let mut buffer = vec![0; 256 * 1024];
    progress.update(stage, bytes, Some(expected_size));
    loop {
        check_stop(stop)?;
        let n = f.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        bytes += n as u64;
        progress.update(stage, bytes, Some(expected_size));
    }
    Ok(Some(format!("{:x}", hasher.finalize())))
}

fn command(
    cmd: &mut Command,
    phase: &str,
    stop: &AtomicBool,
    mut progress: impl FnMut(),
) -> Result<()> {
    let mut child = cmd
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| phase.to_owned())?;
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "{phase} failed ({status}). Run to retry.");
            return Ok(());
        }
        if stop.load(Ordering::Relaxed) {
            let _ = child.kill();
            child.wait()?;
            check_stop(stop)?;
        }
        progress();
        thread::sleep(Duration::from_millis(180));
    }
}

fn download(
    release: &Release,
    part: &Path,
    stop: &AtomicBool,
    progress: &Monitor,
    report: &mut impl FnMut(String),
) -> Result<()> {
    let mut size = fs::metadata(part).map_or(0, |m| m.len());
    if size >= release.ipsw_bytes {
        if digest(part, release.ipsw_bytes, "Verifying download", progress, stop)?.as_deref()
            == Some(release.ipsw_hash)
        {
            return Ok(());
        }
        fs::remove_file(part)?;
        size = 0;
    }
    report(format!(
        "Downloading {} · iOS {} ({}) from Apple · {} MB",
        release.device.display_name(),
        release.version,
        release.build,
        release.ipsw_bytes / 1_000_000
    ));
    for resume in [true, false] {
        let mut curl = Command::new("/usr/bin/curl");
        curl.args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "20",
            "--speed-time",
            "45",
            "--speed-limit",
            "1024",
            "--retry",
            "2",
            "--max-filesize",
            &release.ipsw_bytes.to_string(),
        ]);
        if size > 0 && resume {
            curl.args(["-C", "-"]);
        }
        let mut previous = None;
        let result = command(
            curl.arg("--output").arg(part).arg(release.url),
            "Apple firmware download",
            stop,
            || {
                let bytes = fs::metadata(part).map_or(0, |m| m.len());
                progress.update("Downloading from Apple", bytes, Some(release.ipsw_bytes));
                let percent = (100 * bytes / release.ipsw_bytes).min(100);
                if previous != Some(percent / 5) {
                    report(format!("Firmware download {percent}%"));
                    previous = Some(percent / 5);
                }
            },
        );
        check_stop(stop)?;
        if result.is_err() && (!resume || size == 0) {
            return result;
        }
        if result.is_ok()
            && digest(part, release.ipsw_bytes, "Verifying download", progress, stop)?.as_deref()
                == Some(release.ipsw_hash)
        {
            return Ok(());
        }
        if result.is_ok() && (!resume || size == 0) {
            fs::remove_file(part)?;
            bail!("Apple firmware checksum mismatch. Run to download a fresh copy.");
        }
        report("Retrying the firmware download from the beginning".into());
    }
    bail!("Firmware download incomplete")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FirmwareKeys {
    rootfs_key: String,
    devtree_iv: String,
    devtree_key: String,
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_firmware_keys(data: &[u8]) -> Result<FirmwareKeys> {
    let doc: Value = serde_json::from_slice(data).context("parse firmware keys JSON")?;
    if let (Some(rk), Some(di), Some(dk)) = (
        doc.get("rootfs_key").and_then(|v| v.as_str()),
        doc.get("devtree_iv").and_then(|v| v.as_str()),
        doc.get("devtree_key").and_then(|v| v.as_str()),
    ) {
        ensure!(is_hex(rk) && is_hex(di) && is_hex(dk), "invalid hex in cached keys");
        return Ok(FirmwareKeys {
            rootfs_key: rk.to_owned(),
            devtree_iv: di.to_owned(),
            devtree_key: dk.to_owned(),
        });
    }
    let keys = doc
        .get("keys")
        .and_then(|v| v.as_array())
        .context("firmware keys JSON missing keys array")?;
    let mut rootfs_key = None;
    let mut devtree_iv = None;
    let mut devtree_key = None;
    for entry in keys {
        let image = entry.get("image").and_then(|v| v.as_str()).unwrap_or("");
        let key = entry.get("key").and_then(|v| v.as_str()).unwrap_or("").trim();
        let iv = entry.get("iv").and_then(|v| v.as_str()).unwrap_or("").trim();
        if image.eq_ignore_ascii_case("RootFS") && is_hex(key) {
            rootfs_key = Some(key.to_owned());
        } else if image.eq_ignore_ascii_case("DeviceTree") && is_hex(iv) && is_hex(key) {
            devtree_iv = Some(iv.to_owned());
            devtree_key = Some(key.to_owned());
        }
    }
    Ok(FirmwareKeys {
        rootfs_key: rootfs_key.context("firmware keys missing RootFS key")?,
        devtree_iv: devtree_iv.context("firmware keys missing DeviceTree IV")?,
        devtree_key: devtree_key.context("firmware keys missing DeviceTree key")?,
    })
}

fn fetch_url_bytes(url: &str, stop: &AtomicBool) -> Result<Vec<u8>> {
    check_stop(stop)?;
    let out = Command::new("/usr/bin/curl")
        .args([
            "-q",
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "30",
            url,
        ])
        .output()
        .with_context(|| format!("fetch {url}"))?;
    ensure!(
        out.status.success(),
        "fetch {url} failed ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out.stdout)
}

fn ensure_firmware_keys(
    release: &Release,
    cache_dir: &Path,
    stop: &AtomicBool,
    progress: &Monitor,
    report: &mut impl FnMut(String),
) -> Result<FirmwareKeys> {
    if let Some(override_path) = std::env::var_os("ALUMINA_FIRMWARE_KEYS") {
        let bytes = fs::read(&override_path)
            .with_context(|| format!("read ALUMINA_FIRMWARE_KEYS {}", Path::new(&override_path).display()))?;
        return parse_firmware_keys(&bytes);
    }
    let cached = cache_dir.join("keys.json");
    if let Ok(bytes) = fs::read(&cached) {
        if let Ok(keys) = parse_firmware_keys(&bytes) {
            return Ok(keys);
        }
    }
    progress.update("Fetching firmware keys", 0, None);
    let product = release.device.product_type();
    let build = release.build;
    let mut urls = Vec::new();
    if let Ok(custom) = std::env::var("ALUMINA_FIRMWARE_KEYS_URL") {
        urls.push(
            custom
                .replace("{device}", product)
                .replace("{build}", build),
        );
    }
    urls.push(format!(
        "https://raw.githubusercontent.com/LukeZGD/Legacy-iOS-Kit-Keys/master/{product}/{build}/index.html"
    ));
    urls.push(format!(
        "https://cdn.jsdelivr.net/gh/LukeZGD/Legacy-iOS-Kit-Keys@master/{product}/{build}/index.html"
    ));
    let mut last_err = None;
    for url in &urls {
        report(format!("Fetching firmware keys for {product} {build}…"));
        match fetch_url_bytes(url, stop).and_then(|bytes| {
            let keys = parse_firmware_keys(&bytes)?;
            Ok((bytes, keys))
        }) {
            Ok((_raw, keys)) => {
                let normalized = json!({
                    "device": product,
                    "build": build,
                    "rootfs_key": keys.rootfs_key,
                    "devtree_iv": keys.devtree_iv,
                    "devtree_key": keys.devtree_key,
                });
                let pending = cache_dir.join(format!("keys-{}.tmp", std::process::id()));
                fs::write(&pending, serde_json::to_vec_pretty(&normalized)?)?;
                fs::rename(&pending, &cached)?;
                return Ok(keys);
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("failed to fetch firmware keys")))
}

fn img3_extract_data_tag(img3: &[u8]) -> Result<(&[u8], usize)> {
    ensure!(img3.len() >= 20 && &img3[..4] == b"3gmI", "not an IMG3 container");
    let mut pos = 20usize;
    while pos + 12 <= img3.len() {
        let tag = &img3[pos..pos + 4];
        let total = u32::from_le_bytes(img3[pos + 4..pos + 8].try_into()?) as usize;
        let data_len = u32::from_le_bytes(img3[pos + 8..pos + 12].try_into()?) as usize;
        ensure!(total >= 12 && pos + total <= img3.len(), "truncated IMG3 tag");
        if tag == b"ATAD" {
            let padded = (data_len + 15) & !15;
            let start = pos + 12;
            let end = start + padded;
            ensure!(end <= pos + total, "IMG3 DATA payload exceeds tag");
            return Ok((&img3[start..end], data_len));
        }
        pos += total;
    }
    bail!("IMG3 container missing DATA tag")
}

fn decrypt_img3_devicetree(
    archive: &Path,
    member: &str,
    iv: &str,
    key: &str,
) -> Result<Vec<u8>> {
    let out = Command::new("/usr/bin/unzip")
        .arg("-p")
        .arg(archive)
        .arg(member)
        .output()
        .with_context(|| format!("extract {member}"))?;
    ensure!(out.status.success(), "unzip {member} failed ({})", out.status);
    let (encrypted, data_len) = img3_extract_data_tag(&out.stdout)?;
    let mut child = Command::new("/usr/bin/openssl")
        .args(["enc", "-aes-256-cbc", "-d", "-nopad", "-K", key, "-iv", iv])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn openssl to decrypt DeviceTree")?;
    child.stdin.take().unwrap().write_all(encrypted)?;
    let dec = child.wait_with_output()?;
    ensure!(
        dec.status.success() && dec.stdout.len() >= data_len,
        "openssl DeviceTree decrypt failed ({}): {}",
        dec.status,
        String::from_utf8_lossy(&dec.stderr).trim()
    );
    Ok(dec.stdout[..data_len].to_vec())
}

fn detach(mount: &Path) -> Result<()> {
    let parent_device = mount
        .parent()
        .context("missing mount parent")?
        .metadata()?
        .dev();
    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    loop {
        match fs::metadata(mount) {
            Ok(metadata) if metadata.dev() == parent_device => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        let output = Command::new("/usr/bin/hdiutil")
            .arg("detach")
            .arg(mount)
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        ensure!(
            std::time::Instant::now() < deadline,
            "could not detach {} ({}): {}",
            mount.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        thread::sleep(Duration::from_millis(300));
    }
}

const SKIP_TOP_LEVEL: &[&str] = &[
    ".Trashes",
    ".fseventsd",
    ".Spotlight-V100",
    ".DocumentRevisions-V100",
    ".HFS+ Private Directory Data\r",
    ".HFS+ Private Directory Data",
    "[HFS+ Private Data]",
    ".TemporaryItems",
    ".vol",
];

const DAEMON_PLISTS: &[&str] = &[
    "com.apple.SpringBoard.plist",
    "com.apple.assetsd.plist",
    "com.apple.configd.plist",
    "com.apple.lsd.plist",
    "com.apple.mobile.installd.plist",
    "com.apple.mobile.lockdown.plist",
    "com.apple.notifyd.plist",
    "com.apple.syslogd.plist",
    "com.apple.backboardd.plist",
];

const OVERLAY_DIRS: &[(&str, u32)] = &[
    ("/dev", 0o755),
    ("/private", 0o755),
    ("/private/var", 0o755),
    ("/private/var/db", 0o755),
    ("/private/var/log", 0o755),
    ("/private/var/logs", 0o755),
    ("/private/var/mobile", 0o755),
    ("/private/var/preferences", 0o755),
    ("/private/var/root", 0o755),
    ("/private/var/run", 0o755),
    ("/private/var/tmp", 0o755),
    ("/private/var/wireless", 0o755),
    ("/private/var/db/launchd.db", 0o755),
    ("/private/var/db/timezone", 0o777),
    ("/private/var/db/launchd.db/com.apple.launchd", 0o755),
    ("/private/var/log/DiagnosticMessages", 0o755),
    ("/private/var/mobile/Library", 0o755),
    ("/private/var/mobile/Library/AddressBook", 0o700),
    ("/private/var/mobile/Library/BulletinBoard", 0o755),
    ("/private/var/mobile/Library/Caches", 0o700),
    ("/private/var/mobile/Library/Calendar", 0o700),
    ("/private/var/mobile/Library/Keyboard", 0o700),
    ("/private/var/mobile/Library/Logs", 0o755),
    ("/private/var/mobile/Library/Mail", 0o700),
    ("/private/var/mobile/Library/MobileInstallation", 0o755),
    ("/private/var/mobile/Library/Preferences", 0o755),
    ("/private/var/mobile/Library/SMS", 0o700),
    ("/private/var/mobile/Library/SpringBoard", 0o755),
    ("/private/var/mobile/Library/Voicemail", 0o700),
    ("/private/var/mobile/Library/Caches/Snapshots", 0o755),
    ("/private/var/mobile/Library/Caches/com.apple.IconsCache", 0o700),
    ("/private/var/mobile/Library/Caches/com.apple.springboard", 0o755),
    ("/private/var/mobile/Library/Caches/com.apple.springboard.newsstand", 0o755),
    ("/private/var/mobile/Library/Caches/com.apple.springboard.sharedimagecache", 0o755),
    ("/private/var/mobile/Library/Caches/Snapshots/com.apple.mobilemail", 0o755),
    ("/private/var/mobile/Library/Caches/com.apple.springboard.sharedimagecache/Persistent", 0o755),
    ("/private/var/mobile/Library/Caches/com.apple.springboard.sharedimagecache/Session", 0o755),
    ("/private/var/mobile/Library/Logs/MobileInstallation", 0o755),
    ("/private/var/mobile/Library/Mail/Vault", 0o700),
    ("/private/var/mobile/Library/SpringBoard/DownloadingIconImageCache", 0o755),
    ("/private/var/mobile/Library/SpringBoard/PushStore", 0o755),
    ("/private/var/preferences/SystemConfiguration", 0o755),
    ("/private/var/root/Library", 0o755),
    ("/private/var/root/Library/Lockdown", 0o700),
    ("/private/var/run/lockdown", 0o755),
    ("/private/var/tmp/launchd", 0o700),
    ("/private/var/wireless/Library", 0o755),
    ("/private/var/wireless/Library/CallHistory", 0o755),
];

const GLOBAL_PREFERENCES_PLIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AppleLanguages</key>
	<array>
		<string>en</string>
	</array>
	<key>AppleLocale</key>
	<string>en_US</string>
</dict>
</plist>
"#;

const PURPLEBUDDY_PLIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>SetupDone</key>
	<true/>
</dict>
</plist>
"#;

const INPUTD_PLIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key><string>com.telluride.inputd</string>
    <key>ProgramArguments</key><array><string>/Developer/host/inputd</string></array>
    <key>MachServices</key><dict>
        <key>com.apple.mediaserverd</key><true/>
        <key>com.apple.fig.movie</key><true/>
    </dict>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>StandardErrorPath</key><string>/dev/console</string>
    <key>StandardOutPath</key><string>/dev/console</string>
</dict>
</plist>
"#;

fn read_hfs_owners(hfs_path: &Path) -> Result<HashMap<String, (u16, u16)>> {
    let mut f = File::open(hfs_path)?;
    f.seek(SeekFrom::Start(1024))?;
    let mut vh = [0u8; 512];
    f.read_exact(&mut vh)?;
    ensure!(&vh[..2] == b"H+" || &vh[..2] == b"HX", "not an HFS+ volume");
    let block_size = u32::from_be_bytes(vh[40..44].try_into()?) as u64;
    let cat_size = u64::from_be_bytes(vh[272..280].try_into()?) as usize;
    let mut cat = Vec::with_capacity(cat_size);
    let mut rem = cat_size;
    for i in 0..8 {
        let sb = u32::from_be_bytes(vh[288 + i * 8..292 + i * 8].try_into()?) as u64;
        let bc = u32::from_be_bytes(vh[292 + i * 8..296 + i * 8].try_into()?) as u64;
        if bc == 0 || rem == 0 {
            break;
        }
        let n = rem.min((bc * block_size) as usize);
        let old_len = cat.len();
        cat.resize(old_len + n, 0);
        f.seek(SeekFrom::Start(sb * block_size))?;
        f.read_exact(&mut cat[old_len..old_len + n])?;
        rem -= n;
    }
    ensure!(rem == 0, "HFS+ catalog spans overflow extents");
    let node_size = u16::from_be_bytes(cat[32..34].try_into()?) as usize;
    let total_nodes = u32::from_be_bytes(cat[36..40].try_into()?) as usize;
    let mut nodes: HashMap<u32, (u32, String)> = HashMap::new();
    nodes.insert(1, (0, String::new()));
    nodes.insert(2, (1, String::new()));
    let mut records: Vec<(u32, String, u16, u16)> = Vec::new();
    for ni in 0..total_nodes {
        let base = ni * node_size;
        if base + node_size > cat.len() || cat[base + 8] != 0xFF {
            continue;
        }
        let num_rec = u16::from_be_bytes(cat[base + 10..base + 12].try_into()?) as usize;
        for ri in 0..num_rec {
            let off_pos = base + node_size - 2 * (ri + 1);
            let ptr = base + u16::from_be_bytes(cat[off_pos..off_pos + 2].try_into()?) as usize;
            if ptr + 8 > cat.len() {
                continue;
            }
            let kl = u16::from_be_bytes(cat[ptr..ptr + 2].try_into()?) as usize;
            let pid = u32::from_be_bytes(cat[ptr + 2..ptr + 6].try_into()?);
            let nc = u16::from_be_bytes(cat[ptr + 6..ptr + 8].try_into()?) as usize;
            if ptr + 8 + nc * 2 > cat.len() {
                continue;
            }
            let utf16: Vec<u16> = (0..nc)
                .map(|k| u16::from_be_bytes([cat[ptr + 8 + k * 2], cat[ptr + 9 + k * 2]]))
                .collect();
            let name = String::from_utf16_lossy(&utf16);
            let d = (ptr + 2 + kl + 1) & !1;
            if d + 40 > cat.len() {
                continue;
            }
            let rt = u16::from_be_bytes(cat[d..d + 2].try_into()?);
            if rt == 1 || rt == 2 {
                let cnid = u32::from_be_bytes(cat[d + 8..d + 12].try_into()?);
                let uid = u32::from_be_bytes(cat[d + 32..d + 36].try_into()?) as u16;
                let gid = u32::from_be_bytes(cat[d + 36..d + 40].try_into()?) as u16;
                if rt == 1 {
                    nodes.insert(cnid, (pid, name.clone()));
                }
                records.push((pid, name, uid, gid));
            }
        }
    }
    let mut path_cache: HashMap<u32, Option<String>> = HashMap::new();
    path_cache.insert(2, Some(String::new()));
    fn resolve(
        cnid: u32,
        nodes: &HashMap<u32, (u32, String)>,
        cache: &mut HashMap<u32, Option<String>>,
    ) -> Option<String> {
        if let Some(cached) = cache.get(&cnid) {
            return cached.clone();
        }
        let (parent, name) = nodes.get(&cnid)?;
        let parent_path = resolve(*parent, nodes, cache)?;
        let full = if parent_path.is_empty() {
            format!("/{name}")
        } else {
            format!("{parent_path}/{name}")
        };
        cache.insert(cnid, Some(full.clone()));
        Some(full)
    }
    let mut owners = HashMap::with_capacity(records.len());
    for (pid, name, uid, gid) in records {
        if let Some(pp) = resolve(pid, &nodes, &mut path_cache) {
            let full = if pp.is_empty() {
                format!("/{name}")
            } else {
                format!("{pp}/{name}")
            };
            owners.insert(full, (uid, gid));
        }
    }
    Ok(owners)
}

fn generate_system_pack(
    release: &Release,
    mount: &Path,
    hfs_owners: &HashMap<String, (u16, u16)>,
    devtree: &[u8],
    cache_dir: &Path,
    system_pending: &Path,
    stop: &AtomicBool,
    progress: &Monitor,
) -> Result<(u64, String)> {
    let mut output = BufWriter::new(File::create(system_pending)?);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut system_size = 0u64;
    let mut root_entries: Vec<Value> = Vec::new();
    let mut owner_runs: Vec<u8> = Vec::new();
    let mut cur_owner: Option<(u32, u16, u16)> = None;

    let mut push_owner = |row: u32, uid: u16, gid: u16| {
        if uid == 0 && gid == 0 {
            if let Some((start, ou, og)) = cur_owner.take() {
                owner_runs.extend_from_slice(&start.to_le_bytes());
                owner_runs.extend_from_slice(&row.to_le_bytes());
                owner_runs.extend_from_slice(&ou.to_le_bytes());
                owner_runs.extend_from_slice(&og.to_le_bytes());
            }
        } else {
            match cur_owner {
                Some((_, ou, og)) if ou == uid && og == gid => {}
                Some((start, ou, og)) => {
                    owner_runs.extend_from_slice(&start.to_le_bytes());
                    owner_runs.extend_from_slice(&row.to_le_bytes());
                    owner_runs.extend_from_slice(&ou.to_le_bytes());
                    owner_runs.extend_from_slice(&og.to_le_bytes());
                    cur_owner = Some((row, uid, gid));
                }
                None => cur_owner = Some((row, uid, gid)),
            }
        }
    };

    let mut stack: Vec<(PathBuf, String)> = vec![(mount.to_path_buf(), String::new())];
    while let Some((dir, guest_dir)) = stack.pop() {
        check_stop(stop)?;
        let mut children: Vec<(String, PathBuf)> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        children.sort_by(|a, b| a.0.cmp(&b.0));

        let mut subdirs = Vec::new();
        for (name, path) in children {
            if guest_dir.is_empty() && SKIP_TOP_LEVEL.contains(&name.as_str()) {
                continue;
            }
            let guest_path = if guest_dir.is_empty() {
                format!("/{name}")
            } else {
                format!("{guest_dir}/{name}")
            };
            let meta = fs::symlink_metadata(&path)?;
            let mode = meta.permissions().mode() & 0o7777;
            let mtime_ms = meta.mtime().saturating_mul(1000);
            let row = root_entries.len() as u32;
            let (uid, gid) = hfs_owners.get(&guest_path).copied().unwrap_or((0, 0));
            push_owner(row, uid, gid);

            let ft = meta.file_type();
            if ft.is_symlink() {
                let target = fs::read_link(&path)?.to_string_lossy().into_owned();
                root_entries.push(json!([guest_path, "l", mode, mtime_ms, target]));
            } else if ft.is_dir() {
                root_entries.push(json!([guest_path, "d", mode, mtime_ms, 0]));
                subdirs.push((path, guest_path));
            } else if ft.is_file() {
                let len = meta.len();
                let off = system_size;
                if len > 0 {
                    let mut input = File::open(&path)?;
                    let mut rem = len;
                    while rem > 0 {
                        check_stop(stop)?;
                        let n = rem.min(buffer.len() as u64) as usize;
                        input.read_exact(&mut buffer[..n])?;
                        output.write_all(&buffer[..n])?;
                        hasher.update(&buffer[..n]);
                        system_size += n as u64;
                        rem -= n as u64;
                    }
                    progress.update("Installing system files", system_size, None);
                }
                root_entries.push(json!([guest_path, "f", mode, mtime_ms, len, [], [0, off]]));
            }
        }
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    if let Some((start, ou, og)) = cur_owner.take() {
        let end = root_entries.len() as u32;
        owner_runs.extend_from_slice(&start.to_le_bytes());
        owner_runs.extend_from_slice(&end.to_le_bytes());
        owner_runs.extend_from_slice(&ou.to_le_bytes());
        owner_runs.extend_from_slice(&og.to_le_bytes());
    }
    output.flush()?;
    output.get_ref().sync_all()?;
    let system_hash = format!("{:x}", hasher.finalize());

    let mut init_buf: Vec<u8> = Vec::new();
    let mut overlay_entries: Vec<Value> = OVERLAY_DIRS
        .iter()
        .map(|(dir, mode)| json!([dir, "d", mode, 0, 0]))
        .collect();
    let gp_off = init_buf.len();
    init_buf.extend_from_slice(GLOBAL_PREFERENCES_PLIST);
    overlay_entries.push(json!([
        "/private/var/mobile/Library/Preferences/.GlobalPreferences.plist",
        "f",
        0o600,
        0,
        GLOBAL_PREFERENCES_PLIST.len(),
        gp_off
    ]));
    if !release.version.starts_with("4.") {
        let pb_off = init_buf.len();
        init_buf.extend_from_slice(PURPLEBUDDY_PLIST);
        overlay_entries.push(json!([
            "/private/var/mobile/Library/Preferences/com.apple.purplebuddy.plist",
            "f",
            0o644,
            0,
            PURPLEBUDDY_PLIST.len(),
            pb_off
        ]));
    }

    let mut daemon_entries: Vec<Value> = Vec::new();
    let launch_daemons = mount.join("System/Library/LaunchDaemons");
    for dname in DAEMON_PLISTS {
        let dp = launch_daemons.join(dname);
        if dp.is_file() {
            let blob = fs::read(&dp)?;
            let meta = fs::symlink_metadata(&dp)?;
            let mode = meta.permissions().mode() & 0o7777;
            let mtime_ms = meta.mtime().saturating_mul(1000);
            let off = init_buf.len();
            init_buf.extend_from_slice(&blob);
            daemon_entries.push(json!([format!("/{dname}"), "f", mode, mtime_ms, blob.len(), off]));
        }
    }
    let in_off = init_buf.len();
    init_buf.extend_from_slice(INPUTD_PLIST);
    daemon_entries.push(json!([
        "/com.telluride.inputd.plist",
        "f",
        0o644,
        0,
        INPUTD_PLIST.len(),
        in_off
    ]));

    let dt_off = init_buf.len();
    init_buf.extend_from_slice(devtree);
    let devtree_entries = vec![json!(["", "f", 0o644, 0, devtree.len(), dt_off])];

    let index_obj = json!({
        "page": 4096,
        "block": 65536,
        "trees": [
            {"name": "root", "file": false, "packed": true, "entries": root_entries},
            {"name": "overlay", "file": false, "packed": false, "entries": overlay_entries},
            {"name": "daemons", "file": false, "packed": false, "entries": daemon_entries},
            {"name": "host", "file": false, "packed": false, "entries": []},
            {"name": "devtree", "file": true, "packed": false, "entries": devtree_entries},
        ],
        "shards": [{"url": "system.raw", "encoding": "raw", "size": system_size}],
    });
    let index_raw = serde_json::to_vec(&index_obj)?;

    fs::write(cache_dir.join("index.json"), &index_raw)?;
    fs::write(cache_dir.join("initial.raw"), &init_buf)?;
    if !owner_runs.is_empty() {
        fs::write(cache_dir.join("owners.bin"), &owner_runs)?;
    }
    let pack_json = json!({
        "version": 1,
        "device": release.device.product_type(),
        "build": release.build,
        "system_bytes": system_size,
        "system_hash": system_hash,
        "index": {"url": "index.json", "raw": index_raw.len(), "size": index_raw.len(), "encoding": "raw"},
        "initial": {"url": "initial.raw", "raw": init_buf.len(), "size": init_buf.len(), "encoding": "raw"},
        "trees": [
            {"name": "root"},
            {"name": "overlay"},
            {"name": "daemons", "mount": "/System/Library/LaunchDaemons"},
            {"name": "host", "mount": "/Developer/host"},
            {"name": "devtree"},
        ],
        "args": [
            "--root", "/t/root",
            "--overlay", "/t/overlay",
            "--device-tree", "/t/devtree",
            "--mount", "/System/Library/LaunchDaemons=/t/daemons",
            "--mount", "/Developer/host=/t/host",
            "--boot",
        ],
    });
    let pack_pending = cache_dir.join(format!("pack-{}.tmp", std::process::id()));
    fs::write(&pack_pending, serde_json::to_vec_pretty(&pack_json)?)?;
    fs::rename(&pack_pending, cache_dir.join("pack.json"))?;
    Ok((system_size, system_hash))
}

fn verify_installed_system(
    cache: &Path,
    system: &Path,
    progress: &Monitor,
    stop: &AtomicBool,
) -> Result<bool> {
    let manifest_path = cache.join("pack.json");
    if !manifest_path.is_file() || !system.is_file() {
        return Ok(false);
    }
    let manifest: Value = match fs::read(&manifest_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
    {
        Some(v) => v,
        None => return Ok(false),
    };
    let Some(expected_bytes) = manifest.get("system_bytes").and_then(|v| v.as_u64()) else {
        return Ok(false);
    };
    let Some(expected_hash) = manifest.get("system_hash").and_then(|v| v.as_str()) else {
        return Ok(false);
    };
    Ok(digest(
        system,
        expected_bytes,
        "Checking installed firmware",
        progress,
        stop,
    )?
    .as_deref()
        == Some(expected_hash))
}

pub fn install(
    release: &Release,
    storage: &Path,
    helper: &Path,
    stop: &AtomicBool,
    progress: &Monitor,
    report: &mut impl FnMut(String),
) -> Result<File> {
    let cache = release.system_dir(storage);
    ensure_private_dir(&cache)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cache.join("install.lock"))?;
    let mut waiting = false;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                if !waiting {
                    progress.update("Waiting for another installation", 0, None);
                    report("Waiting for the other firmware installation".into());
                    waiting = true;
                }
                check_stop(stop)?;
                thread::sleep(Duration::from_millis(250));
            }
            Err(e) => return Err(e.into()),
        }
    }
    let system = cache.join("system.raw");
    if verify_installed_system(&cache, &system, progress, stop)? {
        return Ok(File::open(system)?);
    }
    let dmg = cache.join("rootfs.dmg");
    let hfs = cache.join("rootfs.hfs");
    let mount = cache.join("volume");
    let pending = cache.join("system.pending");
    detach(&mount)?;
    fs::create_dir_all(&mount)?;
    let result = (|| -> Result<()> {
        let archive = ensure_ipsw(release, storage, stop, progress, report)?;
        let keys = ensure_firmware_keys(release, &cache, stop, progress, report)?;
        progress.update("Decrypting device tree", 0, None);
        let devtree = decrypt_img3_devicetree(
            &archive,
            release.devtree_member,
            &keys.devtree_iv,
            &keys.devtree_key,
        )?;
        progress.update("Extracting system image", 0, None);
        report("IPSW verified. Extracting the system volume…".into());
        command(
            Command::new("/usr/bin/unzip")
                .arg("-p")
                .arg(&archive)
                .arg(release.member)
                .stdout(File::create(&dmg)?),
            "Extract restore image",
            stop,
            || {},
        )?;
        progress.update("Preparing system volume", 0, None);
        command(
            Command::new(helper)
                .arg("extract")
                .arg(&dmg)
                .arg(&hfs)
                .args(["-k", keys.rootfs_key.trim()])
                .stdout(Stdio::null()),
            "Read restore filesystem",
            stop,
            || {},
        )?;
        let hfs_owners = read_hfs_owners(&hfs).unwrap_or_default();
        progress.update("Mounting system volume", 0, None);
        let status = Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-readonly",
                "-nobrowse",
                "-noautoopen",
                "-owners",
                "off",
                "-quiet",
                "-imagekey",
                "diskimage-class=CRawDiskImage",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(&hfs)
            .status()?;
        ensure!(status.success(), "could not mount read-only iOS filesystem");
        report("Preparing and indexing local iOS system files…".into());
        generate_system_pack(
            release,
            &mount,
            &hfs_owners,
            &devtree,
            &cache,
            &pending,
            stop,
            progress,
        )?;
        Ok(())
    })();
    detach(&mount)?;
    for f in [&dmg, &hfs] {
        if f.exists() {
            fs::remove_file(f)?;
        }
    }
    let _ = fs::remove_dir(&mount);
    if result.is_err() && pending.exists() {
        let _ = fs::remove_file(&pending);
    }
    result?;
    fs::rename(pending, &system)?;
    report(format!(
        "iOS {} installed. Cached IPSW kept in {}.",
        release.version,
        Release::ipsw_dir(storage).display()
    ));
    Ok(File::open(system)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("alumina-fw-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn storage_layout_separates_ipsw_systems_and_volumes() {
        let root = Path::new("/tmp/alumina-root");
        assert_eq!(IOS_613.ipsw_name(), "iPhone4,1_6.1.3_10B329_Restore.ipsw");
        assert_eq!(
            IOS_613.ipsw_path(root),
            PathBuf::from("/tmp/alumina-root/ipsw/iPhone4,1_6.1.3_10B329_Restore.ipsw")
        );
        assert_eq!(
            IOS_613.system_dir(root),
            PathBuf::from("/tmp/alumina-root/systems/iPhone4,1-10B329")
        );
        assert_eq!(
            IOS_613.volume_dir(root),
            PathBuf::from("/tmp/alumina-root/volumes/iPhone4,1-10B329")
        );
    }

    #[test]
    fn find_cached_ipsw_matches_canonical_and_renamed_files_by_hash() -> Result<()> {
        let root = temp_dir("ipsw-cache");
        let result = (|| -> Result<()> {
            let payload = b"sample-ipsw-bytes";
            let hash = format!("{:x}", Sha256::digest(payload));
            let release = Release {
                device: Device::IPhone4_1,
                version: "6.1.3",
                build: "10B329",
                url: "https://example.invalid/iPhone4,1_6.1.3_10B329_Restore.ipsw",
                ipsw_bytes: payload.len() as u64,
                ipsw_hash: Box::leak(hash.into_boxed_str()),
                member: "",
                devtree_member: "",
            };
            let ipsw_dir = Release::ipsw_dir(&root);
            fs::create_dir_all(&ipsw_dir)?;
            let stop = AtomicBool::new(false);
            let progress = Monitor::default();
            assert_eq!(find_cached_ipsw(&release, &ipsw_dir, &stop, &progress)?, None);

            let wrong = ipsw_dir.join("wrong.ipsw");
            fs::write(&wrong, b"wrong-ipsw-bytes!")?;
            assert_eq!(find_cached_ipsw(&release, &ipsw_dir, &stop, &progress)?, None);

            let renamed = ipsw_dir.join("10B329.ipsw");
            fs::write(&renamed, payload)?;
            assert!(release.has_cached_ipsw(&root));
            assert_eq!(
                find_cached_ipsw(&release, &ipsw_dir, &stop, &progress)?,
                Some(renamed)
            );

            let canonical = release.ipsw_path(&root);
            fs::write(&canonical, payload)?;
            assert_eq!(
                find_cached_ipsw(&release, &ipsw_dir, &stop, &progress)?,
                Some(canonical)
            );
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn migrate_legacy_moves_files_without_overwriting_existing_targets() -> Result<()> {
        let root = temp_dir("migrate");
        let result = (|| -> Result<()> {
            let legacy = root.join("legacy");
            let target = root.join("alumina");
            let old_50 = legacy.join("iPhone4,1-9A334");
            let old_613 = legacy.join("iPhone4,1-10B329");
            fs::create_dir_all(&old_50)?;
            fs::create_dir_all(&old_613)?;
            fs::write(legacy.join("settings.json"), r#"{"offline_baseband":true}"#)?;
            fs::write(legacy.join("selected-build"), "10B329")?;
            fs::write(old_50.join("system.raw"), b"sys-50")?;
            fs::write(old_50.join("user-volume.bin"), b"vol-50")?;
            fs::write(old_613.join("system.raw"), b"old-613")?;
            fs::write(old_613.join("restore.ipsw.part"), b"part-613")?;

            let existing_613 = IOS_613.system_dir(&target).join("system.raw");
            fs::create_dir_all(existing_613.parent().unwrap())?;
            fs::write(&existing_613, b"new-613")?;

            migrate_legacy(&legacy, &target)?;

            assert_eq!(
                fs::read_to_string(target.join("settings.json"))?,
                r#"{"offline_baseband":true}"#
            );
            assert_eq!(fs::read_to_string(target.join("selected-build"))?, "10B329");
            assert_eq!(fs::read(IOS_50.system_dir(&target).join("system.raw"))?, b"sys-50");
            assert_eq!(
                fs::read(IOS_50.volume_dir(&target).join("user-volume.bin"))?,
                b"vol-50"
            );
            assert_eq!(fs::read(&existing_613)?, b"new-613");
            assert_eq!(
                fs::read(Release::ipsw_dir(&target).join(format!("{}.part", IOS_613.ipsw_name())))?,
                b"part-613"
            );
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn parse_firmware_keys_accepts_wikiproxy_and_cached_formats() -> Result<()> {
        let wiki = br#"{
            "identifier": "iPhone4,1",
            "buildid": "10B329",
            "keys": [
                {"image": "RootFS", "filename": "048-2613-005.dmg", "key": "deadbeef"},
                {"image": "DeviceTree", "filename": "DeviceTree.n94ap.img3", "iv": "00112233", "key": "44556677"}
            ]
        }"#;
        let parsed = parse_firmware_keys(wiki)?;
        assert_eq!(parsed.rootfs_key, "deadbeef");
        assert_eq!(parsed.devtree_iv, "00112233");
        assert_eq!(parsed.devtree_key, "44556677");

        let cached = br#"{"rootfs_key":"aa","devtree_iv":"bb","devtree_key":"cc"}"#;
        let parsed2 = parse_firmware_keys(cached)?;
        assert_eq!(parsed2.rootfs_key, "aa");
        assert_eq!(parsed2.devtree_iv, "bb");
        assert_eq!(parsed2.devtree_key, "cc");
        Ok(())
    }

    #[test]
    fn img3_extract_data_tag_reads_atad_payload() -> Result<()> {
        let mut img3 = Vec::new();
        img3.extend_from_slice(b"3gmI");
        img3.extend_from_slice(&[0u8; 16]);
        // EPYT tag: total=16, data_len=4
        img3.extend_from_slice(b"EPYT");
        img3.extend_from_slice(&16u32.to_le_bytes());
        img3.extend_from_slice(&4u32.to_le_bytes());
        img3.extend_from_slice(b"ertd");
        // ATAD tag: total=28, data_len=10, padded=16
        img3.extend_from_slice(b"ATAD");
        img3.extend_from_slice(&28u32.to_le_bytes());
        img3.extend_from_slice(&10u32.to_le_bytes());
        img3.extend_from_slice(&[0xABu8; 16]);

        let (payload, len) = img3_extract_data_tag(&img3)?;
        assert_eq!(len, 10);
        assert_eq!(payload, &[0xABu8; 16]);
        Ok(())
    }

    #[test]
    fn generate_system_pack_writes_verifiable_runtime_manifest() -> Result<()> {
        let root = temp_dir("gen-pack");
        let result = (|| -> Result<()> {
            let mount = root.join("mount");
            let cache = root.join("cache");
            fs::create_dir_all(mount.join("System/Library/LaunchDaemons"))?;
            fs::create_dir_all(&cache)?;
            fs::write(mount.join("hello.txt"), b"hello-ios")?;
            fs::write(
                mount.join("System/Library/LaunchDaemons/com.apple.SpringBoard.plist"),
                b"<plist/>",
            )?;
            let system_pending = cache.join("system.pending");
            let stop = AtomicBool::new(false);
            let progress = Monitor::default();
            let (bytes, hash) = generate_system_pack(
                &IOS_613,
                &mount,
                &HashMap::new(),
                b"dummy-devtree",
                &cache,
                &system_pending,
                &stop,
                &progress,
            )?;
            assert_eq!(bytes, 17);
            assert_eq!(hash.len(), 64);
            fs::rename(&system_pending, cache.join("system.raw"))?;
            assert!(verify_installed_system(
                &cache,
                &cache.join("system.raw"),
                &progress,
                &stop
            )?);
            assert!(cache.join("index.json").is_file());
            assert!(cache.join("initial.raw").is_file());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn the_interface_offers_only_accepted_releases_and_always_the_default() {
        for device in Device::ALL {
            let offered: Vec<_> = Release::offered(device).map(Release::selected_id).collect();
            assert!(!offered.is_empty(), "{device:?} should be offered once accepted");
            assert!(offered.contains(&Release::default_for_device(device).unwrap().selected_id()), "{device:?}");
            for pending in UNDER_ACCEPTANCE { assert!(!offered.contains(&pending.selected_id())); }
        }
        assert!(Release::find_by_device_and_version(Device::IPhone3_1, "5.0").is_some(), "the command line still reaches it");
        for device in [Device::IPhone3_1, Device::IPhone3_2, Device::IPhone3_3, Device::IPhone5_1, Device::IPhone5_2, Device::IPod5_1] {
            assert!(Release::offered(device).any(|release| release.version == "6.0"), "{device:?} 6.0 is accepted");
        }
    }

    #[test]
    fn ipod5_1_has_its_own_releases_and_no_baseband() {
        for (version, build) in [("6.0", "10A406"), ("6.1.3", "10B329")] {
            let ipod = Release::find_by_device_and_version(Device::IPod5_1, version).expect("iPod5,1 release");
            assert_eq!(ipod.selected_id(), format!("iPod5,1-{build}"));
            assert!(std::ptr::eq(Release::find(&ipod.selected_id()).unwrap(), ipod));
            assert!(ipod.url.contains("/iPod5,1_") && ipod.devtree_member.contains("n78ap"));
            assert!(!ipod.offline_baseband_default());
        }
        assert_eq!(Release::for_device(Device::IPod5_1).count(), 2, "iOS 5 never shipped for this model");
        assert_eq!(Release::offered(Device::IPod5_1).count(), 2, "accepted and offered in the UI");
        assert_eq!(Device::IPod5_1.board(false), "N78AP");
        assert!(!Device::IPod5_1.has_baseband());
        assert_eq!(Release::find("10B329").unwrap().device, Device::IPhone4_1, "a bare build still means the iPhone 4s");
    }

    #[test]
    fn iphone3_1_10b329_is_isolated_from_iphone4_1_10b329() {
        let i4 = Release::find("iPhone3,1-10B329").expect("iPhone3,1-10B329 release");
        let i4s = Release::find("iPhone4,1-10B329").expect("iPhone4,1-10B329 release");
        let bare = Release::find("10B329").expect("bare 10B329 resolves to iPhone4,1");
        assert_eq!(i4.device, Device::IPhone3_1);
        assert_eq!(i4s.device, Device::IPhone4_1);
        assert_eq!(bare.device, Device::IPhone4_1);
        assert_eq!(i4.device.board(false), "N90AP");
        assert_eq!(i4s.device.board(false), "N94AP");
        assert!(!i4.offline_baseband_default(), "iPhone3,1 starts its virtual baseband only on request");
        assert!(i4s.offline_baseband_default(), "iPhone4,1 10B329 keeps offline baseband default");
        assert!(!IOS_50.offline_baseband_default(), "iPhone4,1 5.0 keeps offline baseband off by default");
        assert!(!IOS_511.offline_baseband_default(), "iPhone4,1 5.1.1 keeps offline baseband off by default");
        assert!(!IPOD4_613.offline_baseband_default(), "iPod4,1 has no baseband");
        assert_eq!(Release::find_by_device_and_version(Device::IPhone3_1, "6.1.3").unwrap().selected_id(), "iPhone3,1-10B329");
    }

    #[test]
    fn iphone3_2_10b329_is_isolated_from_iphone4_1_and_iphone3_1_10b329() {
        let i32 = Release::find("iPhone3,2-10B329").expect("iPhone3,2-10B329 release");
        let i31 = Release::find("iPhone3,1-10B329").expect("iPhone3,1-10B329 release");
        let i4s = Release::find("iPhone4,1-10B329").expect("iPhone4,1-10B329 release");
        assert_eq!(i32.device, Device::IPhone3_2);
        assert_eq!(i32.device.board(false), "N90bAP");
        assert!(i32.device.is_ice3_baseband());
        assert!(!i4s.device.is_ice3_baseband());
        assert!(!i32.offline_baseband_default(), "iPhone3,2 starts its virtual baseband only on request");
        assert_eq!(Release::find_by_device_and_version(Device::IPhone3_2, "6.1.3").unwrap().selected_id(), "iPhone3,2-10B329");
        assert_ne!(i32.url, i31.url);
        assert_ne!(i32.url, i4s.url);
    }

    #[test]
    fn iphone3_3_10b329_is_isolated_from_all_other_10b329_devices() {
        let i33 = Release::find("iPhone3,3-10B329").expect("iPhone3,3-10B329 release");
        let i32 = Release::find("iPhone3,2-10B329").expect("iPhone3,2-10B329 release");
        let i31 = Release::find("iPhone3,1-10B329").expect("iPhone3,1-10B329 release");
        let i4s = Release::find("iPhone4,1-10B329").expect("iPhone4,1-10B329 release");
        let bare = Release::find("10B329").expect("bare 10B329 resolves to iPhone4,1");
        assert_eq!(i33.device, Device::IPhone3_3);
        assert_eq!(i33.device.board(false), "N92AP");
        assert_eq!(i33.device.board(true), "N92DEV");
        assert!(i33.device.has_baseband());
        assert!(i33.device.is_phoenix_baseband());
        assert!(!i33.device.is_ice3_baseband(), "iPhone3,3 (Phoenix CDMA) must never match ICE3 predicate");
        assert!(!i31.device.is_phoenix_baseband());
        assert!(!i32.device.is_phoenix_baseband());
        assert!(!i4s.device.is_phoenix_baseband());
        assert!(!i33.offline_baseband_default(), "iPhone3,3 starts its virtual baseband only on request");
        assert_eq!(bare.device, Device::IPhone4_1);
        assert_eq!(Release::find_by_device_and_version(Device::IPhone3_3, "6.1.3").unwrap().selected_id(), "iPhone3,3-10B329");
        assert_ne!(i33.url, i31.url);
        assert_ne!(i33.url, i32.url);
        assert_ne!(i33.url, i4s.url);
    }
}
