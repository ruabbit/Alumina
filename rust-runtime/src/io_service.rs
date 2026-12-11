use crate::{
    display::{BGRA, HEIGHT, WIDTH},
    iokit::{mig_string, xml_data},
    machine::Machine,
    macho::word,
};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub(crate) const DEVICE_UUID: [u8; 16] = [
    0x7e, 0x11, 0xa1, 0xde, 0x00, 0x05, 0x4e, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
];
const BAD: u32 = 0xe00002c2;
const ABSENT: u32 = 0xe00002c0;
const UNSUPPORTED: u32 = 0xe00002c7;
const NOT_PRIVILEGED: u32 = 0xe00002c1;
const NO_SPACE: u32 = 0xe00002db;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    Root,
    Platform,
    Arm,
    Panel,
    Scaler,
    Surfaces,
    Tv,
    Resources,
    Power,
    Battery,
    KeyStore,
    Hsic,
    Wlan,
    Uart3,
    Bluetooth,
    MobileFileIntegrity,
    BasebandProvider,
    BasebandN94,
    IpAppender,
    HsicBaseband,
    UsbArbitrator,
    ModemPort,
    ModemUsb,
    ModemIf3,
    ModemIf5,
    ModemIf7,
    ModemIf9,
    AudioCodec,
    EmbeddedCodec,
    Voice,
    BasebandVoice,
    BasebandAudio,
    CameraIsp,
    WifiController,
    WifiInterface,
    NetworkStack,
    ModemIf0,
    ModemIf1,
    ModemIf2,
    ModemIf4,
    ModemIf6,
    ModemIf8,
    ModemIf10,
    ModemIf11,
    ModemIf12,
    TrekDownloadDevice,
    TrekDownloadInterface,
}
  const NODES: [Service; 47] = [
    Service::Root,
    Service::Platform,
    Service::Arm,
    Service::Panel,
    Service::Scaler,
    Service::Surfaces,
    Service::Tv,
    Service::Resources,
    Service::Power,
    Service::Battery,
    Service::KeyStore, Service::Hsic, Service::Wlan, Service::Uart3, Service::Bluetooth,
    Service::MobileFileIntegrity, Service::BasebandProvider, Service::BasebandN94, Service::IpAppender, Service::HsicBaseband,
    Service::UsbArbitrator,
    Service::ModemPort, Service::ModemUsb, Service::ModemIf0, Service::ModemIf1, Service::ModemIf2, Service::ModemIf3, Service::ModemIf4, Service::ModemIf5, Service::ModemIf6, Service::ModemIf7, Service::ModemIf8, Service::ModemIf9, Service::ModemIf10, Service::ModemIf11, Service::ModemIf12, Service::TrekDownloadDevice, Service::TrekDownloadInterface, Service::AudioCodec, Service::EmbeddedCodec, Service::Voice, Service::BasebandVoice, Service::BasebandAudio, Service::CameraIsp, Service::WifiController, Service::WifiInterface, Service::NetworkStack,
];
impl Service {
    fn modem_interface(self) -> Option<u8> {
        Some(match self {
            Self::ModemIf0 | Self::TrekDownloadInterface => 0,
            Self::ModemIf1 => 1,
            Self::ModemIf2 => 2,
            Self::ModemIf3 => 3,
            Self::ModemIf4 => 4,
            Self::ModemIf5 => 5,
            Self::ModemIf6 => 6,
            Self::ModemIf7 => 7,
            Self::ModemIf8 => 8,
            Self::ModemIf9 => 9,
            Self::ModemIf10 => 10,
            Self::ModemIf11 => 11,
            Self::ModemIf12 => 12,
            _ => return None,
        })
    }
    fn download(self) -> bool { matches!(self, Self::TrekDownloadDevice | Self::TrekDownloadInterface) }
    fn modem_function(self) -> bool { self.class() == "IOUSBDevice" || self.modem_interface().is_some() }
    fn audio_uid(self) -> Option<&'static str> { Some(match self { Self::EmbeddedCodec=>"Codec",Self::AudioCodec=>"HighlandPark",Self::Voice=>"Voice",Self::BasebandVoice=>"Baseband Voice",Self::BasebandAudio=>"Baseband",_=>return None }) }
    fn audio(self) -> bool { self.audio_uid().is_some() }
    pub(crate) fn tree_path(self, tree: &crate::iokit::DeviceTree) -> Option<&'static str> {
        // N94 moved its HSIC children under usb-ehci in the iOS 6 restore tree;
        // iOS 5 still has an empty usb-ehci node alongside top-level /hsic.
        let integrated = tree
            .find("IODeviceTree:/arm-io/usb-complex/usb-ehci/hsic-baseband")
            .is_some()
            || tree.find("IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan").is_some();
        let sdio_wlan = !integrated && tree.find("IODeviceTree:/arm-io/sdio").is_some();
        let uart1 = tree.find("IODeviceTree:/arm-io/uart3").is_none()
            && tree.find("IODeviceTree:/arm-io/uart1").is_some();
        Some(match self {
            Self::Hsic if integrated => "IODeviceTree:/arm-io/usb-complex/usb-ehci",
            Self::Wlan if integrated => "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan",
            Self::Wlan if sdio_wlan => "IODeviceTree:/arm-io/sdio",
            Self::HsicBaseband | Self::ModemPort if integrated => "IODeviceTree:/arm-io/usb-complex/usb-ehci/hsic-baseband",
            Self::Platform => "IODeviceTree:/",
            Self::Arm => "IODeviceTree:/arm-io",
            Self::CameraIsp => "IODeviceTree:/arm-io/isp",
            Self::HsicBaseband => "IODeviceTree:/hsic/hsic-baseband",
            Self::BasebandProvider => "IODeviceTree:/baseband",
            Self::UsbArbitrator => "IODeviceTree:/arm-io/usb-complex",
            Self::Hsic => "IODeviceTree:/hsic", Self::Wlan => "IODeviceTree:/hsic/wlan",
            Self::Uart3 if uart1 => "IODeviceTree:/arm-io/uart1",
            Self::Bluetooth if uart1 => "IODeviceTree:/arm-io/uart1/bluetooth",
            Self::Uart3 => "IODeviceTree:/arm-io/uart3", Self::Bluetooth => "IODeviceTree:/arm-io/uart3/bluetooth",
            _ => return None,
        })
    }
    fn is_h3_isp(tree: &crate::iokit::DeviceTree) -> bool {
        tree.find("IODeviceTree:/arm-io/isp")
            .and_then(|n| tree.property(n, "compatible", false))
            .is_some_and(|bytes| bytes.split(|b| *b == 0).any(|s| s == b"isp,s5l8930x"))
    }
    fn class_in(self, tree: &crate::iokit::DeviceTree) -> &'static str {
        if self == Self::CameraIsp && Self::is_h3_isp(tree) {
            return "AppleH3CamIn";
        }
        self.class()
    }
    fn name_in(self, tree: &crate::iokit::DeviceTree) -> &'static str {
        match self {
            Self::Wlan if self.tree_path(tree) == Some("IODeviceTree:/arm-io/sdio") => "sdio",
            Self::Uart3 if self.tree_path(tree) == Some("IODeviceTree:/arm-io/uart1") => "uart1",
            Self::CameraIsp if Self::is_h3_isp(tree) => "AppleH3CamIn",
            _ => self.name(),
        }
    }
    fn parent_in(self, tree: &crate::iokit::DeviceTree) -> Option<Self> {
        if self == Self::Wlan && self.tree_path(tree) == Some("IODeviceTree:/arm-io/sdio") {
            return Some(Self::Arm);
        }
        self.parent()
    }
    fn path_in(self, tree: &crate::iokit::DeviceTree) -> String {
        let mut parts = Vec::new();
        let mut current = self;
        while let Some(parent) = current.parent_in(tree) {
            parts.push(current.name_in(tree));
            current = parent;
        }
        parts.reverse();
        format!("IOService:/{}", parts.join("/"))
    }
    fn property_in(self, tree: &crate::iokit::DeviceTree, key: &str) -> Option<Value> {
        if self == Self::CameraIsp && Self::is_h3_isp(tree) {
            match key {
                "IOClass" | "name" => return Some(json!("AppleH3CamIn")),
                "IONameMatch" | "IONameMatched" => return Some(json!("isp,s5l8930x")),
                "CFBundleIdentifier" => return Some(json!("com.apple.driver.AppleH3CameraInterface")),
                _ => {}
            }
        }
        if key == "name" {
            return Some(json!(self.name_in(tree)));
        }
        self.property(key)
    }
    fn present(self, tree: &crate::iokit::DeviceTree, modem_boot_requested: bool, offline: bool, ios6: bool, download: bool) -> bool {
        if self.modem_function() && self.download() != download { return false; }
        if self == Self::NetworkStack { return ios6; }
        // iOS 6 CommCenter enables baseband USB enumeration through the
        // arbitrator that sits under usb-complex, before any QMI traffic.
        if self == Self::UsbArbitrator { return ios6 && Self::UsbArbitrator.tree_path(tree).and_then(|path| tree.find(path)).is_some(); }
        if matches!(self, Self::WifiController | Self::WifiInterface) { return Self::Wlan.tree_path(tree).and_then(|path| tree.find(path)).is_some(); }
        // CommCenter opens this local driver during migration, even with no SIM.
        if self == Self::IpAppender { return offline || ios6; }
        // The HSIC port and its counters exist even without an enumerated modem.
        if ios6 && self == Self::ModemPort { return Self::HsicBaseband.tree_path(tree).and_then(|path| tree.find(path)).is_some(); }
        if !offline && (self.modem_interface().is_some() || matches!(self, Self::ModemPort | Self::ModemUsb | Self::TrekDownloadDevice | Self::HsicBaseband)) { return false; }
        if self.modem_interface().is_some() || matches!(self, Self::ModemPort | Self::ModemUsb | Self::TrekDownloadDevice) {
            return modem_boot_requested && Self::HsicBaseband.tree_path(tree).and_then(|path| tree.find(path)).is_some();
        }
        if matches!(self, Self::BasebandProvider | Self::BasebandN94) {
            if !offline && !cfg!(target_os="macos") { return false; }
            return tree.find("IODeviceTree:/baseband").and_then(|n| tree.property(n, "compatible", false))
                .is_some_and(|bytes| bytes.split(|b| *b == 0).any(|s| s == b"baseband,n94"));
        }
        if matches!(self, Self::AudioCodec | Self::BasebandVoice | Self::BasebandAudio) {
            return tree.find("IODeviceTree:/baseband").is_some();
        }
        matches!(self, Self::Platform | Self::Arm) || self.tree_path(tree).is_none_or(|path| tree.find(path).is_some())
    }
    fn class(self) -> &'static str {
        match self {
            Self::NetworkStack => "IONetworkStack",
            Self::BasebandN94 => "AppleBasebandN94",
            Self::UsbArbitrator => "AppleS5L8930XUSBArbitrator",
            Self::WifiController => "IO80211Controller",
            Self::WifiInterface => "IO80211Interface",
            Self::IpAppender => "AppleIPAppender",
            Self::HsicBaseband => "AppleUSBHSICDevice",
            Self::ModemPort => "AppleUSBHSICPort",
            Self::ModemUsb | Self::TrekDownloadDevice => "IOUSBDevice",
            Self::TrekDownloadInterface | Self::ModemIf0 | Self::ModemIf1 | Self::ModemIf2 | Self::ModemIf3 | Self::ModemIf4 | Self::ModemIf5 | Self::ModemIf6 | Self::ModemIf7 | Self::ModemIf8 | Self::ModemIf9 | Self::ModemIf10 | Self::ModemIf11 | Self::ModemIf12 => "IOUSBInterface",
            Self::BasebandProvider => "IOPlatformDevice",
            Self::Root => "IORegistryEntry",
            Self::Platform => "IOPlatformExpertDevice",
            Self::Hsic | Self::Wlan | Self::Uart3 | Self::Bluetooth | Self::Arm => "IOPlatformDevice",
            Self::AudioCodec => "HighlandParkAudioDevice",
            Self::CameraIsp => "AppleH4CamIn",
            Self::EmbeddedCodec => "AppleEmbeddedAudioDevice",
            Self::Voice | Self::BasebandVoice => "AppleSecondaryAudio",
            Self::BasebandAudio => "AppleBasebandAudio",
            Self::Panel => "AppleCLCD",
            Self::Scaler => "AppleM2ScalerCSCDriver",
            Self::Surfaces => "IOSurfaceRoot",
            Self::Tv => "AppleRGBOUT",
            Self::Resources => "IOResources",
            Self::Power => "IOPMrootDomain",
            Self::Battery => "AppleARMPMUCharger",
            Self::KeyStore => "AppleKeyStore",
            Self::MobileFileIntegrity => "AppleMobileFileIntegrity",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Voice => "Voice", Self::BasebandVoice=>"Baseband Voice",
            Self::HsicBaseband => "hsic-baseband",
            Self::WifiInterface => "en0",
            Self::ModemPort => "hsic-baseband@1200000",
            Self::TrekDownloadDevice | Self::ModemUsb => "Qualcomm CDMA Technologies MSM@1200000",
            interface if interface.modem_interface().is_some() => {
                const NAMES: [&str; 13] = [
                    "IOUSBInterface@0", "IOUSBInterface@1", "IOUSBInterface@2", "IOUSBInterface@3",
                    "IOUSBInterface@4", "IOUSBInterface@5", "IOUSBInterface@6", "IOUSBInterface@7",
                    "IOUSBInterface@8", "IOUSBInterface@9", "IOUSBInterface@a", "IOUSBInterface@b", "IOUSBInterface@c",
                ];
                NAMES[usize::from(interface.modem_interface().unwrap())]
            }

            Self::BasebandProvider => "baseband",
            Self::UsbArbitrator => "usb-complex@F108000",
            Self::Root => "Root",
            Self::Hsic => "hsic", Self::Wlan => "wlan", Self::Uart3 => "uart3", Self::Bluetooth => "bluetooth",
            Self::Arm => "arm-io",
            Self::Surfaces => "IOCoreSurfaceRoot",
            Self::Platform => "Platform",
            _ => self.class(),
        }
    }
    fn parent(self) -> Option<Self> {
        Some(match self {
            Self::Root => return None,
            Self::Platform | Self::Surfaces | Self::Resources => Self::Root,
            Self::Arm | Self::Hsic => Self::Platform,
            Self::WifiInterface => Self::WifiController,
            Self::WifiController => Self::Wlan,
            Self::HsicBaseband => Self::Hsic,
            Self::TrekDownloadInterface => Self::TrekDownloadDevice,
            Self::ModemUsb | Self::TrekDownloadDevice => Self::ModemPort,
            Self::ModemPort => Self::Hsic,
            interface if interface.modem_interface().is_some() => Self::ModemUsb,
            Self::IpAppender => Self::Resources,
            Self::BasebandN94 => Self::BasebandProvider,
            Self::BasebandProvider => Self::Platform,
            Self::UsbArbitrator => Self::Platform,
            Self::Wlan => Self::Hsic, Self::Bluetooth => Self::Uart3,
            Self::Power | Self::KeyStore | Self::MobileFileIntegrity | Self::NetworkStack => Self::Resources,
            _ => Self::Arm,
        })
    }
    fn conforms(self, class: &str) -> bool {
        self.audio() && matches!(class,"IOAudio2Device"|"AppleARMDMAAudioDevice"|"AppleARMIISAudioDevice") || self.class() == class
            || self == Self::CameraIsp && class == "AppleH3CamIn"
            || self == Self::WifiInterface && matches!(class, "IONetworkInterface" | "IOEthernetInterface")
            || self == Self::WifiController && matches!(class, "IONetworkController" | "IOEthernetController")
            || matches!(class, "IOObject" | "IORegistryEntry")
            || class == "IOService" && self != Self::Root
            || self == Self::UsbArbitrator && matches!(class, "AppleS5L8930XUSBArbitrator" | "AppleEmbeddedUSBArbitrator" | "AppleARMIODevice")
            || self == Self::BasebandN94 && matches!(class, "AppleBaseband" | "AppleBasebandN92" | "AppleBasebandJ2")
            || class == "IOMobileFramebuffer" && matches!(self, Self::Panel | Self::Tv)
            || class == "IOPMPowerSource" && self == Self::Battery
    }
    fn property(self, key: &str) -> Option<Value> {
        if self.download() && key == "idProduct" { return Some(json!(0x9008)); }
        if self == Self::TrekDownloadDevice && key != "IORegistryEntryID" { return Self::ModemUsb.property(key); }
        if let Some(uid)=self.audio_uid() {
            static AUDIO:std::sync::OnceLock<Value>=std::sync::OnceLock::new();
            if let Some(v)=AUDIO.get_or_init(||serde_json::from_str(include_str!("../audio-devices.json")).unwrap())[uid].get(key){return Some(v.clone());}
        }
        if let Some(number) = self.modem_interface() {
            let (class, subclass, protocol, endpoints) = crate::modem_usb::interface_fields(number);
            let fields = [1478, 36865, 1, u32::from(number), class.into(), subclass.into(), protocol.into(), endpoints.into()];
            if key == "IOCFPlugInTypes" { return Some(json!({"2d9786c6-9ef3-11d4-ad51-000a27052861": "IOUSBFamily.kext/PlugIns/IOUSBLib.bundle"})); }
            let keys = ["idVendor", "idProduct", "bConfigurationValue", "bInterfaceNumber", "bInterfaceClass", "bInterfaceSubClass", "bInterfaceProtocol", "bNumEndpoints"];
            if let Some(i) = keys.iter().position(|k| *k == key) { return Some(json!(fields[i])); }
        }
        Some(match (self, key) {
            (Self::ModemPort, "port-statistics") => json!({
                "kPortStatRemoteWakeCount":0, "kPortStatEOF2ViolationCount":0,
                "kPortStatAddressFailureCount":0, "kPortStatEnumerationFailureCount":0,
                "kPortStatOverCurrentCount":0, "kPortStatConnectCount":0,
                "kPortStatPowerStateTime":{"kPowerStateOn":"0ms (0%)", "kPowerStateOff":"0ms (0%)", "kPowerStateSuspended":"0ms (0%)"}
            }),
            (Self::ModemUsb, "IOCFPlugInTypes") => json!({"9dc7b780-9ec0-11d4-a54f-000a27052861": "IOUSBFamily.kext/PlugIns/IOUSBLib.bundle"}),
            (Self::ModemUsb, "IOUserClientClass") => json!("IOUSBDeviceUserClientV2"),
            (Self::ModemUsb, "bNumConfigurations") => json!(1),
            (Self::ModemUsb, "bMaxPacketSize0") => json!(64),
            (Self::ModemUsb, "bDeviceClass" | "bDeviceSubClass" | "bDeviceProtocol" | "bcdDevice") => json!(0),
            (Self::ModemUsb, "Device Speed") => json!(2),
            (Self::ModemUsb, "USB Product Name") => json!("Qualcomm CDMA Technologies MSM"),
            (Self::ModemUsb, "idVendor") => json!(1478),
            (Self::ModemUsb, "idProduct") => json!(36865),
            (Self::WifiInterface, "BSD Name") => json!("en0"),
            (Self::WifiInterface, "IOInterfaceNamePrefix") => json!("en"),
            (Self::WifiInterface, "IOInterfaceType") => json!(6),
            (Self::WifiInterface, "IOInterfaceUnit") => json!(0),
            (Self::WifiInterface, "IOBuiltin" | "IOPrimaryInterface") => json!(false),
            (Self::WifiInterface, "IOInterfaceExtraFlags") => json!(0),
            (Self::WifiInterface, "IOInterfaceState") => json!(3),
            (Self::WifiController, "IOMACAddress") => {
                let link = crate::wireless::link();
                property(&xml_data(&link[11..]))?
            }
            (_, "IOClass") => json!(self.class()),
            (_, "IORegistryEntryID") => json!(self as u32 + 1),
            (_, "name") => json!(self.name()),
            (Self::MobileFileIntegrity, "IOProviderClass") => json!("IOResources"),
            (Self::MobileFileIntegrity, "CFBundleIdentifier") => json!("com.apple.driver.AppleMobileFileIntegrity"),
            (Self::MobileFileIntegrity, "IOResourceMatch") => json!("IOBSD"),
            (Self::MobileFileIntegrity, "IOUserClientClass") => json!("AppleMobileFileIntegrityUserClient"),
            (Self::BasebandN94, "IOProviderClass") => json!("IOService"),
            (Self::IpAppender, "IOProviderClass") => json!("IOResources"),
            (Self::IpAppender, "IOUserClientClass") => json!("AppleIPAppenderUserClient"),
            (Self::IpAppender, "CFBundleIdentifier") => json!("com.apple.driver.AppleIPAppender"),
            (Self::BasebandN94, "IONameMatch") => json!("baseband"),
            // TelephonyBasebandGetMaximumBootupTime reads a CFData of at least
            // 24 bytes from the "baseband" service; +8 is maxBootupTime in ms.
            // The 36-byte blob is the retail iPhone4,1 value (9B206 readback).
            (Self::BasebandProvider, "config") => {
                let bytes: Vec<u8> = [131u32, 375, 13_500, 1000, 100, 100, 131, 37, 20]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect();
                json!({"$data": String::from_utf8(crate::iokit::base64(&bytes)).expect("base64 is ASCII")})
            }
            (Self::UsbArbitrator, "IOProviderClass") => json!("AppleARMIODevice"),
            (Self::UsbArbitrator, "IONameMatch" | "IONameMatched") => json!("usb-complex,s5l8930x"),
            (Self::UsbArbitrator, "CFBundleIdentifier") => json!("com.apple.driver.AppleS5L8930XUSB"),
            (Self::UsbArbitrator, "IOMatchCategory") => json!("IODefaultMatchCategory"),
            (Self::BasebandN94, "IOUserClientClass") => json!("AppleBasebandUserClient"),
            (Self::BasebandN94, "CFBundleIdentifier") => json!("com.apple.driver.AppleBasebandN94"),
            (Self::CameraIsp,"IONameMatch"|"IONameMatched")=>json!("isp,s5l8940x"),
            (Self::CameraIsp,"IOProviderClass")=>json!("AppleARMIODevice"),
            (Self::CameraIsp,"CFBundleIdentifier")=>json!("com.apple.driver.AppleH4CameraInterface"),
            (Self::CameraIsp,"FirmwareLoaded"|"BackCameraActive"|"FrontCameraActive")=>json!(false),
            (Self::Panel, "DisplayWidth") => json!(WIDTH),
            (Self::Panel, "DisplayHeight") => json!(HEIGHT),
            (Self::Panel, "DisplayPipePlaneBaseAlignment") => json!({
                "PlaneBaseAlignmentLinear": 64, "PlaneBaseAlignmentTiled": 4096
            }),
            (Self::Panel, "DisplayPipeStrideRequirements") => json!({
                "StrideLinearHorizontal": 64, "StrideLinearVertical": 1,
                "StrideTiledHorizontal": 256, "StrideTiledVertical": 16
            }),
            (Self::Panel, "IOMFBMaxSrcPixels") => json!(1228800),
            (Self::Panel | Self::Tv, "IOMFBDisplayRefresh") => json!(60),
            (Self::Panel, "backlight-control") => json!(true),
            (Self::Panel, "IOMFBSupportsYCBCR") | (Self::Panel | Self::Tv, "swap_notify_trace") => {
                json!(false)
            }
            (Self::Panel, "PerformanceStatistics") => json!({}),
            (Self::Battery, "CurrentCapacity" | "MaxCapacity") => json!(100),
            (Self::Battery, "BatteryInstalled" | "FullyCharged") => json!(true),
            (Self::Battery, "ExternalConnected" | "ExternalChargeCapable" | "IsCharging") => {
                json!(false)
            }
            (Self::Battery, "Voltage") => json!(4200),
            (Self::Battery, "DesignCapacity") => json!(1430),
            (Self::Battery, "CycleCount") => json!(1),
            _ => return None,
        })
    }
    fn properties(self, tree: &crate::iokit::DeviceTree, dynamic: &BTreeMap<(u32, String), Value>) -> Vec<u8> {
        const KEYS: &[&str] = &[
            "BSD Name", "IOInterfaceNamePrefix", "IOInterfaceType", "IOInterfaceUnit", "IOBuiltin", "IOPrimaryInterface", "IOMACAddress",
            "IOInterfaceExtraFlags", "IOInterfaceState",
            "IOClass",
            "IOProviderClass",
            "CFBundleIdentifier",
            "clock domain", "controls", "device UID", "device manufacturer", "input latency", "input safety offset", "input streams", "io buffer frame size", "output latency", "output safety offset", "output streams", "sample rate", "is running", "exclusive access owner",
            "IOResourceMatch",
            "IOUserClientClass",
            "IOCFPlugInTypes", "identifier", "port-statistics",
            "idVendor", "idProduct", "bConfigurationValue", "bInterfaceNumber", "bInterfaceClass", "bInterfaceSubClass", "bInterfaceProtocol", "bNumEndpoints",
            "bNumConfigurations", "bMaxPacketSize0", "bDeviceClass", "bDeviceSubClass", "bDeviceProtocol", "bcdDevice", "Device Speed", "USB Product Name",
            "IONameMatch",
            "IORegistryEntryID",
            "name",
            "DisplayWidth",
            "DisplayHeight",
            "DisplayPipePlaneBaseAlignment",
            "DisplayPipeStrideRequirements",
            "IOMFBMaxSrcPixels",
            "IOMFBDisplayRefresh",
            "backlight-control",
            "IOMFBSupportsYCBCR",
            "swap_notify_trace",
            "PerformanceStatistics",
            "CurrentCapacity",
            "MaxCapacity",
            "BatteryInstalled",
            "FullyCharged",
            "ExternalConnected",
            "ExternalChargeCapable",
            "IsCharging",
            "Voltage",
            "DesignCapacity",
            "CycleCount",
        ];
        let mut result = b"<dict>".to_vec();
        let mut emitted = std::collections::BTreeSet::new();
        for &key in KEYS {
            let override_val = dynamic.get(&(self as u32, key.to_owned()));
            let value = override_val.cloned().or_else(|| self.property_in(tree, key));
            let Some(value) = value else {
                continue;
            };
            emitted.insert(key);
            result.extend(format!("<key>{key}</key>").as_bytes());
            if key == "name" && override_val.is_none() {
                let mut name = self.name_in(tree).as_bytes().to_vec();
                name.push(0);
                let encoded = xml_data(&name);
                result.extend(encoded.strip_suffix(&[0]).unwrap_or(&encoded));
            } else {
                result.extend(serialize(&value).bytes());
            }
        }
        for ((service, key), v) in dynamic {
            if *service == self as u32 && !emitted.contains(key.as_str()) {
                result.extend(
                    format!(
                        "<key>{}</key>{}",
                        key.replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;"),
                        serialize(v)
                    )
                    .bytes(),
                );
            }
        }
        result.extend(b"</dict>\0");
        result
    }

    fn matches(self, dict: &Value, tree: &crate::iokit::DeviceTree) -> bool {
        let Some(dict) = dict.as_object() else {
            return false;
        };
        let mut criterion = false;
        for (k, v) in dict {
            match k.as_str() {
                "IOProviderClass" => {
                    criterion = true;
                    if !v.as_str().is_some_and(|s| self.conforms(s)) {
                        return false;
                    }
                }
                "IONameMatch" => {
                    criterion = true;
                    let name = self.name_in(tree);
                    if v.as_str() != Some(name)
                        && !v
                            .as_array()
                            .is_some_and(|a| a.iter().any(|s| s.as_str() == Some(name)))
                    {
                        return false;
                    }
                }
                "IORegistryEntryID" => {
                    criterion = true;
                    if self.property_in(tree, k).as_ref() != Some(v) {
                        return false;
                    }
                }
                "idVendor" | "idProduct" | "bConfigurationValue" | "bInterfaceNumber" | "bInterfaceClass" | "bInterfaceSubClass" | "bInterfaceProtocol" | "bNumEndpoints" | "BSD Name" => {
                    criterion = true;
                    if self.property_in(tree, k).as_ref() != Some(v) { return false; }
                }
                "IOPathMatch" => {
                    criterion = true;
                    if !v.as_str().is_some_and(|path| path == self.path_in(tree) || self.tree_path(tree) == Some(path)) { return false; }
                }
                "IOPropertyMatch" => {
                    criterion = true;
                    if !v.as_object().is_some_and(|p| {
                        p.iter()
                            .all(|(key, val)| {
                                let actual = self.property_in(tree, key).or_else(|| {
                                    let index = tree.find(self.tree_path(tree)?)?;
                                    property(&xml_data(tree.property(index, key, false)?))
                                });
                                actual.as_ref() == Some(val)
                            })
                    }) {
                        return false;
                    }
                }
                _ => {}
            }
        }
        criterion
    }
}
// MIG c_string fields have a four-byte offset, a byte count and word padding.
// Bytes outside the fields can contain arbitrary port names and padding.
fn matching_string(request: &[u8], at: usize, maximum: usize) -> Option<(&[u8], usize)> {
    let count = word(request, at + 4).ok()? as usize;
    if count == 0 || count > maximum { return None; }
    let data = request.get(at + 8..at + 8 + count)?;
    let end = at + 8 + count.next_multiple_of(4);
    request.get(..end)?;
    let string = data.strip_suffix(&[0])?;
    (!string.contains(&0)).then_some((string, end))
}

fn inline_matching(request: &[u8], notification: bool) -> Option<&[u8]> {
    let at = if notification {
        if word(request, 24).ok()? != 1 || *request.get(39)? != 0 { return None; }
        matching_string(request, 48, 128)?.1
    } else { 32 };
    Some(matching_string(request, at, 512)?.0)
}

fn property(buf: &[u8]) -> Option<Value> {
    let start = buf.iter().position(|c| *c == b'<')?;
    let buf = &buf[start..];
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    let s = std::str::from_utf8(&buf[..end]).ok()?.trim();
    let doc = roxmltree::Document::parse(s).ok()?;
    fn parse(node: roxmltree::Node<'_, '_>, depth: u32) -> Option<Value> {
        if depth > 64 {
            return None;
        }
        if let Some(id) = node.attribute("IDREF") {
            return parse(
                node.document()
                    .descendants()
                    .find(|n| n.attribute("ID") == Some(id))?,
                depth + 1,
            );
        }
        let mut children = node.children().filter(|n| n.is_element());
        let text = node.text().unwrap_or("");
        Some(match node.tag_name().name() {
            "plist" => return parse(children.next()?, depth + 1),
            "dict" => {
                let mut d = serde_json::Map::new();
                while let Some(k) = children.next() {
                    if !k.has_tag_name("key") {
                        return None;
                    }
                    d.insert(k.text()?.into(), parse(children.next()?, depth + 1)?);
                }
                Value::Object(d)
            }
            "array" => Value::Array(
                children
                    .map(|n| parse(n, depth + 1))
                    .collect::<Option<Vec<_>>>()?,
            ),
            "integer" => {
                let s = text.trim();
                let v = if let Some(s) = s.strip_prefix("0x") {
                    u64::from_str_radix(s, 16).ok()?
                } else {
                    s.parse().ok()?
                };
                json!(v)
            }
            "string" | "key" => json!(text),
            "true" => json!(true),
            "false" => json!(false),
            "data" => json!({"$data":text}),
            _ => return None,
        })
    }
    parse(doc.root_element(), 0)
}
fn serialize(value: &Value) -> String {
    match value {
        Value::Number(n) => format!("<integer>{n}</integer>"),
        Value::String(s) => format!(
            "<string>{}</string>",
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        ),
        Value::Bool(v) => format!("<{v}/>"),
        Value::Array(a) => format!(
            "<array>{}</array>",
            a.iter().map(serialize).collect::<String>()
        ),
        Value::Object(d) => {
            if let Some(Value::String(s)) = d.get("$data") {
                format!("<data>{s}</data>")
            } else {
                format!(
                    "<dict>{}</dict>",
                    d.iter()
                        .map(|(k, v)| format!(
                            "<key>{}</key>{}",
                            k.replace('&', "&amp;").replace('<', "&lt;"),
                            serialize(v)
                        ))
                        .collect::<String>()
                )
            }
        }
        _ => String::new(),
    }
}
fn trace_value(v: &Value, depth: u8) -> String {
    match v {
        Value::Bool(b) => format!("bool({b})"),
        Value::Number(n) => format!("int({n})"),
        Value::String(s) => {
            let shown: String = s.chars().take(64).collect();
            if s.chars().count() > 64 {
                format!("str(len={}, {shown:?}...)", s.len())
            } else {
                format!("str({shown:?})")
            }
        }
        Value::Object(d) if d.len() == 1 && d.get("$data").and_then(Value::as_str).is_some() => {
            let b64 = d["$data"].as_str().unwrap();
            let shown: String = b64.chars().take(64).collect();
            if b64.chars().count() > 64 {
                format!("data(b64_len={}, {shown:?}...)", b64.len())
            } else {
                format!("data({shown:?})")
            }
        }
        Value::Object(d) if depth >= 2 => format!("dict(len={})", d.len()),
        Value::Object(d) => {
            let items: Vec<_> = d
                .iter()
                .take(8)
                .map(|(k, val)| format!("{k}:{}", trace_value(val, depth + 1)))
                .collect();
            format!(
                "dict(len={}, {{{}{}}})",
                d.len(),
                items.join(", "),
                if d.len() > 8 { ", ..." } else { "" }
            )
        }
        Value::Array(a) if depth >= 2 => format!("array(len={})", a.len()),
        Value::Array(a) => {
            let items: Vec<_> = a.iter().take(8).map(|val| trace_value(val, depth + 1)).collect();
            format!(
                "array(len={}, [{}{}])",
                a.len(),
                items.join(", "),
                if a.len() > 8 { ", ..." } else { "" }
            )
        }
        Value::Null => "null".into(),
    }
}

fn is_modem_service(s: Service) -> bool {
    s.modem_interface().is_some() || matches!(
        s,
        Service::HsicBaseband
            | Service::ModemPort
            | Service::ModemUsb | Service::TrekDownloadDevice
            | Service::BasebandN94
            | Service::BasebandProvider
            | Service::UsbArbitrator
    )
}

fn loader_frame_digest(frame: &[u8]) -> u64 {
    frame.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[derive(Clone, Copy, Debug)]
enum RegistryEntry { Service(Service), DeviceTree(usize) }
#[derive(Clone)]
struct LateMatch {
    wake_port: u32,
    notification_type: u32,
    reference: [u32; 8],
    reference_count: usize,
    nodes: Vec<RegistryEntry>,
    armed: bool,
    replay: bool,
}
#[derive(Default, Clone)]
pub struct Devices {
    pub(crate) surface_maps:crate::display::SurfaceMappings,
    services: BTreeMap<u32, Service>,
    iterators: BTreeMap<u32, (Vec<RegistryEntry>, usize)>,
    late_matches: BTreeMap<u32, LateMatch>,
    // Subscribers present before the first offline modem boot, local to each task.
    boot_interests: BTreeMap<u32, (u32, u32, [u32; 8])>,
    clients: BTreeMap<u32, Client>,
    audio_owners: BTreeMap<u32,std::rc::Rc<AudioOwner>>,
}
struct AudioOwner { world:std::rc::Weak<crate::process::World>, node:u32, pid:u32 }
impl Drop for AudioOwner {
    fn drop(&mut self) {
        if let Some(world)=self.world.upgrade() {
            let key=(self.node,"exclusive access owner".to_string());
            let mut properties=world.service_properties.borrow_mut();
            if properties.get(&key).and_then(Value::as_u64)==Some(u64::from(self.pid)) {
                properties.remove(&key);
                properties.remove(&(self.node,"is running".to_string()));
            }
        }
    }
}
#[derive(Clone)]
struct AudioMapping { address:u32, data:crate::shared::Backing }
#[derive(Clone)]
struct AudioClock { start:u64, rate:u64, ring:u64, last_sample:Option<u64> }
#[derive(Default, Clone)]
struct Client {
    hsic_ready: bool,
    dormancy: [u32; 2],
    isp_open: bool,
    cameras: [crate::camera_isp::Channel; 2],
    isp_settings: BTreeMap<(u32,u16),Vec<u8>>,
    powered_channel: Option<u64>,
    audio_clock: Option<AudioClock>,
    audio_refcon: u32,
    audio_mappings: BTreeMap<u32,AudioMapping>,
    active_streams: std::collections::BTreeSet<u32>,
    modem_context: Vec<u8>,
    usb_token: Option<std::rc::Rc<()>>,
    usb_wake_port: Option<u32>,
    // Each USB interface has its own interrupt pipe and bulk-in queue.
    // CommCenter arms them independently, so a write on one interface must
    // not consume the interrupt read another interface armed.
    usb_reads: BTreeMap<u8, std::collections::VecDeque<UsbRead>>,
    usb_responses: BTreeMap<u8, std::collections::VecDeque<Vec<u8>>>,
    usb_notifications: BTreeMap<u8, usize>,
    // A bulk-in read submitted while the pipe is empty stays pending, as it
    // does on real hardware, and completes when the next reply arrives.
    // CommCenter's reader keeps a second read queued behind the one it is
    // waiting on (ATCommandStudio "queuing read"); refusing the second one
    // makes it trigger a fatal modem reset, so each interface keeps a FIFO of
    // pending reads and completes them in submission order.
    usb_bulk_pending: BTreeMap<u8, std::collections::VecDeque<UsbRead>>,
    traced_download_probe: bool,
    loader_reply: std::collections::VecDeque<u8>,
    sah: Option<crate::modem_usb::Sah>,
    modem: crate::modem_usb::Qmi,
    usb_idle_policy: Option<[u32; 2]>,
    node: Option<Service>,
    notification: BTreeMap<u32, u32>,
    surface_refs: BTreeMap<u32, (crate::display::Surface, u32)>,
    display_surface: Option<crate::display::Surface>,
    surface_uses: BTreeMap<u32, std::rc::Rc<SurfaceUse>>,
    vblank: Option<Vblank>,
    swap: u32,
}
struct SurfaceUse { surface:crate::display::Surface, count:std::cell::Cell<u32> }
impl SurfaceUse {
    fn adjust(&self, increment:bool)->bool {
        let at=self.surface.metadata+12;let mut buf=self.surface.header.borrow_mut();
        let total=u32::from_le_bytes(buf[at..at+4].try_into().unwrap());let count=self.count.get();
        let (Some(total),Some(count))=(if increment {total.checked_add(1)} else {total.checked_sub(1)},
            if increment {count.checked_add(1)} else {count.checked_sub(1)}) else{return false;};
        self.count.set(count);buf[at..at+4].copy_from_slice(&total.to_le_bytes());true
    }
}
impl Drop for SurfaceUse {
    fn drop(&mut self){let at=self.surface.metadata+12;let mut buf=self.surface.header.borrow_mut();
        let total=u32::from_le_bytes(buf[at..at+4].try_into().unwrap());
        buf[at..at+4].copy_from_slice(&total.saturating_sub(self.count.get()).to_le_bytes());}
}
#[derive(Clone)]
struct UsbRead {
    port: u32,
    callback: u32,
    context: u32,
    buffer: u32,
    capacity: u32,
}
impl UsbRead {
    fn completion(&self, result: u32, transferred: u32) -> Vec<u32> {
        // ARMv7 receives OSNotificationHeader with eight 32-bit references.
        vec![0, 72, 0, self.port, 0, 53, 8, 150, 0, self.callback, self.context,
            0, 0, 0, 0, 0, result, transferred]
    }
}
impl Machine {
    /// Copies queued responses into one bulk-in read, the way a real bulk
    /// pipe delivers every frame that is already available. Whole frames that
    /// fit are copied in order; a frame longer than the remaining space is
    /// left queued. Returns None when nothing is queued; Some((status,
    /// bytes)) otherwise, with status 0 only when the guest buffer accepted
    /// the data.
    fn fill_usb_read(&mut self, read: &UsbRead, responses: &mut std::collections::VecDeque<Vec<u8>>) -> Option<(u32, u32)> {
        let mut bytes = Vec::new();
        while let Some(response) = responses.front() {
            if bytes.len() + response.len() > read.capacity as usize {
                break;
            }
            bytes.extend_from_slice(response);
            responses.pop_front();
        }
        if bytes.is_empty() {
            return if responses.front().is_some() {
                // The next frame alone does not fit the caller's buffer. A
                // real pipe would deliver a truncated packet; the stock
                // client always supplies 4096 bytes, which is larger than
                // any QMI frame, so treat this as a bad buffer.
                Some((BAD, 0))
            } else {
                None
            };
        }
        if self.put(read.buffer, &bytes).is_err() {
            return Some((BAD, 0));
        }
        Some((0, bytes.len() as u32))
    }
    /// Fills a pending bulk-in read from the interface's reply queue, logs
    /// every frame it carries and posts the completion on the wake port.
    fn complete_bulk_read(&mut self, index: u8, read: &UsbRead, responses: &mut std::collections::VecDeque<Vec<u8>>) {
        let Some((status, n)) = self.fill_usb_read(read, responses) else { return };
        if status == 0 {
            self.log_usb_frames(index, read, n);
        }
        self.rights.enqueue_kernel(read.port, read.completion(status, n));
    }
    fn log_usb_frames(&mut self, index: u8, read: &UsbRead, n: u32) {
        if std::env::var_os("ARMV7_TRACE_DEVICES").is_none() { return; }
        let Ok(bytes) = self.read(read.buffer, n as usize) else { return };
        // One bulk read can carry several frames. Log each frame on its own
        // line so QMI transaction pairing stays one frame per line.
        let mut at = 0;
        while let Some(frame) = bytes.get(at..) {
            let Some(length) = frame.get(1..3) else { break };
            let length = 1 + u16::from_le_bytes([length[0], length[1]]) as usize;
            let Some(frame) = frame.get(..length) else { break };
            eprintln!("bb-qmi IN guest_ms={} interface={index} bytes={length} reply={frame:02x?}", self.world.clock.elapsed().as_millis());
            at += length;
        }
    }
    /// Hands the unsolicited frames a virtual baseband has queued to each
    /// owning client's bulk-in pipe. A read that is already waiting is
    /// completed at once; otherwise the frame waits in the reply queue and
    /// the interrupt pipe is pinged so the stock reader re-arms and reads it.
    fn deliver_usb_indications(&mut self, client: &mut Client) {
        let indications = client.modem.take_indications();
        if indications.is_empty() {
            return;
        }
        for (index, frame) in indications {
            if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                eprintln!(
                    "bb-qmi IND guest_ms={} interface={index} bytes={} frame={frame:02x?}",
                    self.world.clock.elapsed().as_millis(),
                    frame.len(),
                );
            }
            let responses = client.usb_responses.entry(index).or_default();
            if responses.len() >= 64 {
                continue;
            }
            responses.push_back(frame);
            let pending = client.usb_bulk_pending.entry(index).or_default().pop_front();
            if let Some(pending) = pending {
                self.complete_bulk_read(index, &pending, responses);
            } else {
                *client.usb_notifications.entry(index).or_default() += 1;
            }
        }
    }
}
impl Client {
    fn cancel_reads(&mut self, rights: &crate::mach::Ports) {
        for read in self.usb_reads.values_mut().flat_map(|reads| reads.drain(..)) {
            rights.enqueue_kernel(read.port, read.completion(0xe00002eb, 0));
        }
        for read in self.usb_bulk_pending.values().flatten() {
            rights.enqueue_kernel(read.port, read.completion(0xe00002eb, 0));
        }
        self.usb_bulk_pending.clear();
    }
}
#[cfg(test)]
#[test]
fn cancelled_usb_read_delivers_one_completion_on_original_port() {
    let mut rights = crate::mach::Ports::default();
    let port = rights.alloc("receive");
    let mut client = Client::default();
    client.usb_reads.entry(3).or_default().push_back(UsbRead { port, callback: 0x1235, context: 0x4560, buffer: 0x8000, capacity: 64 });
    client.cancel_reads(&rights);
    client.cancel_reads(&rights);
    let queues = rights.queues.borrow();
    assert_eq!(queues[&port].len(), 1);
    let bytes = &queues[&port][0].bytes;
    assert_eq!(bytes.len(), 72);
    for (offset, expected) in [(12,port), (20,53), (28,150), (36,0x1235), (40,0x4560), (64,0xe00002eb), (68,0)] {
        assert_eq!(word(bytes,offset).unwrap(), expected);
    }
}
const REFRESH_NS: u64 = 16_666_666;

#[cfg(test)]
#[test]
fn camera_retries_full_notification_queue_with_the_original_stream_buffers() {
    use crate::{camera_frame::Request, display::Display};
    let mut display = Display::default();
    let video = display.allocate_properties(&json!({
        "IOSurfaceWidth":8, "IOSurfaceHeight":4, "IOSurfacePixelFormat":u32::from_be_bytes(*b"420f"),
        "IOSurfacePlaneInfo":[
            {"IOSurfacePlaneWidth":8,"IOSurfacePlaneHeight":4,"IOSurfacePlaneBytesPerElement":1},
            {"IOSurfacePlaneWidth":4,"IOSurfacePlaneHeight":2,"IOSurfacePlaneBytesPerElement":2}
        ]
    })).unwrap();
    let stats1 = display.allocate(16, 1, 1, None, None, 0).unwrap();
    let stats2 = display.allocate(16, 1, 1, None, None, 0).unwrap();
    let port = 0x5203;
    let mut devices = Devices::default();
    let client = devices.clients.entry(1).or_default();
    client.node = Some(Service::CameraIsp);
    let camera = &mut client.cameras[0];
    camera.sensor_power = true;
    camera.streaming = true;
    let record = |surface: &crate::display::Surface, stream| {
        words(&[0x101, 0, 0x200, 0, surface.id, surface.width, surface.height, 0, stream])
    };
    for bytes in [record(&stats2, 2), [record(&video, 0), record(&stats1, 1)].concat()] {
        assert!(Request::parse(port, &bytes, &display).unwrap().queue(&mut camera.pending, 8));
    }
    let before = video.seed();
    devices.refresh(1, true, |_| false, |_, _| panic!("port has no capacity"));
    assert_eq!(video.seed(), before);
    assert_eq!(devices.clients[&1].cameras[0].pending.len(), 1);
    let mut notifications = Vec::new();
    devices.refresh(2, true, |dest| dest == port, |dest, bytes| notifications.push((dest, bytes)));
    devices.refresh(100_000_000, true, |_| true, |_, _| panic!("duplicate completion"));
    assert_eq!(notifications.len(), 1);
    let (dest, bytes) = &notifications[0];
    assert_eq!(*dest, port);
    assert_eq!(word(bytes, 76).unwrap(), video.id);
    assert_eq!(word(bytes, 80).unwrap(), stats1.id);
    assert_eq!(word(bytes, 84).unwrap(), stats2.id);
    assert_eq!(video.seed(), before + 1);

    // During stop the driver counts outstanding surfaces, including a partially
    // submitted frame. It must get every ID back even when the display is off.
    let camera = &mut devices.clients.get_mut(&1).unwrap().cameras[0];
    let partial = [record(&stats2, 2), record(&video, 0)].concat();
    assert!(Request::parse(port, &partial, &display).unwrap().queue(&mut camera.pending, 8));
    let mut command = [0; 12];
    assert_eq!(camera.configure(0xd05, &mut command, 1), Some(true));
    assert_eq!(camera.configure(0xd00, &mut command, 1), Some(true));
    assert_eq!(camera.configure(0x101, &mut command, 1), Some(true));
    assert_eq!(camera.pending.len(), 1);
    assert_eq!(camera.configure(0x104, &mut command, 1), Some(true));
    assert_eq!(camera.configure(0xd01, &mut command, 1), Some(true));
    assert_eq!(camera.configure(0xd04, &mut command, 1), Some(true));
    assert_eq!(camera.configure(0xd00, &mut command, 1), Some(false));
    devices.refresh(3, false, |_| false, |_, _| panic!("full queue"));
    let mut returned = Vec::new();
    devices.refresh(4, false, |_| true, |_, bytes| returned.push(bytes));
    devices.refresh(5, false, |_| true, |_, _| panic!("duplicate return"));
    assert_eq!(returned.len(), 1);
    assert_eq!(returned[0].len(), 84);
    assert_eq!(word(&returned[0], 76).unwrap(), video.id);
    assert_eq!(word(&returned[0], 80).unwrap(), stats2.id);
    assert_eq!(video.seed(), before + 1);
}
#[derive(Clone)]
struct Vblank {
    callback: u32,
    context: u32,
    count: u64,
    next: u64,
    last_delivered: u64,
}
impl Devices {
    pub fn update_audio(&mut self,now:u64) {
        for client in self.clients.values_mut() {
            let (Some(clock),Some(mapping))=(&mut client.audio_clock,client.audio_mappings.get(&0)) else {continue};
            let sample=(u128::from(now.saturating_sub(clock.start))*u128::from(clock.rate)/1_000_000_000) as u64 / clock.ring * clock.ring;
            if clock.last_sample==Some(sample) {continue;}
            let host=clock.start+((u128::from(sample)*1_000_000_000)/u128::from(clock.rate)) as u64;
            let mut data=mapping.data.borrow_mut();
            data[..8].copy_from_slice(&sample.to_le_bytes());
            data[8..16].copy_from_slice(&host.to_le_bytes());
            data[16..24].copy_from_slice(&clock.start.to_le_bytes());
            clock.last_sample=Some(sample);
        }
    }
    pub fn refresh(&mut self, now: u64, display_on: bool, can_send:impl Fn(u32)->bool, mut enqueue: impl FnMut(u32, Vec<u8>)) {
        for client in self.clients.values_mut() {
            if client.node==Some(Service::CameraIsp){
                for cam in &mut client.cameras {
                    while let Some(request) = cam.returning.front() {
                        if !can_send(request.port) { break; }
                        let request = cam.returning.pop_front().unwrap();
                        enqueue(request.port, request.return_message());
                    }
                    if !cam.returning.is_empty() || !display_on || !cam.sensor_power || !cam.streaming || now<cam.next_frame {continue;}
                    if !cam.pending.front().is_some_and(|r|r.full() && can_send(r.port)) {continue;}
                    let request=cam.pending.pop_front().unwrap();
                    cam.sequence=cam.sequence.wrapping_add(1);
                    cam.next_frame=now+33_333_333;
                    enqueue(request.port,request.complete(now,cam.sequence,crate::camera_frame::source()));
                }
            }
            if !display_on { continue; }
            let Some(event) = &mut client.vblank else {
                continue;
            };
            if now < event.next {
                continue;
            }
            let Some(&port) = client.notification.get(&0) else {
                client.vblank = None;
                continue;
            };
            let elapsed = (now - event.next) / REFRESH_NS + 1;
            event.next += elapsed * REFRESH_NS;
            event.count += elapsed;
            event.last_delivered = now;
            let mut bytes = vec![0; 92];
            for (offset, value) in [
                (4, 92),
                (12, port),
                (20, 53),
                (24, 28),
                (28, 150),
                (36, event.callback),
                (40, event.context),
            ] {
                bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            for (offset, value) in [(68, event.count), (76, now), (84, REFRESH_NS)] {
                bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
            }
            enqueue(port, bytes);
        }
    }
}
pub struct Reply {
    pub port: Option<u32>,
    pub status: u32,
    pub payload: Vec<u8>,
    pub complex: bool,
    pub extra_status: bool,
}
impl Reply {
    fn status(s: u32) -> Self {
        Self {
            port: None,
            status: s,
            payload: vec![],
            complex: false,
            extra_status: false,
        }
    }
    fn port(p: u32) -> Self {
        Self {
            port: Some(p),
            ..Self::status(0)
        }
    }
    fn value(v: Vec<u8>) -> Self {
        Self {
            payload: v,
            ..Self::status(0)
        }
    }
}
fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn string_reply(s: &str) -> Reply {
    let n = s.len() + 1;
    let mut d = words(&[0, n as u32]);
    d.extend(s.as_bytes());
    d.resize(8 + n.next_multiple_of(4), 0);
    Reply::value(d)
}
struct Method {
    async_refs: Vec<u64>,
    selector: u32,
    scalars: Vec<u64>,
    input: Vec<u8>,
    max_bytes: u32,
    max_scalars: u32,
    out: u32,
    out_size: u32,
}
impl Method {
    fn parse(m: &mut Machine, b: &[u8]) -> Option<Self> {
        let mut at = if b.get(3)? & 128 != 0 {
            36usize.checked_add(word(b, 24).ok()? as usize * 12)?
        } else {
            32
        };
        fn u(b: &[u8], at: &mut usize) -> Option<u32> {
            let v = word(b, *at).ok()?;
            *at += 4;
            Some(v)
        }
        fn wide(b: &[u8], at: &mut usize) -> Option<u64> {
            let lo = u(b, at)?;
            Some(lo as u64 | (u(b, at)? as u64) << 32)
        }
        let mut async_refs = Vec::new();
        if word(b, 20).ok()? == 2866 {
            let refs = u(b, &mut at)?;
            if refs > 8 {
                return None;
            }
            for _ in 0..refs { async_refs.push(wide(b, &mut at)?); }
        }
        let selector = u(b, &mut at)?;
        let n = u(b, &mut at)?;
        if n > 16 {
            return None;
        }
        let scalars = (0..n)
            .map(|_| wide(b, &mut at))
            .collect::<Option<Vec<_>>>()?;
        let len = u(b, &mut at)? as usize;
        if len > 16 << 20 {
            return None;
        }
        let input_end = at.checked_add(len)?;
        let mut input = b.get(at..input_end)?.to_vec();
        at = at.checked_add(len.next_multiple_of(4))?;
        let (source, size, max_bytes, max_scalars, out, out_size) = if m.pack.ios4() {
            let source = u(b, &mut at)?;
            let size = u(b, &mut at)?;
            let (max_bytes, max_scalars) = if m.pack.build == "8B118" {
                let max_scalars = u(b, &mut at)?;
                let max_bytes = u(b, &mut at)?;
                (max_bytes, max_scalars)
            } else {
                let max_bytes = u(b, &mut at)?;
                let max_scalars = u(b, &mut at)?;
                (max_bytes, max_scalars)
            };
            let out = u(b, &mut at)?;
            let out_size = u(b, &mut at)?;
            (source, size, max_bytes, max_scalars, out, out_size)
        } else {
            let source = u32::try_from(wide(b, &mut at)?).ok()?;
            let size = u32::try_from(wide(b, &mut at)?).ok()?;
            let max_bytes = u(b, &mut at)?;
            let max_scalars = u(b, &mut at)?;
            let out = u32::try_from(wide(b, &mut at)?).ok()?;
            let out_size = u32::try_from(wide(b, &mut at)?).ok()?;
            (source, size, max_bytes, max_scalars, out, out_size)
        };
        if at != b.len()
            || max_bytes > 4096
            || max_scalars > 16
            || size > 16 << 20
            || out_size > 16 << 20
        {
            return None;
        }
        if len == 0 && size != 0 {
            input = m.read(source, size as usize).ok()?;
        }
        Some(Self {
            async_refs,
            selector,
            scalars,
            input,
            max_bytes,
            max_scalars,
            out,
            out_size,
        })
    }
    fn reply(&self, m: &mut Machine, mut data: Vec<u8>, scalars: &[u64]) -> Result<Reply> {
        let mut written = 0;
        if self.out != 0 && self.out_size != 0 {
            written = data.len().min(self.out_size as usize);
            m.put(self.out, &data[..written])?;
            data.clear();
        }
        data.truncate(self.max_bytes as usize);
        let n = scalars.len().min(self.max_scalars as usize);
        let mut body = Vec::new();
        if m.pack.build == "8B118" {
            body.extend((n as u32).to_le_bytes());
            for v in &scalars[..n] {
                body.extend(v.to_le_bytes());
            }
            body.extend((data.len() as u32).to_le_bytes());
            body.extend(&data);
            body.resize(body.len().next_multiple_of(4), 0);
        } else {
            body.extend((data.len() as u32).to_le_bytes());
            body.extend(&data);
            body.resize(body.len().next_multiple_of(4), 0);
            body.extend((n as u32).to_le_bytes());
            for v in &scalars[..n] {
                body.extend(v.to_le_bytes());
            }
        }
        if m.pack.ios4() {
            body.extend((written as u32).to_le_bytes());
        } else {
            body.extend((written as u64).to_le_bytes());
        }
        Ok(Reply::value(body))
    }
}
impl Machine {
    fn service_port(&mut self, s: Service) -> u32 {
        if let Some((&p, _)) = self.rights.devices.services.iter().find(|(_, v)| **v == s) {
            return p;
        }
        let p = self.rights.alloc("ioService");
        self.rights.devices.services.insert(p, s);
        p
    }
    fn returned_service_port(&mut self, s: Service) -> u32 {
        let port = self.service_port(s);
        self.rights.copy_returned_right(port);
        port
    }
    fn retire_download_services(&mut self) {
        let generation = self.world.modem_usb_generation.get().wrapping_add(1);
        self.world.modem_usb_generation.set(generation);
        let retired = self
            .rights
            .devices
            .services
            .iter()
            .filter(|(_, service)| service.download())
            .map(|(port, _)| *port)
            .collect::<Vec<_>>();
        for port in &retired {
            self.rights.devices.services.remove(port);
        }
        let mut properties = self.world.service_properties.borrow_mut();
        for (offset, service) in [Service::TrekDownloadDevice, Service::TrekDownloadInterface]
            .into_iter()
            .enumerate()
        {
            properties.insert(
                (service as u32, "IORegistryEntryID".into()),
                json!(0x7000_0000u64 + u64::from(generation) * 2 + offset as u64),
            );
        }
        drop(properties);
        if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
            eprintln!(
                "bb-loader retired download registry ports generation={generation} ports={retired:?}"
            );
        }
    }
    fn registry_port(&mut self, entry: RegistryEntry) -> u32 {
        match entry {
            RegistryEntry::Service(s) => self.service_port(s),
            RegistryEntry::DeviceTree(i) => {
                if let Some((&port, _)) = self.rights.registry.iter().find(|(_, n)| **n == i) { return port; }
                let port = self.rights.alloc("registry"); self.rights.registry.insert(port,i); port
            }
        }
    }
    fn returned_registry_port(&mut self, entry: RegistryEntry) -> u32 {
        let port = self.registry_port(entry);
        self.rights.copy_returned_right(port);
        port
    }
    pub(crate) fn enumerate_offline_modem(&self) {
        if self.world.pending_modem_boot.get().is_none() {
            self.world
                .pending_modem_boot
                .set(Some(self.world.clock.elapsed()));
        }
        let download = self.world.modem_download_mode.get();
        let device = if download { Service::TrekDownloadDevice } else { Service::ModemUsb };
        if device.present(
            &self.pack.tree,
            true,
            self.world.offline_modem,
            self.pack.ios6(), download,
        ) {
            // Publish the connected port with the device. Repeated start requests
            // within the same boot do not attach an additional device.
            let mut properties = self.world.service_properties.borrow_mut();
            properties.entry((Service::ModemPort as u32, "port-statistics".into())).or_insert_with(|| {
                let mut stats = Service::ModemPort.property("port-statistics").unwrap();
                stats["kPortStatConnectCount"] = json!(1);
                stats
            });
            properties.insert((Service::ModemPort as u32, "port-status".into()), json!(0x103e));
            for node in [Service::HsicBaseband, Service::ModemPort] {
                properties.insert((node as u32, "CurrentState".into()), json!(7));
            }
            for node in NODES.into_iter().filter(|n| n.modem_function() || *n == Service::ModemPort) {
                properties.insert((node as u32, "locationID".into()), json!(0x01200000));
            }
        }
    }
    fn service_for_tree(&self, idx: usize) -> Option<Service> {
        let pending = self.world.pending_modem_boot.get().is_some();
        NODES.into_iter().find(|s| {
            s.present(&self.pack.tree, pending, self.world.offline_modem, self.pack.ios6(), self.world.modem_download_mode.get())
                && s.tree_path(&self.pack.tree)
                    .and_then(|path| self.pack.tree.find(path))
                    == Some(idx)
        })
    }
    fn plane_entry(&self, port: u32, plane: &str) -> Option<RegistryEntry> {
        let service = self.rights.devices.services.get(&port).copied();
        match plane {
            "IOService" => service
                .or_else(|| self.service_for_tree(*self.rights.registry.get(&port)?))
                .map(RegistryEntry::Service),
            "IOPower" => service.filter(|s| *s == Service::Power).map(RegistryEntry::Service),
            "IODeviceTree" => self
                .rights
                .registry
                .get(&port)
                .copied()
                .or_else(|| self.pack.tree.find(service?.tree_path(&self.pack.tree)?))
                .map(RegistryEntry::DeviceTree),
            _ => None,
        }
    }
    fn service_all_properties(&self, s: Service) -> Vec<u8> {
        let mut props = self.world.service_properties.borrow().clone();
        #[cfg(target_os = "macos")]
        if s == Service::WifiInterface {
            for key in ["IOControllerEnabled", "IOInterfaceFlags"] {
                props.insert((s as u32, key.to_owned()), self.wifi_interface_property(key).unwrap());
            }
        }
        if let Some(i) = s
            .tree_path(&self.pack.tree)
            .and_then(|path| self.pack.tree.find(path))
        {
            for (key, value) in self.pack.tree.properties(i) {
                if key != "name" {
                    props
                        .entry((s as u32, key.clone()))
                        .or_insert_with(|| property(&xml_data(value)).unwrap());
                }
            }
        }
        if s == Service::Platform
            && let Some(serial) = self.pack.tree.platform_serial()
        {
            props.insert((s as u32, "IOPlatformSerialNumber".into()), json!(serial));
        }
        s.properties(&self.pack.tree, &props)
    }
    #[cfg(target_os = "macos")]
    fn wifi_interface_property(&self, key: &str) -> Option<Value> {
        let power = self.world.wifi_power.get();
        match key {
            "IOControllerEnabled" => Some(json!(power)),
            "IOInterfaceFlags" => Some(json!(crate::wireless::interface_flags(power))),
            _ => None,
        }
    }
    fn service_property_lookup(
        &self,
        s: Service,
        key: &str,
        check_tree: bool,
    ) -> Option<(Option<Vec<u8>>, Vec<u8>)> {
        let raw = check_tree
            .then(|| {
                s.tree_path(&self.pack.tree)
                    .and_then(|path| self.pack.tree.find(path))
            })
            .flatten()
            .and_then(|i| self.pack.tree.property(i, key, false))
            .map(<[u8]>::to_vec);
        let prop = self
            .world
            .service_properties
            .borrow()
            .get(&(s as u32, key.to_owned()))
            .cloned()
            .or_else(|| {
                (s == Service::Platform && key == "IOPlatformSerialNumber")
                    .then(|| self.pack.tree.platform_serial())
                    .flatten()
                    .map(|v| json!(v))
            })
            .or_else(|| {
                #[cfg(target_os = "macos")]
                if s == Service::WifiInterface {
                    if let Some(value) = self.wifi_interface_property(key) { return Some(value); }
                }
                s.property_in(&self.pack.tree, key)
            })
            .or_else(|| raw.is_some().then_some(Value::Null))?;
        let xml = if let Some(raw) = &raw {
            xml_data(raw)
        } else if key == "name" {
            xml_data(&[s.name_in(&self.pack.tree).as_bytes(), &[0]].concat())
        } else {
            let mut t = serialize(&prop).into_bytes();
            t.push(0);
            t
        };
        let bytes = raw.or_else(|| (key == "name").then(|| [s.name_in(&self.pack.tree).as_bytes(), &[0]].concat()));
        Some((bytes, xml))
    }
    fn entry_property(&self, entry: RegistryEntry, key: &str) -> Option<(Option<Vec<u8>>, Vec<u8>)> {
        match entry {
            RegistryEntry::DeviceTree(idx) => {
                if let Some(raw) = self.pack.tree.property(idx, key, false) {
                    return Some((Some(raw.to_vec()), xml_data(raw)));
                }
                self.service_for_tree(idx)
                    .and_then(|s| self.service_property_lookup(s, key, false))
            }
            RegistryEntry::Service(s) => self.service_property_lookup(s, key, true),
        }
    }
    fn tree_node_name(&self, idx: usize) -> String {
        self.pack
            .tree
            .property(idx, "name", false)
            .map(|bytes| {
                String::from_utf8_lossy(bytes.split(|c| *c == 0).next().unwrap_or_default())
                    .into_owned()
            })
            .unwrap_or_else(|| if idx == 0 { "device-tree".into() } else { String::new() })
    }
    fn registry_neighbors(&self, entry: RegistryEntry, parents: bool) -> Vec<RegistryEntry> {
        match entry {
            RegistryEntry::DeviceTree(i) => self.pack.tree.neighbors(i,parents).into_iter().map(RegistryEntry::DeviceTree).collect(),
            RegistryEntry::Service(s) if parents => s.parent_in(&self.pack.tree).into_iter().map(RegistryEntry::Service).collect(),
            RegistryEntry::Service(s) => NODES.into_iter().filter(|n| n.parent_in(&self.pack.tree) == Some(s) && n.present(&self.pack.tree, self.world.pending_modem_boot.get().is_some(), self.world.offline_modem, self.pack.ios6(), self.world.modem_download_mode.get())).map(RegistryEntry::Service).collect(),
        }
    }
    fn iterator(&mut self, nodes: Vec<RegistryEntry>) -> u32 {
        let p = self.rights.alloc("ioIterator");
        self.rights.devices.iterators.insert(p, (nodes, 0));
        p
    }
    pub(crate) fn deliver_modem_matches(&mut self) {
        let pending = self.world.pending_modem_boot.get().is_some();
        let replay = self.world.modem_reenumeration_pending.get();
        if !self.rights.devices.boot_interests.is_empty() && pending {
            for (token, (provider, wake, reference)) in std::mem::take(&mut self.rights.devices.boot_interests) {
                if !self.rights.holds_io_notification(token) || !self.rights.can_receive(wake) { continue; }
                // Offline experiment: dispatch the listener's false edge when GetReset changes to false.
                let mut msg = vec![0x80001111, 88, token, wake, 0, 53, 1, provider, 0, 17 << 16, 8, 160];
                msg.extend(reference);
                msg.extend([0xe3ff8001, 0]);
                self.rights.retain_io_notification_right(token);
                self.rights.retain_io_notification_right(provider);
                self.rights.enqueue_kernel(wake, msg);
                if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() { eprintln!("bb-reset-interest program={} callback={:#x}", self.program, reference[1]); }
            }
        }
        self.deliver_modem_indications();
        if self.rights.devices.late_matches.is_empty() || (!pending && !replay) { return; }
        let watches = std::mem::take(&mut self.rights.devices.late_matches);
        for (iter, mut watch) in watches {
            let trace_late = std::env::var_os("ARMV7_TRACE_DEVICES").is_some();
            if trace_late {
                let (entries, index) = self.rights.devices.iterators.get(&iter).map_or((&[][..], 0), |(n, i)| (n.as_slice(), *i));
                eprintln!(
                    "bb-late iter={iter} wake={} ty={} nodes={:?} armed={} drained={} kind={:?} held={} pending={pending} replay={replay} download={} tid={}",
                    watch.wake_port,
                    watch.notification_type,
                    watch.nodes,
                    watch.armed,
                    index == entries.len(),
                    self.rights.kind(iter),
                    self.rights.holds_io_notification(iter),
                    self.world.modem_download_mode.get(),
                    self.threads.tid,
                );
            }
            if self.rights.kind(iter) != Some("ioIterator") || !self.rights.holds_io_notification(iter) { continue; }
            let available = if watch.replay { replay } else { pending };
            if !available {
                if !watch.replay { self.rights.devices.late_matches.insert(iter, watch); }
                continue;
            }
            let Some((entries, index)) = self.rights.devices.iterators.get_mut(&iter) else { continue };
            // A monitor created for the post-GO re-enumeration does not have
            // to drain the empty iterator before it waits for the device-added
            // edge. Publish that edge on the next scheduler pass.
            let notify = if watch.replay { true } else { watch.armed && *index == entries.len() };
            let download = self.world.modem_download_mode.get();
            let before = entries.len();
            watch.nodes.retain(|n| match n {
                RegistryEntry::Service(s) if s.download() == download => { entries.push(*n); false },
                _ => true,
            });
            let armed_and_drained = notify;
            let notify = notify && entries.len() > before;
            if trace_late && armed_and_drained && !notify {
                eprintln!(
                    "bb-late-skip iter={iter} wake={} ty={} nodes={:?} before={before} after={} download={download} tid={}",
                    watch.wake_port,
                    watch.notification_type,
                    watch.nodes,
                    entries.len(),
                    self.threads.tid,
                );
            }
            if notify {
                // IOServiceUserNotification copies only the references supplied
                // by the caller. Its 32-bit ping is a Mach header followed by
                // the notification size, type, and that exact reference prefix.
                let size = (8 + watch.reference_count) as u32 * 4;
                let mut msg = vec![
                    19 | (20 << 8),
                    size,
                    iter,
                    watch.wake_port,
                    0,
                    53,
                    0,
                    watch.notification_type,
                ];
                msg.extend(&watch.reference[..watch.reference_count]);
                self.rights.retain_io_notification_right(iter);
                self.rights.enqueue_kernel(watch.wake_port, msg);
                if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                    eprintln!(
                        "ioService {} USB match program={} pid={} iter={iter} wake={} refs={} held={} tid={}",
                        if watch.replay { "replay" } else { "late" },
                        self.program,
                        self.process.pid,
                        watch.wake_port,
                        self.rights.send_right_count(iter),
                        self.rights.can_receive(watch.wake_port),
                        self.threads.tid,
                    );
                }
            }
            if !watch.nodes.is_empty() { self.rights.devices.late_matches.insert(iter, watch); }
        }
    }
    /// Unsolicited QMI frames are produced by the control write handler and
    /// delivered here, one scheduler pass later, through the same bulk-in /
    /// interrupt path as the replies.
    fn deliver_modem_indications(&mut self) {
        if !self.rights.devices.clients.values().any(|client| client.modem.has_indications()) {
            return;
        }
        let owners: Vec<u32> = self.rights.devices.clients.keys().copied().collect();
        for key in owners {
            if !self.rights.devices.clients.get(&key).is_some_and(|client| client.modem.has_indications()) {
                continue;
            }
            let mut client = self.rights.devices.clients.remove(&key).unwrap();
            self.deliver_usb_indications(&mut client);
            self.rights.devices.clients.insert(key, client);
        }
    }
    pub fn device_rpc(
        &mut self,
        kind: Option<&str>,
        id: u32,
        p: u32,
        b: &[u8],
    ) -> Result<Option<Reply>> {
        // iOS 6 inserts io_connect_method_var_output before the two
        // single-service lookups in the IOKit MIG subsystem.
        let bb_trace = (self.program.contains("/CommCenter") || self.program.ends_with("/locationd")) && std::env::var_os("ARMV7_TRACE_DEVICES").is_some();
        if bb_trace && (kind == Some("ioMaster") || id == 2850) {
            eprintln!("bb-rpc pid={} tid={} kind={kind:?} mig={id} len={} desc={} type={:?}", self.process.pid, self.threads.tid, b.len(), word(b,24).unwrap_or(0), b.get(39));
        }
        let match_one = if self.pack.ios6() { 2873 } else { 2872 };
        let match_one_ool = match_one + 1;
        let reg_id = if self.pack.build == "8B118" { 2867 } else { 2871 };
        let r = match (kind, id) {
            (Some("ioMaster"), _) if matches!(id, 2804 | 2849 | 2857 | 2859) || id == match_one || id == match_one_ool => {
                let ool = matches!(id, 2857 | 2859) || id == match_one_ool;
                let external;
                let payload = if ool {
                    let count = word(b, 32)?;
                    if count > 1 << 20 || b.get(39) != Some(&1) {
                        return Ok(Some(Reply::status(BAD)));
                    }
                    external = self.read(word(b, 28)?, count as usize)?;
                    external.as_slice()
                } else if let Some(payload) = inline_matching(b, id == 2849) {
                    payload
                } else {
                    return Ok(Some(Reply::status(BAD)));
                };
                let Some(dict) = property(payload) else {
                    return Ok(Some(Reply::status(BAD)));
                };
                if self.program.ends_with("/locationd") && matches!(id, 2849 | 2859) && std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                    let words: Vec<String> = b.chunks_exact(4).take(60).map(|c| format!("{:08x}", u32::from_le_bytes(c.try_into().unwrap()))).collect();
                    eprintln!("bb-notify-req program={} pid={} mig={id} len={} ool={ool} words={}", self.program, self.process.pid, b.len(), words.join(" "));
                }
                let mut nodes = NODES
                    .into_iter()
                    .filter(|s| s.present(&self.pack.tree, self.world.pending_modem_boot.get().is_some(), self.world.offline_modem, self.pack.ios6(), self.world.modem_download_mode.get()) && s.matches(&dict, &self.pack.tree))
                    .collect::<Vec<_>>();
                // Diagnostic only: force locationd's interface-11 watch onto the
                // late-match path even when the QMI interfaces already exist, so
                // the notification ping can be exercised on every run.
                if self.program.ends_with("/locationd")
                    && std::env::var_os("ALUMINA_FORCE_LATE_IF11").is_some()
                {
                    nodes.retain(|s| *s != Service::ModemIf11);
                }
                if matches!(id, 2849 | 2859)
                    && mig_string(b, 36 + 12 * word(b, 24)? as usize)
                        .is_some_and(|(s, _)| s == "IOServiceTerminate")
                {
                    nodes.clear();
                }
                if self.program == "/usr/sbin/wifid" && std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                    eprintln!("wifid registry match mig={id} class={} count={}", dict.get("IOProviderClass").and_then(Value::as_str).unwrap_or("(other)"), nodes.len());
                }
                let replay = self.world.modem_reenumeration_pending.get()
                    && self.world.modem_download_mode.get()
                    && self.program.contains("/CommCenter")
                    && matches!(id, 2849 | 2859);
                let replay_nodes: Vec<_> = if replay {
                    nodes.iter().filter(|s| s.download()).copied().map(RegistryEntry::Service).collect()
                } else {
                    Vec::new()
                };
                let registration = if self.world.offline_modem && matches!(id, 2849 | 2859) {
                    let late: Vec<_> = NODES.into_iter().filter(|n| {
                        !nodes.contains(n) && n.modem_function() && (!n.download() || self.pack.ios6())
                            && n.present(&self.pack.tree, true, true, self.pack.ios6(), n.download()) && n.matches(&dict, &self.pack.tree)
                    }).map(RegistryEntry::Service).collect();
                    let start = if ool { 60 } else { 48 };
                    if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() && !late.is_empty() {
                        eprintln!(
                            "bb-late-register program={} pid={} candidates={late:?} name={:?}",
                            self.program,
                            self.process.pid,
                            mig_string(b, start).map(|(ty, _)| ty),
                        );
                    }
                    mig_string(b, start).and_then(|(ty, end)| {
                        let notification_type = match ty.as_str() {
                            "IOServicePublish" | "IOServiceFirstPublish" => 100,
                            "IOServiceMatched" | "IOServiceFirstMatch" => 101,
                            _ => return None,
                        };
                        let watched = if replay { replay_nodes.clone() } else { late };
                        if watched.is_empty() { return None; }
                        let at = if ool {end} else {matching_string(b, end, 512)?.1};
                        let count = word(b, at).ok()? as usize;
                        if count > 8 { return None; }
                        // The 32-bit notification contains the whole io_async_ref_t,
                        // even when the caller supplied fewer than eight words.
                        let mut reference = [0; 8];
                        for (i, slot) in reference[..count].iter_mut().enumerate() {
                            *slot = word(b, at + 4 + 4 * i).ok()?;
                        }
                        let wake_port = word(b, if ool {40} else {28}).ok()?;
                        Some(LateMatch {
                            wake_port,
                            reference,
                            reference_count: count,
                            notification_type,
                            nodes: watched,
                            armed: false,
                            replay,
                        })
                    })
                } else { None };
                if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() && (bb_trace || matches!(id, 2849 | 2859)) {
                    eprintln!("bb-match program={} pid={} mig={id} criteria={} n={} late={} replay={replay}", self.program, self.process.pid, trace_value(&dict, 0), nodes.len(), registration.is_some());
                }
                if registration.as_ref().is_some_and(|watch| watch.replay) {
                    // The download functions remain registered for existing
                    // clients. A monitor created after the first-stage GO sees
                    // them as absent until it has armed its iterator, then gets
                    // one fresh match notification for the re-enumeration.
                    nodes.retain(|s| !s.download());
                }
                let port = if id == match_one || id == match_one_ool {
                    nodes.first().map_or(0, |n| self.returned_service_port(*n))
                } else {
                    self.iterator(nodes.into_iter().map(RegistryEntry::Service).collect())
                };
                if let Some(watch) = registration { self.rights.devices.late_matches.insert(port,watch); }
                Reply {
                    extra_status: ool,
                    ..Reply::port(port)
                }
            }
            (Some("ioMaster"), 2835) => {
                let n = word(b,40)? as usize;
                if n > 4096 || b.len() != 44+n.next_multiple_of(4) { return Ok(Some(Reply::status(BAD))); }
                let arg = &b[44..44+n];
                let dict = match word(b,32)? {
                    100 => json!({"IOProviderClass":"IOService"}),
                    kind @ (101|102) => {
                        let Some(end) = arg.iter().position(|c| *c==0) else { return Ok(Some(Reply::status(BAD))); };
                        let Ok(value) = std::str::from_utf8(&arg[..end]) else { return Ok(Some(Reply::status(BAD))); };
                        if kind==101 { json!({"IOProviderClass":"IOService", "BSD Name":value}) }
                        else { json!({"IOPathMatch":format!("IODeviceTree:{value}")}) }
                    }
                    _ => return Ok(Some(Reply::status(UNSUPPORTED))),
                };
                let serialized = serialize(&dict);
                if serialized.len() >= 512 { Reply::status(0xe00002c1) } else { string_reply(&serialized) }
            }
            (Some("ioService"|"registry"), 2826|2833) | (Some("ioMaster"), 2806) => {
                let Some((plane, end)) = mig_string(b,32) else { return Ok(Some(Reply::status(BAD))); };
                let entry = if id == 2806 { match plane.as_str() { "IOService" => Some(RegistryEntry::Service(Service::Root)), "IODeviceTree" if !self.pack.tree.nodes.is_empty() => Some(RegistryEntry::DeviceTree(0)), _ => None } }
                    else { self.plane_entry(p,&plane) };
                let Some(entry) = entry else { return Ok(Some(Reply::status(BAD))); };
                if id == 2826 {
                    match entry {
                        RegistryEntry::DeviceTree(i) => self.pack.tree.path(i).map_or_else(|| Reply::status(BAD), |path| string_reply(&path)),
                        RegistryEntry::Service(_) if plane == "IOPower" => string_reply("IOPower:/IOPowerConnection/IOPMrootDomain"),
                        RegistryEntry::Service(s) => string_reply(&s.path_in(&self.pack.tree)),
                    }
                } else {
                    let flags = word(b,end)?;
                    let parents = flags & 2 != 0;
                    let mut stack = self.registry_neighbors(entry,parents); stack.reverse();
                    let mut entries = Vec::new();
                    while let Some(next) = stack.pop() {
                        entries.push(next);
                        if flags & 1 != 0 { stack.extend(self.registry_neighbors(next,parents).into_iter().rev()); }
                    }
                    Reply::port(self.iterator(entries))
                }
            }
            (Some("ioIterator"), 2834) => Reply::value(words(&[1])),
            (Some("ioMaster"), 2827) => Reply::port(self.returned_service_port(Service::Root)),
            (Some("ioMaster"), 2809) => {
                let Some((path, _)) = mig_string(b, 32) else {
                    return Ok(Some(Reply::status(BAD)));
                };
                if path.starts_with("IODeviceTree:") {
                    return Ok(None);
                }
                let service = if path == "IOPower:/IOPowerConnection/IOPMrootDomain" {
                    Some(Service::Power)
                } else {
                    path.strip_prefix("IOService:/").and_then(|p| {
                        p.split('/').filter(|s| !s.is_empty()).try_fold(
                            Service::Root,
                            |parent, name| {
                                NODES
                                    .into_iter()
                                    .find(|s| s.present(&self.pack.tree, self.world.pending_modem_boot.get().is_some(), self.world.offline_modem, self.pack.ios6(), self.world.modem_download_mode.get()) && s.parent_in(&self.pack.tree) == Some(parent) && s.name_in(&self.pack.tree) == name)
                            },
                        )
                    })
                };
                Reply::port(service.map_or(0, |s| self.returned_service_port(s)))
            }
            (Some("ioIterator"), 2802 | 2803) => {
                let Some((nodes, index)) = self.rights.devices.iterators.get_mut(&p) else {
                    return Ok(Some(Reply::status(ABSENT)));
                };
                if id == 2803 {
                    *index = 0;
                    Reply::status(0)
                } else {
                    let next = nodes.get(*index).copied();
                    let (index_now, len_now) = (*index, nodes.len());
                    if next.is_some() {
                        *index += 1;
                    } else if let Some(watch) = self.rights.devices.late_matches.get_mut(&p) { watch.armed = true; }
                    let trace_modem = self.program.contains("/CommCenter") || self.program.ends_with("/locationd");
                    if trace_modem
                        && std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                        && (self.program.ends_with("/locationd") || next.is_some_and(|entry| matches!(entry, RegistryEntry::Service(service) if service.modem_function())))
                    {
                        let held = self.rights.holds_io_notification(p);
                        let refs = self.rights.send_right_count(p);
                        eprintln!(
                            "bb-iterator program={} pid={} iter={p} index={} len={} next={next:?} held={} refs={} tid={}",
                            self.program,
                            self.process.pid,
                            index_now,
                            len_now,
                            held,
                            refs,
                            self.threads.tid,
                        );
                    }
                    Reply::port(next.map_or(0, |n| self.returned_registry_port(n)))
                }
            }
            (Some("ioService" | "registry"), 2850) => {
                if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() && let Some((interest, end)) = mig_string(b, 48) {
                    let path = match self.plane_entry(p, "IOService") {
                        Some(RegistryEntry::Service(s)) => Some(s.path_in(&self.pack.tree)),
                        _ => self.rights.registry.get(&p).and_then(|&idx| self.pack.tree.path(idx)),
                    };
                    eprintln!("io-interest program={} pid={} path={path:?} interest={interest} wake={:?} refs={:?} callback={:x?}", self.program, self.process.pid, word(b,28).ok(), word(b,end).ok(), word(b,end+8).ok());
                }
                if self.program == "/usr/sbin/wifid" && std::env::var_os("ARMV7_TRACE_RADIO").is_some() {
                    eprintln!("wifid io_service_add_interest_notification mig=2850 -> ioInterest");
                }
                let token = self.rights.alloc("ioInterest");
                if self.world.offline_modem && self.pack.ios6() && self.world.pending_modem_boot.get().is_none()
                    && self.rights.devices.services.get(&p) == Some(&Service::BasebandN94)
                    && let Some((name, end)) = matching_string(b, 48, 128) && name == b"IOGeneralInterest"
                    && let Ok(count @ 0..=8) = word(b, end) && let Ok(wake) = word(b, 28)
                    && b.len() == end + 4 + count as usize * 4 && self.rights.can_receive(wake) {
                    let mut reference = [0; 8];
                    for (i, slot) in reference[..count as usize].iter_mut().enumerate() { *slot = word(b, end + 4 + 4*i)?; }
                    self.rights.devices.boot_interests.insert(token, (p, wake, reference));
                }
                Reply::port(token)
            }
            (Some("ioService" | "registry"), 2813 | 2814) => {
                let entry = if let Some((plane, _)) = mig_string(b, 32) {
                    self.plane_entry(p, &plane)
                } else if kind == Some("ioService") {
                    self.rights.devices.services.get(&p).copied().map(RegistryEntry::Service)
                } else {
                    self.rights.registry.get(&p).copied().map(RegistryEntry::DeviceTree)
                };
                let Some(entry) = entry else {
                    return Ok(Some(Reply::status(0xe00002d9)));
                };
                let nodes = self.registry_neighbors(entry, id == 2814);
                Reply::port(self.iterator(nodes))
            }
            (Some("ioService" | "registry"), 2805 | 2812 | 2855) => {
                let entry = match kind {
                    Some("ioService") => match self.rights.devices.services.get(&p).copied() {
                        Some(s) => RegistryEntry::Service(s),
                        None => return Ok(Some(Reply::status(ABSENT))),
                    },
                    _ => match self.rights.registry.get(&p).copied() {
                        Some(i) => RegistryEntry::DeviceTree(i),
                        None => return Ok(Some(Reply::status(ABSENT))),
                    },
                };
                let Some((first, next)) = mig_string(b, 32) else {
                    return Ok(Some(Reply::status(BAD)));
                };
                let (plane, key, end) = if id == 2855 {
                    let Some((key, end)) = mig_string(b, next) else {
                        return Ok(Some(Reply::status(BAD)));
                    };
                    (Some(first), key, end)
                } else {
                    (None, first, next)
                };
                let mut found = self.entry_property(entry, &key);
                if found.is_none()
                    && let Some(plane) = plane.as_deref()
                {
                    let Ok(options) = word(b, end) else {
                        return Ok(Some(Reply::status(BAD)));
                    };
                    if let Some(start) = self.plane_entry(p, plane) {
                        let parents = options & 2 != 0;
                        let recursive = options & 1 != 0;
                        let mut stack = self.registry_neighbors(start, parents);
                        stack.reverse();
                        while let Some(next_entry) = stack.pop() {
                            if let Some(prop) = self.entry_property(next_entry, &key) {
                                found = Some(prop);
                                break;
                            }
                            if recursive {
                                stack.extend(
                                    self.registry_neighbors(next_entry, parents)
                                        .into_iter()
                                        .rev(),
                                );
                            }
                        }
                    }
                }
                if std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                    && let RegistryEntry::Service(s) = entry
                    && is_modem_service(s)
                {
                    let summary = match &found {
                        Some((_, xml)) => property(xml)
                            .map_or_else(|| format!("xml_len={}", xml.len()), |v| trace_value(&v, 0)),
                        None => format!("status={ABSENT:#x}"),
                    };
                    eprintln!(
                        "ioService getProperty mig={id} class={} plane={:?} key={key} {summary}",
                        s.class(),
                        plane,
                    );
                }
                if let Some((raw, xml)) = found {
                    if id == 2812 {
                        let Ok(limit) = word(b, end) else {
                            return Ok(Some(Reply::status(BAD)));
                        };
                        if let Some(bytes) = raw {
                            if bytes.len() > limit as usize {
                                Reply::status(NO_SPACE)
                            } else {
                                let mut data = words(&[bytes.len() as u32]);
                                data.extend(bytes);
                                data.resize(data.len().next_multiple_of(4), 0);
                                Reply::value(data)
                            }
                        } else {
                            Reply::status(BAD)
                        }
                    } else {
                        let n = xml.len() as u32;
                        let addr = self.allocate(n, 3)?;
                        self.put(addr, &xml)?;
                        Reply {
                            complex: true,
                            payload: words(&[1, addr, n, 0x01000001, 0, 1, n]),
                            ..Reply::status(0)
                        }
                    }
                } else {
                    Reply::status(ABSENT)
                }
            }
            (Some("registry"), 2856) => Reply::value(words(&[0, 0, 0, 0, 0])),
            (Some("registry"), _) if matches!(id, 2800 | 2801 | 2810 | 2811 | 2832 | 2843) || id == reg_id => {
                let Some(&idx) = self.rights.registry.get(&p) else {
                    return Ok(Some(Reply::status(ABSENT)));
                };
                match id {
                    2800 => string_reply(
                        self.service_for_tree(idx)
                            .map_or("IORegistryEntry", Service::class),
                    ),
                    2801 => Reply::value(words(&[mig_string(b, 32).is_some_and(|(class, _)| {
                        self.service_for_tree(idx).is_some_and(|s| s.conforms(&class))
                            || matches!(class.as_str(), "IOObject" | "IORegistryEntry")
                    }) as u32])),
                    2810 | 2843 => {
                        if id == 2843
                            && mig_string(b, 32).is_some_and(|(plane, _)| plane == "IOService")
                            && let Some(s) = self.service_for_tree(idx)
                        {
                            string_reply(s.name())
                        } else {
                            string_reply(&self.tree_node_name(idx))
                        }
                    }
                    2811 if b.len() == 24 => {
                        let properties = if let Some(s) = self.service_for_tree(idx) {
                            self.service_all_properties(s)
                        } else {
                            let mut out = b"<dict>".to_vec();
                            for (key, value) in self.pack.tree.properties(idx) {
                                out.extend(
                                    format!(
                                        "<key>{}</key>",
                                        key.replace('&', "&amp;")
                                            .replace('<', "&lt;")
                                            .replace('>', "&gt;")
                                    )
                                    .as_bytes(),
                                );
                                let encoded = xml_data(value);
                                out.extend(encoded.strip_suffix(&[0]).unwrap_or(&encoded));
                            }
                            out.extend(b"</dict>\0");
                            out
                        };
                        let size = properties.len() as u32;
                        let addr = self.allocate(size, 3)?;
                        self.put(addr, &properties)?;
                        Reply {
                            complex: true,
                            payload: words(&[1, addr, size, 0x01000001, 0, 1, size]),
                            ..Reply::status(0)
                        }
                    }
                    2811 => Reply::status(BAD),
                    2832 => Reply::status(0),
                    _ if id == reg_id => Reply::value(words(&[
                        self.service_for_tree(idx)
                            .map_or(0x10000 + idx as u32, |s| s as u32 + 1),
                        0,
                    ])),
                    _ => unreachable!(),
                }
            }
            (Some("ioService"), _) => {
                let Some(s) = self.rights.devices.services.get(&p).copied() else {
                    return Ok(Some(Reply::status(ABSENT)));
                };
                match id {
                    2800 => string_reply(s.class_in(&self.pack.tree)),
                    2810 | 2843 => {
                        if id == 2843
                            && mig_string(b, 32).is_some_and(|(plane, _)| plane == "IODeviceTree")
                            && let Some(idx) = s
                                .tree_path(&self.pack.tree)
                                .and_then(|path| self.pack.tree.find(path))
                        {
                            string_reply(&self.tree_node_name(idx))
                        } else {
                            string_reply(s.name_in(&self.pack.tree))
                        }
                    }
                    2801 => Reply::value(words(&[mig_string(b, 32)
                        .is_some_and(|(n, _)| s.conforms(&n))
                        as u32])),
                    2831 => Reply::value(words(&[0])), // All virtual services finish matching synchronously.
                    2832 => Reply::status(0),
                    2856 => Reply::value(words(&[
                        if s == Service::Root { 0 } else { 30 },
                        0,
                        0,
                        0,
                        0,
                    ])),
                    _ if id == reg_id => Reply::value(words(&[s as u32 + 1, 0])),
                    2828 => {
                        if b.len() != 52
                            || b[3] & 128 == 0
                            || word(b, 24)? != 1
                            || b[39] != 1
                            || word(b, 32)? != word(b, 48)?
                            || word(b, 32)? > 1 << 20
                        {
                            Reply::status((-304i32) as u32)
                        } else {
                            let bytes = self.read(word(b, 28)?, word(b, 32)? as usize)?;
                            let parsed = property(&bytes);
                            let status = match &parsed {
                                Some(Value::Object(props)) if s.audio() && props.len()==1 && props.contains_key("exclusive access owner") => {
                                    let key=(s as u32, "exclusive access owner".to_string());
                                    let mut registry=self.world.service_properties.borrow_mut();
                                    let current=registry.get(&key).and_then(|v|v.as_i64()).unwrap_or(-1);
                                    let requested=props["exclusive access owner"].as_i64();
                                    let caller=i64::from(self.process.pid);
                                    if current != -1 && current != caller { 0xe00002c5 }
                                    else if requested == Some(caller) {
                                        registry.insert(key,caller.into());
                                        self.rights.devices.audio_owners.entry(s as u32).or_insert_with(||std::rc::Rc::new(AudioOwner{world:std::rc::Rc::downgrade(&self.world),node:s as u32,pid:self.process.pid})); 0
                                    } else if matches!(requested,Some(-1|4294967295)) {
                                        drop(registry);self.rights.devices.audio_owners.remove(&(s as u32));0
                                    }
                                    else { BAD }
                                }
                                Some(Value::Object(props))
                                    if matches!(s, Service::Power | Service::Scaler) =>
                                {
                                    for key in [
                                        "System Boot Complete",
                                        "System Idle Seconds",
                                        "StallSystemAtHalt",
                                        "BatteryWarningsDisabled",
                                    ] {
                                        if let Some(v) = props.get(key) {
                                            self.world
                                                .service_properties
                                                .borrow_mut()
                                                .insert((s as u32, key.into()), v.clone());
                                        }
                                    }
                                    0
                                }
                                Some(Value::Object(props))
                                    if self.world.offline_modem && s == Service::HsicBaseband =>
                                {
                                    let mut idle_policy = None;
                                    let mut start_device = false;
                                    let mut invalid = props.is_empty().then_some(BAD);
                                    for (k, v) in props {
                                        match k.as_str() {
                                            "IdlePolicy" => match v {
                                                Value::Number(n) if n.as_u64() == Some(0) => {
                                                    idle_policy = Some(0u64);
                                                }
                                                Value::Number(_) => invalid = Some(UNSUPPORTED),
                                                _ => {
                                                    invalid = Some(BAD);
                                                    break;
                                                }
                                            },
                                            "StartDevice" => match v {
                                                Value::Bool(true) => start_device = true,
                                                Value::Bool(false) => invalid = Some(UNSUPPORTED),
                                                _ => {
                                                    invalid = Some(BAD);
                                                    break;
                                                }
                                            },
                                            _ => invalid = Some(UNSUPPORTED),
                                        }
                                    }
                                    if let Some(err) = invalid {
                                        err
                                    } else {
                                        if let Some(policy) = idle_policy {
                                            self.world
                                                .service_properties
                                                .borrow_mut()
                                                .insert((s as u32, "IdlePolicy".into()), json!(policy));
                                        }
                                        if start_device {
                                            self.world
                                                .service_properties
                                                .borrow_mut()
                                                .insert((s as u32, "StartDevice".into()), json!(true));
                                            self.enumerate_offline_modem();
                                        }
                                        0
                                    }
                                }
                                // TelephonyBasebandEnableModemUSBEnumerationWithAP
                                // finds the arbitrator by class and sets this
                                // boolean on every match. Storing it is enough
                                // for the virtual board; enumeration itself is
                                // driven by StartDevice on the HSIC port.
                                Some(Value::Object(props))
                                    if self.world.offline_modem && s == Service::UsbArbitrator && props.len() == 1 =>
                                {
                                    match props.get("EnableBBUSB") {
                                        Some(value @ Value::Bool(_)) => {
                                            self.world
                                                .service_properties
                                                .borrow_mut()
                                                .insert((s as u32, "EnableBBUSB".into()), value.clone());
                                            0
                                        }
                                        Some(Value::Number(_)) => UNSUPPORTED,
                                        _ => BAD,
                                    }
                                }
                                Some(Value::Object(_)) => UNSUPPORTED,
                                _ => BAD,
                            };
                            if std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
                                && let Some(Value::Object(props)) = &parsed
                            {
                                for key in ["IdlePolicy", "StartDevice", "EnableBBUSB"] {
                                    if let Some(v) = props.get(key) {
                                        eprintln!(
                                            "ioService setProperty mig=2828 class={} key={key} value={} status={status:#x} program={}",
                                            s.class(),
                                            trace_value(v, 0),
                                            self.program,
                                        );
                                    }
                                }
                            }
                            Reply::value(words(&[status]))
                        }
                    }
                    2811 if b.len() == 24 => {
                        let properties = self.service_all_properties(s);
                        let size = properties.len() as u32;
                        if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() && is_modem_service(s) {
                            let dynamic = self.world.service_properties.borrow();
                            eprintln!(
                                "ioService getProperties mig=2811 class={} bytes={size} CurrentState={} locationID={}",
                                s.class(),
                                dynamic.get(&(s as u32, "CurrentState".into())).map_or_else(|| "absent".into(), |v| trace_value(v, 0)),
                                dynamic.get(&(s as u32, "locationID".into())).map_or_else(|| "absent".into(), |v| trace_value(v, 0)),
                            );
                        }
                        let addr = self.allocate(size, 3)?;
                        self.put(addr, &properties)?;
                        Reply {
                            complex: true,
                            payload: words(&[1, addr, size, 0x01000001, 0, 1, size]),
                            ..Reply::status(0)
                        }
                    }
                    2862 => {
                        if !matches!(
                            s,
                            Service::Surfaces
                                | Service::Panel
                                | Service::Tv
                                | Service::Power
                                | Service::Scaler | Service::AudioCodec | Service::EmbeddedCodec | Service::Voice | Service::BasebandVoice | Service::BasebandAudio | Service::CameraIsp
                                | Service::KeyStore
                                | Service::MobileFileIntegrity
                                | Service::BasebandN94 | Service::IpAppender | Service::NetworkStack
                        ) && !((s.class() == "IOUSBInterface" || s.class() == "IOUSBDevice") && word(b, 60).ok() == Some(0)) {
                            Reply::status(UNSUPPORTED)
                        } else if matches!(s, Service::BasebandN94 | Service::IpAppender | Service::MobileFileIntegrity | Service::NetworkStack) && word(b, 60).ok() != Some(0) {
                            Reply::status(UNSUPPORTED)
                        } else if b.len() < 64
                            || word(b, 24)? == 0
                            || self.rights.kind(word(b, 28)?) != Some("task")
                        {
                            Reply::status(BAD)
                        } else if s == Service::Surfaces && word(b, 60)? != 0 {
                            let id = word(b, 60)?;
                            let surface = self.rights.devices.clients.values()
                                .find_map(|client| client.surface_refs.get(&id).map(|(s, _)| s.clone()));
                            let Some(surface) = surface else { return Ok(Some(Reply::status(ABSENT))); };
                            let name = self.rights.alloc("surfacePort");
                            self.rights.port_objects.insert(name, crate::mach::PortObject::Surface(surface));
                            Reply { extra_status: true, ..Reply::port(name) }
                        } else {
                            let name = self.rights.alloc("ioClient");
                            self.rights.devices.clients.insert(
                                name,
                                Client {
                                    node: Some(s),
                                    ..Default::default()
                                },
                            );
                            if bb_trace && is_modem_service(s) {
                                eprintln!(
                                    "bb-open pid={} node={s:?} port={name} type={:?}",
                                    self.process.pid,
                                    word(b, 60).ok()
                                );
                            }
                            Reply {
                                extra_status: true,
                                ..Reply::port(name)
                            }
                        }
                    }
                    _ => return Ok(None),
                }
            }
            (Some("surfacePort"), 2865) => {
                let Some(c) = Method::parse(self, b) else {return Ok(Some(Reply::status(BAD)));};
                if c.selector != 0 || !c.input.is_empty() || !c.scalars.is_empty() || c.max_scalars != 0
                    || (c.out == 0) != (c.out_size == 0) || (if c.out == 0 {c.max_bytes} else {c.out_size}) < crate::display::Surface::descriptor_len(self.pack.ios_major()) {
                    return Ok(Some(Reply::status(BAD)));
                }
                let Some(crate::mach::PortObject::Surface(surface)) = self.rights.port_objects.get(&p).cloned() else {
                    return Ok(Some(Reply::status(ABSENT)));
                };
                let mut roots = self.rights.devices.clients.iter().filter(|(_, client)| client.node == Some(Service::Surfaces));
                let Some((&root, _)) = roots.clone().next() else {return Ok(Some(Reply::status(ABSENT)));};
                // A zero address tells IOSurface.framework to retain its existing per-task wrapper.
                if roots.any(|(_, client)| client.surface_refs.contains_key(&surface.id)) {
                    let data = surface.descriptor_identity(self.pack.ios_major());
                    c.reply(self, data, &[])?
                } else {
                    let data = surface.descriptor(self)?;
                    let reply = c.reply(self, data, &[])?;
                    self.rights.devices.clients.get_mut(&root).unwrap().surface_refs.insert(surface.id, (surface, 1));
                    reply
                }
            }
            (Some("ioClient"), _) => {
                let Some(mut client) = self.rights.devices.clients.remove(&p) else {
                    return Ok(Some(Reply::status(ABSENT)));
                };
                let result = self.client_rpc(&mut client, id, b);
                if bb_trace && let Ok(reply) = &result && let Some(node) = client.node {
                    eprintln!("bb-client guest_ms={} pid={} tid={} node={node:?} mig={id} status={:#x}", self.world.clock.elapsed().as_millis(), self.process.pid, self.threads.tid, reply.status);
                }
                if id != 2816 {
                    self.rights.devices.clients.insert(p, client);
                }
                result?
            }
            _ => return Ok(None),
        };
        Ok(Some(r))
    }
    fn client_rpc(&mut self, client: &mut Client, id: u32, req: &[u8]) -> Result<Reply> {
        let node = client.node.unwrap();
        match id {
            2816 => {
                for id in client.surface_refs.keys() {
                    if !self.rights.devices.clients.values().any(|other|other.surface_refs.contains_key(id)) {self.release_surface_mapping(*id);}
                }
                if node.audio() && !self.rights.devices.clients.values().any(|other|other.node==Some(node)) {
                    self.rights.devices.audio_owners.remove(&(node as u32));
                }
                client.cancel_reads(&self.rights);
                return Ok(Reply::status(0));
            }
            2817 => return Ok(Reply::port(self.returned_service_port(node))),
            2818 => {
                if req.len() != 56 {
                    return Ok(Reply::status(BAD));
                }
                let port = word(req, 28)?;
                let ty = word(req, 48)?;
                if ty > 3 || port != 0 && self.rights.kind(port) != Some("receive") {
                    return Ok(Reply::status(BAD));
                }
                if port == 0 {
                    client.notification.remove(&ty);
                } else {
                    client.notification.insert(ty, port);
                    if node.audio() && ty==0 {client.audio_refcon=word(req,52)?;}
                }
                return Ok(Reply::status(0));
            }
            2819 if node.audio() && req.len()==64 => {
                let kind = word(req,48)?;
                let size=if kind==0 {4096} else if kind>>28==1 {
                    let stream_id=kind & 0x0fffffff;
                    let bpf=["input streams","output streams"].into_iter().filter_map(|k|node.property(k)).flat_map(|v|v.as_array().cloned().unwrap_or_default()).find(|s|s["stream ID"].as_u64()==Some(u64::from(stream_id))).and_then(|s|s["available formats"].as_array()?.iter().filter_map(|f|f["bytes per frame"].as_u64()).max());
                    let Some(size)=bpf.and_then(|b| b.checked_mul(node.property("io buffer frame size")?.as_u64()?)).and_then(|s|u32::try_from(s).ok()) else{return Ok(Reply::status(BAD));};size
                } else {return Ok(Reply::status(UNSUPPORTED));};
                if self.rights.kind(word(req,28)?)!=Some("task") {return Ok(Reply::status(BAD));}
                if let Some(mapping)=client.audio_mappings.get(&kind)
                    && let Some(icicle_vm::cpu::mem::MemoryMapping::Io(index))=self.vm.cpu.mem.mapping.get(mapping.address.into())
                    && self.shared_maps.get(*index).is_some_and(|m|std::rc::Rc::ptr_eq(&m.data,&mapping.data)) {
                    return Ok(Reply::value(words(&[mapping.address,size])));
                }
                let length=(size as usize).next_multiple_of(4096);
                let address=self.allocate(size,3)?;
                let data=client.audio_mappings.get(&kind).map(|m|m.data.clone()).unwrap_or_else(||crate::shared::SharedBytes::new(vec![0;length]));
                self.vm.cpu.mem.unmap_memory_len(address.into(),length as u64);
                self.shared_region(address.into(),length,3,&data,0);
                client.audio_mappings.insert(kind,AudioMapping{address,data});
                return Ok(Reply::value(words(&[address,size])));
            }
            2865 | 2866 => {}
            _ => return Ok(Reply::status(UNSUPPORTED)),
        };
        let Some(c) = Method::parse(self, req) else {
            return Ok(Reply::status(BAD));
        };
        if (self.program.contains("/CommCenter") || self.program.ends_with("/locationd")) && std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
            eprintln!("bb-method guest_ms={} pid={} tid={} node={node:?} selector={} scalars={:?} input={} max_scalars={} max_bytes={} out_size={}", self.world.clock.elapsed().as_millis(), self.process.pid, self.threads.tid, c.selector, c.scalars, c.input.len(), c.max_scalars, c.max_bytes, c.out_size);
            if matches!(c.selector, 7 | 12) && !c.input.is_empty() {
                eprintln!("bb-method-input bytes={:02x?}", &c.input[..c.input.len().min(32)]);
            }
            if node == Service::TrekDownloadInterface && c.selector == 7 && std::env::var_os("ALUMINA_TRACE_BB_PC").is_some() {
                self.trace_stack();
            }
            if node == Service::TrekDownloadInterface && c.selector == 7 && c.input.len() == 5
                && !client.traced_download_probe {
                client.traced_download_probe = true;
                eprintln!("bb-download first short write pipe={:?} bytes={:02x?}", c.scalars.first(), c.input);
            }
            if node == Service::ModemIf0 && c.selector == 7 && !client.traced_download_probe {
                client.traced_download_probe = true;
                eprintln!(
                    "bb-qmi first ModemIf0 write pipe={:?} bytes={:02x?} timeout={:?}",
                    c.scalars.first(),
                    c.input,
                    c.scalars.get(1),
                );
            }
        }
        if node == Service::ModemIf0 && c.selector == 1 && self.program.ends_with("/CommCenter")
            && std::env::var_os("ALUMINA_TRACE_USB_CLOSE").is_some() {
            self.trace_stack();
        }
        if node.modem_function() && node.download() != self.world.modem_download_mode.get() {
            return Ok(Reply::status(0xe00002c0)); // kIOReturnNoDevice on a detached function.
        }
        let mut data = vec![];
        let mut scalars = vec![];
        match node {
            Service::CameraIsp if c.selector==11 && c.scalars.len()==3 && c.input.is_empty() && c.max_scalars==0 && client.isp_open=>{
                let (addr,length)=(c.scalars[0] as u32,c.scalars[1] as usize);if length<8||length>4096{return Ok(Reply::status(BAD));}
                let command=self.read(addr,length)?;let opcode=u16::from_le_bytes(command[4..6].try_into().unwrap());
                let mut out=vec![0;length];out[4..6].copy_from_slice(&opcode.to_le_bytes());match (opcode,length){
                    (3,28)=>{out[8..12].copy_from_slice(&2u32.to_le_bytes());out[12..16].copy_from_slice(&24_000_000u32.to_le_bytes());}
                    (0x10d,140)=>{let channel=word(&command,8)?;if channel>1{return Ok(Reply::status(BAD));}out[8..12].copy_from_slice(&channel.to_le_bytes());out[32..36].copy_from_slice(&(if channel==0{0x145u32}else{0x7736}).to_le_bytes());out[96..100].copy_from_slice(&(if channel==0{10u32}else{1u32}).to_le_bytes());// Report distinct firmware buffer streams for image pixels and sensor statistics.
                        for (offset,value) in [(100,1u32),(104,4096),(116,2),(120,4096)] {out[offset..offset+4].copy_from_slice(&value.to_le_bytes());}}
                    (0x105|0x106,76)=>{let chan=word(&command,8)?;if chan>1{return Ok(Reply::status(BAD));}let preset=if opcode==0x105{client.cameras[chan as usize].preset}else{word(&command,12)?} as usize;
                        let sizes:&[(u16,u16)] = match chan {0=>&[(3264,2448),(2816,1584),(1632,1224),(1408,792),(2816,792),(1408,792),(640,360),(640,360),(2660,1496),(2112,1188)],1=>&[(640,480)],_=>return Ok(Reply::status(BAD))};
                        let Some(&(width,height))=sizes.get(preset) else{return Ok(Reply::status(BAD));};out[8..12].copy_from_slice(&chan.to_le_bytes());out[12..16].copy_from_slice(&(preset as u32).to_le_bytes());for (i,value) in [(16,width),(18,height),(20,width),(22,height),(28,30<<8)]{out[i..i+2].copy_from_slice(&value.to_le_bytes());}}
                    (0xc302,20)|(0xc00|0xc300,12)|(0x820e,36)|(0x8206|0x21a|0x218|0x229|0x0208|0x020a|0xa14,16)=>{
                        let chan=word(&command,8)?;if chan>1{return Ok(Reply::status(BAD));}
                        client.isp_settings.insert((chan,opcode),command[12..].to_vec());out.copy_from_slice(&command);
                    }
                    _ => {let Some(channel)=word(&command,8).ok().and_then(|n|client.cameras.get_mut(n as usize)) else{return Ok(Reply::status(BAD));};out.copy_from_slice(&command);
                        match channel.configure(opcode,&mut out,if word(&command,8)?==0{10}else{1}) {Some(true)=>{},Some(false)=>return Ok(Reply::status(BAD)),None=>return Ok(Reply::status(UNSUPPORTED))}
                    }
                }self.put(addr,&out)?;
            }
            Service::CameraIsp if c.selector==5 && client.isp_open && id==2866 && c.scalars.is_empty() => {
                let port=word(req,28)?;if self.rights.kind(port)!=Some("receive"){return Ok(Reply::status(BAD));}
                let Some(request)=crate::camera_frame::Request::parse(port,&c.input,&self.world.display.borrow()) else{return Ok(Reply::status(BAD));};
                let Some(camera)=client.cameras.iter_mut().find(|camera|camera.sensor_power) else{return Ok(Reply::status(ABSENT));};
                let capacity = 8usize.saturating_sub(camera.returning.len());
                if !request.queue(&mut camera.pending, capacity){return Ok(Reply::status(0xe00002d8));}
            }
            Service::CameraIsp if c.selector==14 && c.scalars.is_empty() && c.max_bytes==12 && client.isp_open=>{
                let now=self.world.clock.elapsed().as_nanos() as u64;data.extend(now.to_le_bytes());data.extend(crate::camera_frame::ticks(now).to_le_bytes());
            }
            Service::CameraIsp if c.selector==23 && c.scalars.len()==2 && c.input.is_empty() && c.max_scalars==0 && c.max_bytes==0 && client.isp_open => {
                let (channel,enable)=(c.scalars[0],c.scalars[1]);if channel>1||enable>1{return Ok(Reply::status(BAD));}
                let camera=&mut client.cameras[channel as usize];camera.sensor_power=enable==1;if enable==0{camera.streaming=false;camera.return_buffers();}
            }
            Service::CameraIsp if c.selector==4 && c.scalars.is_empty() && c.input.is_empty() && c.max_scalars==1 && client.isp_open => {scalars.push(u64::from(client.powered_channel.is_some()));}
            Service::CameraIsp if c.selector==7 && c.scalars.is_empty() && c.input.is_empty() && c.max_scalars==0 && client.isp_open => {client.powered_channel=None;}
            Service::CameraIsp if matches!(c.selector,12|13) && c.scalars.len()==1 && c.scalars[0]<=1 && c.input.is_empty() && c.max_scalars==0 && client.isp_open => {if c.selector==12 {client.powered_channel=Some(c.scalars[0]);}else if client.powered_channel==Some(c.scalars[0]){client.powered_channel=None;}}
            Service::CameraIsp if c.selector==0 && c.scalars.as_slice()==[0] && c.input.is_empty() && c.max_scalars==0 => {if client.isp_open{return Ok(Reply::status(0xe00002c5));}client.isp_open=true;}
            Service::CameraIsp if c.selector==1 && c.scalars.is_empty() && c.input.is_empty() && c.max_scalars==0 => {client.isp_open=false;client.cameras=Default::default();client.isp_settings.clear();}
            audio if audio.audio() && matches!(c.selector,0|1) && c.scalars.is_empty() && c.input.is_empty() && c.max_scalars==0 => {
                client.audio_clock=if c.selector==0 {
                    let rate=node.property("sample rate").and_then(|v|v.as_u64()).unwrap_or(0)>>32;
                    let ring=node.property("io buffer frame size").and_then(|v|v.as_u64()).unwrap_or(0);
                    if rate==0 || ring==0 {return Ok(Reply::status(BAD));}
                    Some(AudioClock{start:self.world.clock.elapsed().as_nanos() as u64,rate,ring,last_sample:None})
                }else{None};
                self.world.service_properties.borrow_mut().insert((audio as u32,"is running".into()),(c.selector==0).into());
            }
            audio if audio.audio() && c.selector==5 && c.max_scalars==0 && c.scalars.len()==1 && c.input.len()==40 => {
                let stream_id=c.scalars[0];let key=if stream_id==100 {"input streams"}else if stream_id==200 {"output streams"}else{return Ok(Reply::status(BAD));};
                let rate=u64::from_le_bytes(c.input[..8].try_into().unwrap());let fields=["format ID","format flags","bytes per packet","frames per packet","bytes per frame","channels per frame","bits per channel"];
                let mut props=self.world.service_properties.borrow_mut();let streams=props.entry((audio as u32,key.to_string())).or_insert_with(||audio.property(key).unwrap());let stream=&mut streams[0];
                let selected=stream["available formats"].as_array().unwrap().iter().find(|f|f["min sample rate"].as_u64().is_some_and(|min|min<=rate)&&f["max sample rate"].as_u64().is_some_and(|max|max>=rate)&&fields.iter().enumerate().all(|(i,k)|{let mut v=word(&c.input,8+i*4).unwrap();if *k=="format flags"{v &= !64;} f[k].as_u64()==Some(u64::from(v))})).cloned();
                let Some(mut format)=selected else{return Ok(Reply::status(BAD));};let fmt=format.as_object_mut().unwrap();fmt.remove("min sample rate");fmt.remove("max sample rate");fmt.insert("sample rate".into(),rate.into());stream["current format"]=format;
                if let Some(&port)=client.notification.get(&0) {let fc=|x:&[u8;4]|u32::from_be_bytes(*x);self.rights.enqueue_kernel(port,vec![17<<8,64,0,port,0,0,client.audio_refcon,1,stream_id as u32,fc(b"prop"),fc(b"sfmt"),fc(b"glob"),0,0,0,0]);}

            }
            audio if audio.audio() && c.selector==6 && c.max_scalars==0 && c.scalars.len()==2 && c.input.is_empty() => {
                let stream=c.scalars[0] as u32;
                let exists=["input streams","output streams"].into_iter().filter_map(|k|node.property(k)).any(|v|v.as_array().is_some_and(|streams|streams.iter().any(|s|s["stream ID"].as_u64()==Some(c.scalars[0]))));
                if !exists||c.scalars[1]>1{return Ok(Reply::status(BAD));}
                if c.scalars[1]==1 {client.active_streams.insert(stream);}else{client.active_streams.remove(&stream);}
            }
            audio if audio.audio() && c.selector==2 && c.scalars.len()==2 && c.max_scalars==1 && c.input.is_empty() => {
                let mut props=self.world.service_properties.borrow_mut();let controls=props.entry((audio as u32,"controls".to_string())).or_insert_with(||audio.property("controls").unwrap());
                let Some(ctrl)=controls.as_array_mut().unwrap().iter_mut().find(|v| v["control ID"].as_u64()==Some(c.scalars[0]))else{return Ok(Reply::status(BAD));};
                if ctrl["read only"].as_u64()!=Some(0){return Ok(Reply::status(NOT_PRIVILEGED));} ctrl["value"]=Value::from(c.scalars[1]);scalars.push(c.scalars[1]);
            }
            interface if interface.class() == "IOUSBInterface" && matches!(c.selector, 12 | 13)
                => {
                let [0, kind, request, 0, index, size, address, _, _] = c.scalars.as_slice()
                    else { return Ok(Reply::status(BAD)); };
                let is_out = c.selector == 12;
                if id != 2866 || word(req, 24)? != 1 || !c.input.is_empty() || c.out_size != 0
                    || c.max_bytes != 0 || c.max_scalars != if is_out { 0 } else { 1 }
                    || (*kind, *request) != if is_out { (0x21, 0) } else { (0xa1, 1) }
                    || interface.property("bInterfaceNumber").and_then(|v| v.as_u64()) != Some(*index)
                    || !(1..=65535).contains(size) {
                    return Ok(Reply::status(BAD));
                }
                let Ok(index) = u8::try_from(*index) else { return Ok(Reply::status(BAD)); };
                if client.usb_token.is_none() { return Ok(Reply::status(0xe00002cd)); }
                let [_, callback, context] = c.async_refs.as_slice() else { return Ok(Reply::status(BAD)); };
                let (Ok(callback), Ok(context), Ok(buffer)) = (u32::try_from(*callback), u32::try_from(*context), u32::try_from(*address))
                    else { return Ok(Reply::status(BAD)); };
                let port = word(req, 28)?;
                if callback == 0 || client.usb_wake_port != Some(port) || self.rights.kind(port) != Some("receive")
                    || buffer.checked_add(*size as u32 - 1).is_none() { return Ok(Reply::status(BAD)); }
                let read = UsbRead { port, callback, context, buffer, capacity: *size as u32 };
                if is_out {
                    let Ok(command) = self.read(buffer, *size as usize) else { return Ok(Reply::status(BAD)); };
                    let responses = client.usb_responses.entry(index).or_default();
                    if responses.len() >= 64 { return Ok(Reply::status(NO_SPACE)); }
                    let Some(response) = client.modem.respond(index, &command, self.pack.build) else { return Ok(Reply::status(BAD)); };
                    if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                        let offset = if command[4] == 0 {8} else {9};
                        eprintln!(
                            "bb-qmi OUT guest_ms={} interface={index} service={} msg={:#06x} request={:02x?}",
                            self.world.clock.elapsed().as_millis(),
                            command[4],
                            u16::from_le_bytes([command[offset],command[offset+1]]),
                            command,
                        );
                    }
                    responses.push_back(response);
                    // The control write completes first, as it does on a real
                    // host controller. The reply it produced then completes a
                    // bulk-in read that was submitted while the pipe was empty.
                    // Only when no read is pending does it raise a CDC
                    // notification for the interrupt pipe.
                    self.rights.enqueue_kernel(port, read.completion(0, *size as u32));
                    let pending = client.usb_bulk_pending.entry(index).or_default().pop_front();
                    if let Some(pending) = pending {
                        self.complete_bulk_read(index, &pending, responses);
                    } else {
                        *client.usb_notifications.entry(index).or_default() += 1;
                    }
                    // Fall through to the shared reply path so the tail of
                    // this RPC also completes any armed interrupt read.
                } else {
                    // A bulk-in read with nothing queued stays pending on a
                    // real pipe until a reply arrives. Completing it with a
                    // stall makes CommCenter's read worker stop re-reading
                    // the interface, so every later reply goes unread.
                    let responses = client.usb_responses.entry(index).or_default();
                    match self.fill_usb_read(&read, responses) {
                        None => {
                            client.usb_bulk_pending.entry(index).or_default().push_back(read);
                            return c.reply(self, Vec::new(), &[]);
                        }
                        Some((status, n)) => {
                            if status != 0 { return Ok(Reply::status(BAD)); }
                            self.log_usb_frames(index, &read, n);
                            self.rights.enqueue_kernel(port, read.completion(0, n));
                            // Fall through so the tail of this RPC completes
                            // the armed interrupt read with the CDC
                            // notification, which is the order the stock
                            // sel13 -> sel6 re-arm expects.
                            scalars.push(0);
                        }
                    }
                }
            }
            Service::TrekDownloadInterface | Service::ModemIf0 if id == 2865 && matches!(c.selector, 6 | 7) => {
                if client.usb_token.is_none() { return Ok(Reply::status(0xe00002cd)); }
                let [pipe, _, _, 0, 0] = c.scalars.as_slice() else { return Ok(Reply::status(BAD)); };
                if c.max_scalars != 0 { return Ok(Reply::status(BAD)); }
                let trace = std::env::var_os("ARMV7_TRACE_DEVICES").is_some();
                if c.selector == 7 {
                    if *pipe != 2 || c.out != 0 || c.max_bytes != 0 || c.out_size != 0 { return Ok(Reply::status(BAD)); }
                    if !c.input.is_empty() {
                        if let Some(sah) = client.sah.as_mut() {
                            let (event, packets) = match sah.accept(&c.input) {
                                Ok(reply) => reply,
                                Err(error) => {
                                    if trace {
                                        eprintln!(
                                            "bb-sah unsupported OUT length={} error={error:?} prefix={:02x?}",
                                            c.input.len(),
                                            &c.input[..c.input.len().min(16)],
                                        );
                                    }
                                    return Ok(Reply::status(UNSUPPORTED));
                                }
                            };
                            for packet in packets {
                                client.loader_reply.extend(packet);
                            }
                            if trace {
                                match event {
                                    crate::modem_usb::SahEvent::HelloResponse { version, mode, product } => {
                                        eprintln!(
                                            "bb-sah HelloResponse version={version} mode={mode} product={product:#06x}"
                                        );
                                    }
                                    crate::modem_usb::SahEvent::Data { image, offset, bytes, image_size } => {
                                        eprintln!(
                                            "bb-sah data image={image} offset={offset} bytes={bytes} image_size={image_size:?}"
                                        );
                                    }
                                    crate::modem_usb::SahEvent::Done { image } => {
                                        eprintln!(
                                            "bb-sah Done image={image}; DoneResponse and next Hello queued"
                                        );
                                    }
                                }
                            }
                            // A bare status reply carries no MIG body, so mach.rs emits a
                            // 36-byte message. The retail io_connect_method client stub only
                            // accepts that shape for a non-zero RetCode and otherwise returns
                            // MIG_TYPE_ERROR (-300), which made every SAH HelloResponse look
                            // like a failed bulk write. Always answer with the trailing output
                            // counts the stub validates.
                            return c.reply(self, Vec::new(), &[]);
                        }
                        let loader_version = std::env::var("ALUMINA_LOADER_VERSION").unwrap_or_else(|_| "1.0".into());
                        let Some(frame) = crate::modem_usb::loader_response(&c.input, &loader_version) else {
                            if trace { eprintln!("bb-loader unsupported OUT length={} prefix={:02x?}", c.input.len(), &c.input[..c.input.len().min(6)]); }
                            return Ok(Reply::status(UNSUPPORTED));
                        };
                        if client.loader_reply.len() + frame.len() > 2048 { return Ok(Reply::status(NO_SPACE)); }
                        client.loader_reply.extend(frame);
                        if trace {
                            eprintln!(
                                "bb-loader OUT command={:#04x} length={} digest={:#018x} prefix={:02x?}",
                                c.input.get(1).copied().unwrap_or(0),
                                c.input.len(),
                                loader_frame_digest(&c.input),
                                &c.input[..c.input.len().min(16)],
                            );
                        }
                        if c.input.get(1) == Some(&5) && node == Service::TrekDownloadInterface {
                            self.world.modem_reenumeration_pending.set(true);
                            self.retire_download_services();
                            if trace {
                                eprintln!(
                                    "bb-loader GO accepted; download USB re-enumeration pending"
                                );
                            }
                        }
                    }
                } else {
                    if *pipe != 1 || !c.input.is_empty() || (c.out == 0) != (c.out_size == 0)
                        || (c.out_size != 0 && c.max_bytes != 0) { return Ok(Reply::status(BAD)); }
                    let capacity = c.max_bytes.max(c.out_size) as usize;
                    let size = capacity.min(client.loader_reply.len());
                    if size == 0 && capacity != 0 {
                        if trace {
                            eprintln!(
                                "bb-loader IN empty capacity={capacity} timeout_ms={}",
                                c.scalars.get(1).copied().unwrap_or(0)
                            );
                        }
                        return Ok(Reply::status(0xe00002d6));
                    }
                    data.extend(client.loader_reply.iter().take(size).copied());
                    let prefix = data[..data.len().min(24)].to_vec();
                    let reply = c.reply(self, data, &[])?;
                    client.loader_reply.drain(..size);
                    if trace {
                        eprintln!("bb-loader IN bytes={size} prefix={prefix:02x?}");
                    }
                    return Ok(reply);
                }
            }
            interface if interface.class() == "IOUSBInterface" && matches!(c.selector, 6 | 9)
                => {
                if client.usb_token.is_none() { return Ok(Reply::status(0xe00002cd)); }
                if c.scalars.first() != Some(&1) || !c.input.is_empty() || c.max_bytes != 0
                    || c.max_scalars != 0 || c.out != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                if c.selector == 9 {
                    if id != 2865 || c.scalars.len() != 1 { return Ok(Reply::status(BAD)); }
                    client.cancel_reads(&self.rights);
                } else {
                    let [_, 0, 0, buffer, capacity] = c.scalars.as_slice() else { return Ok(Reply::status(BAD)); };
                    let [_, callback, context] = c.async_refs.as_slice() else { return Ok(Reply::status(BAD)); };
                    if id != 2866 || word(req, 24)? != 1 { return Ok(Reply::status(BAD)); }
                    let port = word(req, 28)?;
                    if client.usb_wake_port != Some(port) || self.rights.kind(port) != Some("receive") {
                        return Ok(Reply::status(BAD));
                    }
                    let (Ok(buffer), Ok(capacity), Ok(callback), Ok(context)) =
                        (u32::try_from(*buffer), u32::try_from(*capacity), u32::try_from(*callback), u32::try_from(*context))
                        else { return Ok(Reply::status(BAD)); };
                    if callback == 0 || !(1..=4096).contains(&capacity) || buffer.checked_add(capacity - 1).is_none()
                        || !(0..capacity).all(|n| self.vm.cpu.mem.get_perm(u64::from(buffer + n)) & icicle_vm::cpu::mem::perm::WRITE != 0) {
                        return Ok(Reply::status(BAD));
                    }
                    let index = interface.property("bInterfaceNumber").and_then(|v| v.as_u64()).and_then(|n| u8::try_from(n).ok())
                        .ok_or_else(|| anyhow::anyhow!("interface without number"))?;
                    let reads = client.usb_reads.entry(index).or_default();
                    if reads.len() >= 64 { return Ok(Reply::status(NO_SPACE)); }
                    reads.push_back(UsbRead { port, callback, context, buffer, capacity });
                }
            }
            interface if interface.class() == "IOUSBInterface" && c.selector == 28 => {
                let [first, second] = c.scalars.as_slice() else { return Ok(Reply::status(BAD)); };
                let (Ok(first), Ok(second)) = (u32::try_from(*first), u32::try_from(*second)) else { return Ok(Reply::status(BAD)); };
                if id != 2865 || !c.input.is_empty() || c.max_bytes != 0 || c.max_scalars != 0 || c.out != 0 || c.out_size != 0 { return Ok(Reply::status(BAD)); }
                // The firmware submits an interface power hint. Store it for the
                // connection lifetime. The offline link stays powered while open.
                client.usb_idle_policy = Some([first, second]);
            }
            interface if interface.class() == "IOUSBInterface" && c.selector == 5 => {
                if id != 2865 || c.scalars.len() != 1 || !c.input.is_empty() || c.max_scalars != 5 || c.max_bytes != 0 || c.out != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                let pipe = u8::try_from(c.scalars[0]).ok();
                let number = interface.property("bInterfaceNumber").and_then(|x| x.as_u64()).and_then(|n| u8::try_from(n).ok());
                let Some(properties) = number.zip(pipe).and_then(|(n, p)| crate::modem_usb::pipe_properties(n, p)) else {
                    return Ok(Reply::status(0xe0004061));
                };
                scalars.extend(properties);
            }
            interface if interface.modem_interface().is_some() && c.selector == 11 => {
                let [pipe, 0 | 1] = c.scalars.as_slice() else { return Ok(Reply::status(BAD)); };
                if id != 2865 || !c.input.is_empty() || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 || client.usb_token.is_none() {
                    return Ok(Reply::status(BAD));
                }
                if u8::try_from(*pipe).ok().and_then(|p| crate::modem_usb::pipe_properties(interface.modem_interface().unwrap(), p)).is_none() {
                    return Ok(Reply::status(0xe0004061));
                }
                // The virtual endpoints are already unstalled.
            }
            Service::ModemUsb | Service::TrekDownloadDevice if c.selector == 16 => {
                if id != 2865 || !c.scalars.is_empty() || !c.input.is_empty() || c.max_scalars != 1 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                // IOUSBDevice GetDeviceInformation for the enumerated, enabled internal HSIC port.
                scalars.push(1 | (1 << 2) | (1 << 3) | (1 << 4));
            }
            Service::ModemUsb | Service::TrekDownloadDevice if c.selector == 4 => {
                if id != 2865 || c.scalars.as_slice() != [0] || !c.input.is_empty() || c.max_scalars != 0 || (c.out == 0) != (c.out_size == 0) || c.out != 0 && c.max_bytes != 0 {
                    return Ok(Reply::status(BAD));
                }
                data = if node.download() { crate::modem_usb::download_configuration() } else { crate::modem_usb::configuration() };
            }
            interface if interface.class() == "IOUSBInterface" && c.selector == 22 => {
                if id != 2866 || req.get(3).is_none_or(|b| b & 128 == 0) || word(req,24)? != 1 || !c.scalars.is_empty() || !c.input.is_empty() || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                let port=word(req,28)?;
                if port != 0 && self.rights.kind(port) != Some("receive") { return Ok(Reply::status(BAD)); }
                client.usb_wake_port=(port!=0).then_some(port);
            }
            interface if interface.class() == "IOUSBInterface" && matches!(c.selector,0|1) => {
                if id != 2865 || !c.input.is_empty() || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 || c.scalars.len() != usize::from(c.selector == 0) {
                    return Ok(Reply::status(BAD));
                }
                let mut owners=self.world.usb_interface_owners.borrow_mut();
                let key=interface as u32;
                let held=owners.get(&key).and_then(std::rc::Weak::upgrade);
                let mine=held.as_ref().zip(client.usb_token.as_ref()).is_some_and(|(a,b)| std::rc::Rc::ptr_eq(a,b));
                if c.selector == 0 {
                    if held.is_some() && !mine { return Ok(Reply::status(0xe00002c5)); }
                    let token=client.usb_token.get_or_insert_with(|| std::rc::Rc::new(()));
                    owners.insert(key,std::rc::Rc::downgrade(token));
                    if interface.download() && self.world.modem_reenumeration_pending.get() {
                        self.world.modem_reenumeration_pending.set(false);
                        let osbl = self
                            .pack
                            .file("/usr/local/standalone/firmware/Baseband/Trek/osbl.mbn")
                            .ok();
                        let amss = self
                            .pack
                            .file("/usr/local/standalone/firmware/Baseband/Trek/amss.mbn")
                            .ok();
                        let sah = crate::modem_usb::Sah::from_members(
                            osbl.as_deref(),
                            amss.as_deref(),
                        );
                        let has_images = sah.has_images();
                        let image_count = sah.image_count();
                        let sah = client.sah.get_or_insert(sah);
                        if has_images {
                            client.loader_reply.extend(sah.hello());
                        }
                        if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                            eprintln!(
                                "bb-loader second-stage download interface opened; images={image_count} SAH Hello queued={has_images}"
                            );
                        }
                    }
                } else if mine {
                    let programmed = client
                        .sah
                        .as_ref()
                        .is_some_and(crate::modem_usb::Sah::finished);
                    owners.remove(&key);
                    drop(owners);
                    client.usb_token=None;
                    client.cancel_reads(&self.rights);
                    client.loader_reply.clear();
                    client.sah = None;
                    client.usb_responses.clear();
                    client.usb_notifications.clear();
                    client.modem = Default::default();
                    // A fully programmed target leaves the download function
                    // and enumerates as the QMI modem. CommCenter keeps
                    // restarting the whole programming cycle while it still
                    // finds the download device here.
                    if programmed {
                        self.world.modem_sah_complete.set(true);
                        self.world.modem_download_mode.set(false);
                        self.world.modem_reenumeration_pending.set(false);
                        self.retire_download_services();
                        if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                            eprintln!(
                                "bb-loader second-stage complete; QMI re-enumeration pending"
                            );
                        }
                    }
                }
            }
            interface if interface.class() == "IOUSBInterface" && c.selector == 2 => {
                if id != 2865 || !c.scalars.is_empty() || !c.input.is_empty() || c.max_scalars != 1 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                // The kernel exports the parent device as a new send right to
                // this client. Returning the cached name leaves the caller with
                // a right it does not own, so its first retain fails and the
                // device plugin is torn down before it can open a pipe.
                let parent = self.returned_service_port(interface.parent().unwrap());
                scalars.push(u64::from(parent));
            }
            // TelephonyBasebandControllerGetReset reads one 64-bit scalar and
            // converts it to a boolean. A powered-down modem is held in reset.
            Service::BasebandN94 if c.selector == 4 => {
                if id != 2865 || !c.scalars.is_empty() || !c.input.is_empty()
                    || c.max_scalars != 1 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                scalars.push(u64::from(self.world.pending_modem_boot.get().is_none()));
            }
            Service::BasebandN94 if matches!(c.selector, 15 | 20) => {
                if id != 2865 || c.max_bytes != 0 || c.max_scalars != 0 || c.out_size != 0
                    || (c.selector == 15 && (!matches!(c.scalars.as_slice(), [0 | 1]) || !c.input.is_empty()))
                    || (c.selector == 20 && (!c.scalars.is_empty() || c.input.len() != 64 || !c.input.contains(&0))) {
                    return Ok(Reply::status(BAD));
                }
                if c.selector == 15 { client.hsic_ready = c.scalars[0] == 1; }
                else { client.modem_context.clone_from(&c.input); }
            }
            // PowerOn and the power-cycle request both bring the offline transport up.
            Service::BasebandN94 if matches!(c.selector, 1 | 7) => {
                let expected: &[u64] = if c.selector == 1 { &[1] } else { &[] };
                if id != 2865 || c.scalars != expected || !c.input.is_empty() || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                if self.pack.ios6() && self.world.offline_modem && c.selector == 7 && self.world.pending_modem_boot.get().is_some() {
                    if !self.world.modem_sah_complete.get() {
                        self.world.modem_download_mode.set(true);
                        self.world.pending_modem_boot.set(None);
                        if let Some(stats) = self.world.service_properties.borrow_mut().get_mut(&(Service::ModemPort as u32, "port-statistics".into())) {
                            stats["kPortStatConnectCount"] = json!(stats["kPortStatConnectCount"].as_u64().unwrap_or(0) + 1);
                        }
                    } else {
                        // The programmed target no longer accepts a download
                        // power cycle; bring the QMI functions up instead.
                        self.enumerate_offline_modem();
                    }
                } else {
                    self.enumerate_offline_modem();
                }
            }
            // TelephonyBasebandClearFreqList: the desense controller calls it
            // when the NAS QMI client reports state. The wrapper asks for no
            // scalars or bytes, and the caller only logs the status.
            Service::BasebandN94 if c.selector == 17 => {
                if id != 2865 || !c.scalars.is_empty() || !c.input.is_empty()
                    || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
            }
            Service::IpAppender if c.selector == 4 => {
                if c.input.len() != 8 || !c.scalars.is_empty() || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
                client.dormancy = [word(&c.input, 0)?, word(&c.input, 4)?];
            }
            Service::IpAppender if c.selector == 6 => {
                let capacity = if c.out != 0 { c.out_size } else { c.max_bytes };
                if !c.input.is_empty() || !c.scalars.is_empty() || c.max_scalars != 0 || capacity < 8 {
                    return Ok(Reply::status(BAD));
                }
                // The simulated interface has no radio sleep-time correction.
                data = 0u64.to_le_bytes().to_vec();
            }
            // AppleIPAppenderInterface::setLinkQualityMetric(int) sends one
            // scalar and expects no output. The simulated link has no quality
            // metric to record, so the value is accepted and dropped.
            Service::IpAppender if c.selector == 8 => {
                if id != 2865 || c.scalars.len() != 1 || !c.input.is_empty()
                    || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
            }
            // AppleIPAppenderInterface::restartDormancyCheck takes no arguments.
            Service::IpAppender if c.selector == 9 => {
                if id != 2865 || !c.scalars.is_empty() || !c.input.is_empty()
                    || c.max_scalars != 0 || c.max_bytes != 0 || c.out_size != 0 {
                    return Ok(Reply::status(BAD));
                }
            }
            Service::BasebandN94 | Service::IpAppender => {
                eprintln!("unsupported IOKit method {} selector={}", node.class(), c.selector);
                return Ok(Reply::status(UNSUPPORTED));
            }
            Service::MobileFileIntegrity => {
                if c.selector != 1 { return Ok(Reply::status(UNSUPPORTED)); }
                if id != 2865 || c.input.len() != 32 || !c.scalars.is_empty() || c.max_scalars != 0
                    || (c.out == 0) != (c.out_size == 0) || (c.out != 0 && c.max_bytes != 0) {
                    return Ok(Reply::status(BAD));
                }
                let pid = word(&c.input, 20)?;
                let version = word(&c.input, 28)?;
                let records = self.world.records.borrow();
                let subject = if pid == self.process.pid {
                    Some(&self.process)
                } else {
                    records.get(&pid).map(|(process, _)| process)
                };
                let Some(subject) = subject.filter(|p| p.image_version == version
                    && !self.world.exits.borrow().contains_key(&pid)) else {
                    return Ok(Reply::status(ABSENT));
                };
                let Some(xml) = &subject.firmware_entitlements else {
                    return Ok(Reply::status(NOT_PRIVILEGED));
                };
                if !xml.is_empty() {
                    let capacity = if c.out != 0 { c.out_size } else { c.max_bytes };
                    if xml.len() + 1 > capacity as usize { return Ok(Reply::status(NO_SPACE)); }
                    data.extend_from_slice(xml);
                    data.push(0);
                }
            }
            Service::KeyStore => {
                if std::env::var_os("ARMV7_TRACE_DEVICES").is_some() {
                    eprintln!(
                        "AppleKeyStore selector={} pid={}",
                        c.selector, self.process.pid
                    );
                }
                match c.selector {
                    0 | 4 | 5 | 8 | 9 | 12 | 13 | 15 | 19 => {}
                    2 | 6 => scalars.push(1),
                    7 => scalars.push(4),
                    14 => scalars.push(0),
                    17 => scalars.push(3),
                    23 => data.extend_from_slice(&DEVICE_UUID),
                    _ => return Ok(Reply::status(UNSUPPORTED)),
                }
            }
            Service::Surfaces if matches!(c.selector, 10 | 23 | 25) => scalars.push(0),
            Service::Surfaces if c.selector == 16 => data = words(&[63, 63, 65536, 4096, 4096]),
            Service::Surfaces if matches!(c.selector,8|9) => {
                let input=&c.input;
                let required = crate::display::Surface::descriptor_len(self.pack.ios_major());
                if id!=2865 || !c.scalars.is_empty() || c.max_scalars!=0 || (c.out!=0 && c.out_size<required) || (c.out==0 && c.max_bytes<required) {return Ok(Reply::status(BAD));}
                let surface=match (c.selector,input.len()) {
                    (8,28)=>self.wrap_image(word(input,0)?,word(input,4)?,word(input,8)?,word(input,12)?,word(input,16)?,word(input,20)?,word(input,24)?),
                    (9,16) if word(input,4)?==0 && word(input,12)?==0=>{let size=word(input,8)?; self.wrap_image(size,1,0,1,size,size,word(input,0)?)},
                    _=>return Ok(Reply::status(BAD)),
                };
                let Some(s)=surface else{return Ok(Reply::status(UNSUPPORTED));};
                data=s.descriptor(self)?;client.surface_refs.insert(s.id,(s,1));
            }
            Service::Surfaces => {
                let surface = if c.selector == 0 {
                    let Some(d) = property(&c.input) else {
                        return Ok(Reply::status(BAD));
                    };
                    let s = self.world.display.borrow_mut().allocate_properties(&d);
                    s
                } else {
                    let id = if matches!(c.selector, 1 | 6 | 17 | 18) {
                        c.scalars.first().and_then(|&n| u32::try_from(n).ok())
                    } else {
                        word(&c.input, 0).ok()
                    };
                    id.and_then(|id| self.world.display.borrow().surface(id))
                };
                let Some(s) = surface else {
                    return Ok(Reply::status(if c.selector == 0 { BAD } else { ABSENT }));
                };
                match c.selector {
                    0 | 2 | 4 | 6 => {
                        let Ok(desc) = s.descriptor(self) else {return Ok(Reply::status(0xe00002bd));};
                        if matches!(c.selector,0|6) {
                            client.surface_refs.entry(s.id).or_insert_with(||(s.clone(),0)).1+=1;
                        }
                        data = desc;
                    }
                    1 => {
                        let Some((_,count)) = client.surface_refs.get_mut(&s.id) else {
                            return Ok(Reply::status(BAD));
                        };
                        *count -= 1;
                        if *count == 0 {
                            client.surface_refs.remove(&s.id);
                            if !self.rights.devices.clients.values().any(|other|other.surface_refs.contains_key(&s.id)) {
                                self.release_surface_mapping(s.id);
                            }
                        }
                    }
                    17 | 18 => {
                        if c.scalars.len() != 1 {
                            return Ok(Reply::status(BAD));
                        }
                        if c.selector == 17 {
                            let hold=client.surface_uses.entry(s.id).or_insert_with(|| std::rc::Rc::new(SurfaceUse { surface:s, count:Default::default() }));
                            if !hold.adjust(true) {return Ok(Reply::status(BAD));}
                        } else {
                            let Some(hold)=client.surface_uses.get(&s.id) else {return Ok(Reply::status(BAD));};
                            if !hold.adjust(false) {return Ok(Reply::status(BAD));}
                            if hold.count.get()==0 {client.surface_uses.remove(&s.id);}
                        }
                    }
                    11 => {
                        let Some(v) = property(&c.input[4..]) else {
                            return Ok(Reply::status(BAD));
                        };
                        let Some(pair) = v.as_array().filter(|v| v.len() == 2) else {
                            return Ok(Reply::status(BAD));
                        };
                        let Some(key) = pair[1].as_str() else {
                            return Ok(Reply::status(BAD));
                        };
                        s.properties
                            .borrow_mut()
                            .insert(key.to_owned(), pair[0].clone());
                    }
                    12 | 13 => {
                        let key = String::from_utf8_lossy(
                            c.input[4..].split(|b| *b == 0).next().unwrap_or(&[]),
                        );
                        let mut props = s.properties.borrow_mut();
                        if c.selector == 13 {
                            if key.is_empty() {
                                props.clear();
                            } else {
                                props.remove(key.as_ref());
                            }
                        } else {
                            let value = if key.is_empty() {
                                Value::Object(props.clone())
                            } else if let Some(v) = props.get(key.as_ref()) {
                                v.clone()
                            } else {
                                // IOSurfaceClientCopyValue returns nil on a successful zero-byte result.
                                s.header.borrow_mut()[s.metadata+16..s.metadata+20].fill(0);
                                return c.reply(self,Vec::new(),&[]);
                            };
                            data = serialize(&value).into_bytes();
                            data.push(0);
                            s.header.borrow_mut()[s.metadata + 16..s.metadata + 20]
                                .copy_from_slice(&(data.len() as u32).to_le_bytes());
                            if data.len()
                                > if c.out != 0 { c.out_size } else { c.max_bytes } as usize
                            {
                                return Ok(Reply::status(0xe00002db));
                            }
                        }
                    }
                    3 | 5 => {
                        if c.input.get(4).is_none_or(|n| n & 1 == 0) {
                            s.modified();
                        }
                        data = words(&[s.seed()]);
                    }
                    _ => return Ok(Reply::status(UNSUPPORTED)),
                }
            }
            Service::Scaler if c.selector==4 => {
                if id!=2865 || c.input.len()!=100 || !c.scalars.is_empty() || c.max_scalars!=0 || c.max_bytes!=0 {return Ok(Reply::status(BAD));}
                let bytes=&c.input;
                if word(bytes,32)?!=0 || word(bytes,36)?!=0 || word(bytes,40)?!=0 {return Ok(Reply::status(UNSUPPORTED));}
                let callback=word(bytes,0)?;let port=client.notification.get(&0).copied();
                if callback!=0 && port.is_none(){return Ok(Reply::status(ABSENT));}
                let display=self.world.display.borrow();
                let (Some(src),Some(dst))=(display.surface(word(bytes,24)?),display.surface(word(bytes,28)?)) else{return Ok(Reply::status(ABSENT));};
                let rect=|off|->Result<[u32;4]>{Ok([word(bytes,off)?,word(bytes,off+4)?,word(bytes,off+8)?,word(bytes,off+12)?])};
                if !src.scale_nv12(&dst,rect(48)?,rect(64)?,word(bytes,44)?){return Ok(Reply::status(UNSUPPORTED));}
                if let Some(port)=port.filter(|_|callback!=0){
                    self.rights.enqueue_kernel(port,vec![0,72,0,port,0,53,8,150,0,callback,word(bytes,8)?,0,0,0,0,0,0,word(bytes,16)?]);
                }
            }
            Service::Scaler => {
                if c.selector != 0 {
                    return Ok(Reply::status(UNSUPPORTED));
                }
                if c.input.len() != 52 {
                    return Ok(Reply::status(BAD));
                }
                if c.input[..24]
                    .iter()
                    .chain(&c.input[32..49])
                    .any(|b| *b != 0)
                {
                    return Ok(Reply::status(UNSUPPORTED));
                }
                let display = self.world.display.borrow();
                let (Some(src), Some(dst)) = (
                    display.surface(word(&c.input,24)?),
                    display.surface(word(&c.input,28)?),
                ) else {
                    return Ok(Reply::status(ABSENT));
                };
                if !src.scale_to(&dst) {
                    return Ok(Reply::status(UNSUPPORTED));
                }
            }
            Service::Panel | Service::Tv => {
                let external = node == Service::Tv;
                let (w, h) = if external {
                    (720, 480)
                } else {
                    (WIDTH as u32, HEIGHT as u32)
                };
                match c.selector {
                    3 => {
                        let id = match &client.display_surface {
                            Some(surface) => surface.id,
                            None => {
                                let s = self
                                    .world
                                    .display
                                    .borrow_mut()
                                    .allocate(w, h, 4, None, None, BGRA)
                                    .unwrap();
                                client.display_surface = Some(s.clone());
                                s.id
                            }
                        };
                        scalars.push(id.into());
                    }
                    4 => {
                        client.swap = client.swap.wrapping_add(1);
                        scalars.push(client.swap.into());
                    }
                    5 => {
                        if client.swap < 5 && c.input.len() >= 140 && std::env::var_os("ALUMINA_TRACE_DISPLAY_LAYERS").is_some() {
                            let (dest_off, mask_off) = if c.input.len() >= 216 { (136, 184) } else { (64, 112) };
                            let words = |offset| -> Result<Vec<u32>> { (offset..offset + 16).step_by(4).map(|at| word(&c.input, at)).collect() };
                            eprintln!("display submission pid={} program={} swap={} len={} layers={:x?} surfaces={:x?} source={:?} destination={:?}", self.process.pid, self.program, client.swap, c.input.len(), words(mask_off)?, words(4)?, words(16)?, words(dest_off)?);
                            let display = self.world.display.borrow();
                            for i in 0..3 {
                                if let Some(surface) = display.surface(word(&c.input, 4 + 4 * i)?) {
                                    let bytes = surface.data.borrow();
                                    let payload = &bytes[surface.offset as usize..surface.bytes as usize];
                                    let nonzero = payload.chunks_exact(4).filter(|pixel| pixel[..3] != [0;3]).count();
                                    let opaque = payload.chunks_exact(4).filter(|pixel| pixel[3] == 255).count();
                                    eprintln!("display layer index={i} id={} dimensions={}x{} format={:x} source={:?} destination={:?} colored={nonzero} opaque={opaque}", surface.id, surface.width, surface.height, surface.format, words(16 + 16*i)?, words(dest_off + 16*i)?);
                                }
                            }
                        }
                        if c.input.len() < 140
                            || !external && self.world.display.borrow().swap(&c.input, self.pack.ios6()).is_none()
                        {
                            return Ok(Reply::status(BAD));
                        }
                        if !external {
                            let now = self.world.clock.elapsed().as_nanos() as u64;
                            if let Some(t) = crate::display::trace_time() {
                                eprintln!("guest-clock {t:.6} {:.6}", now as f64 / 1e9);
                            }
                            for c in self.rights.devices.clients.values_mut().chain(std::iter::once(&mut *client)) {
                                if let Some(v) = &mut c.vblank
                                    && now.saturating_sub(v.last_delivered) >= REFRESH_NS / 2
                                    && v.next > now + 2_000_000
                                {
                                    v.next = now;
                                }
                            }
                        }
                    }
                    6 => {}
                    7 => scalars.push(if external { 2 } else { 1 }),
                    8 => scalars.extend([w as u64, h as u64]),
                    9 => {
                        client.vblank = None;
                        if !external
                            && client.notification.contains_key(&0)
                            && let Some(&callback) = c.scalars.first()
                            && callback != 0
                        {
                            client.vblank = Some(Vblank {
                                callback: callback as u32,
                                context: c.scalars.get(1).copied().unwrap_or(0) as u32,
                                count: 0,
                                next: self.world.clock.elapsed().as_nanos() as u64 + REFRESH_NS,
                                last_delivered: 0,
                            });
                        }
                    }
                    12 => {
                        if !external && let Some(&on) = c.scalars.first() {
                            let display = self.world.display.borrow();
                            let mut frame = display.monitor.lock().unwrap();
                            let changed = frame.asleep != (on == 0);
                            if changed {
                                frame.asleep = on == 0;
                                frame.sequence = frame.sequence.wrapping_add(1);
                                if on != 0 {
                                    let next = self.world.clock.elapsed().as_nanos() as u64 + REFRESH_NS;
                                    for c in self
                                        .rights
                                        .devices
                                        .clients
                                        .values_mut()
                                        .chain(std::iter::once(&mut *client))
                                    {
                                        if let Some(v) = &mut c.vblank {
                                            v.next = next;
                                        }
                                    }
                                }
                            }
                            drop(frame);
                            drop(display);
                            if changed {
                                crate::ui::request_redraw();
                            }
                        }
                        scalars.resize(c.max_scalars as usize, 0);
                    }
                    18 => scalars.push(u64::from(!external)),
                    25 => scalars.push(0),
                    27 => {
                        for i in 0..768u32 {
                            data.extend(((i & 255) * 341 / 85).to_le_bytes());
                        }
                    }
                    28 => scalars.push(326),
                    29 => scalars.extend([0, 0, w.into(), h.into()]),
                    1 | 2 | 10 | 11 | 13 | 14 | 15 | 16 | 17 | 19 | 20 | 21 | 22 | 23 | 30 | 31
                    | 32 | 33 | 41 | 43 | 44 => scalars.resize(c.max_scalars as usize, 0),
                    _ => return Ok(Reply::status(UNSUPPORTED)),
                }
            }
            _ => return Ok(Reply::status(UNSUPPORTED)),
        }
        let interface = node.property("bInterfaceNumber").and_then(|v| v.as_u64()).unwrap_or_default() as u8;
        while client.usb_notifications.get(&interface).copied().unwrap_or(0) > 0 {
            let Some(read) = client.usb_reads.entry(interface).or_default().pop_front() else { break; };
            let notification = [0xa1, 1, 0, 0, interface, 0, 0, 0];
            let n = notification.len().min(read.capacity as usize);
            let (status, bytes) = if self.put(read.buffer, &notification[..n]).is_ok() {
                *client.usb_notifications.entry(interface).or_default() -= 1;
                (0, n as u32)
            } else { (BAD, 0) };
            self.rights.enqueue_kernel(read.port, read.completion(status, bytes));
        }
        c.reply(self, data, &scalars)
    }
}

#[cfg(test)]
mod entitlement_tests {
    use super::*;
    use crate::pack::Pack;
    use std::path::Path;

    fn request(token: &[u32; 8], capacity: u32) -> Vec<u8> {
        let mut fields = vec![0, 0, 0, 0, 0, 2865, 0, 1, 1, 0, 32];
        fields.extend(token);
        fields.extend([0, 0, 0, 0, capacity, 0, 0, 0, 0, 0]);
        fields[1] = fields.len() as u32 * 4;
        words(&fields)
    }

    #[test]
    fn amfi_looks_up_the_live_executable_named_in_the_audit_token() -> Result<()> {
        let spec = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut machine = Machine::empty(Pack::empty(), &spec, "/caller", false)?;
        let mut client = Client { node: Some(Service::MobileFileIntegrity), ..Default::default() };
        let mut subject = machine.process.clone();
        subject.pid += 1;
        subject.firmware_entitlements = Some(b"<dict/>".as_slice().into());
        let token = subject.audit_token();
        machine.world.records.borrow_mut().insert(subject.pid, (subject.clone(), "/subject".into()));
        let ok = machine.client_rpc(&mut client, 2865, &request(&token, 8))?;
        assert_eq!(ok.status, 0);
        assert_eq!(word(&ok.payload, 0)?, 8);
        assert_eq!(&ok.payload[4..12], b"<dict/>\0");
        assert_eq!(machine.client_rpc(&mut client, 2865, &request(&token, 7))?.status, NO_SPACE);
        subject.image_version += 1;
        subject.firmware_entitlements = None;
        machine.world.records.borrow_mut().insert(subject.pid, (subject.clone(), "/replacement".into()));
        assert_eq!(machine.client_rpc(&mut client, 2865, &request(&token, 8))?.status, ABSENT);
        let current = request(&subject.audit_token(), 8);
        assert_eq!(machine.client_rpc(&mut client, 2865, &current)?.status, NOT_PRIVILEGED);
        machine.world.exits.borrow_mut().insert(subject.pid, 0);
        assert_eq!(machine.client_rpc(&mut client, 2865, &current)?.status, ABSENT);
        Ok(())
    }
}

#[cfg(test)]
mod matching_tests {
    use super::*;

    fn method_request(selector: u32, scalars: &[u64]) -> Vec<u8> {
        let mut request = vec![0; 32];
        request[20..24].copy_from_slice(&2865u32.to_le_bytes());
        request.extend_from_slice(&selector.to_le_bytes());
        request.extend_from_slice(&(scalars.len() as u32).to_le_bytes());
        for scalar in scalars {
            request.extend_from_slice(&scalar.to_le_bytes());
        }
        request.extend_from_slice(&0u32.to_le_bytes()); // input length
        request.extend_from_slice(&0u64.to_le_bytes()); // input source
        request.extend_from_slice(&0u64.to_le_bytes()); // input size
        request.extend_from_slice(&0u32.to_le_bytes()); // max bytes
        let max_scalars = u32::from(selector == 2); // IOUSBInterfaceUserClientV2::GetDevice returns one io_service_t
        request.extend_from_slice(&max_scalars.to_le_bytes()); // max scalars
        request.extend_from_slice(&0u64.to_le_bytes()); // output source
        request.extend_from_slice(&0u64.to_le_bytes()); // output size
        request
    }

    fn append_string(req: &mut Vec<u8>, data: &[u8]) {
        req.extend_from_slice(&[0x3c; 4]); // Ignore MIG padding from the sender.
        req.extend_from_slice(&((data.len() + 1) as u32).to_le_bytes());
        req.extend_from_slice(data);
        req.push(0);
        req.resize(req.len().next_multiple_of(4), 0x3c);
    }

    #[test]
    fn returned_service_ports_copy_a_send_right_for_each_caller() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/lookup", false)?;
        let task = m.trap(-28, 0, 0, 0, 0, 0)?;
        let service = m.service_port(Service::TrekDownloadDevice);
        assert_eq!(m.rights.send_right_count(service), 1);

        for _ in 0..3 {
            let iterator = m.iterator(vec![RegistryEntry::Service(Service::TrekDownloadDevice)]);
            let returned = m
                .device_rpc(Some("ioIterator"), 2802, iterator, &[])?
                .unwrap()
                .port;
            assert_eq!(returned, Some(service));
            assert_eq!(m.rights.send_right_count(service), 2);
            assert_eq!(m.trap(-18, task, service, 0, 0, 0)?, 0);
            assert_eq!(m.rights.send_right_count(service), 1);
        }

        let client = Client { node: Some(Service::TrekDownloadDevice), ..Default::default() };
        assert_eq!(m.client_rpc(&mut client.clone(), 2817, &[])?.port, Some(service));
        assert_eq!(m.rights.send_right_count(service), 2);
        assert_eq!(m.trap(-18, task, service, 0, 0, 0)?, 0);
        assert_eq!(m.rights.send_right_count(service), 1);
        Ok(())
    }

    #[test]
    fn usb_interface_get_device_exports_a_fresh_send_right_to_the_caller() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/lookup", false)?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = true;
        let task = m.trap(-28, 0, 0, 0, 0, 0)?;
        let device = m.service_port(Service::ModemUsb);
        let before = m.rights.send_right_count(device);

        for _ in 0..2 {
            let mut client = Client { node: Some(Service::ModemIf3), ..Default::default() };
            // IOUSBInterfaceUserClientV2::start -> CreateIOAccessor, then
            // GetDevice -> IOObjectRetain(inService) on the exported right.
            assert_eq!(m.client_rpc(&mut client, 2865, &method_request(0, &[0]))?.status, 0);
            let reply = m.client_rpc(&mut client, 2865, &method_request(2, &[]))?;
            assert_eq!(reply.status, 0);
            // body = [data_len=0][n_scalars=1][scalar: u64][written=0]
            assert_eq!(word(&reply.payload, 8)?, device);
            assert_eq!(m.rights.send_right_count(device), before + 1);
            // The plugin retains the device it was handed; that retain must
            // succeed even when the cached name has no reference in this task.
            assert_eq!(m.trap(-19, task, device, 0, 1, 0)?, 0);
            assert_eq!(m.rights.send_right_count(device), before + 2);
            // The plugin releases its retained device, then its exported right.
            // The plugin releases its retained device, then its exported right.
            assert_eq!(m.trap(-18, task, device, 0, 0, 0)?, 0);
            assert_eq!(m.rights.send_right_count(device), before + 1);
            assert_eq!(m.trap(-18, task, device, 0, 0, 0)?, 0);
            assert_eq!(m.rights.send_right_count(device), before);
        }
        assert_eq!(m.rights.send_right_count(device), before);
        Ok(())
    }

    /// Builds an IOUSBInterfaceUserClientV2 2866 frame the way the stock
    /// user client does: one OOL descriptor, the wake port at 28, three async
    /// references (token, callback, context) then the selector and scalars.
    fn usb_async_request(port: u32, callback: u32, context: u32, selector: u32, scalars: &[u64], input: &[u8], buffer: u32, size: u32, max_scalars: u32) -> Vec<u8> {
        let mut r = vec![0u8; 32];
        r[3] = 0x80;
        r[20..24].copy_from_slice(&2866u32.to_le_bytes());
        r[24..28].copy_from_slice(&1u32.to_le_bytes());
        r[28..32].copy_from_slice(&port.to_le_bytes());
        r.extend_from_slice(&[0x3c; 4]); // descriptor: type, disposition, address, size
        r.extend_from_slice(&[0x3c; 4]);
        r.extend_from_slice(&[0x3c; 4]);
        r.extend_from_slice(&[0x3c; 4]);
        r.extend_from_slice(&3u32.to_le_bytes()); // async references
        r.extend_from_slice(&0u64.to_le_bytes()); // token, replaced by the test
        r.extend_from_slice(&(callback as u64).to_le_bytes());
        r.extend_from_slice(&(context as u64).to_le_bytes());
        r.extend_from_slice(&selector.to_le_bytes());
        r.extend_from_slice(&(scalars.len() as u32).to_le_bytes());
        for s in scalars { r.extend_from_slice(&s.to_le_bytes()); }
        r.extend_from_slice(&(input.len() as u32).to_le_bytes());
        r.extend_from_slice(input);
        r.resize(r.len().next_multiple_of(4), 0);
        // OOL input source/size: the command buffer for a write, none for a read.
        let (source, length) = if input.is_empty() { (0, 0) } else { (buffer, size) };
        r.extend_from_slice(&(source as u64).to_le_bytes());
        r.extend_from_slice(&(length as u64).to_le_bytes());
        r.extend_from_slice(&0u32.to_le_bytes()); // max bytes
        r.extend_from_slice(&max_scalars.to_le_bytes());
        r.extend_from_slice(&0u64.to_le_bytes()); // output
        r.extend_from_slice(&0u64.to_le_bytes());
        r
    }

    #[test]
    fn a_cdc_exchange_keeps_the_stock_write_shape_and_interrupt_notification_order() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/lookup", false)?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = true;
        std::rc::Rc::get_mut(&mut m.world).unwrap().modem_download_mode.set(false);
        let wake = m.rights.alloc("receive");
        crate::macho::map(&mut m.vm.cpu, 0x8000, 4096, 3)?;
        let mut client = Client { node: Some(Service::ModemIf3), ..Default::default() };
        assert_eq!(m.client_rpc(&mut client, 2865, &method_request(0, &[0]))?.status, 0);
        client.usb_wake_port = Some(wake);
        let command = [1u8, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 3]; // CTL_GET_CLIENT_ID(3)
        let bulk = |callback: u32| usb_async_request(wake, callback, 0x4561, 13, &[0, 0xa1, 1, 0, 3, 4096, 0x8000, 500, 500], &[], 0x8000, 4096, 1);

        // Interface up: arm the interrupt pipe, then submit a bulk read
        // while the pipe is empty. The read is accepted and stays pending,
        // exactly as it does on real hardware.
        let interrupt = usb_async_request(wake, 0x1234, 0x4560, 6, &[1, 0, 0, 0x8100, 64], &[], 0x8100, 64, 0);
        assert_eq!(m.client_rpc(&mut client, 2866, &interrupt)?.status, 0);
        let pending = m.client_rpc(&mut client, 2866, &bulk(0x1235))?;
        assert_eq!(pending.status, 0, "an empty read is accepted, not failed");
        assert_eq!(word(&pending.payload, 4)?, 0, "no scalar until data arrives");
        assert_eq!(client.usb_bulk_pending.get(&3).map_or(0, |reads| reads.len()), 1);
        assert_eq!(client.usb_reads.get(&3).map_or(0, |reads| reads.len()), 1, "the interrupt read is still armed");
        assert!(m.rights.queues.borrow().get(&wake).map_or(true, |queue| queue.is_empty()), "nothing completes yet");

        // The control write must answer with the output-count body the 2866
        // client stub validates: a bare status makes the stub treat the
        // call as a synchronous failure and CommCenter later asserts on
        // fOutstandingControlIOCount (USBQMITransfer.cpp:581). Its reply
        // completes the pending bulk read; the interrupt read stays armed
        // because the data was already collected.
        m.put(0x8000, &command)?;
        let write = usb_async_request(wake, 0x1236, 0x4562, 12, &[0, 0x21, 0, 0, 3, command.len() as u64, 0x8000, 500, 500], &[], 0x8000, command.len() as u32, 0);
        let written = m.client_rpc(&mut client, 2866, &write)?;
        assert_eq!(written.status, 0);
        assert_eq!(word(&written.payload, 0)?, 0, "data length");
        assert_eq!(word(&written.payload, 4)?, 0, "scalar count");
        assert!(client.usb_bulk_pending.get(&3).map_or(true, |reads| reads.is_empty()));
        assert!(client.usb_responses.get(&3).map_or(true, |responses| responses.is_empty()));
        {
            let queues = m.rights.queues.borrow();
            let completions = &queues[&wake];
            assert_eq!(completions.len(), 2, "write completion, then the pending bulk read");
            assert_eq!(u32::from_le_bytes(completions[0].bytes[36..40].try_into().unwrap()), 0x1236);
            assert_eq!(u32::from_le_bytes(completions[0].bytes[68..72].try_into().unwrap()), 16);
            assert_eq!(u32::from_le_bytes(completions[1].bytes[36..40].try_into().unwrap()), 0x1235);
            assert_eq!(u32::from_le_bytes(completions[1].bytes[68..72].try_into().unwrap()), 24);
        }
        let mut reply_bytes = [0u8; 24];
        for (i, b) in reply_bytes.iter_mut().enumerate() {
            *b = m.vm.cpu.mem.read::<1>(0x8000 + i as u64, 0)?[0];
        }
        assert_eq!(&reply_bytes[..], &[1,23,0,128,0,0,1,0x20,0x22,0,12,0,2,4,0,0,0,0,0,1,2,0,3,1][..]);

        // A second write finds no bulk read pending, so it raises the CDC
        // notification and the tail of that RPC completes the armed
        // interrupt read.
        m.put(0x8000, &command)?;
        let write = usb_async_request(wake, 0x1238, 0x4562, 12, &[0, 0x21, 0, 0, 3, command.len() as u64, 0x8000, 500, 500], &[], 0x8000, command.len() as u32, 0);
        assert_eq!(m.client_rpc(&mut client, 2866, &write)?.status, 0);
        assert_eq!(client.usb_reads.get(&3).map_or(0, |reads| reads.len()), 0, "the interrupt read completed on this RPC");
        {
            let queues = m.rights.queues.borrow();
            assert_eq!(queues[&wake].len(), 4);
            assert_eq!(u32::from_le_bytes(queues[&wake][3].bytes[36..40].try_into().unwrap()), 0x1234);
            assert_eq!(u32::from_le_bytes(queues[&wake][3].bytes[68..72].try_into().unwrap()), 8);
        }
        let mut notice = [0u8; 8];
        for (i, b) in notice.iter_mut().enumerate() {
            *b = m.vm.cpu.mem.read::<1>(0x8100 + i as u64, 0)?[0];
        }
        assert_eq!(&notice, &[0xa1, 1, 0, 0, 3, 0, 0, 0]);

        // The next bulk read returns the queued reply immediately.
        client.usb_wake_port = Some(wake);
        let read = m.client_rpc(&mut client, 2866, &bulk(0x1237))?;
        assert_eq!(read.status, 0);
        assert_eq!(word(&read.payload, 4)?, 1, "one scalar");
        assert!(client.usb_responses.get(&3).map_or(true, |responses| responses.is_empty()));
        let queues = m.rights.queues.borrow();
        assert_eq!(queues[&wake].len(), 5);
        assert_eq!(u32::from_le_bytes(queues[&wake][4].bytes[36..40].try_into().unwrap()), 0x1237);
        assert_eq!(u32::from_le_bytes(queues[&wake][4].bytes[68..72].try_into().unwrap()), 24);
        drop(queues);
        let mut reply_bytes = [0u8; 24];
        for (i, b) in reply_bytes.iter_mut().enumerate() {
            *b = m.vm.cpu.mem.read::<1>(0x8000 + i as u64, 0)?[0];
        }
        // The second Get Client ID for service 3 allocates the next client id.
        assert_eq!(&reply_bytes[..], &[1,23,0,128,0,0,1,0x20,0x22,0,12,0,2,4,0,0,0,0,0,1,2,0,3,2][..]);
        Ok(())
    }

    #[test]
    fn two_bulk_reads_queued_on_one_interface_complete_in_submission_order() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/lookup", false)?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = true;
        std::rc::Rc::get_mut(&mut m.world).unwrap().modem_download_mode.set(false);
        let wake = m.rights.alloc("receive");
        crate::macho::map(&mut m.vm.cpu, 0x8000, 0x4000, 3)?;
        let mut client = Client { node: Some(Service::ModemIf3), ..Default::default() };
        assert_eq!(m.client_rpc(&mut client, 2865, &method_request(0, &[0]))?.status, 0);
        client.usb_wake_port = Some(wake);
        let command = [1u8, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 3]; // CTL_GET_CLIENT_ID(3)
        let read = |callback: u32, buffer: u32| usb_async_request(wake, callback, 0x4570 + callback, 13, &[0, 0xa1, 1, 0, 3, 4096, buffer as u64, 500, 500], &[], buffer, 4096, 1);
        let write = |callback: u32| usb_async_request(wake, callback, 0x4580 + callback, 12, &[0, 0x21, 0, 0, 3, command.len() as u64, 0x8000, 500, 500], &[], 0x8000, command.len() as u32, 0);

        // CommCenter's reader queues a second bulk read while the first one
        // is still outstanding. ATCommandStudio treats a refusal of that
        // second read as a fatal transport error ("sb error: queuing read").
        let first = m.client_rpc(&mut client, 2866, &read(0x1301, 0x9000))?;
        assert_eq!(first.status, 0, "the first empty read is accepted");
        let second = m.client_rpc(&mut client, 2866, &read(0x1302, 0xA000))?;
        assert_eq!(second.status, 0, "the queued second read is accepted too");
        assert_eq!(word(&second.payload, 4)?, 0, "nothing completes while the pipe is empty");
        assert_eq!(client.usb_bulk_pending.get(&3).map_or(0, |reads| reads.len()), 2);

        // The first reply completes the first read only.
        m.put(0x8000, &command)?;
        assert_eq!(m.client_rpc(&mut client, 2866, &write(0x1303))?.status, 0);
        {
            let queues = m.rights.queues.borrow();
            let completion = queues[&wake].back().unwrap();
            assert_eq!(u32::from_le_bytes(completion.bytes[36..40].try_into().unwrap()), 0x1301);
        }
        assert_eq!(client.usb_bulk_pending.get(&3).map_or(0, |reads| reads.len()), 1);

        // The second reply completes the second read, in its own buffer.
        m.put(0x8000, &command)?;
        assert_eq!(m.client_rpc(&mut client, 2866, &write(0x1304))?.status, 0);
        {
            let queues = m.rights.queues.borrow();
            let completion = queues[&wake].iter().find(|message| u32::from_le_bytes(message.bytes[36..40].try_into().unwrap()) == 0x1302).expect("the second read completes");
            assert_eq!(u32::from_le_bytes(completion.bytes[68..72].try_into().unwrap()), 24);
        }
        assert!(client.usb_bulk_pending.get(&3).map_or(true, |reads| reads.is_empty()));
        let mut first_bytes = [0u8; 24];
        let mut second_bytes = [0u8; 24];
        for i in 0..24 {
            first_bytes[i] = m.vm.cpu.mem.read::<1>(0x9000 + i as u64, 0)?[0];
            second_bytes[i] = m.vm.cpu.mem.read::<1>(0xA000 + i as u64, 0)?[0];
        }
        // The client ids differ, which proves each read received its own reply.
        assert_eq!(first_bytes[23], 1);
        assert_eq!(second_bytes[23], 2);
        Ok(())
    }

    #[test]
    fn an_interrupt_read_armed_on_one_interface_is_not_consumed_by_a_write_on_another() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/lookup", false)?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = true;
        std::rc::Rc::get_mut(&mut m.world).unwrap().modem_download_mode.set(false);
        let wake = m.rights.alloc("receive");
        crate::macho::map(&mut m.vm.cpu, 0x8000, 4096, 3)?;
        let mut client = Client { node: Some(Service::ModemIf3), ..Default::default() };
        assert_eq!(m.client_rpc(&mut client, 2865, &method_request(0, &[0]))?.status, 0);
        client.usb_wake_port = Some(wake);

        // Interface 3 arms its interrupt pipe and then has nothing to read.
        let interrupt = usb_async_request(wake, 0x1234, 0x4560, 6, &[1, 0, 0, 0x8100, 64], &[], 0x8100, 64, 0);
        assert_eq!(m.client_rpc(&mut client, 2866, &interrupt)?.status, 0);

        // Interface 5 is a separate client connection. Its control write must
        // queue a reply and a notification for interface 5 only.
        let mut client5 = Client { node: Some(Service::ModemIf5), ..Default::default() };
        assert_eq!(m.client_rpc(&mut client5, 2865, &method_request(0, &[0]))?.status, 0);
        client5.usb_wake_port = Some(wake);
        let command = [1u8, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 3];
        m.put(0x8000, &command)?;
        let write = usb_async_request(wake, 0x2236, 0x4562, 12, &[0, 0x21, 0, 0, 5, command.len() as u64, 0x8000, 500, 500], &[], 0x8000, command.len() as u32, 0);
        assert_eq!(m.client_rpc(&mut client5, 2866, &write)?.status, 0);

        // Interface 3's armed read is untouched: it has no armed interrupt
        // read of its own, so the write on 5 could not complete anything.
        assert_eq!(client.usb_reads.get(&3).map_or(0, |reads| reads.len()), 1);
        assert!(client.usb_reads.get(&5).map_or(true, |reads| reads.is_empty()));
        assert_eq!(client5.usb_notifications.get(&5), Some(&1));
        assert_eq!(client.usb_notifications.get(&3), None);
        let queues = m.rights.queues.borrow();
        // Only the write completion on interface 5 has been delivered.
        assert_eq!(queues[&wake].len(), 1);
        assert_eq!(u32::from_le_bytes(queues[&wake][0].bytes[36..40].try_into().unwrap()), 0x2236);
        drop(queues);

        // Interface 5 now arms its interrupt pipe; that RPC's tail delivers
        // interface 5's notification, still leaving interface 3's read armed.
        client5.usb_wake_port = Some(wake);
        let interrupt5 = usb_async_request(wake, 0x2234, 0x4560, 6, &[1, 0, 0, 0x8200, 64], &[], 0x8200, 64, 0);
        assert_eq!(m.client_rpc(&mut client5, 2866, &interrupt5)?.status, 0);
        assert_eq!(client5.usb_reads.get(&5).map_or(0, |reads| reads.len()), 0);
        assert_eq!(client.usb_reads.get(&3).map_or(0, |reads| reads.len()), 1);
        let queues = m.rights.queues.borrow();
        assert_eq!(queues[&wake].len(), 2);
        assert_eq!(u32::from_le_bytes(queues[&wake][1].bytes[36..40].try_into().unwrap()), 0x2234);
        assert_eq!(u32::from_le_bytes(queues[&wake][1].bytes[68..72].try_into().unwrap()), 8);
        drop(queues);
        let mut notice = [0u8; 8];
        for (i, b) in notice.iter_mut().enumerate() {
            *b = m.vm.cpu.mem.read::<1>(0x8200 + i as u64, 0)?[0];
        }
        assert_eq!(&notice, &[0xa1, 1, 0, 0, 5, 0, 0, 0]);
        Ok(())
    }

    #[test]
    fn clear_frequency_list_succeeds_without_output_and_rejects_any_payload() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/lookup", false)?;
        let mut client = Client { node: Some(Service::BasebandN94), ..Default::default() };
        // TelephonyBasebandClearFreqList: selector 17, no scalars, no bytes.
        assert_eq!(m.client_rpc(&mut client, 2865, &method_request(17, &[]))?.status, 0);
        // The wrapper never passes a scalar or an output buffer.
        assert_eq!(m.client_rpc(&mut client, 2865, &method_request(17, &[1]))?.status, BAD);
        Ok(())
    }

    #[test]
    fn framebuffer_lookup_decodes_each_firmwares_inline_and_external_requests() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(crate::pack::Pack::empty(), &resources, "/lookup", false)?;
        let xml = b"<dict><key>IOProviderClass</key><string>AppleCLCD</string></dict>";
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        m.put(0x2000, xml)?;
        let mut inline = vec![0; 32];
        append_string(&mut inline, xml);
        let external = words(&[0x80000013, 48, 0, 0, 0, 0, 1, 0x2000, xml.len() as u32, 0x01000100, 0, 0]);
        let panel = m.service_port(Service::Panel);
        for (build, id) in [("9A334",2872), ("9B206",2872), ("10A403",2873), ("10B329",2873)] {
            m.pack.build = build;
            for (offset, request) in [(0,&inline), (1,&external)] {
                let reply = m.device_rpc(Some("ioMaster"), id + offset, 0, request)?.unwrap();
                assert_eq!((reply.port, reply.status, reply.extra_status), (Some(panel), 0, offset == 1));
            }
        }
        Ok(())
    }

    #[test]
    fn matching_dictionary_is_read_only_from_declared_field() {
        let xml = b"<dict><key>IOProviderClass</key><string>AppleCLCD</string></dict>";
        for notification in [false, true] {
            let mut req = vec![0x3c; if notification {48} else {32}];
            if notification {
                req[24..28].copy_from_slice(&1u32.to_le_bytes());
                req[39] = 0;
                append_string(&mut req, b"IOServicePublish");
            }
            let at = req.len();
            append_string(&mut req, xml);
            let payload = inline_matching(&req, notification).unwrap();
            assert_eq!(property(payload), Some(json!({"IOProviderClass":"AppleCLCD"})));
            assert!(inline_matching(&req[..at+8+xml.len()], notification).is_none());
            req[at+4..at+8].copy_from_slice(&513u32.to_le_bytes());
            assert!(inline_matching(&req, notification).is_none());
        }
    }

    fn dt_node(props: &[(&str, &[u8])], children: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend((props.len() as u32).to_le_bytes());
        out.extend((children.len() as u32).to_le_bytes());
        for (k, v) in props {
            let mut name = [0u8; 32];
            name[..k.len()].copy_from_slice(k.as_bytes());
            out.extend(name);
            out.extend((v.len() as u32).to_le_bytes());
            out.extend(*v);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        for child in children {
            out.extend(child);
        }
        out
    }

    #[test]
    fn registry_search_and_properties_handle_children_parents_and_ios6_wlan_path() -> Result<()> {
        let chosen = dt_node(
            &[("name", b"chosen\0"), ("display-scale", &[0; 4]), ("unique-chip-id", b"\x01\x02\x03\x04\x05\x06\x07\x08")],
            &[],
        );
        let wlan = dt_node(&[("name", b"wlan\0"), ("local-mac-address", &[0; 6])], &[]);
        let ehci = dt_node(&[("name", b"usb-ehci\0")], &[wlan]);
        let usb = dt_node(&[("name", b"usb-complex\0")], &[ehci]);
        let arm = dt_node(&[("name", b"arm-io\0")], &[usb]);
        let root_blob = dt_node(
            &[
                ("name", b"device-tree\0"),
                ("compatible", b"N94AP\0iPhone4,1\0"),
                ("serial-number", &[0; 16]),
            ],
            &[chosen, arm],
        );
        let mut tree = crate::iokit::DeviceTree::parse(&root_blob)?;
        tree.populate_n94_identity();
        tree.populate_n94_display();
        tree.set_default_address(
            "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan",
            crate::wireless::adapter_address(1),
        );
        let mut pack = crate::pack::Pack::empty();
        pack.build = "10A403";
        pack.tree = std::rc::Rc::new(tree);
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(pack, &resources, "/probe", false)?;

        // Querying IODeviceTree:/chosen via a registry port supports 2811/2810/2800/2871.
        let chosen_idx = m.pack.tree.find("IODeviceTree:/chosen").unwrap();
        let chosen_port = m.registry_port(RegistryEntry::DeviceTree(chosen_idx));
        let props_reply = m.device_rpc(Some("registry"), 2811, chosen_port, &[0; 24])?.unwrap();
        assert_eq!(props_reply.status, 0);
        let xml = m.read(word(&props_reply.payload, 4)?, word(&props_reply.payload, 8)? as usize)?;
        let dict = property(&xml).unwrap();
        assert!(dict.get("unique-chip-id").is_some());
        assert!(dict.get("display-scale").is_some());

        let name_reply = m.device_rpc(Some("registry"), 2810, chosen_port, &[0; 24])?.unwrap();
        assert_eq!(name_reply.status, 0);
        let name_len = word(&name_reply.payload, 4)? as usize;
        assert_eq!(&name_reply.payload[8..8 + name_len], b"chosen\0");

        let class_reply = m.device_rpc(Some("registry"), 2800, chosen_port, &[0; 24])?.unwrap();
        assert_eq!(class_reply.status, 0);
        let id_reply = m.device_rpc(Some("registry"), 2871, chosen_port, &[0; 24])?.unwrap();
        assert_eq!(id_reply.status, 0);
        assert_eq!(word(&id_reply.payload, 0)?, 0x10000 + chosen_idx as u32);

        // MIG 2855 searches children when kIORegistryIterateRecursively (1) is set.
        let root_port = m.registry_port(RegistryEntry::DeviceTree(0));
        let mut search_mac = vec![0; 32];
        append_string(&mut search_mac, b"IODeviceTree");
        append_string(&mut search_mac, b"local-mac-address");
        search_mac.extend(1u32.to_le_bytes());
        let mac_reply = m.device_rpc(Some("registry"), 2855, root_port, &search_mac)?.unwrap();
        assert_eq!(mac_reply.status, 0);
        let mac_xml = m.read(word(&mac_reply.payload, 4)?, word(&mac_reply.payload, 8)? as usize)?;
        assert_eq!(mac_xml, xml_data(&crate::wireless::adapter_address(1)));

        // The same recursive IODeviceTree search works from Service::Platform.
        let platform_port = m.service_port(Service::Platform);
        let plat_mac = m.device_rpc(Some("ioService"), 2855, platform_port, &search_mac)?.unwrap();
        assert_eq!(plat_mac.status, 0);
        let plat_xml = m.read(word(&plat_mac.payload, 4)?, word(&plat_mac.payload, 8)? as usize)?;
        assert_eq!(plat_xml, xml_data(&crate::wireless::adapter_address(1)));

        // Root DeviceTree and IOPlatformExpertDevice preserve retail N94AP compatible identity.
        let mut compat_req = vec![0; 32];
        append_string(&mut compat_req, b"compatible");
        for (kind, port) in [(Some("registry"), root_port), (Some("ioService"), platform_port)] {
            let compat = m.device_rpc(kind, 2805, port, &compat_req)?.unwrap();
            assert_eq!(compat.status, 0);
            let compat_xml = m.read(word(&compat.payload, 4)?, word(&compat.payload, 8)? as usize)?;
            assert_eq!(compat_xml, xml_data(b"N94AP\0iPhone4,1\0"));
        }

        // MIG 2855 searches parents in IOService (en0 -> IO80211Controller IOMACAddress).
        let en0_port = m.service_port(Service::WifiInterface);
        let mut search_parent = vec![0; 32];
        append_string(&mut search_parent, b"IOService");
        append_string(&mut search_parent, b"IOMACAddress");
        search_parent.extend(3u32.to_le_bytes());
        let en0_mac = m.device_rpc(Some("ioService"), 2855, en0_port, &search_parent)?.unwrap();
        assert_eq!(en0_mac.status, 0);
        let en0_xml = m.read(word(&en0_mac.payload, 4)?, word(&en0_mac.payload, 8)? as usize)?;
        assert_eq!(property(&en0_xml), property(&xml_data(&crate::wireless::link()[11..])));

        // MIG 2814 on chosen in IODeviceTree iterates its parent (root).
        let mut parent_req = vec![0; 32];
        append_string(&mut parent_req, b"IODeviceTree");
        let iter = m.device_rpc(Some("registry"), 2814, chosen_port, &parent_req)?.unwrap().port.unwrap();
        let parent_port = m.device_rpc(Some("ioIterator"), 2802, iter, &[0; 24])?.unwrap().port.unwrap();
        assert_eq!(parent_port, root_port);
        Ok(())
    }

    #[test]
    fn offline_hsic_commands_validate_enumerate_idempotently_and_preserve_default_mode() -> Result<()> {
        let hsic_bb = dt_node(&[("name", b"hsic-baseband\0")], &[]);
        let ehci = dt_node(&[("name", b"usb-ehci\0")], &[hsic_bb]);
        let usb = dt_node(&[("name", b"usb-complex\0")], &[ehci]);
        let arm = dt_node(&[("name", b"arm-io\0")], &[usb]);
        let bb = dt_node(&[("name", b"baseband\0"), ("compatible", b"baseband,n94\0")], &[]);
        let root_blob = dt_node(&[("name", b"device-tree\0")], &[arm, bb]);
        let make_machine = |offline: bool| -> Result<Machine> {
            let mut pack = crate::pack::Pack::empty();
            pack.build = "10A403";
            pack.tree = std::rc::Rc::new(crate::iokit::DeviceTree::parse(&root_blob)?);
            let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
            let mut m = Machine::empty(pack, &resources, "/probe", false)?;
            std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = offline;
            crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
            Ok(m)
        };
        let set_prop = |m: &mut Machine, service: Service, xml: &[u8]| -> Result<u32> {
            m.put(0x2000, xml)?;
            let req = words(&[
                0x80000013, 52, 0, 0, 0, 2828, 1, 0x2000, xml.len() as u32, 0x01000100, 0, 0,
                xml.len() as u32,
            ]);
            let port = m.service_port(service);
            let reply = m.device_rpc(Some("ioService"), 2828, port, &req)?.unwrap();
            assert_eq!(reply.status, 0);
            word(&reply.payload, 0)
        };
        let get_prop = |m: &mut Machine, service: Service, key: &[u8]| -> Result<Option<Value>> {
            let mut req = vec![0; 32];
            append_string(&mut req, key);
            let port = m.service_port(service);
            let reply = m.device_rpc(Some("ioService"), 2805, port, &req)?.unwrap();
            if reply.status == ABSENT {
                return Ok(None);
            }
            assert_eq!(reply.status, 0);
            let bytes = m.read(word(&reply.payload, 4)?, word(&reply.payload, 8)? as usize)?;
            Ok(property(&bytes))
        };
        let match_usb = |m: &mut Machine| -> Result<u32> {
            let mut req = vec![0; 32];
            append_string(&mut req, b"<dict><key>IOProviderClass</key><string>IOUSBDevice</string></dict>");
            Ok(m.device_rpc(Some("ioMaster"), 2873, 0, &req)?.unwrap().port.unwrap())
        };

        // Default no-modem mode rejects HSIC writes with UNSUPPORTED and mutates nothing.
        let mut default_m = make_machine(false)?;
        assert_eq!(set_prop(&mut default_m, Service::HsicBaseband, b"<dict><key>IdlePolicy</key><integer>0</integer></dict>\0")?, UNSUPPORTED);
        assert_eq!(set_prop(&mut default_m, Service::HsicBaseband, b"<dict><key>StartDevice</key><true/></dict>\0")?, UNSUPPORTED);
        assert!(default_m.world.service_properties.borrow().is_empty());
        assert!(default_m.world.pending_modem_boot.get().is_none());

        // Offline modem mode: reject wrong service, bad types, unsupported values, and mixed calls atomically.
        let mut m = make_machine(true)?;
        assert_eq!(set_prop(&mut m, Service::ModemPort, b"<dict><key>StartDevice</key><true/></dict>\0")?, UNSUPPORTED);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict/>\0")?, BAD);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>IdlePolicy</key><true/></dict>\0")?, BAD);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>IdlePolicy</key><integer>500</integer></dict>\0")?, UNSUPPORTED);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>StartDevice</key><integer>1</integer></dict>\0")?, BAD);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>StartDevice</key><false/></dict>\0")?, UNSUPPORTED);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>IdlePolicy</key><integer>0</integer><key>Unknown</key><true/></dict>\0")?, UNSUPPORTED);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>StartDevice</key><true/><key>IdlePolicy</key><integer>500</integer></dict>\0")?, UNSUPPORTED);
        assert!(m.world.service_properties.borrow().is_empty());
        assert!(m.world.pending_modem_boot.get().is_none());
        assert_eq!(match_usb(&mut m)?, 0);

        // Observed sequence: IdlePolicy=0 (no enumeration yet), then StartDevice=true enumerates modem.
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>IdlePolicy</key><integer>0</integer></dict>\0")?, 0);
        assert_eq!(get_prop(&mut m, Service::HsicBaseband, b"IdlePolicy")?, Some(json!(0)));
        assert_eq!(match_usb(&mut m)?, 0);

        let mut watches = Vec::new();
        for armed in [false, true] {
            let wake = m.rights.alloc("receive");
            let mut request = words(&[0x80000013, 0, 0, 0, 0, 2849, 1, wake, 0, 20 << 16, 0, 0]);
            append_string(&mut request, b"IOServiceFirstMatch");
            append_string(&mut request, b"<dict><key>IOProviderClass</key><string>IOUSBDevice</string></dict>");
            request.extend(words(&[3, 0, 0x101, 0x202]));
            let length = request.len() as u32;
            request[4..8].copy_from_slice(&length.to_le_bytes());
            let iter = m.device_rpc(Some("ioMaster"), 2849, 0, &request)?.unwrap().port.unwrap();
            if armed {
                assert_eq!(m.device_rpc(Some("ioIterator"), 2802, iter, &[])?.unwrap().port, Some(0));
            }
            watches.push((armed, wake, iter));
        }

        m.world.clock.advance(std::time::Duration::from_secs(2));
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>StartDevice</key><true/></dict>\0")?, 0);
        let first_boot = m.world.pending_modem_boot.get().unwrap();
        assert_ne!(match_usb(&mut m)?, 0);
        assert_eq!(get_prop(&mut m, Service::HsicBaseband, b"CurrentState")?, Some(json!(7)));
        assert_eq!(get_prop(&mut m, Service::ModemPort, b"CurrentState")?, Some(json!(7)));
        assert_eq!(get_prop(&mut m, Service::ModemPort, b"locationID")?, Some(json!(18874368)));
        assert_eq!(get_prop(&mut m, Service::ModemUsb, b"locationID")?, Some(json!(18874368)));

        // Repeated HSIC start on the same attachment is idempotent.
        m.world.clock.advance(std::time::Duration::from_secs(5));
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>StartDevice</key><true/></dict>\0")?, 0);
        assert_eq!(m.world.pending_modem_boot.get(), Some(first_boot));
        m.deliver_modem_matches();
        m.deliver_modem_matches();
        for (armed, wake, iter) in watches {
            let messages = m.rights.queues.borrow();
            if armed {
                assert_eq!(messages[&wake].len(), 1);
                assert_eq!(
                    messages[&wake][0].bytes,
                    words(&[19 | (20 << 8), 44, iter, wake, 0, 53, 0, 101, 0, 0x101, 0x202])
                );
            } else {
                assert!(messages.get(&wake).is_none_or(|q| q.is_empty()));
            }
            drop(messages);
            let usb = m.service_port(Service::ModemUsb);
            assert_eq!(m.device_rpc(Some("ioIterator"), 2802, iter, &[])?.unwrap().port, Some(usb));
            assert_eq!(m.device_rpc(Some("ioIterator"), 2802, iter, &[])?.unwrap().port, Some(0));
        }
        let stats = get_prop(&mut m, Service::ModemPort, b"port-statistics")?.unwrap();
        assert_eq!(stats["kPortStatConnectCount"], 1);

        let mut bb_client = Client { node: Some(Service::BasebandN94), ..Default::default() };
        let sel7 = words(&[0, 84, 0, 0, 0, 2865, 0, 1, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(m.client_rpc(&mut bb_client, 2865, &sel7)?.status, 0);
        assert_eq!(match_usb(&mut m)?, 0);
        assert_eq!(set_prop(&mut m, Service::HsicBaseband, b"<dict><key>StartDevice</key><true/></dict>\0")?, 0);
        assert_eq!(match_usb(&mut m)?, m.service_port(Service::TrekDownloadDevice));
        assert_eq!(get_prop(&mut m, Service::TrekDownloadDevice, b"idProduct")?, Some(json!(0x9008)));
        assert_eq!(get_prop(&mut m, Service::ModemPort, b"port-statistics")?.unwrap()["kPortStatConnectCount"], 2);

        // A monitor created after the first-stage GO sees the registered
        // download functions as absent, arms its empty iterator, and then
        // receives one fresh match notification for the re-enumeration.
        m.program = "/System/Library/Frameworks/CoreTelephony.framework/Support/CommCenter".into();
        let old_device = m.service_port(Service::TrekDownloadDevice);
        let old_interface = m.service_port(Service::TrekDownloadInterface);
        m.world.modem_reenumeration_pending.set(true);
        m.retire_download_services();
        assert_eq!(m.rights.devices.services.get(&old_device), None);
        assert_eq!(m.rights.devices.services.get(&old_interface), None);
        let new_device = m.service_port(Service::TrekDownloadDevice);
        let new_interface = m.service_port(Service::TrekDownloadInterface);
        assert_ne!(new_device, old_device);
        assert_ne!(new_interface, old_interface);
        assert_eq!(
            get_prop(&mut m, Service::TrekDownloadDevice, b"IORegistryEntryID")?,
            Some(json!(0x7000_0002u64))
        );
        assert_eq!(
            get_prop(&mut m, Service::TrekDownloadInterface, b"IORegistryEntryID")?,
            Some(json!(0x7000_0003u64))
        );
        let replay_wake = m.rights.alloc("receive");
        let mut replay_request = words(&[0x80000013, 0, 0, 0, 0, 2849, 1, replay_wake, 0, 20 << 16, 0, 0]);
        append_string(&mut replay_request, b"IOServiceFirstMatch");
        append_string(
            &mut replay_request,
            b"<dict><key>IOProviderClass</key><string>IOUSBInterface</string><key>bInterfaceClass</key><integer>255</integer><key>bInterfaceSubClass</key><integer>255</integer><key>idVendor</key><integer>1478</integer></dict>",
        );
        replay_request.extend(words(&[3, 0, 0x101, 0x202]));
        let replay_length = replay_request.len() as u32;
        replay_request[4..8].copy_from_slice(&replay_length.to_le_bytes());
        let replay_iter = m.device_rpc(Some("ioMaster"), 2849, 0, &replay_request)?.unwrap().port.unwrap();
        m.deliver_modem_matches();
        assert_eq!(m.rights.queues.borrow()[&replay_wake].len(), 1);
        assert_eq!(
            m.device_rpc(Some("ioIterator"), 2802, replay_iter, &[])?.unwrap().port,
            Some(new_interface)
        );
        assert_eq!(m.device_rpc(Some("ioIterator"), 2802, replay_iter, &[])?.unwrap().port, Some(0));
        let mut download_client = Client { node: Some(Service::TrekDownloadInterface), ..Default::default() };
        assert_eq!(m.client_rpc(&mut download_client, 2865, &method_request(0, &[0]))?.status, 0);
        assert!(download_client.usb_token.is_some());
        assert!(!m.world.modem_reenumeration_pending.get());

        // Reverse order: BasebandN94 selector 7 first, then StartDevice=true preserves boot state.
        let mut rev = make_machine(true)?;
        rev.world.clock.advance(std::time::Duration::from_secs(3));
        let mut rev_client = Client { node: Some(Service::BasebandN94), ..Default::default() };
        assert_eq!(rev.client_rpc(&mut rev_client, 2865, &sel7)?.status, 0);
        let sel7_boot = rev.world.pending_modem_boot.get().unwrap();
        rev.world.clock.advance(std::time::Duration::from_secs(4));
        assert_eq!(set_prop(&mut rev, Service::HsicBaseband, b"<dict><key>StartDevice</key><true/></dict>\0")?, 0);
        assert_eq!(rev.world.pending_modem_boot.get(), Some(sel7_boot));
        assert_eq!(get_prop(&mut rev, Service::ModemPort, b"CurrentState")?, Some(json!(7)));
        assert_eq!(get_prop(&mut rev, Service::ModemPort, b"locationID")?, Some(json!(18874368)));

        // Trace formatter bounds oversized payloads.
        assert_eq!(trace_value(&json!(true), 0), "bool(true)");
        assert_eq!(trace_value(&json!(0), 0), "int(0)");
        let long = "A".repeat(80);
        assert!(trace_value(&json!({"$data": long}), 0).starts_with("data(b64_len=80, "));
        assert!(trace_value(&json!({"$data": long}), 0).ends_with("...)"));
        Ok(())
    }

    #[test]
    fn sah_second_stage_write_answers_with_the_mig_shaped_success_body() -> Result<()> {
        let hsic_bb = dt_node(&[("name", b"hsic-baseband\0")], &[]);
        let ehci = dt_node(&[("name", b"usb-ehci\0")], &[hsic_bb]);
        let usb = dt_node(&[("name", b"usb-complex\0")], &[ehci]);
        let arm = dt_node(&[("name", b"arm-io\0")], &[usb]);
        let bb = dt_node(&[("name", b"baseband\0"), ("compatible", b"baseband,n94\0")], &[]);
        let root_blob = dt_node(&[("name", b"device-tree\0")], &[arm, bb]);
        let mut pack = crate::pack::Pack::empty();
        pack.build = "10A403";
        pack.tree = std::rc::Rc::new(crate::iokit::DeviceTree::parse(&root_blob)?);
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(pack, &resources, "/probe", false)?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = true;
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        m.world.modem_download_mode.set(true);

        let mut osbl = vec![0u8; 450_640];
        osbl[0..4].copy_from_slice(&11u32.to_le_bytes());
        let mut client = Client { node: Some(Service::TrekDownloadInterface), ..Default::default() };
        client.usb_token = Some(std::rc::Rc::new(()));
        client.sah = Some(crate::modem_usb::Sah::from_members(Some(&osbl), Some(&vec![0u8; 0x800])));

        let mut hello_response = vec![0u8; 48];
        hello_response[0..4].copy_from_slice(&2u32.to_le_bytes());
        hello_response[4..8].copy_from_slice(&48u32.to_le_bytes());
        hello_response[8..12].copy_from_slice(&1u32.to_le_bytes());
        hello_response[12..16].copy_from_slice(&1u32.to_le_bytes());
        hello_response[24..28].copy_from_slice(&0x9008u32.to_le_bytes());

        let mut request = vec![0u8; 32];
        request[20..24].copy_from_slice(&2865u32.to_le_bytes());
        request.extend_from_slice(&7u32.to_le_bytes());
        request.extend_from_slice(&5u32.to_le_bytes());
        for scalar in [2u64, 10_000, 10_000, 0, 0] {
            request.extend_from_slice(&scalar.to_le_bytes());
        }
        request.extend_from_slice(&(hello_response.len() as u32).to_le_bytes());
        request.extend_from_slice(&hello_response);
        request.resize(request.len().next_multiple_of(4), 0);
        request.extend_from_slice(&0u64.to_le_bytes());
        request.extend_from_slice(&0u64.to_le_bytes());
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&0u64.to_le_bytes());
        request.extend_from_slice(&0u64.to_le_bytes());

        let reply = m.client_rpc(&mut client, 2865, &request)?;
        assert_eq!(reply.status, 0);
        // io_connect_method's client stub requires a 52-byte success reply. A
        // status-only reply is 36 bytes, which it rejects with MIG_TYPE_ERROR
        // (-300) and CommCenter then treats the SAH HelloResponse as a failed
        // bulk write.
        assert_eq!(reply.payload, words(&[0, 0, 0, 0]));
        assert!(client.loader_reply.len() >= 20, "the ReadData request must be queued");
        Ok(())
    }

    #[test]
    fn location_interface_match_registered_before_enumeration_is_delivered_after_start() -> Result<()> {
        let hsic_bb = dt_node(&[("name", b"hsic-baseband\0")], &[]);
        let ehci = dt_node(&[("name", b"usb-ehci\0")], &[hsic_bb]);
        let usb = dt_node(&[("name", b"usb-complex\0")], &[ehci]);
        let arm = dt_node(&[("name", b"arm-io\0")], &[usb]);
        let bb = dt_node(&[("name", b"baseband\0"), ("compatible", b"baseband,n94\0")], &[]);
        let root_blob = dt_node(&[("name", b"device-tree\0")], &[arm, bb]);
        let mut pack = crate::pack::Pack::empty();
        pack.build = "10B329";
        pack.tree = std::rc::Rc::new(crate::iokit::DeviceTree::parse(&root_blob)?);
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(pack, &resources, "/probe", false)?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = true;
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        m.program = "/usr/libexec/locationd".into();
        assert!(m.world.pending_modem_boot.get().is_none());

        // locationd's exact matching dictionary (retail137b line 4952): it
        // asks for interface 11 by number before CommCenter has started the
        // HSIC device, so the iterator is born empty.
        let wake = m.rights.alloc("receive");
        let mut request = words(&[0x80000013, 0, 0, 0, 0, 2849, 1, wake, 0, 20 << 16, 0, 0]);
        append_string(&mut request, b"IOServiceFirstMatch");
        append_string(
            &mut request,
            b"<dict><key>IOProviderClass</key><string>IOUSBInterface</string><key>bConfigurationValue</key><integer>1</integer><key>bInterfaceNumber</key><integer>11</integer><key>idProduct</key><integer>36865</integer><key>idVendor</key><integer>1478</integer></dict>",
        );
        request.extend(words(&[3, 0, 0x101, 0x202]));
        let length = request.len() as u32;
        request[4..8].copy_from_slice(&length.to_le_bytes());
        let iter = m.device_rpc(Some("ioMaster"), 2849, 0, &request)?.unwrap().port.unwrap();
        assert_eq!(m.device_rpc(Some("ioIterator"), 2802, iter, &[])?.unwrap().port, Some(0));
        assert!(
            m.rights.devices.late_matches.contains_key(&iter),
            "locationd's pre-enumeration match must be registered for late delivery"
        );

        m.world.clock.advance(std::time::Duration::from_secs(2));
        m.program = "/usr/libexec/locationd".into();
        let xml = b"<dict><key>StartDevice</key><true/></dict>\0";
        m.put(0x2000, xml)?;
        let req = words(&[
            0x80000013, 52, 0, 0, 0, 2828, 1, 0x2000, xml.len() as u32, 0x01000100, 0, 0,
            xml.len() as u32,
        ]);
        let port = m.service_port(Service::HsicBaseband);
        assert_eq!(m.device_rpc(Some("ioService"), 2828, port, &req)?.unwrap().status, 0);
        m.deliver_modem_matches();
        let messages = m.rights.queues.borrow();
        assert_eq!(messages[&wake].len(), 1, "the armed iterator must receive the interface 11 publish");
        assert_eq!(
            messages[&wake][0].bytes,
            words(&[19 | (20 << 8), 44, iter, wake, 0, 53, 0, 101, 0, 0x101, 0x202])
        );
        drop(messages);
        assert_eq!(
            m.device_rpc(Some("ioIterator"), 2802, iter, &[])?.unwrap().port,
            Some(m.service_port(Service::ModemIf11))
        );
        assert_eq!(m.device_rpc(Some("ioIterator"), 2802, iter, &[])?.unwrap().port, Some(0));

        // Retail 137b: locationd ran the same match while CommCenter was
        // still programming the modem through the download function. The
        // QMI interfaces are absent in download mode, but they appear once
        // the second stage finishes, so the watch must survive that mode.
        m.world.modem_download_mode.set(true);
        m.world.modem_sah_complete.set(false);
        assert!(Service::ModemIf11.present(&m.pack.tree, true, true, m.pack.ios6(), m.world.modem_download_mode.get()) == false);
        let download_wake = m.rights.alloc("receive");
        let mut download_request = words(&[0x80000013, 0, 0, 0, 0, 2849, 1, download_wake, 0, 20 << 16, 0, 0]);
        append_string(&mut download_request, b"IOServiceFirstMatch");
        append_string(
            &mut download_request,
            b"<dict><key>IOProviderClass</key><string>IOUSBInterface</string><key>bConfigurationValue</key><integer>1</integer><key>bInterfaceNumber</key><integer>11</integer><key>idProduct</key><integer>36865</integer><key>idVendor</key><integer>1478</integer></dict>",
        );
        download_request.extend(words(&[3, 0, 0x101, 0x202]));
        let download_length = download_request.len() as u32;
        download_request[4..8].copy_from_slice(&download_length.to_le_bytes());
        let download_iter = m.device_rpc(Some("ioMaster"), 2849, 0, &download_request)?.unwrap().port.unwrap();
        assert_eq!(m.device_rpc(Some("ioIterator"), 2802, download_iter, &[])?.unwrap().port, Some(0));
        assert!(
            m.rights.devices.late_matches.contains_key(&download_iter),
            "a location interface watch made in download mode must be kept for the QMI re-enumeration"
        );
        m.deliver_modem_matches();
        assert!(m.rights.queues.borrow().get(&download_wake).is_none_or(|q| q.is_empty()));

        // Second stage GO: the download function leaves and the QMI modem
        // enumerates, which is the edge locationd has been waiting for.
        m.world.modem_sah_complete.set(true);
        m.world.modem_download_mode.set(false);
        m.world.modem_reenumeration_pending.set(false);
        m.retire_download_services();
        m.deliver_modem_matches();
        let messages = m.rights.queues.borrow();
        assert_eq!(messages[&download_wake].len(), 1);
        assert_eq!(
            messages[&download_wake][0].bytes,
            words(&[19 | (20 << 8), 44, download_iter, download_wake, 0, 53, 0, 101, 0, 0x101, 0x202])
        );
        drop(messages);
        assert_eq!(
            m.device_rpc(Some("ioIterator"), 2802, download_iter, &[])?.unwrap().port,
            Some(m.service_port(Service::ModemIf11))
        );
        Ok(())
    }

    #[test]
    fn a_finished_second_stage_leaves_the_download_function_for_the_qmi_modem() -> Result<()> {
        let ehci = dt_node(&[("name", b"ehci\0")], &[]);
        let usb = dt_node(&[("name", b"usb-complex\0")], &[ehci]);
        let arm = dt_node(&[("name", b"arm-io\0")], &[usb]);
        let bb = dt_node(&[("name", b"baseband\0"), ("compatible", b"baseband,n94\0")], &[]);
        let root_blob = dt_node(&[("name", b"device-tree\0")], &[arm, bb]);
        let mut pack = crate::pack::Pack::empty();
        pack.build = "10A403";
        pack.tree = std::rc::Rc::new(crate::iokit::DeviceTree::parse(&root_blob)?);
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut m = Machine::empty(pack, &resources, "/probe", false)?;
        std::rc::Rc::get_mut(&mut m.world).unwrap().offline_modem = true;
        crate::macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        m.world.modem_download_mode.set(true);

        let mut client = Client { node: Some(Service::TrekDownloadInterface), ..Default::default() };
        assert_eq!(m.client_rpc(&mut client, 2865, &method_request(0, &[0]))?.status, 0);
        assert!(client.usb_token.is_some());

        // One 40-byte image: header id 11 with header[4] = 0.
        let mut osbl = vec![0u8; 40];
        osbl[0..4].copy_from_slice(&11u32.to_le_bytes());
        let mut sah = crate::modem_usb::Sah::from_members(Some(&osbl), None);
        assert_eq!(sah.image_count(), 1);
        let mut hello_response = vec![0u8; 48];
        hello_response[0..4].copy_from_slice(&2u32.to_le_bytes());
        hello_response[4..8].copy_from_slice(&48u32.to_le_bytes());
        sah.accept(&hello_response).unwrap();
        sah.accept(&osbl).unwrap();
        assert!(!sah.finished(), "the done response is still outstanding");
        sah.accept(&[5, 0, 0, 0, 8, 0, 0, 0]).unwrap();
        assert!(sah.finished());
        client.sah = Some(sah);

        let old_interface = m.service_port(Service::TrekDownloadInterface);
        assert_eq!(m.client_rpc(&mut client, 2865, &method_request(1, &[]))?.status, 0);
        assert!(m.world.modem_sah_complete.get());
        assert!(!m.world.modem_download_mode.get());
        assert!(!m.world.modem_reenumeration_pending.get());
        assert_eq!(m.rights.devices.services.get(&old_interface), None);

        // A later power-cycle request must not drag the programmed target
        // back into the download function.
        let mut bb_client = Client { node: Some(Service::BasebandN94), ..Default::default() };
        let power_cycle = words(&[0, 84, 0, 0, 0, 2865, 0, 1, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(m.client_rpc(&mut bb_client, 2865, &power_cycle)?.status, 0);
        assert!(!m.world.modem_download_mode.get());
        Ok(())
    }

    #[test]
    fn ios5_hsic_paths_ignore_empty_usb_ehci_node() -> Result<()> {
        let ehci = dt_node(&[("name", b"usb-ehci\0")], &[]);
        let usb = dt_node(&[("name", b"usb-complex\0")], &[ehci]);
        let arm = dt_node(&[("name", b"arm-io\0")], &[usb]);
        let hsic_bb = dt_node(&[("name", b"hsic-baseband\0".as_slice()), ("identifier", &[1, 0, 2, 0])], &[]);
        let wlan = dt_node(&[("name", b"wlan\0".as_slice()), ("identifier", &[1, 0, 3, 0])], &[]);
        let hsic = dt_node(&[("name", b"hsic\0")], &[hsic_bb, wlan]);
        let root_blob = dt_node(&[("name", b"device-tree\0")], &[arm, hsic]);
        let tree = crate::iokit::DeviceTree::parse(&root_blob)?;

        assert_eq!(Service::Hsic.tree_path(&tree), Some("IODeviceTree:/hsic"));
        assert_eq!(Service::HsicBaseband.tree_path(&tree), Some("IODeviceTree:/hsic/hsic-baseband"));
        assert_eq!(Service::Wlan.tree_path(&tree), Some("IODeviceTree:/hsic/wlan"));
        assert!(Service::HsicBaseband.present(&tree, false, true, false, false));
        assert!(Service::WifiInterface.present(&tree, false, true, false, false));
        let criteria = json!({
            "IOProviderClass": "AppleUSBHSICDevice",
            "IOPropertyMatch": { "identifier": { "$data": "AQACAA==" } },
        });
        assert!(Service::HsicBaseband.matches(&criteria, &tree));
        Ok(())
    }

    #[test]
    fn baseband_audio_services_require_device_tree_baseband_node() -> Result<()> {
        let without_bb = crate::iokit::DeviceTree::parse(&dt_node(&[("name", b"device-tree\0")], &[]))?;
        for svc in [Service::AudioCodec, Service::BasebandVoice, Service::BasebandAudio] {
            assert!(!svc.present(&without_bb, false, false, false, false));
            assert!(!svc.present(&without_bb, false, true, true, false));
        }
        let bb = dt_node(&[("name", b"baseband\0")], &[]);
        let with_bb = crate::iokit::DeviceTree::parse(&dt_node(&[("name", b"device-tree\0")], &[bb]))?;
        for svc in [Service::AudioCodec, Service::BasebandVoice, Service::BasebandAudio] {
            assert!(svc.present(&with_bb, false, false, false, false));
        }
        Ok(())
    }

    #[test]
    fn ios4_connect_method_and_registry_entry_id_match_build_abi() -> Result<()> {
        let resources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        for (build, reg_id, expected_order_scalars_first) in [
            ("8B118", 2867u32, true),
            ("8L1", 2871u32, false),
        ] {
            let mut pack = crate::pack::Pack::empty();
            pack.device = crate::pack::Device::IPod4_1;
            pack.build = build;
            let mut m = Machine::empty(pack, &resources, "/probe", false)?;

            // Verify io_registry_entry_get_registry_entry_id MIG ID dispatch.
            let svc = m.service_port(Service::Panel);
            let other_id = if reg_id == 2867 { 2871 } else { 2867 };
            let req = |id| words(&[0, 24, 0, 0, 0, id]);
            let ok_reply = m.device_rpc(Some("ioService"), reg_id, svc, &req(reg_id))?.unwrap();
            assert_eq!(ok_reply.status, 0);
            assert_eq!(word(&ok_reply.payload, 0)?, Service::Panel as u32 + 1);
            assert!(m.device_rpc(Some("ioService"), other_id, svc, &req(other_id))?.is_none());

            // Verify io_connect_method request/reply layout differences between 4.1 (8B118) and 4.3.5 (8L1).
            let (w1, w2) = if expected_order_scalars_first { (2u32, 8u32) } else { (8u32, 2u32) };
            // 32-byte header, selector=7, n_scalars=0, inline_len=0, source=0, size=0, (w1, w2), out=0, out_size=0.
            let msg = words(&[0, 68, 0, 0, 0, 2865, 0, 0, 7, 0, 0, 0, 0, w1, w2, 0, 0]);
            let method = Method::parse(&mut m, &msg).expect("Method::parse should accept iOS 4 layout");
            assert_eq!(method.selector, 7);
            assert_eq!(method.max_scalars, 2);
            assert_eq!(method.max_bytes, 8);
            let reply = method.reply(&mut m, vec![0xaa, 0xbb, 0xcc, 0xdd], &[0x1122_3344_5566_7788])?;
            assert_eq!(reply.status, 0);
            if expected_order_scalars_first {
                // 8B118: scalar_cnt(4), scalar(8), byte_cnt(4), bytes(4), written32(4) = 24 bytes
                assert_eq!(reply.payload.len(), 24);
                assert_eq!(word(&reply.payload, 0)?, 1);
                assert_eq!(word(&reply.payload, 4)?, 0x5566_7788);
                assert_eq!(word(&reply.payload, 8)?, 0x1122_3344);
                assert_eq!(word(&reply.payload, 12)?, 4);
                assert_eq!(&reply.payload[16..20], &[0xaa, 0xbb, 0xcc, 0xdd]);
                assert_eq!(word(&reply.payload, 20)?, 0);
            } else {
                // 8L1: byte_cnt(4), bytes(4), scalar_cnt(4), scalar(8), written32(4) = 24 bytes
                assert_eq!(reply.payload.len(), 24);
                assert_eq!(word(&reply.payload, 0)?, 4);
                assert_eq!(&reply.payload[4..8], &[0xaa, 0xbb, 0xcc, 0xdd]);
                assert_eq!(word(&reply.payload, 8)?, 1);
                assert_eq!(word(&reply.payload, 12)?, 0x5566_7788);
                assert_eq!(word(&reply.payload, 16)?, 0x1122_3344);
                assert_eq!(word(&reply.payload, 20)?, 0);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod surface_port_tests {
    use super::*;
    use crate::{macho, pack::Pack};
    use std::path::Path;

    #[test]
    fn moved_surface_survives_transit_and_is_mapped_in_the_receiving_task() -> Result<()> {
        let resources = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        for (build, size, id_offset) in [("9B206",1344,12), ("10A403",1352,20), ("10B329",1352,20)] {
            let mut pack = Pack::empty();
            pack.build = build;
            let mut receiver = Machine::empty(pack, &resources, "/receiver", false)?;
            macho::map(&mut receiver.vm.cpu, 0x2000, 4096, 3)?;
            let queue = receiver.rights.alloc("receive");
            receiver.rights.registered[0] = queue;
            receiver.fork_process()?;
            let mut sender = receiver.siblings.pop().unwrap();
            let service = sender.service_port(Service::Surfaces);
            let task = sender.trap(-28,0,0,0,0,0)?;
            let open = |id| words(&[0,64,0,0,0,2862,1,task,0,0,0,0,0,0,0,id]);
            let root = sender.device_rpc(Some("ioService"),2862,service,&open(0))?.unwrap().port.unwrap();
            let surface = sender.world.display.borrow_mut().allocate(8,8,4,None,None,0).unwrap();
            let id = surface.id;
            let desc = surface.descriptor(&mut sender)?;
            sender.put(word(&desc,0)?, b"RGBA")?;
            assert_eq!(sender.device_rpc(Some("ioService"),2862,service,&open(id))?.unwrap().status, ABSENT);
            sender.rights.devices.clients.get_mut(&root).unwrap().surface_refs.insert(id,(surface,1));
            let port = sender.device_rpc(Some("ioService"),2862,service,&open(id))?.unwrap().port.unwrap();
            sender.put(0x2000,&words(&[0x80000013,40,queue,0,0,42,1,port,0,17<<16]))?;
            assert_eq!(sender.trap(-31,0x2000,1,40,0,0)?,0);
            assert!(sender.rights.kind(port).is_none());
            sender.device_rpc(Some("ioClient"),2816,root,&[])?;
            drop(sender);
            let root = receiver.rights.alloc("ioClient");
            receiver.rights.devices.clients.insert(root,Client { node:Some(Service::Surfaces), ..Default::default() });
            let lookup = words(&[0,84,0,0,0,2865,0,0,0,0,0,0,0,0,0,size,0,0,0,0,0]);
            let import = |m: &mut Machine| m.device_rpc(Some("surfacePort"),2865,port,&lookup);
            assert_eq!(import(&mut receiver)?.unwrap().status,ABSENT);
            assert_eq!(receiver.receive_msg(0x2000,128,queue,0)?,Some(0));
            let first = import(&mut receiver)?.unwrap();
            assert_eq!(first.status,0);
            assert_eq!(word(&first.payload,id_offset)?,id);
            assert_eq!(word(&first.payload,0)?, size);
            let addr = word(&first.payload,4)?;
            assert_eq!(receiver.read(addr,4)?,b"RGBA");
            let second = import(&mut receiver)?.unwrap();
            assert_eq!(word(&second.payload,0)?, size);
            assert_eq!(word(&second.payload,4)?,0);
            assert_eq!(word(&second.payload,id_offset)?,id);
            let task = receiver.trap(-28,0,0,0,0,0)?;
            assert_eq!(receiver.trap(-18,task,port,0,0,0)?,0);
            assert_eq!(receiver.read(addr,4)?,b"RGBA");
            receiver.device_rpc(Some("ioClient"),2816,root,&[])?;
            assert!(receiver.read(addr,4).is_err());
            assert!(receiver.world.display.borrow().surface(id).is_none());
        }
        Ok(())
    }
}
