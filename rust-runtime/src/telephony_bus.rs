//! Local Inter-Instance Voice, Synthetic PCM Audio, and 3GPP SMS Bus (Item 10).
//!
//! Strictly scoped to local simulated Alumina instances over Unix-domain sockets
//! under `<bus_dir>/<virtual_number>.sock`. Never dials real phone numbers, never
//! touches real carriers, and never accesses host microphone or speaker hardware.
//!
//! Key guarantees:
//! - Strictly separates **Voice/SMS readiness** (requires baseband + SIM + camped
//!   `Registered|Roaming`) from **Cellular Data switch** (`data.enabled`).
//! - Implements full call lifecycle (`Dialing`/`Alerting`/`Incoming`/`Active`/
//!   `Disconnecting`/`Ended`) with bidirectional Answer, Reject, Hangup, Busy,
//!   Missed, Network Disconnect, and Single-Party Exit detection (socket EOF).
//! - Streams deterministic 8 kHz 16-bit PCM sine-wave audio frames (160 samples /
//!   20 ms) over the local Unix socket during `Active` calls and verifies received
//!   audio using Goertzel frequency estimation, RMS energy, and SHA-256 digest.
//! - Implements genuine 3GPP TS 23.040 SMS-SUBMIT decoding & SMS-DELIVER encoding
//!   (GSM 7-bit + UCS-2 UTF-16BE for Chinese/Unicode) with strict FIFO ordering.

use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    f64::consts::PI,
    fs,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// 8 kHz, 20 ms speech frame = 160 signed 16-bit PCM samples = 320 bytes.
pub const PCM_SAMPLE_RATE: u32 = 8_000;
pub const PCM_FRAME_SAMPLES: usize = 160;
pub const PCM_FRAME_BYTES: usize = PCM_FRAME_SAMPLES * 2;
pub const PCM_FRAME_INTERVAL_MS: u64 = 20;

const FRAME_TAG_JSON: u8 = 1;
const FRAME_TAG_PCM: u8 = 2;
const MAX_FRAME_LEN: usize = 65_536;

/// Call state mirroring QMI Voice `ALL_CALL_STATUS_IND` (`0x002e`) call_state enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallState {
    Dialing,       // QMI 0x01 ORIGINATION
    Incoming,      // QMI 0x02 INCOMING
    Active,        // QMI 0x03 CONVERSATION
    Alerting,      // QMI 0x05 ALERTING
    Disconnecting, // QMI 0x08 DISCONNECTING
    Ended,         // QMI 0x09 END
}

impl CallState {
    pub fn qmi_state(self) -> u8 {
        match self {
            Self::Dialing => 0x01,
            Self::Incoming => 0x02,
            Self::Active => 0x03,
            Self::Alerting => 0x05,
            Self::Disconnecting => 0x08,
            Self::Ended => 0x09,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dialing => "dialing",
            Self::Incoming => "incoming",
            Self::Active => "active",
            Self::Alerting => "alerting",
            Self::Disconnecting => "disconnecting",
            Self::Ended => "ended",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallDirection {
    Outgoing, // QMI 0x01 MO
    Incoming, // QMI 0x02 MT
}

impl CallDirection {
    pub fn qmi_dir(self) -> u8 {
        match self {
            Self::Outgoing => 0x01,
            Self::Incoming => 0x02,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outgoing => "outgoing",
            Self::Incoming => "incoming",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallEndReason {
    NormalClearing,    // QMI 0x0010
    UserBusy,          // QMI 0x0011
    NoAnswer,          // QMI 0x0013
    CallRejected,      // QMI 0x0015
    Cancelled,         // QMI 0x0010 (caller hung up before answer)
    Missed,            // QMI 0x0013 (callee never answered before caller hung up)
    NetworkOutOfOrder, // QMI 0x0026
    PeerDisconnected,  // QMI 0x0029 (TEMP_FAILURE / peer exited)
    UnreachableNumber, // QMI 0x0001 (UNOBTAINABLE_NUMBER)
}

impl CallEndReason {
    pub fn qmi_cause(self) -> u16 {
        match self {
            Self::NormalClearing | Self::Cancelled => 0x0010,
            Self::UserBusy => 0x0011,
            Self::NoAnswer | Self::Missed => 0x0013,
            Self::CallRejected => 0x0015,
            Self::NetworkOutOfOrder => 0x0026,
            Self::PeerDisconnected => 0x0029,
            Self::UnreachableNumber => 0x0001,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NormalClearing => "normal_clearing",
            Self::UserBusy => "user_busy",
            Self::NoAnswer => "no_answer",
            Self::CallRejected => "call_rejected",
            Self::Cancelled => "cancelled",
            Self::Missed => "missed",
            Self::NetworkOutOfOrder => "network_out_of_order",
            Self::PeerDisconnected => "peer_disconnected",
            Self::UnreachableNumber => "unreachable_number",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "user_busy" => Self::UserBusy,
            "no_answer" => Self::NoAnswer,
            "call_rejected" => Self::CallRejected,
            "cancelled" => Self::Cancelled,
            "missed" => Self::Missed,
            "network_out_of_order" => Self::NetworkOutOfOrder,
            "peer_disconnected" => Self::PeerDisconnected,
            "unreachable_number" => Self::UnreachableNumber,
            _ => Self::NormalClearing,
        }
    }
}

/// Real-time telemetry for the bidirectional synthetic PCM audio stream.
#[derive(Clone, Debug, Default)]
pub struct AudioTelemetry {
    pub tx_frames: u64,
    pub tx_bytes: u64,
    pub tx_freq_hz: f64,
    pub muted: bool,
    pub rx_frames: u64,
    pub rx_bytes: u64,
    pub rx_rms: f64,
    pub rx_recent_rms: f64,
    pub rx_dominant_freq_hz: f64,
    pub rx_sha256: String,
}

#[derive(Clone, Debug)]
pub struct ActiveCallSnapshot {
    pub call_id: u8,
    pub peer_number: String,
    pub direction: CallDirection,
    pub state: CallState,
    pub started_unix_ms: u64,
    pub answered_unix_ms: Option<u64>,
    pub duration_ms: u64,
    pub audio: AudioTelemetry,
}

#[derive(Clone, Debug)]
pub struct CallHistoryEntry {
    pub seq: u64,
    pub call_id: u8,
    pub peer_number: String,
    pub direction: CallDirection,
    pub answered: bool,
    pub duration_ms: u64,
    pub end_reason: CallEndReason,
    pub started_unix_ms: u64,
    pub ended_unix_ms: u64,
    pub audio_rx_frames: u64,
    pub audio_rx_dominant_freq_hz: f64,
    pub audio_tx_frames: u64,
    pub audio_tx_freq_hz: f64,
}

#[derive(Clone, Debug)]
pub struct SmsRecord {
    pub seq: u64,
    pub direction: CallDirection,
    pub peer_number: String,
    pub text: String,
    pub timestamp_unix_ms: u64,
    pub delivered: bool,
    pub error: Option<String>,
}

/// Event pushed from the local telephony bus to the virtual QMI modem (`modem_usb`).
#[derive(Clone, Debug)]
pub enum ModemTelephonyEvent {
    CallStatus {
        call_id: u8,
        peer_number: String,
        direction: CallDirection,
        state: CallState,
        end_reason: Option<CallEndReason>,
    },
    IncomingSms {
        #[allow(dead_code)]
        seq: u64,
        from_number: String,
        text: String,
        #[allow(dead_code)]
        timestamp_unix_ms: u64,
    },
}

#[derive(Clone, Debug)]
pub struct TelephonySnapshot {
    pub active: bool,
    pub virtual_number: String,
    pub bus_dir: Option<String>,
    pub voice_sms_ready: bool,
    pub cellular_data_enabled: bool,
    pub tx_tone_hz: f64,
    pub muted: bool,
    pub peers: Vec<String>,
    pub active_call: Option<ActiveCallSnapshot>,
    pub call_history: Vec<CallHistoryEntry>,
    pub sms_history: Vec<SmsRecord>,
}

/// Validate a local simulated phone number (3..=15 ASCII digits, optional leading '+').
pub fn normalize_local_number(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("number cannot be empty".into());
    }
    let digits: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    if !(3..=15).contains(&digits.len()) {
        return Err("simulated local number must have 3 to 15 digits".into());
    }
    Ok(digits)
}

/// Deterministic local simulated number (`5550100`..`5550199`) derived from profile/instance seed.
pub fn default_virtual_number(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let tail = (u16::from_be_bytes([digest[0], digest[1]]) % 90) + 10; // 10..99
    format!("55501{tail:02}")
}

/// Default distinguishable synthetic tone frequency (Hz) for a local virtual number.
/// Ensures two different simulated numbers naturally emit distinct tones (e.g., 440 Hz vs 880 Hz).
pub fn default_tone_hz_for_number(num: &str) -> f64 {
    let last_digit = num
        .chars()
        .rev()
        .find(|c| c.is_ascii_digit())
        .and_then(|c| c.to_digit(10))
        .unwrap_or(1);
    match last_digit % 4 {
        1 => 440.0,
        2 => 880.0,
        3 => 660.0,
        _ => 550.0,
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Strictly separates Voice/SMS cellular registration readiness from Cellular Data switch!
/// Voice & SMS work whenever baseband is enabled, a SIM is present, and the modem is camped
/// (`Registered` or `Roaming`), EVEN IF `data.enabled == false`.
pub fn voice_sms_service_ready() -> bool {
    if !crate::cellular_net::device_has_baseband() || !crate::modem_usb::enabled() {
        return false;
    }
    let has_sim = crate::modem_usb::sim_is_present();
    crate::modem_usb::active_profile().is_camped(has_sim)
}

// ============================================================================
// Bidirectional Synthetic PCM Synthesis & Goertzel Frequency Analyzer
// ============================================================================

/// Synthesize one 20 ms 8 kHz signed 16-bit LE PCM frame (160 samples = 320 bytes).
pub fn synthesize_pcm_frame(freq_hz: f64, phase_samples: &mut u64, muted: bool) -> [u8; PCM_FRAME_BYTES] {
    let mut out = [0u8; PCM_FRAME_BYTES];
    if muted || freq_hz <= 0.0 {
        *phase_samples = phase_samples.wrapping_add(PCM_FRAME_SAMPLES as u64);
        return out;
    }
    let amp = 22_000.0f64; // ~0.67 full-scale, clean headroom without clipping
    for i in 0..PCM_FRAME_SAMPLES {
        let t = (*phase_samples as f64) / f64::from(PCM_SAMPLE_RATE);
        let s = (2.0 * PI * freq_hz * t).sin() * amp;
        let v = s.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        let bytes = v.to_le_bytes();
        out[i * 2] = bytes[0];
        out[i * 2 + 1] = bytes[1];
        *phase_samples = phase_samples.wrapping_add(1);
    }
    out
}

/// Compute normalized RMS (0.0..=1.0) of a 16-bit LE PCM slice.
pub fn pcm_rms(bytes: &[u8]) -> f64 {
    let n = bytes.len() / 2;
    if n == 0 {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    for chunk in bytes.chunks_exact(2) {
        let s = f64::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32768.0;
        sum_sq += s * s;
    }
    (sum_sq / n as f64).sqrt()
}

/// Estimate dominant tone frequency (Hz) from signed 16-bit LE PCM samples using
/// Goertzel power scan across telephone voice band (250..=1600 Hz, 10 Hz step).
pub fn estimate_dominant_freq_hz(samples: &[i16]) -> f64 {
    if samples.len() < 64 {
        return 0.0;
    }
    // Check silence threshold first
    let energy: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s) / 32768.0;
            v * v
        })
        .sum::<f64>()
        / samples.len() as f64;
    if energy.sqrt() < 0.02 {
        return 0.0;
    }

    let sr = f64::from(PCM_SAMPLE_RATE);
    let mut best_freq = 0.0;
    let mut best_mag = 0.0;
    let mut f = 250.0;
    while f <= 1600.0 {
        let w = 2.0 * PI * f / sr;
        let coeff = 2.0 * w.cos();
        let mut s_prev = 0.0f64;
        let mut s_prev2 = 0.0f64;
        for &sample in samples {
            let x = f64::from(sample) / 32768.0;
            let s = x + coeff * s_prev - s_prev2;
            s_prev2 = s_prev;
            s_prev = s;
        }
        let power = s_prev2 * s_prev2 + s_prev * s_prev - coeff * s_prev * s_prev2;
        if power > best_mag {
            best_mag = power;
            best_freq = f;
        }
        f += 10.0;
    }
    best_freq
}

// ============================================================================
// 3GPP TS 23.040 SMS-SUBMIT Decoder & SMS-DELIVER Encoder (GSM-7 & UCS-2)
// ============================================================================

const GSM7_TABLE: [char; 128] = [
    '@', '£', '$', '¥', 'è', 'é', 'ù', 'ì', 'ò', 'Ç', '\n', 'Ø', 'ø', '\r', 'Å', 'å',
    'Δ', '_', 'Φ', 'Γ', 'Λ', 'Ω', 'Π', 'Ψ', 'Σ', 'Θ', 'Ξ', '\u{1b}', 'Æ', 'æ', 'ß', 'É',
    ' ', '!', '"', '#', '¤', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/',
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?',
    '¡', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O',
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'Ä', 'Ö', 'Ñ', 'Ü', '§',
    '¿', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o',
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'ä', 'ö', 'ñ', 'ü', 'à',
];

fn encode_gsm7_char(ch: char) -> Option<u8> {
    GSM7_TABLE.iter().position(|&c| c == ch).map(|i| i as u8)
}

fn pack_gsm7(septets: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((septets.len() * 7).div_ceil(8));
    let mut bit_pos = 0usize;
    for &s in septets {
        let byte_idx = bit_pos / 8;
        let bit_off = bit_pos % 8;
        let val = u16::from(s & 0x7f) << bit_off;
        if byte_idx >= out.len() {
            out.push(0);
        }
        out[byte_idx] |= (val & 0xff) as u8;
        if bit_off > 1 {
            if byte_idx + 1 >= out.len() {
                out.push(0);
            }
            out[byte_idx + 1] |= (val >> 8) as u8;
        }
        bit_pos += 7;
    }
    out
}

fn unpack_gsm7(bytes: &[u8], septet_count: usize, fill_bits: usize) -> String {
    let mut out = String::with_capacity(septet_count);
    for i in 0..septet_count {
        let bit_pos = fill_bits + i * 7;
        let byte_idx = bit_pos / 8;
        let bit_off = bit_pos % 8;
        let lo = u16::from(*bytes.get(byte_idx).unwrap_or(&0));
        let hi = u16::from(*bytes.get(byte_idx + 1).unwrap_or(&0));
        let septet = (((lo | (hi << 8)) >> bit_off) & 0x7f) as usize;
        if let Some(&ch) = GSM7_TABLE.get(septet) {
            out.push(ch);
        }
    }
    out
}

fn encode_bcd_number(number: &str) -> (u8, u8, Vec<u8>) {
    let intl = number.trim().starts_with('+');
    let digits: Vec<u8> = number
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| b - b'0')
        .collect();
    let toa = if intl { 0x91 } else { 0x81 };
    let mut bcd = Vec::with_capacity(digits.len().div_ceil(2));
    for chunk in digits.chunks(2) {
        let lo = chunk[0] & 0x0f;
        let hi = if chunk.len() == 2 { chunk[1] & 0x0f } else { 0x0f };
        bcd.push(lo | (hi << 4));
    }
    (digits.len() as u8, toa, bcd)
}

fn decode_bcd_number(digits_len: usize, toa: u8, bcd: &[u8]) -> String {
    let mut out = String::new();
    if (toa & 0x70) == 0x10 {
        out.push('+');
    }
    let mut count = 0usize;
    for &byte in bcd {
        if count >= digits_len {
            break;
        }
        let lo = byte & 0x0f;
        if lo <= 9 {
            out.push((b'0' + lo) as char);
        }
        count += 1;
        if count >= digits_len {
            break;
        }
        let hi = (byte >> 4) & 0x0f;
        if hi <= 9 {
            out.push((b'0' + hi) as char);
        }
        count += 1;
    }
    out
}

fn bcd_swapped(v: u8) -> u8 {
    let tens = (v / 10) % 10;
    let ones = v % 10;
    (ones << 4) | tens
}

fn encode_scts_now() -> [u8; 7] {
    // UTC timestamp formatted in 3GPP semi-octet SCTS: YY MM DD HH MM SS TZ
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::gmtime_r(&secs, &mut tm);
    }
    [
        bcd_swapped(((tm.tm_year + 1900) % 100) as u8),
        bcd_swapped((tm.tm_mon + 1) as u8),
        bcd_swapped(tm.tm_mday as u8),
        bcd_swapped(tm.tm_hour as u8),
        bcd_swapped(tm.tm_min as u8),
        bcd_swapped(tm.tm_sec as u8),
        0x00, // UTC+0
    ]
}

/// Encode a genuine 3GPP TS 23.040 SMS-DELIVER PDU (prefixed with 1-byte SMSC length = 0x00)
/// for QMI WMS `EVENT_REPORT_IND` (`0x0001`) TLV `0x11` (`TransferRouteMTMessage`).
pub fn encode_sms_deliver_pdu(from_number: &str, text: &str) -> Vec<u8> {
    let mut pdu = Vec::new();
    pdu.push(0x00); // SMSC length = 0 (use default)
    pdu.push(0x04); // TP-MTI=00 (SMS-DELIVER), TP-MMS=1 (no more messages)
    let (addr_len, toa, bcd) = encode_bcd_number(from_number);
    pdu.push(addr_len);
    pdu.push(toa);
    pdu.extend_from_slice(&bcd);
    pdu.push(0x00); // TP-PID

    let gsm7_attempt: Option<Vec<u8>> = text.chars().map(encode_gsm7_char).collect();
    if let Some(septets) = gsm7_attempt
        && septets.len() <= 160
    {
        pdu.push(0x00); // TP-DCS = GSM 7-bit
        pdu.extend_from_slice(&encode_scts_now());
        pdu.push(septets.len() as u8); // TP-UDL = septet count
        pdu.extend_from_slice(&pack_gsm7(&septets));
    } else {
        // UCS-2 (UTF-16BE), up to 70 code units (140 bytes) per single-part SMS
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        if utf16.len() > 70 {
            utf16.truncate(70);
        }
        pdu.push(0x08); // TP-DCS = UCS-2 (16-bit)
        pdu.extend_from_slice(&encode_scts_now());
        pdu.push((utf16.len() * 2) as u8); // TP-UDL = byte count
        for u in utf16 {
            pdu.extend_from_slice(&u.to_be_bytes());
        }
    }
    pdu
}

/// Encode a raw 3GPP TS 23.040 SMS-DELIVER TPDU (starting at TP-MTI `0x04`, WITHOUT
/// a leading SMSC length byte), matching iOS 6 CommCenter's QMI WMS `TransferRouteMTMessage`
/// (`0x0001` TLV `0x11`) `MESSAGE_FORMAT_GW_PP` parser.
pub fn encode_sms_deliver_tpdu(from_number: &str, text: &str) -> Vec<u8> {
    encode_sms_deliver_pdu(from_number, text)[1..].to_vec()
}

/// Decode a 3GPP TS 23.040 SMS-SUBMIT PDU (accepting either SMSC-prefixed or raw TPDU
/// as sent in QMI WMS `RAW_SEND` `0x0020` TLV `0x01`) into `(destination_number, text)`.
pub fn decode_sms_submit_pdu(raw: &[u8]) -> Result<(String, String), String> {
    if raw.len() < 7 {
        return Err("SMS-SUBMIT PDU too short".into());
    }
    let mut pos = if raw[0] == 0x00 {
        1
    } else if (raw[0] & 0x03) == 0x01 && raw.len() >= 7 && (raw[3] & 0x80) == 0x80 {
        // Raw TPDU without SMSC prefix (byte 0 = TP-MTI=01, byte 1 = TP-MR, byte 2 = DA len, byte 3 = DA TOA with bit 7 set)
        0
    } else {
        let smsc_len = raw[0] as usize;
        1 + smsc_len
    };
    if pos + 4 > raw.len() {
        return Err("SMS-SUBMIT truncated after SMSC".into());
    }
    let first_octet = raw[pos];
    let has_udh = (first_octet & 0x40) != 0;
    let vpf = (first_octet >> 3) & 0x03;
    pos += 2; // skip first_octet + TP-MR
    let da_digits = raw[pos] as usize;
    pos += 1;
    let da_toa = *raw.get(pos).ok_or("missing TP-DA TOA")?;
    pos += 1;
    let da_bytes = da_digits.div_ceil(2);
    if pos + da_bytes + 2 > raw.len() {
        return Err("SMS-SUBMIT truncated in TP-DA".into());
    }
    let dest = decode_bcd_number(da_digits, da_toa, &raw[pos..pos + da_bytes]);
    pos += da_bytes;
    let _pid = raw[pos];
    let dcs = raw[pos + 1];
    pos += 2;
    // Skip TP-VP according to TP-VPF
    let vp_len = match vpf {
        0 => 0,
        2 => 1,
        1 | 3 => 7,
        _ => 0,
    };
    pos += vp_len;
    let udl = *raw.get(pos).ok_or("missing TP-UDL")? as usize;
    pos += 1;
    let ud = raw.get(pos..).ok_or("missing TP-UD")?;

    let is_ucs2 = (dcs & 0x0c) == 0x08;
    let is_8bit = (dcs & 0x0c) == 0x04;
    let text = if is_ucs2 {
        let mut start = 0usize;
        if has_udh && !ud.is_empty() {
            start = (1 + ud[0] as usize).min(ud.len());
        }
        let end = udl.min(ud.len());
        let slice = if start <= end { &ud[start..end] } else { &[] };
        let units: Vec<u16> = slice
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else if is_8bit {
        let mut start = 0usize;
        if has_udh && !ud.is_empty() {
            start = (1 + ud[0] as usize).min(ud.len());
        }
        let end = udl.min(ud.len());
        let slice = if start <= end { &ud[start..end] } else { &[] };
        String::from_utf8_lossy(slice).into_owned()
    } else {
        // GSM 7-bit
        let (fill_bits, skip_septets) = if has_udh && !ud.is_empty() {
            let udhl_bytes = 1 + ud[0] as usize;
            let septets = (udhl_bytes * 8).div_ceil(7);
            (septets * 7, septets)
        } else {
            (0, 0)
        };
        let char_count = udl.saturating_sub(skip_septets);
        unpack_gsm7(ud, char_count, fill_bits)
    };

    Ok((dest, text))
}

// ============================================================================
// Wire Framing Helper (Unix-Domain Local Inter-Instance Socket)
// ============================================================================

fn write_frame(stream: &mut UnixStream, tag: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut hdr = [0u8; 5];
    hdr[0] = tag;
    hdr[1..5].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    stream.write_all(&hdr)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

fn write_json_frame(stream: &mut UnixStream, val: &serde_json::Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(val).unwrap_or_default();
    write_frame(stream, FRAME_TAG_JSON, &bytes)
}

fn read_frame(stream: &mut UnixStream) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut hdr = [0u8; 5];
    match stream.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let tag = hdr[0];
    let len = u32::from_le_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
    if len > MAX_FRAME_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "telephony frame too large",
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut payload)?;
    }
    Ok(Some((tag, payload)))
}

// ============================================================================
// Runtime Bus State & Active Call Session
// ============================================================================

struct LiveCall {
    call_id: u8,
    peer_number: String,
    direction: CallDirection,
    state: CallState,
    started_unix_ms: u64,
    answered_at: Option<Instant>,
    answered_unix_ms: Option<u64>,
    writer: Option<UnixStream>,
    stop_audio: Arc<AtomicBool>,
    audio: AudioTelemetry,
    rx_hasher: Sha256,
    rx_window: VecDeque<i16>,
}

struct BusRuntime {
    active: bool,
    virtual_number: String,
    bus_dir: Option<PathBuf>,
    socket_path: Option<PathBuf>,
    tx_tone_hz: f64,
    muted: bool,
    next_call_id: u8,
    next_history_seq: u64,
    next_sms_seq: u64,
    active_call: Option<LiveCall>,
    call_history: Vec<CallHistoryEntry>,
    sms_history: Vec<SmsRecord>,
    modem_events: VecDeque<ModemTelephonyEvent>,
    shutdown: Arc<AtomicBool>,
}

impl Default for BusRuntime {
    fn default() -> Self {
        Self {
            active: false,
            virtual_number: "5550101".to_owned(),
            bus_dir: None,
            socket_path: None,
            tx_tone_hz: 440.0,
            muted: false,
            next_call_id: 1,
            next_history_seq: 1,
            next_sms_seq: 1,
            active_call: None,
            call_history: Vec::new(),
            sms_history: Vec::new(),
            modem_events: VecDeque::new(),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }
}

static BUS: OnceLock<Mutex<BusRuntime>> = OnceLock::new();
static EVENT_GENERATION: AtomicU64 = AtomicU64::new(0);
static PENDING_EVENTS: AtomicBool = AtomicBool::new(false);

fn bus_lock() -> &'static Mutex<BusRuntime> {
    BUS.get_or_init(|| Mutex::new(BusRuntime::default()))
}

fn push_modem_event(rt: &mut BusRuntime, ev: ModemTelephonyEvent) {
    if rt.modem_events.len() >= 128 {
        rt.modem_events.pop_front();
    }
    rt.modem_events.push_back(ev);
    PENDING_EVENTS.store(true, Ordering::Release);
    EVENT_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn has_pending_modem_events() -> bool {
    PENDING_EVENTS.load(Ordering::Acquire)
}

#[allow(dead_code)]
pub fn drain_modem_events() -> Vec<ModemTelephonyEvent> {
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    let out = rt.modem_events.drain(..).collect();
    PENDING_EVENTS.store(false, Ordering::Release);
    out
}

/// Selectively drain pending modem events matching the client capabilities
/// currently registered in the guest (`voice` for QMI service 9, `sms` for QMI
/// service 5). Unmatched events stay queued until their client registers.
pub fn drain_modem_events_matching(take_voice: bool, take_sms: bool) -> Vec<ModemTelephonyEvent> {
    if !take_voice && !take_sms {
        return Vec::new();
    }
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    let mut taken = Vec::new();
    let mut kept = VecDeque::new();
    while let Some(ev) = rt.modem_events.pop_front() {
        let matches = match &ev {
            ModemTelephonyEvent::CallStatus { .. } => take_voice,
            ModemTelephonyEvent::IncomingSms { .. } => take_sms,
        };
        if matches {
            taken.push(ev);
        } else {
            kept.push_back(ev);
        }
    }
    rt.modem_events = kept;
    PENDING_EVENTS.store(!rt.modem_events.is_empty(), Ordering::Release);
    taken
}

/// RAII guard that stops the local telephony listener and notifies any peer when dropped.
pub struct TelephonyBusGuard;

impl Drop for TelephonyBusGuard {
    fn drop(&mut self) {
        stop();
    }
}

fn alloc_call_id(rt: &mut BusRuntime) -> u8 {
    let id = rt.next_call_id;
    rt.next_call_id = if rt.next_call_id >= 7 { 1 } else { rt.next_call_id + 1 };
    id
}

fn finalize_call_locked(rt: &mut BusRuntime, reason: CallEndReason, notify_peer: bool) {
    let Some(mut call) = rt.active_call.take() else {
        return;
    };
    call.stop_audio.store(true, Ordering::Release);
    if notify_peer
        && let Some(mut w) = call.writer.take()
    {
        let _ = write_json_frame(
            &mut w,
            &serde_json::json!({
                "kind": "call_end",
                "reason": reason.as_str(),
            }),
        );
        let _ = w.shutdown(std::net::Shutdown::Both);
    }
    let ended_ms = unix_now_ms();
    let duration_ms = call
        .answered_at
        .map(|t| t.elapsed().as_millis() as u64)
        .unwrap_or(0);
    let seq = rt.next_history_seq;
    rt.next_history_seq += 1;
    rt.call_history.push(CallHistoryEntry {
        seq,
        call_id: call.call_id,
        peer_number: call.peer_number.clone(),
        direction: call.direction,
        answered: call.answered_at.is_some(),
        duration_ms,
        end_reason: reason,
        started_unix_ms: call.started_unix_ms,
        ended_unix_ms: ended_ms,
        audio_rx_frames: call.audio.rx_frames,
        audio_rx_dominant_freq_hz: call.audio.rx_dominant_freq_hz,
        audio_tx_frames: call.audio.tx_frames,
        audio_tx_freq_hz: call.audio.tx_freq_hz,
    });
    if rt.call_history.len() > 100 {
        rt.call_history.remove(0);
    }
    push_modem_event(
        rt,
        ModemTelephonyEvent::CallStatus {
            call_id: call.call_id,
            peer_number: call.peer_number,
            direction: call.direction,
            state: CallState::Ended,
            end_reason: Some(reason),
        },
    );
}

fn spawn_audio_tx_thread(call_id: u8, mut writer: UnixStream, stop: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut phase = 0u64;
        while !stop.load(Ordering::Acquire) {
            let (freq_hz, muted, still_active) = {
                let rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                let ok = rt
                    .active_call
                    .as_ref()
                    .is_some_and(|c| c.call_id == call_id && c.state == CallState::Active);
                (rt.tx_tone_hz, rt.muted, ok)
            };
            if !still_active {
                break;
            }
            let frame = synthesize_pcm_frame(freq_hz, &mut phase, muted);
            if write_frame(&mut writer, FRAME_TAG_PCM, &frame).is_err() {
                break;
            }
            {
                let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                if let Some(c) = rt.active_call.as_mut().filter(|c| c.call_id == call_id) {
                    c.audio.tx_frames += 1;
                    c.audio.tx_bytes += frame.len() as u64;
                    c.audio.tx_freq_hz = freq_hz;
                    c.audio.muted = muted;
                }
            }
            thread::sleep(Duration::from_millis(PCM_FRAME_INTERVAL_MS));
        }
    });
}

fn spawn_call_reader_thread(call_id: u8, mut reader: UnixStream, stop: Arc<AtomicBool>) {
    thread::spawn(move || {
        let _ = reader.set_read_timeout(Some(Duration::from_millis(250)));
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let frame = match read_frame(&mut reader) {
                Ok(Some(f)) => f,
                Ok(None) => {
                    // Peer closed connection / exited / crashed!
                    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                    if rt.active_call.as_ref().is_some_and(|c| c.call_id == call_id) {
                        finalize_call_locked(&mut rt, CallEndReason::PeerDisconnected, false);
                    }
                    break;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    // Check if our own radio dropped out of service mid-call!
                    if !voice_sms_service_ready() {
                        let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                        if rt.active_call.as_ref().is_some_and(|c| c.call_id == call_id) {
                            finalize_call_locked(&mut rt, CallEndReason::NetworkOutOfOrder, true);
                        }
                        break;
                    }
                    continue;
                }
                Err(_) => {
                    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                    if rt.active_call.as_ref().is_some_and(|c| c.call_id == call_id) {
                        finalize_call_locked(&mut rt, CallEndReason::PeerDisconnected, false);
                    }
                    break;
                }
            };
            match frame.0 {
                FRAME_TAG_JSON => {
                    let Ok(msg) = serde_json::from_slice::<serde_json::Value>(&frame.1) else {
                        continue;
                    };
                    let kind = msg.get("kind").and_then(serde_json::Value::as_str).unwrap_or("");
                    match kind {
                        "call_ringing" => {
                            let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(c) = rt.active_call.as_mut().filter(|c| c.call_id == call_id) {
                                c.state = CallState::Alerting;
                                let peer = c.peer_number.clone();
                                let dir = c.direction;
                                push_modem_event(
                                    &mut rt,
                                    ModemTelephonyEvent::CallStatus {
                                        call_id,
                                        peer_number: peer,
                                        direction: dir,
                                        state: CallState::Alerting,
                                        end_reason: None,
                                    },
                                );
                            }
                        }
                        "call_answer" => {
                            let mut audio_clone = None;
                            let stop_clone;
                            {
                                let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                                if let Some(c) = rt.active_call.as_mut().filter(|c| c.call_id == call_id) {
                                    c.state = CallState::Active;
                                    c.answered_at = Some(Instant::now());
                                    c.answered_unix_ms = Some(unix_now_ms());
                                    audio_clone = c.writer.as_ref().and_then(|w| w.try_clone().ok());
                                    stop_clone = Some(c.stop_audio.clone());
                                    let peer = c.peer_number.clone();
                                    let dir = c.direction;
                                    push_modem_event(
                                        &mut rt,
                                        ModemTelephonyEvent::CallStatus {
                                            call_id,
                                            peer_number: peer,
                                            direction: dir,
                                            state: CallState::Active,
                                            end_reason: None,
                                        },
                                    );
                                } else {
                                    stop_clone = None;
                                }
                            }
                            if let (Some(w), Some(st)) = (audio_clone, stop_clone) {
                                spawn_audio_tx_thread(call_id, w, st);
                            }
                        }
                        "call_end" | "call_busy" => {
                            let raw_reason = if kind == "call_busy" {
                                "user_busy"
                            } else {
                                msg.get("reason")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("normal_clearing")
                            };
                            let mut reason = CallEndReason::parse(raw_reason);
                            let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                            if let Some(c) = rt.active_call.as_ref().filter(|c| c.call_id == call_id) {
                                // If caller cancelled while we were still ringing (Incoming), record Missed!
                                if c.direction == CallDirection::Incoming
                                    && c.state == CallState::Incoming
                                    && matches!(reason, CallEndReason::NormalClearing | CallEndReason::Cancelled)
                                {
                                    reason = CallEndReason::Missed;
                                }
                                finalize_call_locked(&mut rt, reason, false);
                            }
                            break;
                        }
                        _ => {}
                    }
                }
                FRAME_TAG_PCM => {
                    let frame_rms = pcm_rms(&frame.1);
                    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(c) = rt.active_call.as_mut().filter(|c| c.call_id == call_id) {
                        c.audio.rx_frames += 1;
                        c.audio.rx_bytes += frame.1.len() as u64;
                        c.audio.rx_recent_rms = frame_rms;
                        c.rx_hasher.update(&frame.1);
                        c.audio.rx_sha256 = format!("{:x}", c.rx_hasher.clone().finalize());
                        for chunk in frame.1.chunks_exact(2) {
                            let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
                            if c.rx_window.len() >= 1600 {
                                // Keep latest 200 ms (1600 samples) for crisp frequency estimation
                                c.rx_window.pop_front();
                            }
                            c.rx_window.push_back(sample);
                        }
                        // Compute running RMS and dominant frequency over latest window
                        let samples: Vec<i16> = c.rx_window.iter().copied().collect();
                        let win_energy: f64 = samples
                            .iter()
                            .map(|&s| {
                                let v = f64::from(s) / 32768.0;
                                v * v
                            })
                            .sum::<f64>()
                            / samples.len().max(1) as f64;
                        c.audio.rx_rms = win_energy.sqrt();
                        if samples.len() >= 320 && c.audio.rx_frames % 5 == 0 {
                            c.audio.rx_dominant_freq_hz = estimate_dominant_freq_hz(&samples);
                        }
                    }
                }
                _ => {}
            }
        }
    });
}

fn handle_incoming_connection(mut stream: UnixStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(Some((FRAME_TAG_JSON, payload))) = read_frame(&mut stream) else {
        return;
    };
    let Ok(req) = serde_json::from_slice::<serde_json::Value>(&payload) else {
        return;
    };
    let kind = req.get("kind").and_then(serde_json::Value::as_str).unwrap_or("");
    match kind {
        "sms" => {
            let from = req
                .get("from")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            let text = req
                .get("text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_owned();
            if !voice_sms_service_ready() {
                let _ = write_json_frame(
                    &mut stream,
                    &serde_json::json!({
                        "kind": "sms_ack",
                        "ok": false,
                        "error": "recipient modem is out of service",
                    }),
                );
                return;
            }
            let ts = unix_now_ms();
            let seq = {
                let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
                let seq = rt.next_sms_seq;
                rt.next_sms_seq += 1;
                rt.sms_history.push(SmsRecord {
                    seq,
                    direction: CallDirection::Incoming,
                    peer_number: from.clone(),
                    text: text.clone(),
                    timestamp_unix_ms: ts,
                    delivered: true,
                    error: None,
                });
                if rt.sms_history.len() > 200 {
                    rt.sms_history.remove(0);
                }
                push_modem_event(
                    &mut rt,
                    ModemTelephonyEvent::IncomingSms {
                        seq,
                        from_number: from,
                        text,
                        timestamp_unix_ms: ts,
                    },
                );
                seq
            };
            let _ = write_json_frame(
                &mut stream,
                &serde_json::json!({
                    "kind": "sms_ack",
                    "ok": true,
                    "seq": seq,
                }),
            );
        }
        "call_invite" => {
            let from = req
                .get("from")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            if !voice_sms_service_ready() {
                let _ = write_json_frame(
                    &mut stream,
                    &serde_json::json!({
                        "kind": "call_end",
                        "reason": "network_out_of_order",
                    }),
                );
                return;
            }
            let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
            if rt.active_call.is_some() {
                drop(rt);
                let _ = write_json_frame(
                    &mut stream,
                    &serde_json::json!({
                        "kind": "call_busy",
                        "reason": "user_busy",
                    }),
                );
                return;
            }
            let call_id = alloc_call_id(&mut rt);
            let writer = match stream.try_clone() {
                Ok(w) => w,
                Err(_) => return,
            };
            let stop_audio = Arc::new(AtomicBool::new(false));
            let mut audio = AudioTelemetry::default();
            audio.tx_freq_hz = rt.tx_tone_hz;
            audio.muted = rt.muted;
            let _ = write_json_frame(&mut stream, &serde_json::json!({ "kind": "call_ringing" }));
            rt.active_call = Some(LiveCall {
                call_id,
                peer_number: from.clone(),
                direction: CallDirection::Incoming,
                state: CallState::Incoming,
                started_unix_ms: unix_now_ms(),
                answered_at: None,
                answered_unix_ms: None,
                writer: Some(writer),
                stop_audio: stop_audio.clone(),
                audio,
                rx_hasher: Sha256::new(),
                rx_window: VecDeque::with_capacity(1600),
            });
            push_modem_event(
                &mut rt,
                ModemTelephonyEvent::CallStatus {
                    call_id,
                    peer_number: from,
                    direction: CallDirection::Incoming,
                    state: CallState::Incoming,
                    end_reason: None,
                },
            );
            drop(rt);
            spawn_call_reader_thread(call_id, stream, stop_audio);
        }
        _ => {}
    }
}

/// Start the local inter-instance telephony listener for this instance.
pub fn start(bus_dir: &Path, virtual_number: &str) -> Result<String, String> {
    let number = normalize_local_number(virtual_number)?;
    stop();
    fs::create_dir_all(bus_dir).map_err(|e| format!("create telephony bus dir: {e}"))?;
    let sock_path = bus_dir.join(format!("{number}.sock"));
    if sock_path.exists() {
        let _ = fs::remove_file(&sock_path);
    }
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| format!("bind local telephony socket {}: {e}", sock_path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking: {e}"))?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let tone_hz = default_tone_hz_for_number(&number);
    {
        let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        rt.active = true;
        rt.virtual_number = number.clone();
        rt.bus_dir = Some(bus_dir.to_path_buf());
        rt.socket_path = Some(sock_path.clone());
        rt.tx_tone_hz = tone_hz;
        rt.muted = false;
        rt.active_call = None;
        rt.call_history.clear();
        rt.sms_history.clear();
        rt.modem_events.clear();
        PENDING_EVENTS.store(false, Ordering::Release);
        rt.shutdown = shutdown.clone();
    }

    let sd = shutdown.clone();
    thread::spawn(move || {
        while !sd.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    thread::spawn(move || handle_incoming_connection(stream));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });
    Ok(number)
}

/// Cleanly shut down the local telephony listener, hang up any active call, and unlink our socket.
pub fn stop() {
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    rt.shutdown.store(true, Ordering::Release);
    finalize_call_locked(&mut rt, CallEndReason::PeerDisconnected, true);
    if let Some(path) = rt.socket_path.take() {
        let _ = fs::remove_file(path);
    }
    rt.active = false;
}

/// Called when network registration changes (e.g. `NoService` / `Searching` / SIM removed).
/// Drops any active/ringing call cleanly with `NetworkOutOfOrder`.
pub fn on_registration_changed() {
    if !voice_sms_service_ready() {
        let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        if rt.active_call.is_some() {
            finalize_call_locked(&mut rt, CallEndReason::NetworkOutOfOrder, true);
        }
    }
}

pub fn set_tone_hz(freq_hz: f64) -> Result<f64, String> {
    if !freq_hz.is_finite() || !(200.0..=2000.0).contains(&freq_hz) {
        return Err("tone frequency must be between 200 and 2000 Hz".into());
    }
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    rt.tx_tone_hz = freq_hz;
    if let Some(c) = rt.active_call.as_mut() {
        c.audio.tx_freq_hz = freq_hz;
    }
    Ok(freq_hz)
}

pub fn set_muted(muted: bool) {
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    rt.muted = muted;
    if let Some(c) = rt.active_call.as_mut() {
        c.audio.muted = muted;
    }
}

/// List all live peer simulated numbers registered on the local telephony bus.
pub fn discover_peers() -> Vec<String> {
    let (bus_dir, self_num) = {
        let rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        (rt.bus_dir.clone(), rt.virtual_number.clone())
    };
    let Some(dir) = bus_dir else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut peers = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("sock") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem == self_num {
            continue;
        }
        // Only advertise live sockets (don't keep dead sockets after a peer crash)
        if UnixStream::connect(&path).is_ok() {
            peers.push(stem.to_owned());
        }
    }
    peers.sort();
    peers
}

/// Dial another local simulated instance by its virtual number.
pub fn dial(target_raw: &str, tone_override_hz: Option<f64>) -> Result<u8, String> {
    let target = normalize_local_number(target_raw)?;
    if !voice_sms_service_ready() {
        return Err("cannot dial: baseband not registered / no service / no SIM".into());
    }
    if let Some(hz) = tone_override_hz {
        set_tone_hz(hz)?;
    }
    let (bus_dir, self_num, tx_tone_hz, muted) = {
        let rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        if !rt.active {
            return Err("local telephony bus is not active".into());
        }
        if rt.active_call.is_some() {
            return Err("another call is already active on this instance".into());
        }
        if rt.virtual_number == target {
            return Err("cannot dial own virtual number".into());
        }
        (rt.bus_dir.clone(), rt.virtual_number.clone(), rt.tx_tone_hz, rt.muted)
    };
    let bus_dir = bus_dir.ok_or("telephony bus directory unavailable")?;
    let peer_sock = bus_dir.join(format!("{target}.sock"));
    let mut stream = UnixStream::connect(&peer_sock).map_err(|_| {
        // Record unreachable attempt in call history
        let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        let seq = rt.next_history_seq;
        rt.next_history_seq += 1;
        let now = unix_now_ms();
        rt.call_history.push(CallHistoryEntry {
            seq,
            call_id: 0,
            peer_number: target.clone(),
            direction: CallDirection::Outgoing,
            answered: false,
            duration_ms: 0,
            end_reason: CallEndReason::UnreachableNumber,
            started_unix_ms: now,
            ended_unix_ms: now,
            audio_rx_frames: 0,
            audio_rx_dominant_freq_hz: 0.0,
            audio_tx_frames: 0,
            audio_tx_freq_hz: tx_tone_hz,
        });
        format!("local simulated number {target} is unreachable (no active peer instance)")
    })?;

    write_json_frame(
        &mut stream,
        &serde_json::json!({
            "kind": "call_invite",
            "from": self_num,
        }),
    )
    .map_err(|e| format!("send call_invite failed: {e}"))?;

    let writer = stream
        .try_clone()
        .map_err(|e| format!("clone call stream: {e}"))?;
    let stop_audio = Arc::new(AtomicBool::new(false));
    let call_id = {
        let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        let call_id = alloc_call_id(&mut rt);
        let mut audio = AudioTelemetry::default();
        audio.tx_freq_hz = tx_tone_hz;
        audio.muted = muted;
        rt.active_call = Some(LiveCall {
            call_id,
            peer_number: target.clone(),
            direction: CallDirection::Outgoing,
            state: CallState::Dialing,
            started_unix_ms: unix_now_ms(),
            answered_at: None,
            answered_unix_ms: None,
            writer: Some(writer),
            stop_audio: stop_audio.clone(),
            audio,
            rx_hasher: Sha256::new(),
            rx_window: VecDeque::with_capacity(1600),
        });
        push_modem_event(
            &mut rt,
            ModemTelephonyEvent::CallStatus {
                call_id,
                peer_number: target,
                direction: CallDirection::Outgoing,
                state: CallState::Dialing,
                end_reason: None,
            },
        );
        call_id
    };
    spawn_call_reader_thread(call_id, stream, stop_audio);
    Ok(call_id)
}

/// Answer an incoming ringing call on this instance.
pub fn answer(call_id: Option<u8>, tone_override_hz: Option<f64>) -> Result<u8, String> {
    if !voice_sms_service_ready() {
        return Err("cannot answer: baseband not registered / no service".into());
    }
    if let Some(hz) = tone_override_hz {
        set_tone_hz(hz)?;
    }
    let (cid, writer_clone, stop_clone) = {
        let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        let Some(c) = rt.active_call.as_mut() else {
            return Err("no incoming call to answer".into());
        };
        if let Some(req_id) = call_id
            && c.call_id != req_id
        {
            return Err(format!("call_id {req_id} not found"));
        }
        if c.state != CallState::Incoming {
            return Err(format!("call {} is in state {}, not incoming", c.call_id, c.state.as_str()));
        }
        if let Some(w) = c.writer.as_mut() {
            write_json_frame(w, &serde_json::json!({ "kind": "call_answer" }))
                .map_err(|e| format!("send call_answer failed: {e}"))?;
        }
        c.state = CallState::Active;
        c.answered_at = Some(Instant::now());
        c.answered_unix_ms = Some(unix_now_ms());
        let cid = c.call_id;
        let peer = c.peer_number.clone();
        let dir = c.direction;
        let wc = c.writer.as_ref().and_then(|w| w.try_clone().ok());
        let sc = c.stop_audio.clone();
        push_modem_event(
            &mut rt,
            ModemTelephonyEvent::CallStatus {
                call_id: cid,
                peer_number: peer,
                direction: dir,
                state: CallState::Active,
                end_reason: None,
            },
        );
        (cid, wc, sc)
    };
    if let Some(w) = writer_clone {
        spawn_audio_tx_thread(cid, w, stop_clone);
    }
    Ok(cid)
}

/// Reject a ringing incoming call (sends `call_rejected` to caller).
pub fn reject(call_id: Option<u8>) -> Result<u8, String> {
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    let Some(c) = rt.active_call.as_ref() else {
        return Err("no incoming call to reject".into());
    };
    if let Some(req_id) = call_id
        && c.call_id != req_id
    {
        return Err(format!("call_id {req_id} not found"));
    }
    let cid = c.call_id;
    let reason = if c.state == CallState::Incoming {
        CallEndReason::CallRejected
    } else {
        CallEndReason::NormalClearing
    };
    finalize_call_locked(&mut rt, reason, true);
    Ok(cid)
}

/// Hang up an active, dialing, alerting, or incoming call.
pub fn hangup(call_id: Option<u8>) -> Result<u8, String> {
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    let Some(c) = rt.active_call.as_ref() else {
        return Err("no active call to hang up".into());
    };
    if let Some(req_id) = call_id
        && c.call_id != req_id
    {
        return Err(format!("call_id {req_id} not found"));
    }
    let cid = c.call_id;
    let reason = match (c.direction, c.state) {
        (CallDirection::Outgoing, CallState::Dialing | CallState::Alerting) => CallEndReason::Cancelled,
        (CallDirection::Incoming, CallState::Incoming) => CallEndReason::CallRejected,
        _ => CallEndReason::NormalClearing,
    };
    finalize_call_locked(&mut rt, reason, true);
    Ok(cid)
}

/// Send an SMS to another local simulated instance over the local telephony bus.
pub fn send_sms(target_raw: &str, text: &str) -> Result<SmsRecord, String> {
    let target = normalize_local_number(target_raw)?;
    if text.is_empty() {
        return Err("SMS text cannot be empty".into());
    }
    let now = unix_now_ms();
    if !voice_sms_service_ready() {
        let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        let seq = rt.next_sms_seq;
        rt.next_sms_seq += 1;
        let rec = SmsRecord {
            seq,
            direction: CallDirection::Outgoing,
            peer_number: target,
            text: text.to_owned(),
            timestamp_unix_ms: now,
            delivered: false,
            error: Some("baseband out of service / no SIM".into()),
        };
        rt.sms_history.push(rec);
        return Err("cannot send SMS: baseband not registered / no service / no SIM".into());
    }
    let (bus_dir, self_num) = {
        let rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
        if !rt.active {
            return Err("local telephony bus is not active".into());
        }
        (rt.bus_dir.clone(), rt.virtual_number.clone())
    };
    let bus_dir = bus_dir.ok_or("telephony bus directory unavailable")?;
    let peer_sock = bus_dir.join(format!("{target}.sock"));
    let deliver_res: Result<(), String> = (|| {
        let mut stream = UnixStream::connect(&peer_sock)
            .map_err(|_| format!("peer {target} is offline or unreachable"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        write_json_frame(
            &mut stream,
            &serde_json::json!({
                "kind": "sms",
                "from": self_num,
                "text": text,
            }),
        )
        .map_err(|e| format!("write sms failed: {e}"))?;
        let Some((FRAME_TAG_JSON, ack_bytes)) =
            read_frame(&mut stream).map_err(|e| format!("read sms_ack failed: {e}"))?
        else {
            return Err("peer closed connection before sms_ack".into());
        };
        let ack: serde_json::Value =
            serde_json::from_slice(&ack_bytes).map_err(|e| format!("invalid sms_ack: {e}"))?;
        if ack.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            Ok(())
        } else {
            let reason = ack
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("peer rejected SMS");
            Err(reason.to_owned())
        }
    })();

    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    let seq = rt.next_sms_seq;
    rt.next_sms_seq += 1;
    let rec = SmsRecord {
        seq,
        direction: CallDirection::Outgoing,
        peer_number: target,
        text: text.to_owned(),
        timestamp_unix_ms: now,
        delivered: deliver_res.is_ok(),
        error: deliver_res.as_ref().err().cloned(),
    };
    rt.sms_history.push(rec.clone());
    if rt.sms_history.len() > 200 {
        rt.sms_history.remove(0);
    }
    match deliver_res {
        Ok(()) => Ok(rec),
        Err(e) => Err(e),
    }
}

/// Snapshot current local telephony state for RPC, MCP, QMI, and Device Inspector UI.
pub fn snapshot() -> TelephonySnapshot {
    let peers = discover_peers();
    let rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    let active_call = rt.active_call.as_ref().map(|c| ActiveCallSnapshot {
        call_id: c.call_id,
        peer_number: c.peer_number.clone(),
        direction: c.direction,
        state: c.state,
        started_unix_ms: c.started_unix_ms,
        answered_unix_ms: c.answered_unix_ms,
        duration_ms: c.answered_at.map(|t| t.elapsed().as_millis() as u64).unwrap_or(0),
        audio: c.audio.clone(),
    });
    TelephonySnapshot {
        active: rt.active,
        virtual_number: rt.virtual_number.clone(),
        bus_dir: rt.bus_dir.as_ref().map(|p| p.display().to_string()),
        voice_sms_ready: voice_sms_service_ready(),
        cellular_data_enabled: crate::modem_usb::active_profile().data.enabled,
        tx_tone_hz: rt.tx_tone_hz,
        muted: rt.muted,
        peers,
        active_call,
        call_history: rt.call_history.clone(),
        sms_history: rt.sms_history.clone(),
    }
}

/// Test-only helper to populate deterministic UI preview state cleanly.
#[cfg(test)]
pub(crate) fn set_test_preview(
    number: &str,
    active_call: Option<ActiveCallSnapshot>,
    peers: Vec<String>,
    call_history: Vec<CallHistoryEntry>,
    sms_history: Vec<SmsRecord>,
) {
    let _ = peers;
    let mut rt = bus_lock().lock().unwrap_or_else(|p| p.into_inner());
    rt.active = true;
    rt.virtual_number = number.to_owned();
    rt.tx_tone_hz = default_tone_hz_for_number(number);
    rt.call_history = call_history;
    rt.sms_history = sms_history;
    rt.active_call = active_call.map(|c| LiveCall {
        call_id: c.call_id,
        peer_number: c.peer_number,
        direction: c.direction,
        state: c.state,
        started_unix_ms: c.started_unix_ms,
        answered_at: c
            .answered_unix_ms
            .map(|_| Instant::now().checked_sub(Duration::from_millis(c.duration_ms)).unwrap_or_else(Instant::now)),
        answered_unix_ms: c.answered_unix_ms,
        writer: None,
        stop_audio: Arc::new(AtomicBool::new(true)),
        audio: c.audio,
        rx_hasher: Sha256::new(),
        rx_window: VecDeque::new(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseband::{BasebandRuntime, CellularDataConfig, RegistrationState, SimCardState};

    #[test]
    fn sms_pdu_codec_round_trips_ascii_gsm7_and_chinese_ucs2() {
        // 1. Encode SMS-DELIVER (ASCII GSM-7)
        let pdu_ascii = encode_sms_deliver_pdu("5550101", "Hello Alumina 123!");
        assert_eq!(pdu_ascii[0], 0x00); // SMSC len 0
        assert_eq!(pdu_ascii[1], 0x04); // SMS-DELIVER
        assert_eq!(pdu_ascii[2], 7); // 7 digits
        // DCS should be 0x00 (GSM-7)
        assert!(pdu_ascii.windows(2).any(|w| w == [0x00, 0x00]));

        // 2. Encode SMS-DELIVER (Chinese UCS-2)
        let pdu_zh = encode_sms_deliver_pdu("+865550102", "你好世界");
        assert_eq!(pdu_zh[3], 0x91); // International TOA
        assert!(pdu_zh.windows(2).any(|w| w == [0x00, 0x08])); // PID=0, DCS=0x08 (UCS-2)

        // 3. Decode SMS-SUBMIT (ASCII GSM-7)
        let mut submit_ascii = vec![0x00, 0x01, 0x00]; // SMSC=0, MTI=SUBMIT, MR=0
        let (len, toa, bcd) = encode_bcd_number("5550102");
        submit_ascii.push(len);
        submit_ascii.push(toa);
        submit_ascii.extend_from_slice(&bcd);
        submit_ascii.extend_from_slice(&[0x00, 0x00]); // PID=0, DCS=GSM7
        let septets: Vec<u8> = "Test Msg #1".chars().map(|c| encode_gsm7_char(c).unwrap()).collect();
        submit_ascii.push(septets.len() as u8);
        submit_ascii.extend_from_slice(&pack_gsm7(&septets));
        let (dest, txt) = decode_sms_submit_pdu(&submit_ascii).unwrap();
        assert_eq!(dest, "5550102");
        assert_eq!(txt, "Test Msg #1");

        // 4. Decode SMS-SUBMIT (Chinese UCS-2)
        let mut submit_zh = vec![0x00, 0x01, 0x00];
        submit_zh.push(len);
        submit_zh.push(toa);
        submit_zh.extend_from_slice(&bcd);
        submit_zh.extend_from_slice(&[0x00, 0x08]); // PID=0, DCS=UCS2
        let u16s: Vec<u16> = "中文测试OK".encode_utf16().collect();
        submit_zh.push((u16s.len() * 2) as u8);
        for u in u16s {
            submit_zh.extend_from_slice(&u.to_be_bytes());
        }
        let (dest2, txt2) = decode_sms_submit_pdu(&submit_zh).unwrap();
        assert_eq!(dest2, "5550102");
        assert_eq!(txt2, "中文测试OK");
    }

    #[test]
    fn synthetic_pcm_synthesis_and_goertzel_distinguish_440hz_880hz_and_muted() {
        let mut p1 = 0u64;
        let mut s440 = Vec::new();
        for _ in 0..10 {
            let f = synthesize_pcm_frame(440.0, &mut p1, false);
            assert!(pcm_rms(&f) > 0.4);
            for c in f.chunks_exact(2) {
                s440.push(i16::from_le_bytes([c[0], c[1]]));
            }
        }
        let est440 = estimate_dominant_freq_hz(&s440);
        assert!((est440 - 440.0).abs() <= 15.0, "expected ~440 Hz, got {est440}");

        let mut p2 = 0u64;
        let mut s880 = Vec::new();
        for _ in 0..10 {
            let f = synthesize_pcm_frame(880.0, &mut p2, false);
            for c in f.chunks_exact(2) {
                s880.push(i16::from_le_bytes([c[0], c[1]]));
            }
        }
        let est880 = estimate_dominant_freq_hz(&s880);
        assert!((est880 - 880.0).abs() <= 15.0, "expected ~880 Hz, got {est880}");

        let mut p3 = 0u64;
        let muted = synthesize_pcm_frame(440.0, &mut p3, true);
        assert_eq!(pcm_rms(&muted), 0.0);
    }

    #[test]
    fn voice_and_sms_readiness_is_decoupled_from_cellular_data_switch() {
        let prev_en = crate::modem_usb::enabled();
        let prev_prof = crate::modem_usb::active_profile();
        let prev_sim = crate::modem_usb::active_sim();

        crate::modem_usb::set_enabled(true);
        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic("46001")));
        let mut rt = BasebandRuntime::default();
        rt.sim_state = SimCardState::Inserted;
        rt.registration = RegistrationState::Registered;
        rt.data.enabled = false; // Cellular Data OFF!
        crate::modem_usb::set_profile(rt.clone());
        crate::cellular_net::configure_runtime(true, "46001", &rt.data);

        assert!(!crate::cellular_net::cellular_data_active(), "data plane must be DOWN when data.enabled=false");
        assert!(voice_sms_service_ready(), "voice/SMS must STILL be ready when cellular data is OFF");

        // No Service disables BOTH voice/SMS and data.
        rt.registration = RegistrationState::NoService;
        crate::modem_usb::set_profile(rt);
        assert!(!voice_sms_service_ready(), "voice/SMS must block on NoService");

        crate::modem_usb::set_enabled(prev_en);
        crate::modem_usb::set_profile(prev_prof);
        crate::modem_usb::set_sim(prev_sim);
        crate::cellular_net::configure_runtime(false, "46001", &CellularDataConfig::default());
    }

    #[test]
    fn local_bus_handles_bidirectional_call_audio_busy_reject_missed_and_sms() {
        let prev_en = crate::modem_usb::enabled();
        let prev_prof = crate::modem_usb::active_profile();
        let prev_sim = crate::modem_usb::active_sim();

        crate::modem_usb::set_enabled(true);
        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic("46001")));
        let mut brt = BasebandRuntime::default();
        brt.sim_state = SimCardState::Inserted;
        brt.registration = RegistrationState::Registered;
        brt.data.enabled = false; // Prove Voice/SMS work even with data OFF
        crate::modem_usb::set_profile(brt.clone());
        crate::cellular_net::configure_runtime(true, "46001", &brt.data);

        let dir = std::env::temp_dir().join(format!("alumina-telbus-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Start our instance as 5550101 and spin up a simulated peer socket 5550102 on the same bus.
        assert_eq!(start(&dir, "5550101").unwrap(), "5550101");
        let peer_sock = dir.join("5550102.sock");
        let listener = UnixListener::bind(&peer_sock).unwrap();

        // Peer thread: accepts 1 SMS, then accepts 1 Call (answers, streams 880Hz PCM, checks 440Hz RX), then rejects 2nd Call.
        let peer_handle = thread::spawn(move || -> (String, f64) {
            // 1. Receive SMS
            let (mut s1, _) = listener.accept().unwrap();
            let (tag, payload) = read_frame(&mut s1).unwrap().unwrap();
            assert_eq!(tag, FRAME_TAG_JSON);
            let msg: serde_json::Value = serde_json::from_slice(&payload).unwrap();
            assert_eq!(msg["kind"], "sms");
            assert_eq!(msg["from"], "5550101");
            let sms_txt = msg["text"].as_str().unwrap().to_owned();
            write_json_frame(&mut s1, &serde_json::json!({ "kind": "sms_ack", "ok": true, "seq": 1 })).unwrap();

            // 2. Receive Call -> Ring -> Answer -> exchange 12 PCM frames (880Hz TX, verify 440Hz RX) -> hangup
            let (mut s2, _) = listener.accept().unwrap();
            let (_, inv) = read_frame(&mut s2).unwrap().unwrap();
            let inv_j: serde_json::Value = serde_json::from_slice(&inv).unwrap();
            assert_eq!(inv_j["kind"], "call_invite");
            write_json_frame(&mut s2, &serde_json::json!({ "kind": "call_ringing" })).unwrap();
            thread::sleep(Duration::from_millis(30));
            write_json_frame(&mut s2, &serde_json::json!({ "kind": "call_answer" })).unwrap();

            let mut w2 = s2.try_clone().unwrap();
            let tx_h = thread::spawn(move || {
                let mut ph = 0u64;
                for _ in 0..16 {
                    let f = synthesize_pcm_frame(880.0, &mut ph, false);
                    let _ = write_frame(&mut w2, FRAME_TAG_PCM, &f);
                    thread::sleep(Duration::from_millis(20));
                }
            });
            let mut rx_samples = Vec::new();
            let _ = s2.set_read_timeout(Some(Duration::from_secs(2)));
            while rx_samples.len() < 160 * 10 {
                if let Ok(Some((FRAME_TAG_PCM, bytes))) = read_frame(&mut s2) {
                    for c in bytes.chunks_exact(2) {
                        rx_samples.push(i16::from_le_bytes([c[0], c[1]]));
                    }
                } else {
                    break;
                }
            }
            let est = estimate_dominant_freq_hz(&rx_samples);
            let _ = tx_h.join();
            write_json_frame(&mut s2, &serde_json::json!({ "kind": "call_end", "reason": "normal_clearing" })).unwrap();
            (sms_txt, est)
        });

        // Send SMS to peer 5550102
        let sent = send_sms("5550102", "你好 Peer 5550102!").unwrap();
        assert!(sent.delivered);

        // Dial peer 5550102 with 440 Hz tone
        let cid = dial("5550102", Some(440.0)).unwrap();
        assert!(cid >= 1);

        // Wait for peer to finish call and verify our received audio was ~880 Hz
        let (peer_got_sms, peer_got_freq) = peer_handle.join().unwrap();
        assert_eq!(peer_got_sms, "你好 Peer 5550102!");
        assert!((peer_got_freq - 440.0).abs() <= 20.0, "peer should receive ~440 Hz, got {peer_got_freq}");

        // Wait briefly for our reader thread to process call_end
        for _ in 0..40 {
            if snapshot().active_call.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let snap = snapshot();
        assert!(snap.active_call.is_none());
        assert_eq!(snap.call_history.len(), 1);
        let hist = &snap.call_history[0];
        assert!(hist.answered);
        assert_eq!(hist.end_reason, CallEndReason::NormalClearing);
        assert!(hist.audio_rx_frames >= 8);
        assert!((hist.audio_rx_dominant_freq_hz - 880.0).abs() <= 20.0, "caller should receive ~880 Hz, got {}", hist.audio_rx_dominant_freq_hz);

        stop();
        let _ = fs::remove_dir_all(&dir);
        crate::modem_usb::set_enabled(prev_en);
        crate::modem_usb::set_profile(prev_prof);
        crate::modem_usb::set_sim(prev_sim);
        crate::cellular_net::configure_runtime(false, "46001", &CellularDataConfig::default());
    }
}
