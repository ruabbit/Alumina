//! Structured Baseband Emulation configuration, device radio capability matrix,
//! carrier presets (preserving MNC leading zeros), validation, and effective
//! runtime snapshot shared by settings persistence, virtual modems, and UI.

use crate::pack::Device;

/// Default carrier (MCC + MNC) when no Donor SIM or user override is present.
pub const DEFAULT_MCC: &str = "460";
pub const DEFAULT_MNC: &str = "01";
pub const DEFAULT_LAC: u16 = 0x1234;
pub const DEFAULT_CELL_ID: u32 = 0x0002_abcd;
pub const DEFAULT_BARS: u8 = 5;
pub const DEFAULT_RSSI_DBM: i8 = -57;
pub const DEFAULT_RSCP_DBM: i16 = -65;
pub const DEFAULT_ECIO_DB: i8 = -4;
pub const DEFAULT_REGION: &str = "CN";

/// Controls where the simulated SIM identity and default carrier originate.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum SimCardSource {
    /// Default (compatible with Item 02 `Auto`): read Donor `com.apple.commcenter.plist`
    /// read-only when present on a Donor profile; fall back to Virtual SIM otherwise.
    #[default]
    Donor,
    /// Explicitly use a synthetic virtual SIM with the configured carrier/preset
    /// (Item 02 `TestOverride`), never altering Donor exported records.
    Virtual,
    /// Explicit custom SIM carrier fields (MCC, MNC with leading zeros, custom
    /// long/short operator names and SPN).
    Custom,
}

impl SimCardSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Donor => "donor",
            Self::Virtual => "virtual",
            Self::Custom => "custom",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Donor => "Donor (Auto)",
            Self::Virtual => "Virtual",
            Self::Custom => "Custom",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "donor" | "auto" => Some(Self::Donor),
            "virtual" | "test_override" | "test" => Some(Self::Virtual),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// Physical/lock state of the simulated SIM slot.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum SimCardState {
    #[default]
    Inserted,
    NotInserted,
    PinLocked,
}

impl SimCardState {
    pub const ALL: [Self; 3] = [Self::Inserted, Self::NotInserted, Self::PinLocked];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inserted => "inserted",
            Self::NotInserted => "not_inserted",
            Self::PinLocked => "pin_locked",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Inserted => "Inserted",
            Self::NotInserted => "Not inserted",
            Self::PinLocked => "PIN locked",
        }
    }
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "inserted" | "ready" => Some(Self::Inserted),
            "not_inserted" | "absent" | "none" => Some(Self::NotInserted),
            "pin_locked" | "pin" | "locked" => Some(Self::PinLocked),
            _ => None,
        }
    }
}

/// Cellular Radio Access Technology (RAT). Available options are strictly gated
/// by the simulated device's real baseband hardware (e.g., iPhone 4s has no LTE).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RadioAccessTech {
    Gsm,
    Gprs,
    Edge,
    Umts,
    Hspa,
    Cdma,
    Lte,
}

impl RadioAccessTech {
    pub const ALL: [Self; 7] = [
        Self::Gsm,
        Self::Gprs,
        Self::Edge,
        Self::Umts,
        Self::Hspa,
        Self::Cdma,
        Self::Lte,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gsm => "gsm",
            Self::Gprs => "gprs",
            Self::Edge => "edge",
            Self::Umts => "umts",
            Self::Hspa => "hspa",
            Self::Cdma => "cdma",
            Self::Lte => "lte",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gsm => "GSM",
            Self::Gprs => "GPRS",
            Self::Edge => "EDGE",
            Self::Umts => "UMTS",
            Self::Hspa => "HSPA",
            Self::Cdma => "CDMA",
            Self::Lte => "LTE",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gsm" => Some(Self::Gsm),
            "gprs" => Some(Self::Gprs),
            "edge" => Some(Self::Edge),
            "umts" | "wcdma" | "3g" => Some(Self::Umts),
            "hspa" | "hsdpa" | "hsupa" | "hspa+" => Some(Self::Hspa),
            "cdma" | "cdma2000" | "1x" | "evdo" => Some(Self::Cdma),
            "lte" | "4g" => Some(Self::Lte),
            _ => None,
        }
    }

    /// QMI NAS radio interface ID (`nas::RadioInterface` in iOS 5/6 CommCenter).
    pub const fn qmi_radio_if(self) -> u8 {
        match self {
            Self::Cdma => 1,
            Self::Gsm | Self::Gprs | Self::Edge => 3,
            Self::Umts | Self::Hspa => 4,
            Self::Lte => 8,
        }
    }

    /// QMI NAS `selected_network` field: `1` = 3GPP2 (CDMA), `2` = 3GPP (GSM/UMTS/LTE).
    pub const fn qmi_selected_network(self) -> u8 {
        match self {
            Self::Cdma => 1,
            Self::Gsm | Self::Gprs | Self::Edge | Self::Umts | Self::Hspa | Self::Lte => 2,
        }
    }

    /// QMI NAS TLV `0x11` data service capabilities list (count + capability enums).
    pub const fn qmi_data_caps(self) -> &'static [u8] {
        match self {
            Self::Gsm => &[1, 9],            // GSM
            Self::Gprs => &[1, 1],           // GPRS
            Self::Edge => &[1, 2],           // EDGE
            Self::Umts => &[1, 5],           // WCDMA (UMTS without HSPA)
            Self::Hspa => &[3, 5, 3, 4],     // WCDMA + HSDPA + HSUPA
            Self::Cdma => &[1, 6],           // CDMA
            Self::Lte => &[1, 11],           // LTE
        }
    }

    /// 3GPP 27.007 `+CREG` / `+CGREG` `<AcT>` value for Infineon ICE3 AT baseband.
    pub const fn ice3_act(self) -> u8 {
        match self {
            Self::Gsm => 0,
            Self::Gprs => 3,
            Self::Edge => 3,
            Self::Umts => 2,
            Self::Hspa => 6,
            Self::Cdma => 2,
            Self::Lte => 7,
        }
    }

    /// Infineon `+XSIGSTR` `<rat>` field (`0` = GSM, `2` = UMTS).
    pub const fn ice3_sig_rat(self) -> u8 {
        match self {
            Self::Gsm | Self::Gprs | Self::Edge => 0,
            _ => 2,
        }
    }
}

/// Hardware-supported Radio Access Technologies for each simulated device.
///
/// - `iPod4,1` / `iPod5,1`: no cellular hardware (`&[]`)
/// - `iPhone3,1` / `iPhone3,2` (Infineon ICE3): 2G/3G GSM/UMTS only
/// - `iPhone3,3` (MDM6600 Phoenix): CDMA2000 only
/// - `iPhone4,1` (MDM6610 Trek): GSM/GPRS/EDGE/UMTS/HSPA/CDMA — **no LTE**
/// - `iPhone5,1` / `iPhone5,2` (MDM9615 Mav5): full GSM/GPRS/EDGE/UMTS/HSPA/CDMA/LTE
pub fn supported_rats(device: Device) -> &'static [RadioAccessTech] {
    use RadioAccessTech::*;
    match device {
        Device::IPod4_1 | Device::IPod5_1 => &[],
        Device::IPhone3_1 | Device::IPhone3_2 => &[Gsm, Gprs, Edge, Umts, Hspa],
        Device::IPhone3_3 => &[Cdma],
        Device::IPhone4_1 => &[Gsm, Gprs, Edge, Umts, Hspa, Cdma],
        Device::IPhone5_1 | Device::IPhone5_2 => &[Gsm, Gprs, Edge, Umts, Hspa, Cdma, Lte],
    }
}

pub fn default_rat(device: Device) -> Option<RadioAccessTech> {
    match device {
        Device::IPod4_1 | Device::IPod5_1 => None,
        Device::IPhone3_3 => Some(RadioAccessTech::Cdma),
        Device::IPhone3_1
        | Device::IPhone3_2
        | Device::IPhone4_1
        | Device::IPhone5_1
        | Device::IPhone5_2 => Some(RadioAccessTech::Umts),
    }
}

pub fn validate_rat_for_device(device: Device, rat: RadioAccessTech) -> Result<RadioAccessTech, String> {
    let allowed = supported_rats(device);
    if allowed.contains(&rat) {
        Ok(rat)
    } else if allowed.is_empty() {
        Err(format!("{} has no cellular baseband hardware", device.display_name()))
    } else {
        let supported: Vec<&str> = allowed.iter().map(|r| r.label()).collect();
        Err(format!(
            "{} does not support {} (supported: {})",
            device.display_name(),
            rat.label(),
            supported.join(", ")
        ))
    }
}

/// Network registration state presented by the simulated modem.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum RegistrationState {
    #[default]
    Registered,
    Searching,
    NoService,
    Roaming,
}

impl RegistrationState {
    pub const ALL: [Self; 4] = [
        Self::Registered,
        Self::Searching,
        Self::NoService,
        Self::Roaming,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Searching => "searching",
            Self::NoService => "no_service",
            Self::Roaming => "roaming",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Registered => "Registered",
            Self::Searching => "Searching",
            Self::NoService => "No Service",
            Self::Roaming => "Roaming",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "registered" | "home" => Some(Self::Registered),
            "searching" => Some(Self::Searching),
            "no_service" | "noservice" | "none" => Some(Self::NoService),
            "roaming" => Some(Self::Roaming),
            _ => None,
        }
    }
}

/// Built-in carrier preset definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CarrierPreset {
    pub plmn: &'static str,
    pub mcc: &'static str,
    pub mnc: &'static str,
    pub display_name: &'static str,
    pub long_name: &'static str,
    pub short_name: &'static str,
    pub spn: &'static str,
    pub region: &'static str,
    pub default_apn: &'static str,
}

/// All 9 roadmap carrier presets (covering 2-digit MNCs with leading zeros
/// and 3-digit US MNCs).
pub const CARRIER_PRESETS: [CarrierPreset; 9] = [
    CarrierPreset {
        plmn: "46000",
        mcc: "460",
        mnc: "00",
        display_name: "中国移动",
        long_name: "China Mobile",
        short_name: "CMCC",
        spn: "China Mobile",
        region: "CN",
        default_apn: "cmnet",
    },
    CarrierPreset {
        plmn: "46002",
        mcc: "460",
        mnc: "02",
        display_name: "中国移动",
        long_name: "China Mobile",
        short_name: "CMCC",
        spn: "China Mobile",
        region: "CN",
        default_apn: "cmnet",
    },
    CarrierPreset {
        plmn: "46007",
        mcc: "460",
        mnc: "07",
        display_name: "中国移动",
        long_name: "China Mobile",
        short_name: "CMCC",
        spn: "China Mobile",
        region: "CN",
        default_apn: "cmnet",
    },
    CarrierPreset {
        plmn: "46001",
        mcc: "460",
        mnc: "01",
        display_name: "中国联通",
        long_name: "CHN-UNICOM",
        short_name: "UNICOM",
        spn: "CHN-UNICOM",
        region: "CN",
        default_apn: "3gnet",
    },
    CarrierPreset {
        plmn: "46006",
        mcc: "460",
        mnc: "06",
        display_name: "中国联通",
        long_name: "CHN-UNICOM",
        short_name: "UNICOM",
        spn: "CHN-UNICOM",
        region: "CN",
        default_apn: "3gnet",
    },
    CarrierPreset {
        plmn: "46003",
        mcc: "460",
        mnc: "03",
        display_name: "中国电信",
        long_name: "China Telecom",
        short_name: "CT",
        spn: "China Telecom",
        region: "CN",
        default_apn: "ctnet",
    },
    CarrierPreset {
        plmn: "46005",
        mcc: "460",
        mnc: "05",
        display_name: "中国电信",
        long_name: "China Telecom",
        short_name: "CT",
        spn: "China Telecom",
        region: "CN",
        default_apn: "ctnet",
    },
    CarrierPreset {
        plmn: "310410",
        mcc: "310",
        mnc: "410",
        display_name: "AT&T",
        long_name: "at&t",
        short_name: "AT&T",
        spn: "AT&T",
        region: "US",
        default_apn: "phone",
    },
    CarrierPreset {
        plmn: "311480",
        mcc: "311",
        mnc: "480",
        display_name: "Verizon",
        long_name: "Verizon",
        short_name: "VZW",
        spn: "Verizon",
        region: "US",
        default_apn: "vzwinternet",
    },
];

pub fn find_preset(plmn: &str) -> Option<&'static CarrierPreset> {
    CARRIER_PRESETS.iter().find(|p| p.plmn == plmn)
}

pub fn default_region_for_mcc(mcc: &str) -> &'static str {
    match mcc {
        "460" => "CN",
        "310" | "311" | "312" | "313" | "316" => "US",
        "440" | "441" => "JP",
        "450" => "KR",
        "454" => "HK",
        "466" => "TW",
        "234" | "235" => "GB",
        "262" => "DE",
        "208" => "FR",
        _ => "INTL",
    }
}

pub fn valid_mcc(mcc: &str) -> bool {
    mcc.len() == 3 && mcc.bytes().all(|b| b.is_ascii_digit())
}

pub fn valid_mnc(mnc: &str) -> bool {
    matches!(mnc.len(), 2 | 3) && mnc.bytes().all(|b| b.is_ascii_digit())
}

pub fn split_carrier(plmn: &str) -> Option<(&str, &str)> {
    if matches!(plmn.len(), 5 | 6) && plmn.bytes().all(|b| b.is_ascii_digit()) {
        Some(plmn.split_at(3))
    } else {
        None
    }
}

/// Operator MCC/MNC (preserving leading zeros) and optional custom names.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CarrierConfig {
    pub mcc: String,
    pub mnc: String,
    pub long_name: String,
    pub short_name: String,
    pub spn: String,
}

impl Default for CarrierConfig {
    fn default() -> Self {
        Self {
            mcc: DEFAULT_MCC.to_owned(),
            mnc: DEFAULT_MNC.to_owned(),
            long_name: String::new(),
            short_name: String::new(),
            spn: String::new(),
        }
    }
}

impl CarrierConfig {
    pub fn from_plmn(plmn: &str) -> Self {
        if let Some((mcc, mnc)) = split_carrier(plmn) {
            Self {
                mcc: mcc.to_owned(),
                mnc: mnc.to_owned(),
                ..Self::default()
            }
        } else {
            Self::default()
        }
    }

    pub fn plmn(&self) -> String {
        format!("{}{}", self.mcc, self.mnc)
    }

    pub fn is_valid(&self) -> bool {
        valid_mcc(&self.mcc) && valid_mnc(&self.mnc)
    }

    pub fn has_custom_names(&self) -> bool {
        !self.long_name.trim().is_empty()
            || !self.short_name.trim().is_empty()
            || !self.spn.trim().is_empty()
    }

    /// True if this carrier matches a built-in preset's PLMN and either has
    /// auto (empty) names or matches the preset's built-in names verbatim.
    pub fn matches_preset(&self, preset: &CarrierPreset) -> bool {
        self.mcc == preset.mcc
            && self.mnc == preset.mnc
            && (!self.has_custom_names()
                || (self.long_name == preset.long_name
                    && self.short_name == preset.short_name
                    && self.spn == preset.spn))
    }

    pub fn is_default(&self) -> bool {
        self.mcc == DEFAULT_MCC && self.mnc == DEFAULT_MNC && !self.has_custom_names()
    }
}

/// Per-(device, RAT) applicability and wire-accurate naming/units for RF signal
/// and cell parameters. Prevents showing misleading or non-effective fields.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SignalFieldApplicability {
    /// Secondary power metric (`RSRP` dBm for LTE QMI TLV 0x14; `RSCP` dBm for
    /// ICE3 AT `+XSIGSTR` UMTS/HSPA). `None` when not carried on the wire
    /// (e.g., QMI WCDMA TLV 0x13 / CDMA TLV 0x10 / 2G GSM TLV 0x12).
    pub secondary: Option<(&'static str, &'static str, i16, i16)>,
    pub secondary_na_label: &'static str,
    /// Tertiary quality metric (`RSRQ` dB for LTE QMI TLV 0x14; `Ec/Io` dB for
    /// UMTS/HSPA/CDMA). `None` for 2G GSM/GPRS/EDGE (RSSI only).
    pub tertiary: Option<(&'static str, &'static str, i8, i8)>,
    pub tertiary_na_label: &'static str,
    /// Area code label (`TAC` on LTE, `LAC` on GSM/UMTS/CDMA).
    pub area_code_label: &'static str,
}

pub fn signal_field_applicability(device: Device, rat: RadioAccessTech) -> SignalFieldApplicability {
    let is_ice3_at = matches!(device, Device::IPhone3_1 | Device::IPhone3_2);
    match rat {
        RadioAccessTech::Gsm | RadioAccessTech::Gprs | RadioAccessTech::Edge => {
            SignalFieldApplicability {
                secondary: None,
                secondary_na_label: "RSCP (N/A on 2G)",
                tertiary: None,
                tertiary_na_label: "Ec/Io (N/A on 2G)",
                area_code_label: "LAC",
            }
        }
        RadioAccessTech::Umts | RadioAccessTech::Hspa => SignalFieldApplicability {
            secondary: if is_ice3_at {
                Some(("RSCP", " dBm", -120, -25))
            } else {
                None
            },
            secondary_na_label: "RSCP (not in QMI WCDMA)",
            tertiary: Some(("Ec/Io", " dB", -32, 0)),
            tertiary_na_label: "",
            area_code_label: "LAC",
        },
        RadioAccessTech::Cdma => SignalFieldApplicability {
            secondary: None,
            secondary_na_label: "RSCP (not in QMI CDMA)",
            tertiary: Some(("Ec/Io", " dB", -32, 0)),
            tertiary_na_label: "",
            area_code_label: "LAC",
        },
        RadioAccessTech::Lte => SignalFieldApplicability {
            secondary: Some(("RSRP", " dBm", -140, -44)),
            secondary_na_label: "",
            tertiary: Some(("RSRQ", " dB", -20, -3)),
            tertiary_na_label: "",
            area_code_label: "TAC",
        },
    }
}

/// Simulated RF signal & serving cell parameters.
/// Note: `region` is host-side preset/display metadata only; Guest derives ISO
/// country code from MCC (never fabricated separately on the modem wire).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SignalCellConfig {
    pub bars: u8,
    pub rssi_dbm: i8,
    /// `RSCP` (dBm) for ICE3 AT UMTS/HSPA or `RSRP` (dBm, `-140..=-44`) for LTE QMI TLV `0x14`.
    pub rscp_dbm: i16,
    /// `Ec/Io` (dB) for UMTS/HSPA/CDMA or `RSRQ` (dB, `-20..=-3`) for LTE QMI TLV `0x14`.
    pub ecio_db: i8,
    pub lac: u16,
    pub cell_id: u32,
    pub region: String,
}

impl Default for SignalCellConfig {
    fn default() -> Self {
        Self {
            bars: DEFAULT_BARS,
            rssi_dbm: DEFAULT_RSSI_DBM,
            rscp_dbm: DEFAULT_RSCP_DBM,
            ecio_db: DEFAULT_ECIO_DB,
            lac: DEFAULT_LAC,
            cell_id: DEFAULT_CELL_ID,
            region: DEFAULT_REGION.to_owned(),
        }
    }
}

impl SignalCellConfig {
    /// Update RF metrics coherently when the user selects 0..=5 signal bars.
    pub fn set_bars(&mut self, bars: u8) {
        self.bars = bars.min(5);
        let (rssi, rscp, ecio) = match self.bars {
            0 => (-113, -120, -24),
            1 => (-103, -110, -16),
            2 => (-95, -101, -12),
            3 => (-85, -91, -9),
            4 => (-73, -79, -6),
            _ => (DEFAULT_RSSI_DBM, DEFAULT_RSCP_DBM, DEFAULT_ECIO_DB),
        };
        self.rssi_dbm = rssi;
        self.rscp_dbm = rscp;
        self.ecio_db = ecio;
    }

    pub fn clamp_fields(&mut self) {
        self.bars = self.bars.min(5);
        self.rssi_dbm = self.rssi_dbm.clamp(-113, -51);
        self.rscp_dbm = self.rscp_dbm.clamp(-140, -25);
        self.ecio_db = self.ecio_db.clamp(-32, 0);
        if self.region.trim().is_empty() {
            self.region = DEFAULT_REGION.to_owned();
        }
    }

    /// QMI `ecio` field in 0.5 dB units (e.g. `-4` dB -> `-8`).
    pub fn qmi_ecio_half_db(&self) -> i16 {
        i16::from(self.ecio_db) * 2
    }

    /// 3GPP `+CSQ` RSSI index (0..=31, 99 = unknown).
    pub fn csq_rssi(&self) -> u8 {
        if self.bars == 0 || self.rssi_dbm <= -113 {
            0
        } else {
            (((i32::from(self.rssi_dbm) + 113) / 2).clamp(0, 31)) as u8
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Cellular data configuration (Item 05 modem signaling + Item 09 real `pdp_ip0`
/// IP data plane & 2G/3G/4G link shaping).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CellularDataConfig {
    pub enabled: bool,
    pub apn: String,
    pub data_roaming: bool,
    /// Optional custom downlink cap in kbps (`None` = realistic per-RAT preset).
    pub downlink_kbps: Option<u32>,
    /// Optional custom uplink cap in kbps (`None` = realistic per-RAT preset).
    pub uplink_kbps: Option<u32>,
    /// Optional custom base RTT latency in ms (`None` = realistic per-RAT preset).
    pub latency_ms: Option<u32>,
    /// Whether 2G/3G/4G bandwidth & RTT latency shaping is active on `pdp_ip0`.
    pub shaping_enabled: bool,
    /// Optional custom `pdp_ip0` IPv4 address (default `10.64.0.2`).
    pub ipv4: Option<String>,
    /// Optional custom `pdp_ip0` gateway IPv4 address (default `10.64.0.1`).
    pub gateway: Option<String>,
    /// Optional custom cellular DNS server list (comma/space separated IPv4s).
    pub dns: Option<String>,
}

impl Default for CellularDataConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            apn: String::new(),
            data_roaming: false,
            downlink_kbps: None,
            uplink_kbps: None,
            latency_ms: None,
            shaping_enabled: true,
            ipv4: None,
            gateway: None,
            dns: None,
        }
    }
}

impl CellularDataConfig {
    pub fn is_default(&self) -> bool {
        self.enabled
            && self.apn.trim().is_empty()
            && !self.data_roaming
            && self.downlink_kbps.is_none()
            && self.uplink_kbps.is_none()
            && self.latency_ms.is_none()
            && self.shaping_enabled
            && self.ipv4.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.gateway.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.dns.as_deref().is_none_or(|s| s.trim().is_empty())
    }
}

/// Full per-device Baseband Emulation settings stored in `settings.json`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct BasebandConfig {
    pub sim_source: SimCardSource,
    pub sim_state: SimCardState,
    pub carrier: CarrierConfig,
    /// `None` uses the device's default legal RAT (UMTS on GSM/4s/5, CDMA on iPhone 4 CDMA).
    pub rat: Option<RadioAccessTech>,
    /// Populated only during load/validation if an unsupported RAT was encountered in config.
    pub invalid_rat_raw: Option<String>,
    pub registration: RegistrationState,
    pub signal: SignalCellConfig,
    pub data: CellularDataConfig,
    /// Optional local simulated virtual phone number for inter-instance Voice/SMS (Item 10).
    pub virtual_number: Option<String>,
}

impl BasebandConfig {
    pub fn is_default(&self) -> bool {
        self.sim_source == SimCardSource::Donor
            && self.sim_state == SimCardState::Inserted
            && self.carrier.is_default()
            && self.rat.is_none()
            && self.invalid_rat_raw.is_none()
            && self.registration == RegistrationState::Registered
            && self.signal.is_default()
            && self.data.is_default()
            && self.virtual_number.as_deref().is_none_or(|s| s.trim().is_empty())
    }

    /// Apply one of the built-in carrier presets, populating its PLMN, built-in
    /// operator names (Long/Short/SPN), host region metadata, and default APN.
    pub fn apply_preset(&mut self, preset: &CarrierPreset) {
        self.carrier.mcc = preset.mcc.to_owned();
        self.carrier.mnc = preset.mnc.to_owned();
        self.carrier.long_name = preset.long_name.to_owned();
        self.carrier.short_name = preset.short_name.to_owned();
        self.carrier.spn = preset.spn.to_owned();
        self.signal.region = preset.region.to_owned();
        self.data.apn = preset.default_apn.to_owned();
        if self.sim_source == SimCardSource::Donor {
            self.sim_source = SimCardSource::Virtual;
        }
    }

    /// Validate and resolve the effective RAT for `device`, returning `(rat, warning)`.
    pub fn resolved_rat(&self, device: Device) -> (Option<RadioAccessTech>, Option<String>) {
        let Some(default) = default_rat(device) else {
            return (None, None);
        };
        if let Some(raw) = self.invalid_rat_raw.as_deref() {
            let allowed: Vec<&str> = supported_rats(device).iter().map(|r| r.label()).collect();
            return (
                Some(default),
                Some(format!(
                    "Unsupported radio tech {:?} for {} (falling back to {}; supported: {})",
                    raw,
                    device.display_name(),
                    default.label(),
                    allowed.join(", ")
                )),
            );
        }
        match self.rat {
            None => (Some(default), None),
            Some(rat) => match validate_rat_for_device(device, rat) {
                Ok(valid) => (Some(valid), None),
                Err(msg) => (Some(default), Some(format!("{msg}; using {}", default.label()))),
            },
        }
    }

    /// Restore Donor SIM precedence without altering any exported Donor files.
    pub fn restore_donor_sim(&mut self) {
        self.sim_source = SimCardSource::Donor;
        self.sim_state = SimCardState::Inserted;
        self.carrier.long_name.clear();
        self.carrier.short_name.clear();
        self.carrier.spn.clear();
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert("sim_source".into(), serde_json::Value::String(self.sim_source.as_str().into()));
        map.insert("sim_state".into(), serde_json::Value::String(self.sim_state.as_str().into()));
        map.insert(
            "carrier".into(),
            serde_json::json!({
                "mcc": self.carrier.mcc,
                "mnc": self.carrier.mnc,
                "long_name": self.carrier.long_name,
                "short_name": self.carrier.short_name,
                "spn": self.carrier.spn,
            }),
        );
        if let Some(rat) = self.rat {
            map.insert("rat".into(), serde_json::Value::String(rat.as_str().into()));
        }
        map.insert("registration".into(), serde_json::Value::String(self.registration.as_str().into()));
        map.insert(
            "signal".into(),
            serde_json::json!({
                "bars": self.signal.bars,
                "rssi_dbm": self.signal.rssi_dbm,
                "rscp_dbm": self.signal.rscp_dbm,
                "ecio_db": self.signal.ecio_db,
                "lac": self.signal.lac,
                "cell_id": self.signal.cell_id,
                "region": self.signal.region,
            }),
        );
        let mut data_map = serde_json::Map::new();
        data_map.insert("enabled".into(), serde_json::Value::Bool(self.data.enabled));
        data_map.insert("apn".into(), serde_json::Value::String(self.data.apn.clone()));
        data_map.insert("data_roaming".into(), serde_json::Value::Bool(self.data.data_roaming));
        if let Some(v) = self.data.downlink_kbps {
            data_map.insert("downlink_kbps".into(), serde_json::Value::from(v));
        }
        if let Some(v) = self.data.uplink_kbps {
            data_map.insert("uplink_kbps".into(), serde_json::Value::from(v));
        }
        if let Some(v) = self.data.latency_ms {
            data_map.insert("latency_ms".into(), serde_json::Value::from(v));
        }
        if !self.data.shaping_enabled {
            data_map.insert("shaping_enabled".into(), serde_json::Value::Bool(false));
        }
        if let Some(v) = self.data.ipv4.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            data_map.insert("ipv4".into(), serde_json::Value::String(v.to_owned()));
        }
        if let Some(v) = self.data.gateway.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            data_map.insert("gateway".into(), serde_json::Value::String(v.to_owned()));
        }
        if let Some(v) = self.data.dns.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            data_map.insert("dns".into(), serde_json::Value::String(v.to_owned()));
        }
        map.insert("data".into(), serde_json::Value::Object(data_map));
        if let Some(v) = self.virtual_number.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            map.insert("virtual_number".into(), serde_json::Value::String(v.to_owned()));
        }
        serde_json::Value::Object(map)
    }

    pub fn from_json(value: &serde_json::Value, device: Option<Device>) -> Self {
        let mut cfg = Self::default();
        if let Some(s) = value.get("sim_source").and_then(serde_json::Value::as_str).and_then(SimCardSource::parse) {
            cfg.sim_source = s;
        }
        if let Some(s) = value.get("sim_state").and_then(serde_json::Value::as_str).and_then(SimCardState::parse) {
            cfg.sim_state = s;
        }
        if let Some(c) = value.get("carrier").and_then(serde_json::Value::as_object) {
            if let Some(mcc) = c.get("mcc").and_then(serde_json::Value::as_str).filter(|s| valid_mcc(s)) {
                cfg.carrier.mcc = mcc.to_owned();
            }
            if let Some(mnc) = c.get("mnc").and_then(serde_json::Value::as_str).filter(|s| valid_mnc(s)) {
                cfg.carrier.mnc = mnc.to_owned();
            }
            if let Some(v) = c.get("long_name").and_then(serde_json::Value::as_str) {
                cfg.carrier.long_name = v.to_owned();
            }
            if let Some(v) = c.get("short_name").and_then(serde_json::Value::as_str) {
                cfg.carrier.short_name = v.to_owned();
            }
            if let Some(v) = c.get("spn").and_then(serde_json::Value::as_str) {
                cfg.carrier.spn = v.to_owned();
            }
        }
        if let Some(raw_rat) = value.get("rat").and_then(serde_json::Value::as_str) {
            let trimmed = raw_rat.trim();
            if !trimmed.is_empty() {
                match RadioAccessTech::parse(trimmed) {
                    Some(parsed) => {
                        if let Some(dev) = device {
                            if validate_rat_for_device(dev, parsed).is_ok() {
                                cfg.rat = Some(parsed);
                            } else {
                                cfg.invalid_rat_raw = Some(trimmed.to_owned());
                            }
                        } else {
                            cfg.rat = Some(parsed);
                        }
                    }
                    None => {
                        cfg.invalid_rat_raw = Some(trimmed.to_owned());
                    }
                }
            }
        }
        if let Some(r) = value
            .get("registration")
            .and_then(serde_json::Value::as_str)
            .and_then(RegistrationState::parse)
        {
            cfg.registration = r;
        }
        if let Some(s) = value.get("signal").and_then(serde_json::Value::as_object) {
            if let Some(v) = s.get("bars").and_then(serde_json::Value::as_u64) {
                cfg.signal.bars = (v as u8).min(5);
            }
            if let Some(v) = s.get("rssi_dbm").and_then(serde_json::Value::as_i64) {
                cfg.signal.rssi_dbm = (v.clamp(-113, -51)) as i8;
            }
            if let Some(v) = s.get("rscp_dbm").and_then(serde_json::Value::as_i64) {
                cfg.signal.rscp_dbm = (v.clamp(-140, -25)) as i16;
            }
            if let Some(v) = s.get("ecio_db").and_then(serde_json::Value::as_i64) {
                cfg.signal.ecio_db = (v.clamp(-32, 0)) as i8;
            }
            if let Some(v) = s.get("lac").and_then(serde_json::Value::as_u64) {
                cfg.signal.lac = v.min(u16::MAX as u64) as u16;
            }
            if let Some(v) = s.get("cell_id").and_then(serde_json::Value::as_u64) {
                cfg.signal.cell_id = v.min(u32::MAX as u64) as u32;
            }
            if let Some(v) = s.get("region").and_then(serde_json::Value::as_str)
                && !v.trim().is_empty()
            {
                cfg.signal.region = v.trim().to_owned();
            }
        }
        if let Some(d) = value.get("data").and_then(serde_json::Value::as_object) {
            if let Some(v) = d.get("enabled").and_then(serde_json::Value::as_bool) {
                cfg.data.enabled = v;
            }
            if let Some(v) = d.get("apn").and_then(serde_json::Value::as_str) {
                cfg.data.apn = v.to_owned();
            }
            if let Some(v) = d.get("data_roaming").and_then(serde_json::Value::as_bool) {
                cfg.data.data_roaming = v;
            }
            if let Some(v) = d.get("downlink_kbps").and_then(serde_json::Value::as_u64) {
                cfg.data.downlink_kbps = Some((v as u32).clamp(16, 200_000));
            }
            if let Some(v) = d.get("uplink_kbps").and_then(serde_json::Value::as_u64) {
                cfg.data.uplink_kbps = Some((v as u32).clamp(16, 100_000));
            }
            if let Some(v) = d.get("latency_ms").and_then(serde_json::Value::as_u64) {
                cfg.data.latency_ms = Some((v as u32).min(5000));
            }
            if let Some(v) = d.get("shaping_enabled").and_then(serde_json::Value::as_bool) {
                cfg.data.shaping_enabled = v;
            }
            if let Some(v) = d.get("ipv4").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                cfg.data.ipv4 = Some(v.to_owned());
            }
            if let Some(v) = d.get("gateway").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                cfg.data.gateway = Some(v.to_owned());
            }
            if let Some(v) = d.get("dns").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                cfg.data.dns = Some(v.to_owned());
            }
        }
        if let Some(v) = value
            .get("virtual_number")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cfg.virtual_number = Some(v.to_owned());
        }
        cfg.signal.clamp_fields();
        cfg
    }
}

/// Runtime baseband emulation state pushed to the virtual modems (`modem_usb`,
/// `modem_mdm9615`, `modem_ice3`, `modem_phoenix`) on launch.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct BasebandRuntime {
    pub sim_state: SimCardState,
    pub rat: RadioAccessTech,
    pub registration: RegistrationState,
    pub long_name: String,
    pub short_name: String,
    pub spn: String,
    pub signal: SignalCellConfig,
    pub data: CellularDataConfig,
}

impl Default for BasebandRuntime {
    fn default() -> Self {
        Self {
            sim_state: SimCardState::Inserted,
            rat: RadioAccessTech::Umts,
            registration: RegistrationState::Registered,
            long_name: String::new(),
            short_name: String::new(),
            spn: String::new(),
            signal: SignalCellConfig::default(),
            data: CellularDataConfig::default(),
        }
    }
}

impl BasebandRuntime {
    pub fn from_config(device: Device, config: &BasebandConfig) -> Self {
        let (rat, _) = config.resolved_rat(device);
        let rat = rat.unwrap_or(RadioAccessTech::Umts);
        let mut signal = config.signal.clone();
        signal.clamp_fields();
        Self {
            sim_state: config.sim_state,
            rat,
            registration: config.registration,
            long_name: config.carrier.long_name.trim().to_owned(),
            short_name: config.carrier.short_name.trim().to_owned(),
            spn: config.carrier.spn.trim().to_owned(),
            signal,
            data: config.data.clone(),
        }
    }

    /// Whether the simulated modem can camp on a cell (requires Inserted SIM
    /// AND Registered/Roaming state).
    pub fn is_camped(&self, has_sim_identity: bool) -> bool {
        has_sim_identity
            && self.sim_state == SimCardState::Inserted
            && matches!(self.registration, RegistrationState::Registered | RegistrationState::Roaming)
    }

    pub fn is_roaming(&self) -> bool {
        self.registration == RegistrationState::Roaming
    }

    /// Whether packet-switched (PS) cellular data is attached in modem signaling.
    /// Actual IP packet routing over cellular is deferred to Item 09.
    pub fn ps_attached(&self, has_sim_identity: bool) -> bool {
        if !self.is_camped(has_sim_identity) || !self.data.enabled {
            return false;
        }
        if self.is_roaming() && !self.data.data_roaming {
            return false;
        }
        true
    }

    pub fn effective_apn(&self) -> &str {
        self.data.apn.trim()
    }

    pub fn has_custom_names(&self) -> bool {
        !self.long_name.is_empty() || !self.short_name.is_empty() || !self.spn.is_empty()
    }

    pub fn effective_long_name<'a>(&'a self, fallback: Option<&'a str>) -> Option<&'a str> {
        if !self.long_name.is_empty() {
            Some(self.long_name.as_str())
        } else if !self.short_name.is_empty() {
            Some(self.short_name.as_str())
        } else if !self.spn.is_empty() {
            Some(self.spn.as_str())
        } else {
            fallback
        }
    }

    pub fn effective_short_name<'a>(&'a self, fallback: Option<&'a str>) -> Option<&'a str> {
        if !self.short_name.is_empty() {
            Some(self.short_name.as_str())
        } else if !self.long_name.is_empty() {
            Some(self.long_name.as_str())
        } else {
            fallback
        }
    }

    pub fn effective_spn<'a>(&'a self, fallback: Option<&'a str>) -> Option<&'a str> {
        if !self.spn.is_empty() {
            Some(self.spn.as_str())
        } else if !self.long_name.is_empty() {
            Some(self.long_name.as_str())
        } else {
            fallback
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_rat_capabilities_gate_lte_off_iphone4s_and_hide_ipods() {
        assert!(supported_rats(Device::IPod4_1).is_empty());
        assert!(supported_rats(Device::IPod5_1).is_empty());
        assert!(validate_rat_for_device(Device::IPhone4_1, RadioAccessTech::Lte).is_err());
        assert!(validate_rat_for_device(Device::IPhone4_1, RadioAccessTech::Umts).is_ok());
        assert!(validate_rat_for_device(Device::IPhone4_1, RadioAccessTech::Cdma).is_ok());
        assert!(validate_rat_for_device(Device::IPhone3_1, RadioAccessTech::Lte).is_err());
        assert!(validate_rat_for_device(Device::IPhone3_1, RadioAccessTech::Cdma).is_err());
        assert!(validate_rat_for_device(Device::IPhone3_1, RadioAccessTech::Edge).is_ok());
        assert!(validate_rat_for_device(Device::IPhone3_3, RadioAccessTech::Cdma).is_ok());
        assert!(validate_rat_for_device(Device::IPhone3_3, RadioAccessTech::Umts).is_err());
        assert!(validate_rat_for_device(Device::IPhone5_1, RadioAccessTech::Lte).is_ok());
        assert!(validate_rat_for_device(Device::IPhone5_2, RadioAccessTech::Lte).is_ok());
    }

    #[test]
    fn presets_preserve_leading_zero_and_three_digit_mnc() {
        assert_eq!(CARRIER_PRESETS.len(), 9);
        for (plmn, mcc, mnc) in [
            ("46000", "460", "00"),
            ("46002", "460", "02"),
            ("46007", "460", "07"),
            ("46001", "460", "01"),
            ("46006", "460", "06"),
            ("46003", "460", "03"),
            ("46005", "460", "05"),
            ("310410", "310", "410"),
            ("311480", "311", "480"),
        ] {
            let p = find_preset(plmn).expect(plmn);
            assert_eq!(p.mcc, mcc);
            assert_eq!(p.mnc, mnc);
        }
        // Leading-zero 3-digit MNC custom carrier survives JSON round-trip intact.
        let mut cfg = BasebandConfig::default();
        cfg.sim_source = SimCardSource::Custom;
        cfg.carrier.mcc = "310".into();
        cfg.carrier.mnc = "004".into();
        let rt = BasebandConfig::from_json(&cfg.to_json(), Some(Device::IPhone4_1));
        assert_eq!(rt.carrier.mcc, "310");
        assert_eq!(rt.carrier.mnc, "004");
        assert_eq!(rt.carrier.plmn(), "310004");
    }

    #[test]
    fn illegal_rat_in_json_flags_warning_and_falls_back_to_legal_default() {
        let raw = serde_json::json!({
            "sim_source": "virtual",
            "sim_state": "inserted",
            "carrier": {"mcc": "460", "mnc": "00"},
            "rat": "lte",
            "registration": "registered"
        });
        let parsed = BasebandConfig::from_json(&raw, Some(Device::IPhone4_1));
        assert_eq!(parsed.invalid_rat_raw.as_deref(), Some("lte"));
        let (rat, warn) = parsed.resolved_rat(Device::IPhone4_1);
        assert_eq!(rat, Some(RadioAccessTech::Umts));
        assert!(warn.unwrap().contains("lte"));
        // Same JSON on iPhone 5 accepts LTE cleanly with no warning.
        let parsed_5 = BasebandConfig::from_json(&raw, Some(Device::IPhone5_1));
        assert!(parsed_5.invalid_rat_raw.is_none());
        assert_eq!(parsed_5.resolved_rat(Device::IPhone5_1), (Some(RadioAccessTech::Lte), None));
    }

    #[test]
    fn per_rat_signal_applicability_and_preset_names_match_hardware() {
        // iPhone 4s QMI UMTS disables RSCP (not in QMI WCDMA TLV 0x13); ICE3 AT UMTS enables RSCP.
        let a4s = signal_field_applicability(Device::IPhone4_1, RadioAccessTech::Umts);
        assert!(a4s.secondary.is_none());
        assert_eq!(a4s.secondary_na_label, "RSCP (not in QMI WCDMA)");
        assert_eq!(a4s.tertiary.unwrap().0, "Ec/Io");
        assert_eq!(a4s.area_code_label, "LAC");

        let a4_ice3 = signal_field_applicability(Device::IPhone3_1, RadioAccessTech::Umts);
        assert_eq!(a4_ice3.secondary.unwrap().0, "RSCP");
        assert_eq!(a4_ice3.tertiary.unwrap().0, "Ec/Io");

        // iPhone 5 LTE labels RSRP (-140..-44 dBm), RSRQ (-20..-3 dB), TAC.
        let a5_lte = signal_field_applicability(Device::IPhone5_1, RadioAccessTech::Lte);
        assert_eq!(a5_lte.secondary, Some(("RSRP", " dBm", -140, -44)));
        assert_eq!(a5_lte.tertiary, Some(("RSRQ", " dB", -20, -3)));
        assert_eq!(a5_lte.area_code_label, "TAC");

        // 2G GSM/EDGE disables both RSCP and Ec/Io.
        let a_gsm = signal_field_applicability(Device::IPhone4_1, RadioAccessTech::Edge);
        assert!(a_gsm.secondary.is_none());
        assert!(a_gsm.tertiary.is_none());

        // Applying a preset populates built-in names + APN while matches_preset stays true.
        let mut cfg = BasebandConfig::default();
        let cmcc = find_preset("46000").unwrap();
        cfg.apply_preset(cmcc);
        assert_eq!(cfg.carrier.long_name, "China Mobile");
        assert_eq!(cfg.carrier.short_name, "CMCC");
        assert_eq!(cfg.carrier.spn, "China Mobile");
        assert_eq!(cfg.data.apn, "cmnet");
        assert!(cfg.carrier.matches_preset(cmcc));
    }
}
