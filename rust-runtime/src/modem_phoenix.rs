//! Minimal high-fidelity Qualcomm MDM6600 ("Phoenix" `3.0.04`) SPI-QMUX virtual baseband
//! for iPhone 4 CDMA (`iPhone3,3` / `N92AP`).
//!
//! Strictly gated on `Device::is_phoenix_baseband() && crate::modem_usb::enabled()` so
//! `iPhone4,1` (Qualcomm Trek USB-QMI), `iPhone3,1`/`iPhone3,2` (Infineon ICE3 SPI-AT),
//! and `iPod4,1` are completely unaffected even when sharing build `"10B329"`.
//!
//! Architecture verified by §30.164–§30.165 disassembly and live IOKit probe of `iPhone3,3-10B329`:
//! - `CommCenter` (`C2KRadioModule` + `boot::EUR1`, no DLOAD/Sahara upload) and `locationd`
//!   (`CLGpsController92` + `CLQmiMuxManager::connectSPI`) open `/dev/mux.spi-baseband` and
//!   `/dev/dlci.spi-baseband.*` (`qmux_control`, `qmux1..4`, `loc_c`, `extra`, `loc`, `test`,
//!   `logchannel`) via `AppleSerialMultiplexer.framework`.
//! - Each QMUX DLCI carries raw Qualcomm QMUX binary frames (`0x01 + u16 len + u8 flags +
//!   u8 svc + u8 cid + QMI SDU`) directly over `ATCSFileDescriptorIPCDriver` (`read`/`write`/`select`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

pub const MUX_PATH: &str = "/dev/mux.spi-baseband";
pub const DLCI_PREFIX: &str = "/dev/dlci.spi-baseband.";

// AppleSerialMultiplexer ioctl request codes (shared with AppleSerialMultiplexer.framework).
pub const ASMIOCCREATEDLCI: u32 = 0xc070_780a; // _IOWR('x', 10, 112)
pub const ASMIOCCREATEDLCIEXT: u32 = 0xc078_7814; // _IOWR('x', 20, 120)
pub const ASMIOC_GET_FATAL_OR_MODE: u32 = 0x4004_7896; // _IOR('x', 150, 4)
pub const ASMIOC_GET_STATS: u32 = 0x4040_78e6; // _IOR('x', 230, 64)
pub const ASMIOC_GET_FATAL_ERROR_CODE: u32 = 0x4004_7990; // _IOR('y', 144, 4) -> 0
pub const ASMIOC_GET_FATAL_ERROR_STR: u32 = 0x4100_7991; // _IOR('y', 145, 256)
pub const ASMIOC_Y_GET_U32: u32 = 0x4004_79ae; // _IOR('y', 174, 4)

/// Version and build time stored in `amss.mbn` of each build's Phoenix firmware.
pub fn revision(build: &str) -> &'static str {
    match build {
        "9A334" => "3.0.03 08/31/2011 16:30:57",
        _ => "3.0.04 12/05/2011 20:01:49",
    }
}
const PHOENIX_MFR: &str = "Qualcomm Incorporated";
const PHOENIX_MODEL: &str = "iPhone3,3";
const PHOENIX_MDN: &str = "15550100001";
const PHOENIX_MIN: &str = "5550100001";
const PHOENIX_IMSI_STR: &str = "310004555010000";
// 8-byte BCD EF.IMSI payload (without length byte) for 310004555010000 (parity=1 | digit0=3 -> 0x39).
const PHOENIX_IMSI_BCD: [u8; 8] = [0x39, 0x01, 0x00, 0x54, 0x55, 0x10, 0x00, 0x00];
const PHOENIX_ESN: &str = "80123456";
const PHOENIX_IMEI: &str = "012345678901234";
const PHOENIX_MEID: &str = "A1000012345678";
const PHOENIX_ICCID: &str = "89148000001234567890";
const PHOENIX_PRL_VERSION: u16 = 53118;
// Exact PriVersion from each build's Zeppelin_US.bundle/carrier.plist:
// 9A334 -> '00.01.035', 9B206 -> '00.01.037', 10A403 / 10B329 -> '00.01.038'.
const PHOENIX_PRI_MAJOR: u8 = 0;
const PHOENIX_PRI_MINOR: u8 = 1;
fn pri_release(build: &str) -> u16 {
    match build {
        "9A334" => 35,
        "9B206" => 37,
        _ => 38,
    }
}
// Exact HomeERI ([64] -> "Verizon", is_home_system=True, Data_Supported=True) from
// Zeppelin_US.bundle/carrier.plist & ERI.plist (ERI 1 maps to empty string "").
const HOME_ERI: u8 = 64;

const RADIO_CDMA_1X: u8 = 1;
#[allow(dead_code)]
const RADIO_CDMA_HDR: u8 = 2;
const SIGNAL_RSSI: i8 = -57;
const SIGNAL_ECIO: i16 = 10; // in 0.5 dB units -> -5.0 dB (excellent)
const SIGNAL_SINR: u8 = 8; // 0..8 max
const SIGNAL_IO: i32 = -60;
const HOME_MCC: u16 = 310;
const HOME_MNC: u16 = 4;
const HOME_SID: u16 = 100;
const HOME_NID: u16 = 1;
const CARRIER_NAME: &[u8] = b"Verizon";
/// Realistic NAND EFS write/verify latency before the MDM6600 raises the
/// asynchronous BSP `0xe2/0xa001` file-transfer completion indication.
pub const EFS_COMMIT_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

const SERVICES: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 0xe0, 0xe1, 0xe2, 0xe4,
];

pub fn is_phoenix_device_path(path: &str) -> bool {
    matches!(
        path,
        MUX_PATH | "/dev/mux.log" | "/dev/uart.umts" | "/dev/uart.debug" | "/dev/bbcdc.eureka.0"
    ) || path.starts_with(DLCI_PREFIX)
}

fn trace_enabled() -> bool {
    std::env::var_os("ARMV7_TRACE_RADIO").is_some()
        || std::env::var_os("ARMV7_TRACE_DEVICES").is_some()
}

/// Handle ioctls on `/dev/mux.spi-baseband`, `/dev/dlci.spi-baseband.*`, and related Phoenix
/// serial/mux device nodes.
pub fn handle_ioctl(path: &str, req: u32, arg_buf: &mut [u8]) -> Option<Result<usize, u32>> {
    if !is_phoenix_device_path(path) {
        return None;
    }
    match req {
        ASMIOCCREATEDLCI | ASMIOCCREATEDLCIEXT => {
            let expected = if req == ASMIOCCREATEDLCI { 112 } else { 120 };
            if arg_buf.len() < expected {
                return Some(Err(22)); // EINVAL
            }
            let dlci = u32::from_le_bytes(arg_buf[4..8].try_into().unwrap());
            let name_bytes = &arg_buf[8..40];
            let name_end = name_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_bytes.len());
            let desired = std::str::from_utf8(&name_bytes[..name_end])
                .unwrap_or("")
                .trim()
                .to_string();
            let suffix = if desired.is_empty() {
                format!("dlci_{dlci}")
            } else {
                desired.clone()
            };
            let created = format!("{DLCI_PREFIX}{suffix}");
            let out_slot = &mut arg_buf[0x30..0x70];
            out_slot.fill(0);
            let n = created.len().min(out_slot.len() - 1);
            out_slot[..n].copy_from_slice(&created.as_bytes()[..n]);
            if trace_enabled() {
                eprintln!(
                    "phoenix-mux ioctl={req:#010x} dlci={dlci} desired={desired:?} -> {created:?}"
                );
            }
            Some(Ok(expected))
        }
        ASMIOC_GET_FATAL_OR_MODE | ASMIOC_GET_FATAL_ERROR_CODE | ASMIOC_Y_GET_U32 => {
            if arg_buf.len() < 4 {
                return Some(Err(22));
            }
            arg_buf[..4].fill(0);
            if trace_enabled() {
                eprintln!("phoenix-ioctl path={path} req={req:#010x} -> u32(0)");
            }
            Some(Ok(4))
        }
        ASMIOC_GET_FATAL_ERROR_STR => {
            if arg_buf.len() < 256 {
                return Some(Err(22));
            }
            arg_buf[..256].fill(0);
            Some(Ok(256))
        }
        ASMIOC_GET_STATS => {
            if arg_buf.len() < 64 {
                return Some(Err(22));
            }
            arg_buf[..64].fill(0);
            Some(Ok(64))
        }
        // AppleSerialMultiplexer control / power / disengage ioctls ('x', 'y', 'T', BSD tty)
        0x8030_7864
        | 0x8004_7869
        | 0x8004_786e
        | 0x8004_7878
        | 0x8004_78a0
        | 0x8010_7828
        | 0x2000_7832
        | 0x2000_7846
        | 0x2000_78c8
        | 0x2000_78d2
        | 0x800c_79f4
        | 0x8008_79f5
        | 0x8004_5402
        | 0x8004_5408
        | 0x8004_5409
        | 0x8004_5410
        | 0x8004_7410
        | 0x2000_740d
        | 0x2000_740e
        | 0x802c_7414
        | 0x802c_7415
        | 0x802c_7416
        | 0x2000_7479
        | 0x2000_7478
        | 0x8004_746d => {
            if trace_enabled() {
                eprintln!("phoenix-ioctl path={path} req={req:#010x} -> 0");
            }
            Some(Ok(0))
        }
        // TIOCGETA (struct termios, 44 bytes on 32-bit Darwin)
        0x402c_7413 => {
            if arg_buf.len() < 44 {
                return Some(Err(22));
            }
            arg_buf[..44].fill(0);
            arg_buf[8..12].copy_from_slice(&0x0000_8b00u32.to_le_bytes());
            arg_buf[36..40].copy_from_slice(&115_200u32.to_le_bytes());
            arg_buf[40..44].copy_from_slice(&115_200u32.to_le_bytes());
            Some(Ok(44))
        }
        // TIOCMGET
        0x4004_746a => {
            if arg_buf.len() < 4 {
                return Some(Err(22));
            }
            arg_buf[..4].copy_from_slice(&0x0000_0166u32.to_le_bytes());
            Some(Ok(4))
        }
        _ => {
            if trace_enabled() {
                eprintln!("phoenix-ioctl UNKNOWN path={path} req={req:#010x} -> 0");
            }
            let dir = req >> 28;
            let sz = ((req >> 16) & 0x1fff) as usize;
            if matches!(dir, 4 | 0xc) && sz <= arg_buf.len() {
                arg_buf[..sz].fill(0);
                Some(Ok(sz))
            } else {
                Some(Ok(0))
            }
        }
    }
}

fn tlv(out: &mut Vec<u8>, kind: u8, value: &[u8]) {
    out.push(kind);
    out.extend((value.len() as u16).to_le_bytes());
    out.extend(value);
}

fn indication(service: u8, cid: u8, msg: u16, body: &[u8]) -> Vec<u8> {
    let mut frame = vec![1, 0, 0, 0x80, service, cid, 4, 0, 0, 0, 0, 0, 0];
    frame.extend(body);
    let total = (frame.len() - 1) as u16;
    let body_length = body.len() as u16;
    frame[1..3].copy_from_slice(&total.to_le_bytes());
    frame[9..11].copy_from_slice(&msg.to_le_bytes());
    frame[11..13].copy_from_slice(&body_length.to_le_bytes());
    frame
}

fn cdma_serving_system_with_profile(profile: &crate::baseband::BasebandRuntime) -> Vec<u8> {
    use crate::baseband::RegistrationState;
    if matches!(profile.registration, RegistrationState::NoService | RegistrationState::Searching) {
        let mut out = Vec::new();
        let reg = if profile.registration == RegistrationState::Searching { 2u8 } else { 0u8 };
        tlv(&mut out, 0x01, &[reg, 2, 2, 0, 0]);
        return out;
    }
    let eri = if profile.is_roaming() { 0u8 } else { HOME_ERI };
    let ps = if profile.data.enabled && (!profile.is_roaming() || profile.data.data_roaming) {
        1u8
    } else {
        2u8
    };
    let name_bytes = profile
        .effective_long_name(None)
        .map(str::as_bytes)
        .unwrap_or(CARRIER_NAME);
    let mut out = Vec::new();
    tlv(&mut out, 0x01, &[1, 1, ps, 1, 1, RADIO_CDMA_1X]);
    tlv(&mut out, 0x10, &[eri]);
    tlv(&mut out, 0x11, if ps == 1 { &[1, 1] } else { &[0] });
    let mut plmn = Vec::new();
    plmn.extend(HOME_MCC.to_le_bytes());
    plmn.extend(HOME_MNC.to_le_bytes());
    plmn.push(name_bytes.len().min(255) as u8);
    plmn.extend_from_slice(&name_bytes[..name_bytes.len().min(255)]);
    tlv(&mut out, 0x12, &plmn);
    let mut sid_nid = Vec::new();
    sid_nid.extend(HOME_SID.to_le_bytes());
    sid_nid.extend(HOME_NID.to_le_bytes());
    tlv(&mut out, 0x13, &sid_nid);
    let mut bs = Vec::new();
    bs.extend(1u16.to_le_bytes());
    bs.extend(0i32.to_le_bytes());
    bs.extend(0i32.to_le_bytes());
    tlv(&mut out, 0x14, &bs);
    tlv(&mut out, 0x15, &[1, RADIO_CDMA_1X, eri]);
    tlv(&mut out, 0x16, &[eri]);
    out
}

fn cdma_serving_system() -> Vec<u8> {
    cdma_serving_system_with_profile(&crate::baseband::BasebandRuntime::default())
}

fn cdma_home_network() -> Vec<u8> {
    let mut out = Vec::new();
    let mut net = Vec::new();
    net.extend(HOME_MCC.to_le_bytes());
    net.extend(HOME_MNC.to_le_bytes());
    net.push(CARRIER_NAME.len() as u8);
    net.extend(CARRIER_NAME);
    tlv(&mut out, 0x01, &net);
    let mut sid_nid = Vec::new();
    sid_nid.extend(HOME_SID.to_le_bytes());
    sid_nid.extend(HOME_NID.to_le_bytes());
    tlv(&mut out, 0x10, &sid_nid);
    out
}

fn cdma_system_info() -> Vec<u8> {
    let mut out = Vec::new();
    // TLV 0x10: CDMA service status {srv_status=2 (available), is_pref_data_path=1}.
    tlv(&mut out, 0x10, &[2, 1]);
    // TLV 0x11: HDR service status {srv_status=2 (available), is_pref_data_path=0}.
    tlv(&mut out, 0x11, &[2, 0]);
    // TLV 0x15: CDMA system info (exact 42-byte QMI nas_cdma_sys_info_type_v01).
    let mut cdma = Vec::with_capacity(42);
    cdma.extend([1, 3]); // srv_domain_valid=1, srv_domain=3 (CS+PS)
    cdma.extend([1, 3]); // srv_capability_valid=1, srv_capability=3 (CS+PS)
    cdma.extend([1, HOME_ERI]); // roam_status_valid=1, roam_status=64 (Verizon HomeERI)
    cdma.extend([1, 0]); // is_sys_forbidden_valid=1, forbidden=0
    cdma.extend([1, 1]); // is_sys_prl_match_valid=1, prl_match=1
    cdma.extend([1, 6]); // p_rev_in_use_valid=1, p_rev=6
    cdma.extend([1, 6]); // bs_p_rev_valid=1, bs_p_rev=6
    cdma.extend([1, 0]); // ccs_supported_valid=1, ccs=0
    cdma.push(1); // cdma_sys_id_valid=1
    cdma.extend(HOME_SID.to_le_bytes());
    cdma.extend(HOME_NID.to_le_bytes());
    cdma.push(1); // bs_info_valid=1
    cdma.extend(1u16.to_le_bytes());
    cdma.extend(0i32.to_le_bytes());
    cdma.extend(0i32.to_le_bytes());
    cdma.push(1); // packet_zone_valid=1
    cdma.extend(0u16.to_le_bytes());
    cdma.push(1); // network_id_valid=1
    cdma.extend(b"310");
    cdma.extend(b"004");
    debug_assert_eq!(cdma.len(), 42);
    tlv(&mut out, 0x15, &cdma);
    out
}

fn cdma_signal_strength() -> Vec<u8> {
    let mut out = Vec::new();
    // TLV 0x01: signal strength {rssi: i8, radio_if: u8}
    tlv(&mut out, 0x01, &[SIGNAL_RSSI as u8, RADIO_CDMA_1X]);
    // TLV 0x10: strength list {count: u16, [rssi: i8, radio_if: u8]}
    tlv(&mut out, 0x10, &[1, 0, SIGNAL_RSSI as u8, RADIO_CDMA_1X]);
    // TLV 0x11: Apple RssiList {count: u16, [|rssi|: u8, radio_if: u8]}
    tlv(
        &mut out,
        0x11,
        &[1, 0, SIGNAL_RSSI.unsigned_abs(), RADIO_CDMA_1X],
    );
    // TLV 0x12: EcioList {count: u16, [ecio: u8, radio_if: u8]}
    tlv(&mut out, 0x12, &[1, 0, SIGNAL_ECIO as u8, RADIO_CDMA_1X]);
    // TLV 0x13: IO (i32)
    tlv(&mut out, 0x13, &SIGNAL_IO.to_le_bytes());
    // TLV 0x14: SINR (u8, 0..8)
    tlv(&mut out, 0x14, &[SIGNAL_SINR]);
    out
}

fn cdma_signal_info() -> Vec<u8> {
    let mut out = Vec::new();
    // TLV 0x10: CDMA signal strength {rssi: i8, ecio: i16}
    let [ecio_lo, ecio_hi] = SIGNAL_ECIO.to_le_bytes();
    tlv(&mut out, 0x10, &[SIGNAL_RSSI as u8, ecio_lo, ecio_hi]);
    // TLV 0x11: HDR signal strength {rssi: i8, ecio: i16, sinr: u8, io: i32}
    let mut hdr = vec![SIGNAL_RSSI as u8, ecio_lo, ecio_hi, SIGNAL_SINR];
    hdr.extend(SIGNAL_IO.to_le_bytes());
    tlv(&mut out, 0x11, &hdr);
    out
}

fn empty_uim_card_status() -> Vec<u8> {
    let mut status = vec![0xff; 8];
    status.extend([1, 0, 0, 0, 0, 0, 0]);
    status
}

/// Per-DLCI QMUX/QMI link state for Phoenix MDM6600.
#[derive(Default)]
pub struct PhoenixQmiState {
    build: &'static str,
    clients: BTreeSet<(u8, u8)>,
    operating_mode: u8,
    card_event_masks: BTreeMap<u8, u32>,
    registrations: BTreeMap<(u8, u8, u16, u8), Vec<u8>>,
    ip_families: BTreeMap<u8, u8>,
    indications: VecDeque<Vec<u8>>,
    delayed_indications: VecDeque<(std::time::Duration, Vec<u8>)>,
}

impl PhoenixQmiState {
    pub fn respond(&mut self, channel: &str, packet: &[u8]) -> Option<Vec<u8>> {
        if packet.len() < 12
            || packet[0] != 1
            || packet[3] != 0
            || packet[6] != 0
            || u16::from_le_bytes([packet[1], packet[2]]) as usize + 1 != packet.len()
        {
            return None;
        }
        let service = packet[4];
        let cid = packet[5];
        let offset = if service == 0 { 8 } else { 9 };
        let header = packet.get(..offset + 4)?;
        let msg = u16::from_le_bytes([header[offset], header[offset + 1]]);
        let body_len = u16::from_le_bytes([header[offset + 2], header[offset + 3]]) as usize;
        let mut body = &packet[header.len()..];
        if body.len() != body_len {
            return None;
        }
        let mut fields = BTreeMap::new();
        while !body.is_empty() {
            let prefix = body.get(..3)?;
            let len = u16::from_le_bytes([prefix[1], prefix[2]]) as usize;
            let value = body.get(3..3 + len)?;
            if fields.insert(prefix[0], value).is_some() {
                return None;
            }
            body = &body[3 + len..];
        }

        let mut extra = Vec::new();
        let mut error: u16 = 0;
        let mut unhandled = false;

        match (service, msg) {
            // --- CTL (0x00) ---
            (0, 0x0020) => {
                if let Some(instance) = fields.get(&1).copied() {
                    tlv(&mut extra, 1, instance);
                }
            }
            (0, 0x0021) => {
                let mut versions = vec![SERVICES.len() as u8];
                for &s in SERVICES {
                    versions.extend([s, 1, 0, 0, 0]);
                }
                tlv(&mut extra, 1, &versions);
            }
            (0, 0x0022) => match fields.get(&1).copied() {
                Some(&[s]) if s != 0 && SERVICES.contains(&s) => {
                    if let Some(new_cid) = (1..=254).find(|&c| self.clients.insert((s, c))) {
                        tlv(&mut extra, 1, &[s, new_cid]);
                    } else {
                        error = 5;
                    }
                }
                _ => error = 31,
            },
            (0, 0x0023) => match fields.get(&1).copied() {
                Some(&[s, c]) if self.clients.remove(&(s, c)) => {
                    self.registrations
                        .retain(|&(svc, cl, _, _), _| (svc, cl) != (s, c));
                    if s == 11 {
                        self.card_event_masks.remove(&c);
                    }
                    if s == 4 {
                        self.ip_families.remove(&c);
                    }
                    tlv(&mut extra, 1, &[s, c]);
                }
                _ => error = 7,
            },
            (0, 0x0026) => match (fields.get(&1).copied(), fields.get(&0x10).copied()) {
                (Some(&[0..=1]), Some(&[protocol @ 1..=2, 0])) => {
                    tlv(&mut extra, 0x10, &[protocol, 0]);
                }
                _ => error = 48,
            },
            (0, 0x0027) => {
                self.clients.clear();
                self.card_event_masks.clear();
                self.registrations.clear();
                self.ip_families.clear();
            }
            (0, 0x0028 | 0x0029 | 0x002a) => {}
            (0, 0x002b) => tlv(&mut extra, 1, &[0]),
            (s, _) if s != 0 && !self.clients.contains(&(s, cid)) => {
                error = 7;
            }

            // --- DMS (0x02) ---
            (2, 0x0021) => tlv(&mut extra, 1, PHOENIX_MFR.as_bytes()),
            (2, 0x0022) => tlv(&mut extra, 1, PHOENIX_MODEL.as_bytes()),
            (2, 0x0023) => tlv(&mut extra, 1, revision(self.build).as_bytes()),
            (2, 0x0024) => {
                tlv(&mut extra, 0x01, PHOENIX_MDN.as_bytes());
                tlv(&mut extra, 0x10, PHOENIX_MIN.as_bytes());
                tlv(&mut extra, 0x11, PHOENIX_IMSI_STR.as_bytes());
            }
            (2, 0x0025) => {
                tlv(&mut extra, 0x10, PHOENIX_ESN.as_bytes());
                tlv(&mut extra, 0x11, PHOENIX_IMEI.as_bytes());
                tlv(&mut extra, 0x12, PHOENIX_MEID.as_bytes());
            }
            (2, 0x002c) => tlv(&mut extra, 1, &[1, 100]), // external power, 100% battery
            (2, 0x002d) => tlv(&mut extra, 1, &[self.operating_mode]),
            (2, 0x002e) => match fields.get(&1).copied() {
                Some(&[m @ (0 | 1 | 3 | 6 | 7)]) => {
                    self.operating_mode = m;
                    error = 0x1a; // NO_EFFECT + current mode advances CommCenter state machine
                    tlv(&mut extra, 0x10, &[m]);
                    let mut ind_body = Vec::new();
                    tlv(&mut ind_body, 0x14, &[m]);
                    self.indications.push_back(indication(2, cid, 0x0010, &ind_body));
                }
                other => {
                    if trace_enabled() {
                        eprintln!("phoenix-qmi dms-set-opmode unexpected tlv1={other:?}");
                    }
                    error = 48;
                }
            },
            (2, 0x002f) => tlv(&mut extra, 1, &[0xdc, 0x07, 1, 1, 0, 0, 0]),
            (2, 0x0030) => tlv(&mut extra, 1, &PHOENIX_PRL_VERSION.to_le_bytes()),
            (2, 0x0031) => tlv(&mut extra, 1, &2u16.to_le_bytes()), // Service Activated
            (2, 0x003c) => tlv(&mut extra, 1, PHOENIX_ICCID.as_bytes()),
            (2, 0x0044) => tlv(&mut extra, 1, &[2]),
            (2, 0x0048) => {
                tlv(&mut extra, 0x10, &PHOENIX_PRL_VERSION.to_le_bytes());
                tlv(&mut extra, 0x11, &[0]);
            }
            (2, 0x004a) => {} // DMS_SET_TIME
            (2, 0x5557) => match fields.get(&1).and_then(|v| <[u8; 4]>::try_from(*v).ok()) {
                Some(_) => {
                    tlv(&mut extra, 1, &[0; 4]);
                    tlv(&mut extra, 0x10, &[0]);
                }
                None => error = 31,
            },

            // --- NAS (0x03) ---
            (3, 0x0020) => {
                let profile = crate::modem_usb::active_profile();
                if matches!(
                    profile.registration,
                    crate::baseband::RegistrationState::NoService
                        | crate::baseband::RegistrationState::Searching
                ) {
                    error = 13;
                } else {
                    extra.extend(cdma_signal_strength());
                }
            }
            (3, 0x0024) => extra.extend(cdma_serving_system_with_profile(&crate::modem_usb::active_profile())),
            (3, 0x0025) => extra.extend(cdma_home_network()),
            (3, 0x002c) => tlv(&mut extra, 1, &[0]), // NAS_GET_ACCOLC
            (3, 0x0031) => tlv(&mut extra, 1, &[0]), // NAS_GET_TECHNOLOGY_PREFERENCE
            (3, 0x0034) => {
                tlv(&mut extra, 0x10, &[0]);
                tlv(&mut extra, 0x11, &3u16.to_le_bytes()); // CDMA 1x + HDR
                tlv(&mut extra, 0x16, &[0]);
            }
            (3, 0x0033) => {} // NAS_SET_SYSTEM_SELECTION_PREFERENCE
            (3, 0x003b) => tlv(&mut extra, 1, &[0]), // NAS_GET_PLMN_MODE_BIT
            (3, 0x004d) => extra.extend(cdma_system_info()),
            (3, 0x004f) => extra.extend(cdma_signal_info()),
            // NAS_GET_PROVISIONING_MODE (CommCenter @ 0x1c31de..0x1c321e):
            // reads u16 from TLV 0x01; 0 = provisioned / normal operating mode.
            (3, 0x5556) => tlv(&mut extra, 0x01, &0u16.to_le_bytes()),

            // --- Event Report / Indication Registration ---
            (2, 0x0001) | (3, 0x0002 | 0x0003) | (5, 0x0001) | (9, 0x0003) => {
                let mut reports = Vec::new();
                let mut changed = false;
                for (&kind, &value) in &fields {
                    let prev = self
                        .registrations
                        .insert((service, cid, msg, kind), value.to_vec());
                    let newly_set = prev.as_ref().is_none_or(|old| old != value);
                    changed |= newly_set;
                    if service == 3 && value.first() == Some(&1) && newly_set {
                        match (msg, kind) {
                            (0x0003, 0x13) => reports.push(0x0024),
                            (0x0003, 0x18) => reports.push(0x004e),
                            (0x0003, 0x19) => reports.push(0x0051),
                            (0x0002, 0x10 | 0x13) => reports.push(0x0002),
                            _ => {}
                        }
                    }
                }
                if service == 3 && msg == 0x0003 && changed {
                    for ind_msg in [0x0024u16, 0x004e, 0x0051] {
                        if !reports.contains(&ind_msg) {
                            reports.push(ind_msg);
                        }
                    }
                }
                if service == 3 && msg == 0x0002 && changed {
                    if !reports.contains(&0x0002) {
                        reports.push(0x0002);
                    }
                    if !reports.contains(&0x0024) {
                        reports.push(0x0024);
                    }
                }
                if service == 2 && msg == 0x0001 && changed {
                    let mut ind_body = Vec::new();
                    tlv(&mut ind_body, 0x14, &[self.operating_mode]);
                    // Standard QMI_DMS_EVENT_REPORT_IND is 0x0001; also emit 0x0010 for parity.
                    self.indications
                        .push_back(indication(2, cid, 0x0001, &ind_body));
                    self.indications
                        .push_back(indication(2, cid, 0x0010, &ind_body));
                }
                for rmsg in reports {
                    let profile = crate::modem_usb::active_profile();
                    let ind_body = match rmsg {
                        0x0024 => cdma_serving_system_with_profile(&profile),
                        0x004e => cdma_system_info(),
                        0x0051 => cdma_signal_info(),
                        0x0002 => {
                            // QMI_NAS_EVENT_REPORT_IND (0x0002): TLV 0x10 is Signal Strength
                            // {i8 rssi, u8 radio_if}. Do NOT put 0x0020 TLVs (0x11/0x12/0x14)
                            // here because 0x11/0x12/0x14 have different schemas in 0x0002 and
                            // trip QMIParser's "QMI parsing error" assertion.
                            let rssi = if profile.signal == crate::baseband::SignalCellConfig::default() {
                                SIGNAL_RSSI
                            } else {
                                profile.signal.rssi_dbm
                            };
                            let mut b = Vec::new();
                            tlv(&mut b, 0x10, &[rssi as u8, RADIO_CDMA_1X]);
                            b
                        }
                        _ => Vec::new(),
                    };
                    self.indications
                        .push_back(indication(3, cid, rmsg, &ind_body));
                }
            }

            // --- PDS (0x06) for locationd CLGpsController92 on loc_c ---
            (
                6,
                0x0000 | 0x0001 | 0x0021 | 0x0027 | 0x002b | 0x002c | 0x002d | 0x0031 | 0x0034
                | 0x0036 | 0x003f | 0x0040 | 0x0057 | 0x005f | 0xaa07,
            ) => {}
            (6, 0x0020 | 0x0049) => tlv(&mut extra, 1, &[0, 0]),
            (6, 0x0028) => tlv(&mut extra, 1, &[1, 0, 0, 0]),

            // --- MAV BSP (0xe2) ---
            (0xe2, 0x7701 | 0x7702) => {
                tlv(&mut extra, 0x11, &[0; 4]);
                tlv(&mut extra, 0x12, &[0; 4]);
                tlv(&mut extra, 0x13, &[0; 4]);
            }
            (0xe2, 0x8802) => {} // Release reset detect
            // QMIFileTransferModel::sendFile (PRL/PRI/DMU/EFS segments from Carrier Bundle):
            // TLV 0x01 = [file_type: u8, flags: u8, seg_idx: u16 LE, total_segs: u16 LE, data...].
            // After ACKing the last segment (seg_idx + 1 == total_segs), emit BSP 0xa001
            // indication with TLV 0x01 = [file_type, status=0 (success)].
            (0xe2, 0xa000) => match fields.get(&1).copied() {
                Some(v) if v.len() >= 6 => {
                    let file_type = v[0];
                    let seg_idx = u16::from_le_bytes([v[2], v[3]]);
                    let total_segs = u16::from_le_bytes([v[4], v[5]]);
                    if total_segs > 0 && seg_idx.saturating_add(1) >= total_segs {
                        let mut ind_body = Vec::new();
                        tlv(&mut ind_body, 0x01, &[file_type, 0]);
                        self.delayed_indications.push_back((
                            EFS_COMMIT_DELAY,
                            indication(0xe2, cid, 0xa001, &ind_body),
                        ));
                    }
                }
                _ => error = 48,
            },
            (0xe2, 0xc001) => {} // restoreCarrierNV
            (0xe2, 0xb001 | 0xb002 | 0xb003) => {
                if msg == 0xb003 {
                    // CommCenter postponement handler (0x2a0430..0x2a0600):
                    // TLV 0x03 (4B): u16 status=0, u8 activation_result=0 (kResultAccepted),
                    //                u8 service_provision_status=0 (true).
                    tlv(&mut extra, 0x03, &[0, 0, 0, 0]);
                    // TLV 0x04 (13B = kActivationInfoLength):
                    //   u8 pri_major=0, u8 pri_minor=1, u16 pri_release_no (build-matched),
                    //   u16 prl_name=53118 (aligned with PHOENIX_PRL_VERSION),
                    //   [u8; 7] carrier_id="310VZW\0" (6 isalnum + NUL).
                    // Matches /System/Library/Carrier Bundles/iPhone/310VZW -> Zeppelin_US.bundle
                    // (CarrierID-based CDMA bundle, CarrierName="Verizon", ShowCallForwarding=False).
                    let mut act_info = Vec::with_capacity(13);
                    act_info.push(PHOENIX_PRI_MAJOR); // priVersion.fMajor
                    act_info.push(PHOENIX_PRI_MINOR); // priVersion.fMinor
                    act_info.extend(pri_release(self.build).to_le_bytes()); // priVersion.fReleaseNo
                    act_info.extend(PHOENIX_PRL_VERSION.to_le_bytes()); // fPrlName
                    act_info.extend(b"310VZW\0"); // fCarrierID (7 bytes)
                    tlv(&mut extra, 0x04, &act_info);
                    tlv(&mut extra, 0x11, &PHOENIX_IMSI_BCD);
                } else {
                    tlv(&mut extra, 0x03, &[0, 0, 2, 0]);
                    if msg == 0xb001 {
                        tlv(&mut extra, 0x01, b"SN01ALUM");
                    }
                }
            }

            // --- WDS (0x01) / WMS (0x05) / VOICE (0x09) / QOS/WDS-4 ---
            (1, 0x0001 | 0x004d) | (5, 0x0032 | 0x0038 | 0x0039 | 0x003a) => {}
            (1, 0x0025) => {
                tlv(&mut extra, 0x01, &[1, 0, 1, 7, b'A', b'l', b'u', b'm', b'i', b'n', b'a']);
            }
            (1, 0x0027 | 0x0028) => {
                let profile = crate::modem_usb::active_profile();
                tlv(&mut extra, 0x10, b"Alumina");
                tlv(&mut extra, 0x11, &[0]);
                tlv(&mut extra, 0x14, profile.effective_apn().as_bytes());
            }
            (1, 0x002d) => {
                let profile = crate::modem_usb::active_profile();
                if profile.ps_attached(true) {
                    tlv(&mut extra, 0x11, &[0]);
                    tlv(&mut extra, 0x14, profile.effective_apn().as_bytes());
                } else {
                    error = 15; // QMI_ERR_OUT_OF_CALL
                }
            }
            (4, 0x002a) => match fields.get(&1).copied() {
                Some(&[family @ (4 | 6)]) => {
                    self.ip_families.insert(cid, family);
                }
                _ => error = 48,
            },

            // --- UIM (0x0b) ---
            (11, 0x002e) => match fields.get(&1).and_then(|v| <[u8; 4]>::try_from(*v).ok()) {
                Some(mask) => {
                    let supported = u32::from_le_bytes(mask) & 1;
                    self.card_event_masks.insert(cid, supported);
                    tlv(&mut extra, 0x10, &supported.to_le_bytes());
                }
                None => error = 48,
            },
            (11, 0x002f) => tlv(&mut extra, 0x10, &empty_uim_card_status()),

            // --- Unhandled requests: return QMI_ERR_NOT_SUPPORTED (0x005e) so CommCenter
            // takes its error branch instead of dereferencing missing mandatory TLVs. ---
            _ => {
                unhandled = true;
                error = 0x5e;
            }
        }

        if trace_enabled() {
            if unhandled {
                eprintln!(
                    "phoenix-qmi UNHANDLED ch={channel} svc={service:#04x} cid={cid} msg={msg:#06x} body_len={body_len} -> err=0x5e"
                );
            } else {
                eprintln!(
                    "phoenix-qmi ch={channel} svc={service:#04x} cid={cid} msg={msg:#06x} body_len={body_len} -> err={error:#x} extra={}B",
                    extra.len()
                );
            }
        }

        let mut response = header.to_vec();
        response[3] = 0x80;
        response[6] = if service == 0 { 1 } else { 2 };
        let [lo, hi] = error.to_le_bytes();
        tlv(&mut response, 2, &[u8::from(error != 0), 0, lo, hi]);
        response.extend(extra);
        let body_length = (response.len() - header.len()) as u16;
        response[offset + 2..offset + 4].copy_from_slice(&body_length.to_le_bytes());
        let total = (response.len() - 1) as u16;
        response[1..3].copy_from_slice(&total.to_le_bytes());
        Some(response)
    }

    pub fn take_indications(&mut self) -> Vec<Vec<u8>> {
        self.indications.drain(..).collect()
    }

    pub fn take_delayed_indications(&mut self) -> Vec<(std::time::Duration, Vec<u8>)> {
        self.delayed_indications.drain(..).collect()
    }
}

/// Per-open-channel QMUX stream responder for `/dev/dlci.spi-baseband.*` on `iPhone3,3`.
pub struct PhoenixChannel {
    pub name: String,
    pub peer: Rc<crate::files::Endpoint>,
    rx_buf: RefCell<Vec<u8>>,
    qmi: RefCell<PhoenixQmiState>,
}

impl PhoenixChannel {
    pub fn new(path: &str, peer: crate::files::Endpoint, build: &'static str) -> Self {
        let short = path.strip_prefix(DLCI_PREFIX).unwrap_or(path).to_string();
        if trace_enabled() {
            eprintln!("phoenix-ch open path={path} short={short}");
        }
        Self {
            name: short,
            peer: Rc::new(peer),
            rx_buf: RefCell::new(Vec::new()),
            qmi: RefCell::new(PhoenixQmiState { build, ..Default::default() }),
        }
    }

    /// Feed guest `write()` bytes into the QMUX stream framer, supporting coalesced frames
    /// and partial/split writes, writing immediate responses + indications back to the guest
    /// endpoint and returning any delayed asynchronous indications `(delay, frame)`.
    pub fn feed_tx(&self, bytes: &[u8]) -> Vec<(std::time::Duration, Vec<u8>)> {
        let mut all_delayed = Vec::new();
        if bytes.is_empty() {
            return all_delayed;
        }
        let mut buf = self.rx_buf.borrow_mut();
        buf.extend_from_slice(bytes);

        loop {
            // Resync to QMUX IFType marker 0x01.
            if let Some(pos) = buf.iter().position(|&b| b == 0x01) {
                if pos > 0 {
                    if trace_enabled() {
                        eprintln!(
                            "phoenix-rx ch={} skipped {} non-QMUX bytes: {:02x?}",
                            self.name,
                            pos,
                            &buf[..pos.min(16)]
                        );
                    }
                    buf.drain(..pos);
                }
            } else {
                if trace_enabled() {
                    eprintln!(
                        "phoenix-rx ch={} dropped {} non-QMUX bytes: {:02x?}",
                        self.name,
                        buf.len(),
                        &buf[..buf.len().min(16)]
                    );
                }
                buf.clear();
                break;
            }

            if buf.len() < 3 {
                break;
            }
            let total_len = u16::from_le_bytes([buf[1], buf[2]]) as usize + 1;
            if !(12..=8192).contains(&total_len) {
                buf.remove(0);
                continue;
            }
            if buf.len() < total_len {
                break;
            }
            let packet: Vec<u8> = buf.drain(..total_len).collect();
            let (resp, inds, delayed) = {
                let mut qmi = self.qmi.borrow_mut();
                let resp = qmi.respond(&self.name, &packet);
                let inds = qmi.take_indications();
                let delayed = qmi.take_delayed_indications();
                (resp, inds, delayed)
            };
            if let Some(resp) = resp {
                let _ = self.peer.write(&resp);
            }
            for ind in inds {
                let _ = self.peer.write(&ind);
            }
            all_delayed.extend(delayed);
        }
        all_delayed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::Device;

    fn make_ctl_req(txid: u8, msg: u16, tlvs: &[u8]) -> Vec<u8> {
        let mut pkt = vec![1, 0, 0, 0, 0, 0, 0, txid];
        pkt.extend(msg.to_le_bytes());
        pkt.extend((tlvs.len() as u16).to_le_bytes());
        pkt.extend(tlvs);
        let total = (pkt.len() - 1) as u16;
        pkt[1..3].copy_from_slice(&total.to_le_bytes());
        pkt
    }

    fn make_svc_req(svc: u8, cid: u8, txid: u16, msg: u16, tlvs: &[u8]) -> Vec<u8> {
        let mut pkt = vec![1, 0, 0, 0, svc, cid, 0];
        pkt.extend(txid.to_le_bytes());
        pkt.extend(msg.to_le_bytes());
        pkt.extend((tlvs.len() as u16).to_le_bytes());
        pkt.extend(tlvs);
        let total = (pkt.len() - 1) as u16;
        pkt[1..3].copy_from_slice(&total.to_le_bytes());
        pkt
    }

    #[test]
    fn phoenix_device_predicate_is_strictly_isolated_across_all_10b329_devices() {
        assert!(Device::IPhone3_3.is_phoenix_baseband());
        assert!(!Device::IPhone3_3.is_ice3_baseband());
        assert!(!Device::IPhone3_1.is_phoenix_baseband());
        assert!(!Device::IPhone3_2.is_phoenix_baseband());
        assert!(!Device::IPhone4_1.is_phoenix_baseband());
        assert!(!Device::IPod4_1.is_phoenix_baseband());
    }

    #[test]
    fn phoenix_mux_ioctl_creates_expected_dlci_path() {
        let mut buf = vec![0u8; 112];
        buf[4..8].copy_from_slice(&1u32.to_le_bytes());
        buf[8..20].copy_from_slice(b"qmux_control");
        let wb = handle_ioctl(MUX_PATH, ASMIOCCREATEDLCI, &mut buf)
            .expect("handled")
            .expect("ok");
        assert_eq!(wb, 112);
        let out = &buf[0x30..0x70];
        let end = out.iter().position(|&b| b == 0).unwrap();
        assert_eq!(&out[..end], b"/dev/dlci.spi-baseband.qmux_control");
    }

    #[test]
    fn qmux_stream_handles_split_and_coalesced_frames_with_ctl_dms_nas_pds() {
        let (user, peer) = crate::files::Endpoint::pair(true);
        let ch = PhoenixChannel::new("/dev/dlci.spi-baseband.qmux1", peer, "10B329");

        // Allocate DMS (2), NAS (3), PDS (6) client IDs in one coalesced + split write.
        let mut ctl_dms_tlv = Vec::new();
        tlv(&mut ctl_dms_tlv, 1, &[2]);
        let req1 = make_ctl_req(1, 0x0022, &ctl_dms_tlv);

        let mut ctl_nas_tlv = Vec::new();
        tlv(&mut ctl_nas_tlv, 1, &[3]);
        let req2 = make_ctl_req(2, 0x0022, &ctl_nas_tlv);

        let mut ctl_pds_tlv = Vec::new();
        tlv(&mut ctl_pds_tlv, 1, &[6]);
        let req3 = make_ctl_req(3, 0x0022, &ctl_pds_tlv);

        let mut combined = Vec::new();
        combined.extend(&req1);
        combined.extend(&req2);
        combined.extend(&req3);

        // Feed in two halves across a frame boundary.
        let split = req1.len() + 5;
        ch.feed_tx(&combined[..split]);
        ch.feed_tx(&combined[split..]);

        let resp_bytes = user.peek(user.available());
        user.consume(resp_bytes.len());
        assert!(resp_bytes.len() >= 3 * 12);

        // Query DMS GetDeviceRevId (0x0023) -> must contain "3.0.04".
        let dms_rev = make_svc_req(2, 1, 10, 0x0023, &[]);
        ch.feed_tx(&dms_rev);
        let dms_resp = user.peek(user.available());
        user.consume(dms_resp.len());
        assert!(dms_resp.windows(6).any(|w| w == b"3.0.04"));

        // Query NAS GetServingSystem (0x0024) -> must contain "Verizon".
        let nas_ss = make_svc_req(3, 1, 11, 0x0024, &[]);
        ch.feed_tx(&nas_ss);
        let nas_resp = user.peek(user.available());
        user.consume(nas_resp.len());
        assert!(nas_resp.windows(7).any(|w| w == b"Verizon"));

        // Query PDS GetGpsServiceState (0x0049) -> Result=0 + TLV 0x01 [0, 0].
        let pds_st = make_svc_req(6, 1, 12, 0x0049, &[]);
        ch.feed_tx(&pds_st);
        let pds_resp = user.peek(user.available());
        user.consume(pds_resp.len());
        assert_eq!(pds_resp[4], 6);
        assert_eq!(pds_resp[6], 2);
        assert!(pds_resp.ends_with(&[1, 2, 0, 0, 0]));
    }

    #[test]
    fn unhandled_qmi_returns_not_supported_0x5e_and_bsp_8802_succeeds() {
        let (user, peer) = crate::files::Endpoint::pair(true);
        let ch = PhoenixChannel::new("/dev/dlci.spi-baseband.qmux2_c", peer, "10B329");

        // Allocate BSP (0xe2) client id 1.
        let mut ctl_bsp = Vec::new();
        tlv(&mut ctl_bsp, 1, &[0xe2]);
        ch.feed_tx(&make_ctl_req(1, 0x0022, &ctl_bsp));
        let _ = user.consume(user.available());

        // BSP 0x8802 (release reset detect) -> Result=0.
        ch.feed_tx(&make_svc_req(0xe2, 1, 2, 0x8802, &[]));
        let resp_ok = user.peek(user.available());
        user.consume(resp_ok.len());
        assert_eq!(&resp_ok[resp_ok.len() - 7..], &[2, 4, 0, 0, 0, 0, 0]);

        // Unhandled BSP 0xb004 -> Result=1, Error=0x005e (QMI_ERR_NOT_SUPPORTED).
        ch.feed_tx(&make_svc_req(0xe2, 1, 3, 0xb004, &[]));
        let resp_err = user.peek(user.available());
        user.consume(resp_err.len());
        assert_eq!(&resp_err[resp_err.len() - 7..], &[2, 4, 0, 1, 0, 0x5e, 0]);
    }

    #[test]
    fn phoenix_rev_id_and_cdma_sys_info_match_expected_layouts() {
        for build in ["9B206", "10A403", "10B329"] { assert_eq!(revision(build), "3.0.04 12/05/2011 20:01:49"); }
        assert_eq!(revision("9A334"), "3.0.03 08/31/2011 16:30:57");
        let sys_info = cdma_system_info();
        // TLV 0x10 (5B) + TLV 0x11 (5B) + TLV 0x15 (3B hdr + 42B body) = 55B.
        assert_eq!(sys_info.len(), 55);
        assert_eq!(&sys_info[10..13], &[0x15, 42, 0]);
        assert_eq!(&sys_info[49..55], b"310004");
    }

    #[test]
    fn nas_event_report_ind_uses_compliant_tlv_0x10_only_and_pds_0x34_succeeds() {
        let mut qmi = PhoenixQmiState::default();
        let mut ctl_nas = Vec::new();
        tlv(&mut ctl_nas, 1, &[3]);
        assert!(qmi.respond("qmux1_c", &make_ctl_req(1, 0x0022, &ctl_nas)).is_some());
        let mut ctl_pds = Vec::new();
        tlv(&mut ctl_pds, 1, &[6]);
        assert!(qmi.respond("loc_c", &make_ctl_req(2, 0x0022, &ctl_pds)).is_some());

        // Trigger NAS_SET_EVENT_REPORT (0x0002) with TLV 0x10 = [1].
        let mut req_tlv = Vec::new();
        tlv(&mut req_tlv, 0x10, &[1]);
        let resp = qmi.respond("qmux1_c", &make_svc_req(3, 1, 3, 0x0002, &req_tlv)).unwrap();
        assert_eq!(&resp[resp.len() - 7..], &[2, 4, 0, 0, 0, 0, 0]);
        let inds = qmi.take_indications();
        let ev = inds.iter().find(|f| f[4] == 3 && u16::from_le_bytes([f[9], f[10]]) == 0x0002)
            .expect("NAS_EVENT_REPORT_IND emitted");
        // Body must be exactly TLV 0x10 (len=2): [0x10, 0x02, 0x00, SIGNAL_RSSI, RADIO_CDMA_1X].
        assert_eq!(&ev[13..], &[0x10, 2, 0, SIGNAL_RSSI as u8, RADIO_CDMA_1X]);

        // PDS 0x0034 -> Result=0.
        let pds34 = qmi.respond("loc_c", &make_svc_req(6, 1, 4, 0x0034, &[])).unwrap();
        assert_eq!(&pds34[pds34.len() - 7..], &[2, 4, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn cdma_provisioning_mode_msisdn_and_bsp_b003_include_required_tlvs() {
        let mut qmi = PhoenixQmiState::default();
        for (txid, svc) in [(1u8, 2u8), (2, 3), (3, 0xe2)] {
            let mut ctl = Vec::new();
            tlv(&mut ctl, 1, &[svc]);
            assert!(qmi.respond("qmux1_c", &make_ctl_req(txid, 0x0022, &ctl)).is_some());
        }
        // NAS 0x5556 -> TLV 0x01 u16(0) (provisioned)
        let prov = qmi.respond("qmux1_c", &make_svc_req(3, 1, 10, 0x5556, &[])).unwrap();
        assert!(prov.ends_with(&[1, 2, 0, 0, 0]));
        // DMS 0x0024 -> includes MDN, MIN, IMSI
        let msisdn = qmi.respond("qmux2_c", &make_svc_req(2, 1, 11, 0x0024, &[])).unwrap();
        assert!(msisdn.windows(PHOENIX_MIN.len()).any(|w| w == PHOENIX_MIN.as_bytes()));
        assert!(msisdn.windows(PHOENIX_IMSI_STR.len()).any(|w| w == PHOENIX_IMSI_STR.as_bytes()));
        // BSP 0xb003 -> includes TLV 0x11 8-byte BCD IMSI
        let b003 = qmi.respond("qmux2_c", &make_svc_req(0xe2, 1, 12, 0xb003, &[])).unwrap();
        assert!(b003.windows(8).any(|w| w == PHOENIX_IMSI_BCD));
        // BSP 0xb003 -> includes TLV 0x03 (4B accepted/provisioned) and TLV 0x04 (13B with 310VZW)
        let mut parsed = std::collections::HashMap::new();
        let mut pos = 13;
        while pos + 3 <= b003.len() {
            let tag = b003[pos];
            let len = u16::from_le_bytes([b003[pos + 1], b003[pos + 2]]) as usize;
            parsed.insert(tag, &b003[pos + 3..pos + 3 + len]);
            pos += 3 + len;
        }
        assert_eq!(parsed.get(&0x03).copied(), Some(&[0u8, 0, 0, 0][..]));
        let act_info = parsed.get(&0x04).copied().expect("TLV 0x04 present");
        assert_eq!(act_info.len(), 13);
        assert_eq!(act_info[0], PHOENIX_PRI_MAJOR);
        assert_eq!(act_info[1], PHOENIX_PRI_MINOR);
        let release_no = u16::from_le_bytes([act_info[2], act_info[3]]);
        assert_eq!(release_no, pri_release(""));
        assert_eq!(pri_release("9A334"), 35);
        assert_eq!(pri_release("9B206"), 37);
        assert_eq!(pri_release("10A403"), 38);
        assert_eq!(pri_release("10B329"), 38);
        let prl_name = u16::from_le_bytes([act_info[4], act_info[5]]);
        assert_eq!(prl_name, PHOENIX_PRL_VERSION);
        assert_eq!(&act_info[6..13], b"310VZW\0");
        assert!(act_info[6..12].iter().all(|b| b.is_ascii_alphanumeric()));

        // NAS 0x0024 & 0x004d must carry Verizon HomeERI (64) so ERI.plist maps to "Verizon".
        let ss = cdma_serving_system();
        assert!(ss.windows(4).any(|w| w == [0x10, 1, 0, HOME_ERI]));
        assert!(ss.windows(6).any(|w| w == [0x15, 3, 0, 1, RADIO_CDMA_1X, HOME_ERI]));
        assert!(ss.windows(4).any(|w| w == [0x16, 1, 0, HOME_ERI]));
        let si = cdma_system_info();
        assert_eq!(si[17..19], [1, HOME_ERI]);
    }

    #[test]
    fn bsp_file_transfer_acks_segments_emits_a001_on_last_and_restore_nv_succeeds() {
        let mut qmi = PhoenixQmiState {
            build: "9A334",
            ..Default::default()
        };
        let mut ctl = Vec::new();
        tlv(&mut ctl, 1, &[0xe2]);
        assert!(qmi.respond("qmux2_c", &make_ctl_req(1, 0x0022, &ctl)).is_some());

        // Segment 0 of 2 for PRL (file_type=1): ACK with Result=0, no indication yet.
        let mut seg0 = Vec::new();
        tlv(&mut seg0, 1, &[1, 0, 0, 0, 2, 0, 0xaa, 0xbb]);
        let r0 = qmi.respond("qmux2_c", &make_svc_req(0xe2, 1, 2, 0xa000, &seg0)).unwrap();
        assert_eq!(&r0[r0.len() - 7..], &[2, 4, 0, 0, 0, 0, 0]);
        assert!(qmi.take_indications().is_empty());
        assert!(qmi.take_delayed_indications().is_empty());

        // Segment 1 of 2 (last segment) for PRL (file_type=1): immediate ACK + delayed 0xa001 indication [1, 0].
        let mut seg1 = Vec::new();
        tlv(&mut seg1, 1, &[1, 0, 1, 0, 2, 0, 0xcc]);
        let r1 = qmi.respond("qmux2_c", &make_svc_req(0xe2, 1, 3, 0xa000, &seg1)).unwrap();
        assert_eq!(&r1[r1.len() - 7..], &[2, 4, 0, 0, 0, 0, 0]);
        assert!(qmi.take_indications().is_empty());
        let delayed = qmi.take_delayed_indications();
        assert_eq!(delayed.len(), 1);
        assert_eq!(delayed[0].0, EFS_COMMIT_DELAY);
        let ind = &delayed[0].1;
        assert_eq!(ind[4], 0xe2);
        assert_eq!(u16::from_le_bytes([ind[9], ind[10]]), 0xa001);
        assert_eq!(&ind[13..], &[0x01, 2, 0, 1, 0]);

        // restoreCarrierNV (0xc001) -> Result=0.
        let rnv = qmi.respond("qmux2_c", &make_svc_req(0xe2, 1, 4, 0xc001, &[])).unwrap();
        assert_eq!(&rnv[rnv.len() - 7..], &[2, 4, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn phoenix_wds_reports_configured_apn_and_ps_attach() {
        let prev_prof = crate::modem_usb::active_profile();
        let mut qmi = PhoenixQmiState {
            build: "10B329",
            ..Default::default()
        };
        let mut ctl = Vec::new();
        tlv(&mut ctl, 1, &[1]); // WDS
        assert!(qmi.respond("qmux1_c", &make_ctl_req(1, 0x0022, &ctl)).is_some());

        let mut p1 = crate::baseband::BasebandRuntime::default();
        p1.data.apn = "vzwinternet".into();
        crate::modem_usb::set_profile(p1.clone());
        let r1 = qmi.respond("qmux1_c", &make_svc_req(1, 1, 2, 0x0027, &[])).unwrap();
        assert!(r1.windows(14).any(|w| w == b"\x14\x0b\x00vzwinternet"));

        let mut p2 = p1;
        p2.data.apn = "vzw.custom".into();
        crate::modem_usb::set_profile(p2);
        let r2 = qmi.respond("qmux1_c", &make_svc_req(1, 1, 3, 0x002d, &[])).unwrap();
        assert!(r2.windows(13).any(|w| w == b"\x14\x0a\x00vzw.custom"));

        crate::modem_usb::set_profile(prev_prof);
    }
}
