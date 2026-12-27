//! USB configuration for the virtual offline N94 modem. Interface class and
//! endpoint counts follow the board profile. Endpoint addresses and CDC union
//! descriptors describe the virtual controller's own wiring.
// The iOS 5.1.1 (9B206) build is selected per RPC by the device service so the
// enumeration staging below can keep the iOS 6 behaviour untouched; tests drive
// it through the same RPC entry.
// The build selection is per thread (one RPC thread per machine, and tests run
// several builds side by side in one process). The stage-two flag is what the
// QMI responder flips and the scheduler-side presence checks read, so it is a
// process-wide atomic that is only consulted while the iOS 5 build is selected.
thread_local! {
    static IOS5_9B206: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static QMI_STAGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn ios5_9b206() -> bool { IOS5_9B206.with(|f| f.get()) }
pub fn set_ios5_9b206(on: bool) {
    if IOS5_9B206.with(|f| f.replace(on)) != on {
        QMI_STAGED.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}
static USBLIB_BASE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub fn set_usblib_base(v: u32) { USBLIB_BASE.store(v, std::sync::atomic::Ordering::Relaxed); }
pub fn usblib_base() -> u32 { USBLIB_BASE.load(std::sync::atomic::Ordering::Relaxed) }
static TRAP_TRACE_WINDOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub fn trap_trace_window() -> u32 { TRAP_TRACE_WINDOW.load(std::sync::atomic::Ordering::Relaxed) }
pub fn set_trap_trace_window(n: u32) { TRAP_TRACE_WINDOW.store(n, std::sync::atomic::Ordering::Relaxed); }
pub fn qmi_staged() -> bool { QMI_STAGED.load(std::sync::atomic::Ordering::Relaxed) }
pub fn set_qmi_staged(on: bool) { QMI_STAGED.store(on, std::sync::atomic::Ordering::Relaxed); }
/// iOS 5.1.1 publishes the QMI interfaces in two stages until the first QMI frame
/// on the control interface is answered: the AT channel's interface 0 and the
/// control interface the first qmux controller expects (interface 3), then the
/// full set. The QMI controller's connectInterface dictionary sees interface 3
/// alone because interface 0 publishes no idProduct (see Service::property).
/// iOS 6 publishes everything at once.
// Experiment (iOS 5.1.1 only, env-gated): a real baseband only enumerates on the
// host controller some time after it is powered, so the AT interface cannot match
// while CommCenter's boot state machine is still running its firmware stage.
// ALUMINA_IOS5_ENUM_DELAY_MS=<ms> holds every modem interface back for that
// long after each enumeration request (io_service::enumerate_offline_modem);
// unset, nothing changes.
static ENUM_DEADLINE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
pub fn arm_enum_delay() {
    arm_enum_delay_ms(std::env::var("ALUMINA_IOS5_ENUM_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()));
}
pub fn arm_enum_delay_ms(ms: Option<u64>) {
    *ENUM_DEADLINE.lock().unwrap() = ms.map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
}
pub(crate) fn enum_delayed() -> bool {
    ENUM_DEADLINE.lock().unwrap().is_some_and(|deadline| std::time::Instant::now() < deadline)
}
pub fn interface_present(number: u8) -> bool {
    if !ios5_9b206() || qmi_staged() || single_pass_enabled() && loader_stage_enabled() { return true; }
    if enum_delayed() { return false; }
    matches!(number, 0 | 3)
}
// iOS 5.1.1 (ALUMINA_IOS5_SINGLE_PASS, 9B206 only, default on, =0 to disable;
// acts together with ALUMINA_IOS5_LOADER_STAGE): the host's updater ends every
// Sahara pass with "go back to initial, then wait for the baseband to come up
// booted" (BBUpdater 0x4bbce6/0x4bbcf4) and only runs a second pass when that
// probe fails. Enabled, the baseband reboots into the AT/QMI personality as
// soon as the last DONE reply is delivered, and the QMI interfaces are all
// published with that enumeration: the QMI controllers' matching dictionaries
// carry their own interface number (ATCS TelephonyUSBAddInterfaceNumberMatching),
// so the staged publication is not what keeps each of them at a single match.
// Tests select it per thread because the environment is process-wide.
thread_local! {
    static SINGLE_PASS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
pub fn set_single_pass(enabled: Option<bool>) { SINGLE_PASS.with(|f| f.set(enabled)); }
pub fn single_pass_enabled() -> bool {
    SINGLE_PASS.with(|f| f.get()).unwrap_or_else(|| {
        std::env::var_os("ALUMINA_IOS5_SINGLE_PASS").map_or(true, |v| v != "0")
    })
}
// iOS 5.1.1's firmware stage powers the baseband on and waits for it to come up
// as the Qualcomm loader (PID 0x9008) before its first-stage query.
// ALUMINA_IOS5_LOADER_STAGE (9B206 only, default on, =0 to disable) makes the
// first power-on bring the download device up in place of the modem, through
// the same device the iOS 6 profile uses. Tests select it per thread because
// the environment is process-wide.
thread_local! {
    static LOADER_STAGE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
pub fn set_loader_stage(enabled: Option<bool>) { LOADER_STAGE.with(|f| f.set(enabled)); }
pub fn loader_stage_enabled() -> bool {
    LOADER_STAGE.with(|f| f.get()).unwrap_or_else(|| {
        std::env::var_os("ALUMINA_IOS5_LOADER_STAGE").map_or(true, |v| v != "0")
    })
}
// iOS 5.1.1 (loader switch): the host's loader *device* handle outlives the
// download function once the programmed baseband enumerates as the AT/QMI modem
// at the same location. With ALUMINA_IOS5_STALE_HANDLE_ALIAS set, device-level
// queries on that handle describe the modem now present (so the ATCS re-attach
// does not read kIOReturnNoDevice and back off); unset, the handle stays a
// detached function like on iOS 6. Tests select it per thread.
thread_local! {
    static STALE_HANDLE_ALIAS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
pub fn set_stale_handle_alias(enabled: Option<bool>) { STALE_HANDLE_ALIAS.with(|f| f.set(enabled)); }
pub fn stale_handle_alias_enabled() -> bool {
    STALE_HANDLE_ALIAS.with(|f| f.get()).unwrap_or_else(|| std::env::var_os("ALUMINA_IOS5_STALE_HANDLE_ALIAS").is_some())
}
// iOS 5.1.1's second firmware stage ("Saving personalized image") runs another
// Sahara session over interface 0: the updater opens the AT function and waits
// for the target to speak first (a 24-byte Hello) before serving its images.
// ALUMINA_IOS5_AT_SAHARA, together with the loader switch, hands interface 0's
// bulk pair to the same Sahara engine the download function uses and queues
// that Hello when the interface opens; unset, nothing changes.
thread_local! {
    static AT_SAHARA: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
pub fn set_at_sahara(enabled: Option<bool>) { AT_SAHARA.with(|f| f.set(enabled)); }
pub fn at_sahara_enabled() -> bool {
    AT_SAHARA.with(|f| f.get()).unwrap_or_else(|| std::env::var_os("ALUMINA_IOS5_AT_SAHARA").is_some())
}

// CommCenter's iOS 5 ATCS stack (libUSBControl connectInterface) matches every
// published IOUSBInterface by class name alone and disconnects unless exactly one
// answers, so the staging is done on the registry side (which interfaces are
// present). The endpoint layout follows the iOS 6 profile on both builds: the
// QMI control interface is a CDC control interface with one interrupt endpoint,
// which is what libUSBControl's USBQMIControl::setupInterruptPipe looks for.
pub fn interface_fields(number: u8) -> (u8, u8, u8, u8) {
    match number {
        0 | 1 => (255, 255, 255, 2),
        2 => (255, 255, 255, 3),
        n if n % 2 == 1 => (255, 255, 255, 1),
        _ => (10, 0, 0, 2),
    }
}
pub fn configuration() -> Vec<u8> {
    let mut bytes = vec![9, 2, 0, 0, 13, 1, 0, 0x80, 0];
    let mut next_in = 1u8;
    let mut next_out = 1u8;
    for number in 0..13 {
        let control = number >= 3 && number % 2 == 1;
        let (class, subclass, protocol, endpoints) = interface_fields(number);
        bytes.extend([9, 4, number, 0, endpoints, class, subclass, protocol, 0]);
        if control {
            bytes.extend([5, 0x24, 6, number, number + 1]);
        }
        if control || number == 2 {
            bytes.extend([7, 5, 0x80 | next_in, 3, 16, 0, 9]);
            next_in += 1;
        }
        if !control {
            bytes.extend([7, 5, 0x80 | next_in, 2, 0, 2, 0]);
            bytes.extend([7, 5, next_out, 2, 0, 2, 0]);
            next_in += 1;
            next_out += 1;
        }
    }
    let total = u16::try_from(bytes.len()).expect("fixed virtual configuration fits wTotalLength");
    bytes[2..4].copy_from_slice(&total.to_le_bytes());
    bytes
}
/// The virtual download function exposes only interface zero and its bulk pair.
pub fn download_configuration() -> Vec<u8> {
    let mut bytes = configuration();
    bytes.truncate(9 + 9 + 7 + 7);
    let size = bytes.len() as u16;
    bytes[2..4].copy_from_slice(&size.to_le_bytes());
    bytes[4] = 1;
    bytes
}
pub(crate) fn hdlc_frame(payload: &[u8]) -> Vec<u8> {
    let mut crc = 0xffffu16;
    for &byte in payload {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0x8408 } else { 0 };
        }
    }
    let mut frame = vec![0x7e];
    for byte in payload.iter().copied().chain((!crc).to_le_bytes()) {
        if matches!(byte, 0x7e | 0x7d) { frame.extend([0x7d, byte ^ 0x20]); }
        else { frame.push(byte); }
    }
    frame.push(0x7e);
    frame
}
pub(crate) fn hdlc_payload(frame: &[u8]) -> Option<Vec<u8>> {
    if frame.len() < 5 || frame.first() != Some(&0x7e) || frame.last() != Some(&0x7e) {
        return None;
    }
    let mut decoded = Vec::with_capacity(frame.len());
    let mut escaped = false;
    for &byte in &frame[1..frame.len() - 1] {
        if escaped {
            decoded.push(byte ^ 0x20);
            escaped = false;
        } else if byte == 0x7d {
            escaped = true;
        } else {
            decoded.push(byte);
        }
    }
    if escaped || decoded.len() < 3 {
        return None;
    }
    let mut crc = 0xffffu16;
    for &byte in &decoded {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0x8408 } else { 0 };
        }
    }
    if crc != 0xf0b8 {
        return None;
    }
    decoded.truncate(decoded.len() - 2);
    Some(decoded)
}
/// Answers the first-stage loader queries sent by both supported iOS 6 builds.
pub fn loader_response(request: &[u8], loader_version: &str) -> Option<Vec<u8>> {
    let payload = hdlc_payload(request)?;
    let response: Vec<u8> = match payload.as_slice() {
        [7] => vec![8, 1, 1, 2, 0, 0, 0, 0],
        [12] => {
            let version = loader_version.as_bytes();
            let mut response = vec![13, version.len() as u8];
            response.extend(version);
            response
        }
        [20, 0xdd] => vec![20, 32, 0, 0, 0, 0],
        [15, _, _, _, _, high, low, data @ ..]
            if data.len() == usize::from(*high) << 8 | usize::from(*low) => vec![2],
        [5, ..] => vec![2],
        _ => return None,
    };
    Some(hdlc_frame(&response))
}

/// Second-stage programming uses raw SAH packets instead of the HDLC-framed
/// DLOAD protocol used by the first-stage loader.
#[derive(Clone, Default)]
pub struct Sah {
    phase: SahPhase,
    image: u32,
    offset: u32,
    remaining: u32,
    image_sizes: Vec<u32>,
    /// Body of a Hello longer than Trek's (see `modem_mdm9615`).
    hello: Option<[u32; 10]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SahPhase {
    #[default]
    HelloResponse,
    Data,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SahEvent {
    HelloResponse {
        version: u32,
        mode: u32,
        product: u32,
    },
    Data {
        image: u32,
        offset: u32,
        bytes: u32,
        image_size: u32,
    },
    Done {
        image: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SahError {
    InvalidHelloResponse,
    InvalidData,
    InvalidDone,
    MissingImage,
}

const SAH_OSBL_HEADER: usize = 40;
const SAH_MAX_CHUNK: u32 = 16 << 20;

fn sah_packet(command: u32, payload: &[u32]) -> Vec<u8> {
    let length = 8 + payload.len() * 4;
    let mut packet = Vec::with_capacity(length);
    packet.extend(command.to_le_bytes());
    packet.extend((length as u32).to_le_bytes());
    for word in payload {
        packet.extend(word.to_le_bytes());
    }
    packet
}

fn sah_word(packet: &[u8], offset: usize) -> Option<u32> {
    packet
        .get(offset..offset + 4)
        .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
}

impl Sah {
    /// Build the transfer plan from the same members CommCenter receives in
    /// Trek-personalized.zip. The retail programmer derives the OSBL size
    /// from its 40-byte Multi-Image header and leaves the AMSS member length
    /// unchanged.
    ///
    /// The OSBL reader keeps the header at `obj+8` and returns
    /// `imageSize = *(obj+0x18) + 40`. It overwrites `obj+0x18` with
    /// `memberSize - 40` when the header id is outside the accepted set, and
    /// otherwise leaves whatever the header read stored there, which is
    /// `header[4]`. For the shipped `Trek.Release.bbfw` the id is 11 and
    /// `header[4]` is 450600, so the whole 450640-byte member is transferred.
    pub fn from_members(osbl: Option<&[u8]>, amss: Option<&[u8]>) -> Self {
        let mut image_sizes = Vec::new();
        if let Some(osbl) = osbl.filter(|bytes| bytes.len() >= SAH_OSBL_HEADER) {
            let image_id = sah_word(osbl, 0).unwrap_or(0);
            let header_size = sah_word(osbl, 16).unwrap_or(0);
            let accepts_header_size = image_id <= 0xB
                && 1u32
                    .checked_shl(image_id)
                    .is_some_and(|bit| bit & 0xC04 != 0);
            let size = if accepts_header_size {
                header_size.wrapping_add(SAH_OSBL_HEADER as u32)
            } else {
                osbl.len() as u32
            };
            image_sizes.push(size);
        }
        if let Some(amss) = amss {
            image_sizes.push(amss.len() as u32);
        }
        Self {
            image_sizes,
            ..Self::default()
        }
    }

    /// A session with a known transfer plan and its own Hello body.
    pub fn with_hello(image_sizes: Vec<u32>, hello: [u32; 10]) -> Self {
        Self { image_sizes, hello: Some(hello), ..Self::default() }
    }

    pub fn has_images(&self) -> bool {
        !self.image_sizes.is_empty()
    }

    pub fn image_count(&self) -> usize {
        self.image_sizes.len()
    }

    /// True once every planned image has been acknowledged with a done
    /// response, which is when the programmed target reboots out of the
    /// download function.
    pub fn finished(&self) -> bool {
        self.image as usize >= self.image_sizes.len()
    }

    /// The programmer waits for the target to speak first. A 24-byte Hello
    /// with mode zero asks CommCenter to begin pending image transfer.
    pub fn hello(&self) -> Vec<u8> {
        self.hello.map_or_else(|| sah_packet(1, &[1, 1, 0, 0]), |body| sah_packet(1, &body))
    }

    fn read_data(&mut self, offset: u32, length: u32) -> Vec<u8> {
        self.offset = offset;
        self.remaining = length;
        sah_packet(3, &[0, offset, length])
    }

    fn begin_image(&mut self) -> Vec<u8> {
        let size = self.image_sizes[self.image as usize];
        self.read_data(0, size.min(SAH_MAX_CHUNK))
    }

    /// Consume one host packet and return the raw SAH packets to queue on the
    /// bulk-IN pipe. Raw image data may arrive in several writes.
    pub fn accept(&mut self, packet: &[u8]) -> Result<(SahEvent, Vec<Vec<u8>>), SahError> {
        match self.phase {
            SahPhase::HelloResponse => {
                if packet.len() != 48 || sah_word(packet, 0) != Some(2) || sah_word(packet, 4) != Some(48) {
                    return Err(SahError::InvalidHelloResponse);
                }
                let event = SahEvent::HelloResponse {
                    version: sah_word(packet, 8).ok_or(SahError::InvalidHelloResponse)?,
                    mode: sah_word(packet, 20).ok_or(SahError::InvalidHelloResponse)?,
                    product: sah_word(packet, 24).ok_or(SahError::InvalidHelloResponse)?,
                };
                if self.image as usize >= self.image_sizes.len() {
                    return Err(SahError::MissingImage);
                }
                self.phase = SahPhase::Data;
                Ok((event, vec![self.begin_image()]))
            }
            SahPhase::Data => {
                let bytes = u32::try_from(packet.len()).map_err(|_| SahError::InvalidData)?;
                if bytes == 0 || bytes > self.remaining {
                    return Err(SahError::InvalidData);
                }
                let offset = self.offset;
                self.offset = self.offset.checked_add(bytes).ok_or(SahError::InvalidData)?;
                self.remaining -= bytes;
                if self.remaining != 0 {
                    return Ok((
                        SahEvent::Data {
                            image: self.image,
                            offset,
                            bytes,
                            image_size: self.image_sizes[self.image as usize],
                        },
                        Vec::new(),
                    ));
                }
                let size = self.image_sizes[self.image as usize];
                let event = SahEvent::Data {
                    image: self.image,
                    offset,
                    bytes,
                    image_size: size,
                };
                if self.offset == size {
                    self.phase = SahPhase::Done;
                    Ok((event, vec![sah_packet(4, &[0, 0])]))
                } else {
                    let remaining = size - self.offset;
                    Ok((
                        event,
                        vec![self.read_data(self.offset, remaining.min(SAH_MAX_CHUNK))],
                    ))
                }
            }
            SahPhase::Done => {
                if packet.len() != 8 || sah_word(packet, 0) != Some(5) || sah_word(packet, 4) != Some(8) {
                    return Err(SahError::InvalidDone);
                }
                let image = self.image;
                self.image += 1;
                self.phase = SahPhase::HelloResponse;
                let mut packets = vec![sah_packet(6, &[0])];
                if (self.image as usize) < self.image_sizes.len() {
                    packets.push(self.hello());
                }
                Ok((SahEvent::Done { image }, packets))
            }
        }
    }
}
/// IOUSB interface pipe references index this interface's endpoints from one.
/// The default control pipe is shared by the device.
pub fn pipe_properties(interface: u8, pipe: u8) -> Option<[u64; 5]> {
    let configuration = configuration();
    let mut descriptors = configuration.as_slice();
    let mut selected = false;
    let mut ordinal = 0u8;
    while !descriptors.is_empty() {
        let (descriptor, rest) = descriptors.split_at(usize::from(descriptors[0]));
        descriptors = rest;
        match descriptor[1] {
            4 => {
                selected = descriptor[2] == interface;
                ordinal = 0;
                if selected && pipe == 0 {
                    return Some([3, 0, 0, 64, 0]);
                }
            }
            5 if selected => {
                ordinal += 1;
                if pipe == ordinal {
                    let address = descriptor[2];
                    let packet = u16::from_le_bytes([descriptor[4], descriptor[5]]);
                    return Some([
                        u64::from(address >> 7),
                        u64::from(address & 15),
                        u64::from(descriptor[3] & 3),
                        u64::from(packet),
                        u64::from(descriptor[6]),
                    ]);
                }
            }
            _ => {}
        }
    }
    None
}
// Revision string reported by DMS_GET_REV. The iOS 5 byte-for-byte replay
// keeps the bare "1.0.11" its session was recorded with (that session's
// lockdownd readback of BasebandVersion was empty). The iOS 6 builds use the
// retail "<version> MM/DD/YYYY HH:MM:SS" form: the iOS 5 amss-revision run
// answered "1.0.11 09/11/2011 12:00:28" and lockdownd published "1.0.11".
fn revision(build: &str) -> &'static str {
    match build {
        "10A403" => "3.0.04 08/15/2012 12:22:13",
        "10B329" => "3.4.03 02/13/2013 13:39:16",
        // iPhone4,1 5.1.1 (9B206) Trek-2.0.12.Release.bbfw amss.mbn (0xfca0a0)
        // and 5.0 (9A334) amss-revision recording. Kept behind
        // loader_stage_enabled() so the recorded iOS 5 byte-for-byte replay
        // stays on bare "1.0.11" when the switch is off.
        "9B206" if loader_stage_enabled() => "2.0.12 04/16/2012 23:04:27",
        "9A334" if loader_stage_enabled() => "1.0.11 09/11/2011 12:00:28",
        _ => "1.0.11",
    }
}
pub fn firmware_version(build: &str) -> &'static str {
    revision(build).split_ascii_whitespace().next().unwrap()
}
// True for the iOS 6 builds whose CommCenter parsers were reverse
// engineered for the QMI replies that differ from the iOS 5 session.
fn is_ios6(build: &str) -> bool {
    matches!(build, "10A403" | "10B329")
}
/// iOS 5.0 (9A334) and 5.1.1 (9B206) ask the same Apple BSP, WDS, WMS, UIM and
/// NAS messages as iOS 6 once QMI is up (default on; ALUMINA_IOS5_LOADER_STAGE=0
/// disables for the historical byte-for-byte no-SIM replay test).
fn shares_ios6_answers(build: &str) -> bool {
    is_ios6(build) || (matches!(build, "9A334" | "9B206") && loader_stage_enabled())
}
/// locationd drives the PDS service (QMI service 6) on every iOS version
/// this runtime boots, and every one of them resets the whole baseband
/// through CommCenter when a PDS reply is an error: CLQmiPdsManager::
/// handleResponse (9A334 0x14f4xx, 9B206 0x150b88, 10B329) logs "Qmi Error
/// Response" and calls triggerQmuxErrorRecovery as soon as the QMI error
/// code at +0x18 is non-zero, before it looks at the message id. On 9B206
/// the first PDS_RESET (0x0000) answered 0x5e produced exactly that
/// ("QMI Client (QMI-PDS) triggered Qmux recovery: Qmi Error Response" ->
/// "CL reset baseband!" x19 -> Setup.app abort loop, measured 2026-12-16).
fn has_locationd_pds(build: &str) -> bool {
    matches!(build, "9A334" | "9B206" | "10A403" | "10B329")
}
/// The SIM a real-device dump describes. A donor's com.apple.commcenter.plist
/// names the carrier bundle as MCC + MNC and carries the ICCID of the card
/// that was in the phone. No dump so far includes the IMSI, so its subscriber
/// part is derived from the ICCID: stable for one dump, and visibly not a
/// real subscriber number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sim {
    pub carrier: String, // CarrierBundleName, e.g. "46007" = MCC 460, MNC 07.
    iccid: Vec<u8>,      // EF.ICCID: BCD with swapped nibbles, 0xF padding.
    imsi: Vec<u8>,       // EF.IMSI: length byte, then BCD with swapped nibbles.
}

impl Sim {
    /// The synthetic test card: the ICCID of the ALUMINA_SIM_PRESENT
    /// experiment on the given carrier (MCC + MNC, see
    /// `settings::DEFAULT_SIM_CARRIER`), with a subscriber part that keeps
    /// the IMSI at fifteen digits. An unknown carrier falls back to the
    /// default.
    pub fn synthetic(carrier: &str) -> Self {
        let carrier = if crate::settings::valid_sim_carrier(carrier) { carrier } else { crate::settings::DEFAULT_SIM_CARRIER };
        let mut sim = Self {
            carrier: carrier.to_owned(),
            iccid: bcd(b"89860000000000000001", 0xf),
            imsi: Vec::new(),
        };
        let (mcc, mnc) = carrier.split_at(3);
        sim.imsi = imsi_file(mcc, mnc, &"1234567890"[..15 - carrier.len()]);
        sim
    }

    pub fn from_commcenter_plist(bytes: &[u8]) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        let root = crate::bplist::parse(bytes)?;
        let carrier = root.get("CarrierBundleName").and_then(crate::bplist::Value::as_str)
            .context("CarrierBundleName")?;
        anyhow::ensure!(
            (carrier.len() == 5 || carrier.len() == 6) && carrier.bytes().all(|b| b.is_ascii_digit()),
            "unexpected carrier bundle name {carrier:?}"
        );
        let iccid = root.get("ICCID").and_then(crate::bplist::Value::as_str).context("ICCID")?;
        let digits: Vec<u8> = iccid.bytes().filter(|b| b.is_ascii_digit()).collect();
        anyhow::ensure!((19..=20).contains(&digits.len()), "unexpected ICCID length {}", digits.len());
        let (mcc, mnc) = carrier.split_at(3);
        let mut sim = Self {
            carrier: carrier.to_owned(),
            iccid: bcd(&digits, 0xf),
            imsi: Vec::new(),
        };
        // The subscriber part is ten digits for a two-digit MNC and nine for
        // a three-digit one, so the IMSI always has fifteen digits.
        let subscriber: String = (0..15 - carrier.len())
            .map(|index| {
                let mix = digits.iter().enumerate().fold(0u32, |sum, (position, &digit)| sum + u32::from(digit) * (position as u32 + index as u32 + 1));
                char::from(b'0' + (mix % 10) as u8)
            })
            .collect();
        sim.imsi = imsi_file(mcc, mnc, &subscriber);
        Ok(sim)
    }

    pub fn iccid_digits(&self) -> String {
        digits(&self.iccid)
    }
    pub fn imsi_digits(&self) -> String {
        digits(&self.imsi[1..])
    }
}

/// BCD with the low nibble first, as SIM files store digits.
fn bcd(digits: &[u8], pad: u8) -> Vec<u8> {
    digits.chunks(2).map(|pair| (pair[0] & 0x0f) | ((pair.get(1).copied().unwrap_or(pad)) << 4)).collect()
}
/// EF.IMSI: a length byte, then MCC, MNC and subscriber digits as one BCD
/// stream with swapped nibbles.
fn imsi_file(mcc: &str, mnc: &str, subscriber: &str) -> Vec<u8> {
    let stream: Vec<u8> = format!("{mcc}{mnc}{subscriber}").bytes().collect();
    let mut file = vec![(stream.len() + 1) as u8 / 2];
    file.extend(bcd(&stream, 0xf));
    file
}
fn digits(bcd: &[u8]) -> String {
    bcd.iter().flat_map(|&byte| [(byte & 0x0f), (byte >> 4)]).filter_map(|nibble| (nibble < 10).then(|| char::from(b'0' + nibble))).collect()
}

// The network a card registers on. A real device camps on its home PLMN, so
// the virtual modem reports the SIM's carrier (MCC + MNC from the dump) as a
// UMTS cell with a strong signal. QMI NAS carries MCC and MNC as plain
// little-endian integers (libqmi reads guint16 and prints them as decimal),
// unlike the BCD of the SIM files above.
const HOME_LAC: u16 = 0x1234;
const HOME_CID: u32 = 0x0002_abcd;
const SIGNAL_RSSI: i8 = -57;
const SIGNAL_ECIO: i16 = -8;
// 10B329 CommCenter's nas::RadioInterface numbering differs from the stock
// QMI one: radio_if 4 is WCDMA and selects signalstrength::EURTrekGW (the
// GSM/WCDMA model); 5 lands on EURTrekC2K (CDMA2000), whose Inputs handler
// never accepts a UMTS RSSI. Measured r53 (model C2K with 5) and r56 (GW
// with 4, status bar bars drawn).
const RADIO_UMTS: u8 = 4;
impl Sim {
    fn plmn(&self) -> (u16, u16) {
        let mcc = self.carrier[..3].parse().unwrap_or(0);
        let mnc = self.carrier[3..].parse().unwrap_or(0);
        (mcc, mnc)
    }
    /// QMI NAS_GET_SERVING_SYSTEM / SERVING_SYSTEM indication TLVs:
    /// registered on the home network, CS and PS attached, one UMTS radio
    /// interface, not roaming, with the current PLMN and cell identity. The
    /// network description is left empty so the carrier bundle names the
    /// network.
    fn serving_system(&self) -> Vec<u8> {
        let (mcc, mnc) = self.plmn();
        let mut out = Vec::new();
        // Registration state 1 = registered, CS and PS attached, selected
        // network 2 = 3GPP, one radio interface (UMTS); roaming indicator
        // 0 = off (10B329 maps byte 1 of TLV 0x10 onto QMI_NAS_ROAMING).
        tlv(&mut out, 1, &[1, 1, 1, 2, 1, RADIO_UMTS]);
        tlv(&mut out, 0x10, &[1]);
        tlv(&mut out, 0x11, &[3, 5, 3, 4]);
        let mut plmn = mcc.to_le_bytes().to_vec();
        plmn.extend(mnc.to_le_bytes());
        plmn.push(0);
        tlv(&mut out, 0x12, &plmn);
        tlv(&mut out, 0x1d, &HOME_LAC.to_le_bytes());
        tlv(&mut out, 0x1e, &HOME_CID.to_le_bytes());
        out
    }
    /// QMI NAS_GET_HOME_NETWORK TLVs: the card's own network, named after
    /// its MCC + MNC as iOS names an unnamed carrier bundle.
    fn home_network(&self) -> Vec<u8> {
        let (mcc, mnc) = self.plmn();
        let mut out = Vec::new();
        let mut network = mcc.to_le_bytes().to_vec();
        network.extend(mnc.to_le_bytes());
        network.push(0);
        tlv(&mut out, 0x01, &network);
        tlv(&mut out, 0x12, &[1, u8::from(mnc >= 100)]);
        out
    }
    /// QMI NAS_GET_SYS_INFO / SYSTEM_INFO indication TLVs: WCDMA service
    /// available on the home PLMN. The MNC field is three characters; a
    /// two-digit code ends with 0xff (QMI nas_wcdma_sys_info_type_v01;
    /// CommCenter 10A405 0x1bcbc4 checks mnc[2] == 0xff).
    fn system_info(&self) -> Vec<u8> {
        let (mcc, _) = self.plmn();
        let mut out = Vec::new();
        tlv(&mut out, 0x13, &[2, 2, 1]);
        let mut wcdma = vec![1, 3, 1, 3, 1, 0, 1, 0, 1];
        wcdma.extend(HOME_LAC.to_le_bytes());
        wcdma.push(1);
        wcdma.extend(HOME_CID.to_le_bytes());
        wcdma.extend([0, 0, 0, 1]);
        wcdma.extend(format!("{mcc:03}").bytes());
        let mnc = &self.carrier[3..];
        let mut field = [0xffu8; 3];
        field[..mnc.len()].copy_from_slice(mnc.as_bytes());
        wcdma.extend(field);
        // hs_call_status_valid/status (2B) + hs_ind_valid/ind (2B) + psc_valid/psc (3B)
        // -> 26 + 7 = 33 bytes total (QMI nas_wcdma_sys_info_type_v01).
        // iOS 6 CommCenter (10A405 0x1dbcc8..0x1dbf40) requires remaining == 0 after
        // these 33 bytes or clears boost::optional::m_initialized and drops TLV 0x18.
        wcdma.extend([0; 7]);
        tlv(&mut out, 0x18, &wcdma);
        out
    }
    /// QMI NAS_CURRENT_PLMN_NAME_IND (0x0061) TLVs (0x11 SPN, 0x12 short,
    /// 0x13 long). Leaving the names empty matches `serving_system()`'s empty
    /// network description so iOS 6 CommCenter (`0x1bc3c4 -> 0x1bc6ec -> 0x1bc7ba`)
    /// composes the MCC/MNC operator name and lets the Carrier Bundle display it.
    pub(crate) fn current_plmn_name(&self) -> Vec<u8> {
        let mut out = Vec::new();
        tlv(&mut out, 0x11, &[0, 0]);
        tlv(&mut out, 0x12, &[0, 0, 0, 0]);
        tlv(&mut out, 0x13, &[0, 0, 0, 0]);
        out
    }
}
/// QMI NAS_GET_SIGNAL_STRENGTH TLVs: one UMTS measurement. The stock
/// TLVs (0x01 strength, 0x10 list) come first; 10B329 CommCenter's
/// handleNASGetSignalStrengthResp ignores them and reads Apple's TLV
/// 0x11 RssiList (u16 count, then {u8 |rssi| in dBm, u8 radio} per item;
/// decoded at 0x41647C/0x416514 as value = -rssi), 0x12 EcioListItem
/// and 0xa0 LinkQuality. Without 0x11 every Inputs object keeps the
/// default -113 dBm and the status bar stays at "no signal" (measured
/// r29-r33: the model getter returned 0xffffff8f on every SpringBoard
/// query; with 0x11 and radio_if 4 the model reads -57 and the bars are
/// drawn, r56).
fn signal_strength() -> Vec<u8> {
    let mut out = Vec::new();
    tlv(&mut out, 1, &[SIGNAL_RSSI as u8, RADIO_UMTS]);
    tlv(&mut out, 0x10, &[1, 0, SIGNAL_RSSI as u8, RADIO_UMTS]);
    tlv(&mut out, 0x11, &[1, 0, SIGNAL_RSSI.unsigned_abs(), RADIO_UMTS]);
    // TLV 0x12 EcioList (u16 count, then {u8 |ecio*2|, u8 radio_if}; decoded as
    // -0.5 * u8 at 10A405 0x40ead4 / 0x40dbc0). iPhone 5 UMTS signal bars use
    // RSCP = RSSI + EcIo.
    tlv(&mut out, 0x12, &[1, 0, SIGNAL_ECIO.unsigned_abs() as u8, RADIO_UMTS]);
    out
}
/// QMI NAS_GET_SIGNAL_INFO / SIGNAL_INFO indication TLV 0x13.
fn signal_info() -> Vec<u8> {
    let mut out = Vec::new();
    tlv(&mut out, 0x13, &[SIGNAL_RSSI as u8, SIGNAL_ECIO as u8, (SIGNAL_ECIO >> 8) as u8]);
    out
}
/// A QMI indication for the client that sent the request, on its own QMUX
/// link: same layout as a response with the 0x80 flag and message type 4.
fn indication(packet: &[u8], service: u8, msg: u16, body: &[u8]) -> Vec<u8> {
    let mut frame = vec![1, 0, 0, 0x80, service, packet[5], 4, 0, 0, 0, 0, 0, 0];
    frame.extend(body);
    let total = (frame.len() - 1) as u16;
    let body_length = body.len() as u16;
    frame[1..3].copy_from_slice(&total.to_le_bytes());
    frame[9..11].copy_from_slice(&msg.to_le_bytes());
    frame[11..13].copy_from_slice(&body_length.to_le_bytes());
    frame
}

// The card a launch presents: the active donor dump's, else the experiment's
// synthetic card when ALUMINA_SIM_PRESENT is set, else no card.
static SIM: std::sync::Mutex<Option<Sim>> = std::sync::Mutex::new(None);
pub fn set_sim(sim: Option<Sim>) {
    *SIM.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = sim;
}
/// The card a real-identity launch presents: the one its donor dump
/// describes in `records`, else the synthetic test card on `carrier` when
/// the dump has no commcenter.plist (older exports), else none for a
/// virtual identity.
pub fn sim_for_launch(real_identity: bool, records: Option<std::path::PathBuf>, carrier: &str) -> Option<Sim> {
    if !real_identity {
        return None;
    }
    let from_dump = records.as_ref().and_then(|records| {
        std::fs::read(records.join("private/var/root/Library/Lockdown/com.apple.commcenter.plist")).ok()
            .and_then(|bytes| Sim::from_commcenter_plist(&bytes).ok())
    });
    Some(from_dump.unwrap_or_else(|| Sim::synthetic(carrier)))
}
fn sim_card() -> Option<Sim> {
    SIM.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
        .or_else(|| std::env::var_os("ALUMINA_SIM_PRESENT").is_some().then(|| Sim::synthetic(crate::settings::DEFAULT_SIM_CARRIER)))
}
// QMI_UIM_GET_CARD_STATUS response TLV 0x10. 10B329 parses it in
// sub_34AC88/sub_34AD14/sub_34AE84/sub_34AF0C/sub_34B098 (10A403:
// sub_344C64/sub_344CF0/sub_344E60/sub_344EE8/sub_345074): four pairs of
// primary/secondary GW and 1x application indices, the slot count, one slot
// per slot count, then one application per application count.
//
// The empty-slot value is the recorded iOS 5 answer. The SIM-present
// experiment selects the primary GW application in slot 0 and reports one
// USIM application in state 0x07 (READY) with PIN1 and PIN2 in state 0x03
// (disabled). CommCenter's GW controller then dispatches the ready event
// (10B329 sub_33EA5C) instead of the detected event (sub_33EA28); its "All
// ready!" aggregation also requires the UIM file-status keys, which is what
// the experiment is meant to observe next.
fn card_status(sim_present: bool) -> Vec<u8> {
    if sim_present {
        Vec::from([
            0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, // GW 0/0; 1x and secondary invalid.
            0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01, // One present slot, one application.
            0x02, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, // USIM, READY, no personalization, no AID.
            0x00, 0x03, 0x03, 0x0a, 0x03, 0x03, 0x0a, // UPIN off; PIN1/PIN2 disabled.
        ])
    } else {
        let mut status = vec![0xff; 8]; // No provisioning application is selected.
        status.extend([1, 0, 0, 0, 0, 0, 0]); // One empty slot, zero applications.
        status
    }
}
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn enable() {
    ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

// EF contents of the card: ICCID and IMSI come from the SIM, GID1/GID2 are
// synthetic test values no carrier bundle keys on, and every other file
// CommCenter reads is two zero bytes.
fn uim_file(file_id: u16, sim: Option<&Sim>) -> Vec<u8> {
    match (file_id, sim) {
        (0x6f3e, _) => vec![0x01, 0x02, 0x03, 0x04], // EF.GID1
        (0x6f3f, _) => vec![0x05, 0x06, 0x07, 0x08], // EF.GID2
        (0x6f07 | 0x6f40, Some(sim)) => sim.imsi.clone(), // EF.IMSI
        (0x2fe2, Some(sim)) => sim.iccid.clone(), // EF.ICCID
        (_, Some(_)) => vec![0, 0],
        (_, None) => Vec::new(),
    }
}
// QMI_UIM_GET_FILE_ATTRIBUTES reply TLV 0x11 as 10B329 parses it in
// sub_344F98/sub_344FFC/sub_345064: file_size:u16, file_id:u16,
// file_type:u8, record_size:u16, record_count:u16, five {logic:u8,
// attributes:u16} access conditions, then a u16-length raw-data array.
// A record size of 0 makes sub_338138 read the file transparently.
fn uim_file_attributes(file_id: u16, size: usize) -> Vec<u8> {
    let mut attributes = Vec::new();
    attributes.extend((size as u16).to_le_bytes());
    attributes.extend(file_id.to_le_bytes());
    attributes.push(0); // File type: transparent.
    attributes.extend([0; 4]); // Record size and record count.
    for _ in 0..5 {
        attributes.push(0); // Security attribute logic: always.
        attributes.extend([0; 2]); // Security attributes.
    }
    attributes.extend([0; 2]); // Raw data: empty.
    attributes
}
// The File TLV (0x02) shared by the attribute and read requests: a file id
// followed by a byte-counted path.
fn uim_file_id(field: Option<&[u8]>) -> Option<u16> {
    let field = field?;
    let id = u16::from_le_bytes([*field.first()?, *field.get(1)?]);
    let path_length = *field.get(2)? as usize;
    field.get(3..3 + path_length)?;
    Some(id)
}
pub fn enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = TEST_SWITCH.get() { return enabled; }
    ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}
#[cfg(test)]
thread_local! {
    /// The switch as one test sees it; tests share the process-wide flag.
    static TEST_SWITCH: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
#[cfg(test)]
pub(crate) struct TestSwitch(Option<bool>);
#[cfg(test)]
impl Drop for TestSwitch {
    fn drop(&mut self) { TEST_SWITCH.set(self.0); }
}
#[cfg(test)]
pub(crate) fn test_switch(enabled: bool) -> TestSwitch { TestSwitch(TEST_SWITCH.replace(Some(enabled))) }

#[derive(Clone, Default)]
pub struct Qmi {
    // Every USB interface is its own QMUX link with an independent CTL
    // client-id space. CommCenter opens interfaces 3, 5, 7 and 9 and
    // locationd opens interface 11, so one shared (service, client) table
    // handed locationd the client id CommCenter owned on another link.
    clients: std::collections::BTreeSet<(u8, u8, u8)>,
    operating_mode: u8,
    card_event_masks: std::collections::BTreeMap<(u8, u8), u32>,
    registrations: std::collections::BTreeMap<(u8, u8, u8, u16, u8), Vec<u8>>,
    ip_families: std::collections::BTreeMap<(u8, u8), u8>,
    // Unsolicited frames the virtual baseband owes a guest. Each entry is
    // (interface, frame) and is handed to the USB bulk-in queue by the host
    // on the next scheduler pass, so the guest sees it arrive after the
    // control write that produced it has completed.
    indications: std::collections::VecDeque<(u8, Vec<u8>)>,
}
const SERVICES: &[u8] = &[
    0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 0xe0, 0xe1, 0xe2, 0xe4,
];

fn tlv(out: &mut Vec<u8>, kind: u8, value: &[u8]) {
    out.push(kind);
    out.extend((value.len() as u16).to_le_bytes());
    out.extend(value);
}

impl Qmi {
    pub fn respond(&mut self, interface: u8, packet: &[u8], build: &str) -> Option<Vec<u8>> {
        let sim = sim_card();
        self.respond_with(interface, packet, build, sim.as_ref())
    }

    fn respond_with(
        &mut self,
        interface: u8,
        packet: &[u8],
        build: &str,
        sim: Option<&Sim>,
    ) -> Option<Vec<u8>> {
        let sim_present = sim.is_some();
        if packet.len() < 12
            || packet[0] != 1
            || packet[3] != 0
            || packet[6] != 0
            || u16::from_le_bytes([packet[1], packet[2]]) as usize + 1 != packet.len()
        {
            return None;
        }
        let service = packet[4];
        let offset = if service == 0 { 8 } else { 9 };
        let header = packet.get(..offset + 4)?;
        let msg = u16::from_le_bytes([header[offset], header[offset + 1]]);
        let mut body = &packet[header.len()..];
        if body.len() != u16::from_le_bytes([header[offset + 2], header[offset + 3]]) as usize {
            return None;
        }
        let mut fields = std::collections::BTreeMap::new();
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
        match (service, msg) {
            // QMI_CTL_SET_INSTANCE_ID. The response carries the link id the
            // caller asked for.
            (0, 0x20) => {
                if let Some(instance) = fields.get(&1).copied() {
                    tlv(&mut extra, 1, instance);
                }
            }
            (0, 0x27) => {
                // QMI_CTL_SYNC only realigns the control state of the link
                // it arrives on. The recorded iOS 5 session relied on this
                // reply clearing the whole table, so that behaviour is kept
                // for every build whose reply bytes must stay identical.
                if shares_ios6_answers(build) {
                    self.clients.retain(|&(link, _, _)| link != interface);
                    self.card_event_masks.retain(|&(link, _), _| link != interface);
                    self.registrations.retain(|&(link, _, _, _, _), _| link != interface);
                    self.ip_families.retain(|&(link, _), _| link != interface);
                } else {
                    *self = Self::default();
                }
            }
            (0, 0x21) => {
                let mut versions = vec![SERVICES.len() as u8];
                for &s in SERVICES {
                    versions.extend([s, 1, 0, 0, 0]);
                }
                tlv(&mut extra, 1, &versions);
            }
            (0, 0x22) => match fields.get(&1).copied() {
                Some(&[s]) if s != 0 && SERVICES.contains(&s) => {
                    if let Some(cid) = (1..=254).find(|&cid| self.clients.insert((interface, s, cid))) {
                        tlv(&mut extra, 1, &[s, cid]);
                    } else {
                        error = 5;
                    }
                }
                _ => error = 31,
            },
            (0, 0x23) => match fields.get(&1).copied() {
                Some(&[s, c]) if self.clients.remove(&(interface, s, c)) => {
                    self.registrations
                        .retain(|&(link, service, client, _, _), _| (link, service, client) != (interface, s, c));
                    if s == 11 {
                        self.card_event_masks.remove(&(interface, c));
                    }
                    if s == 4 {
                        self.ip_families.remove(&(interface, c));
                    }
                    tlv(&mut extra, 1, &[s, c])
                }
                _ => error = 7,
            },
            (0, 0x26) => match (fields.get(&1).copied(), fields.get(&0x10).copied()) {
                (Some(&[0..=1]), Some(&[protocol @ 1..=2, 0])) => {
                    tlv(&mut extra, 0x10, &[protocol, 0]);
                }
                _ => error = 48,
            },
            // QMI_CTL_SET_EVENT, SET_POWER_SAVE_CONFIG and SET_POWER_SAVE_MODE
            // only carry a result code. iOS 6 CommCenter sends the power save
            // mode request during its control handshake and abandons the whole
            // transport when it is refused.
            (0, 0x28 | 0x29 | 0x2a) => {}
            // QMI_CTL_GET_POWER_SAVE_MODE. The virtual modem never sleeps.
            (0, 0x2b) => tlv(&mut extra, 1, &[0]),
            (s, _) if s != 0 && !self.clients.contains(&(interface, s, packet[5])) => error = 7,
            (2, 0x23) => tlv(&mut extra, 1, revision(build).as_bytes()),
            // DMS_GET_TIME. The virtual board has no clock of its own, so it
            // reports a fixed restore-time timestamp.
            (2, 0x2f) => tlv(&mut extra, 1, &[0xdc, 0x07, 1, 1, 0, 0, 0]),
            // Apple's vendor DMS NV-item read. The request carries the item id
            // in TLV 0x01. CommCenter's reply handler (10B329 sub_120710) first
            // takes isError(), then reads TLV 0x01 as the NV status and only a
            // zero status lets it read the byte in TLV 0x10. A reply with no
            // TLV 0x01 crashes it inside Tlv::Reader::getDWord, which is what
            // iOS 6.1.3 did on an ack without data.
            (2, 0x5557) => match fields.get(&1).and_then(|v| <[u8; 4]>::try_from(*v).ok()) {
                Some(_) => {
                    tlv(&mut extra, 1, &[0; 4]);
                    // Items 6, 818, 1018, 3851, 58001 and 58002 are stored as
                    // Tx/Rx diversity capability bytes. This board has a single
                    // receive chain, so every capability byte is zero.
                    tlv(&mut extra, 0x10, &[0]);
                }
                None => error = 31,
            },
            (2, 0x44) => tlv(&mut extra, 1, &[2]),
            // Apple bsp 0x7701 and 0x7702 are both delivered to the same
            // CommCenter handler (sub_143DE0 -> sub_143ED8 on 10B329, measured
            // in candidate 163: the txid=2 reply of 0x7702 reached sub_143ED8
            // with only TLV 0x02 and tripped "Processing Temperature Report
            // Failed"). The handler reads three arrays of 4-byte entries (TLV
            // 0x11/0x12/0x13) and requires equal lengths. One zero entry each
            // means "no sensors".
            (0xe2, 0x7701 | 0x7702) if shares_ios6_answers(build) => {
                tlv(&mut extra, 0x11, &[0; 4]);
                tlv(&mut extra, 0x12, &[0; 4]);
                tlv(&mut extra, 0x13, &[0; 4]);
            }
            // Apple BSP postponement / activation queries (10B329 CommCenter
            // sub_2A0A9C "Asking baseband for postponement state"). An error
            // reply to 0xB003 takes the "Ticket rejected" path and lockdownd
            // then reports BasebandStatus = BBRejectedTicket (measured in
            // candidate 169); a missing TLV 0x03 trips __TUAssertTrigger.
            // TLV 0x03 is {activation state u16, result u8, flag u8}. Word 0
            // is the retail "activated" exit: sub_202AF4 maps it to status 4
            // (Activated) and lockdownd reports BBInfoAvailable. Word 1 is
            // the not-activated ticket branch (N94 has no ticket, and its
            // radio type 2 keeps the +170 "go online" shortcut off, so it
            // ends in Error 5, measured in candidate 170); Word >= 2 is
            // MEIDNotProvisioned (measured in candidate 171). Byte 2 is the
            // result the handler expects (Byte | 2 == 2). 0xB001 and 0xB002
            // share the handler; 0xB001 additionally wants the chip id and
            // serial number in TLV 0x01 (8 bytes).
            (0xe2, 0xb001 | 0xb002 | 0xb003) if shares_ios6_answers(build) => {
                tlv(&mut extra, 0x03, &[0, 0, 2, 0]);
                if msg == 0xb001 {
                    tlv(&mut extra, 0x01, &[0x53, 0x4e, 0x30, 0x31, 0x41, 0x4c, 0x55, 0x4d]);
                }
                // TLV 0x11 is the IMSI (8 BCD bytes, EF.IMSI without the
                // length byte) the baseband was activated with. The 0xB003
                // handler stores it and the activation model only proceeds
                // past "Activated" when the field is present.
                if msg == 0xb003 {
                    if let Some(sim) = sim {
                        tlv(&mut extra, 0x11, &sim.imsi[1..9]);
                    }
                }
            }
            // DMS_UIM_GET_ICCID reads TLV 0x01 as the ASCII digits; the dump
            // has no MSISDN, so that query keeps the empty-slot answer.
            (2, 0x3c) => match sim {
                Some(sim) => tlv(&mut extra, 1, sim.iccid_digits().as_bytes()),
                None => error = 102,
            },
            (2, 0x24) => error = 102,
            (2, 0x25) => error = 74, // This virtual board has no factory equipment identifiers.
            (2, 0x30) => error = 16, // No provisioned CDMA PRL.
            (2, 0x2d) => tlv(&mut extra, 1, &[self.operating_mode]),
            (2, 0x2e) => match fields.get(&1).copied() {
                Some(&[m @ (0 | 1 | 3 | 5 | 6 | 7)]) => {
                    self.operating_mode = m;
                    // The reply alone does not advance CommCenter's model
                    // (10B329 sub_FAB88 only logs a result-0 response, measured
                    // in candidate 168: dms_set_mode_resp hit with r3=0 and the
                    // model stayed idle). The state machine advances in
                    // sub_FAD14, reached from (a) the DMS EVENT_REPORT
                    // indication (sub_F3630 reads TLV 0x14) or (b) a
                    // NO_EFFECT reply carrying the current mode in TLV 0x10.
                    // The virtual modem is already in the requested mode, so
                    // NO_EFFECT (0x1A) is the truthful answer and takes path
                    // (b). Path (a) is still queued for the stock reader.
                    if shares_ios6_answers(build) {
                        error = 0x1A;
                        tlv(&mut extra, 0x10, &[m]);
                        // Same QMUX layout as a response: marker, length, 0,
                        // 0x80 flag, service, client id, message type (4 =
                        // indication), transaction id 0, reserved 0, message
                        // id, body length.
                        let mut indication = vec![1, 0, 0, 0x80, service, packet[5], 4, 0, 0, 0x10, 0, 0, 0];
                        tlv(&mut indication, 0x14, &[m]);
                        let total = (indication.len() - 1) as u16;
                        let body_length = (indication.len() - 13) as u16;
                        indication[1..3].copy_from_slice(&total.to_le_bytes());
                        indication[11..13].copy_from_slice(&body_length.to_le_bytes());
                        self.indications.push_back((interface, indication));
                    }
                }
                _ => error = 48,
            },
            (11, 0x2e) => match fields.get(&1).and_then(|v| <[u8; 4]>::try_from(*v).ok()) {
                Some(mask) => {
                    let supported = u32::from_le_bytes(mask) & 1;
                    self.card_event_masks.insert((interface, packet[5]), supported);
                    tlv(&mut extra, 0x10, &supported.to_le_bytes());
                }
                None => error = 48,
            },
            // With a card the NAS answers the registration queries of iOS 6
            // CommCenter with the home network (see Sim's builders). Without a
            // card the recorded answers stay: not registered, no signal.
            (3, 0x24 | 0x25 | 0x4d | 0x4f | 0x34) if shares_ios6_answers(build) && sim.is_some() => {
                let sim = sim.unwrap();
                extra.extend(match msg {
                    0x24 => sim.serving_system(),
                    0x25 => sim.home_network(),
                    0x4d => sim.system_info(),
                    0x4f => signal_info(),
                    _ => {
                        let mut preference = Vec::new();
                        tlv(&mut preference, 0x10, &[0]);
                        tlv(&mut preference, 0x11, &6u16.to_le_bytes());
                        tlv(&mut preference, 0x12, &((1u64 << 25) | (1 << 27) | (1 << 28) | (1 << 32) | (1 << 36) | (1 << 37)).to_le_bytes());
                        tlv(&mut preference, 0x16, &[0]);
                        tlv(&mut preference, 0x18, &3u32.to_le_bytes());
                        preference
                    }
                });
            }
            // NAS_GET_PLMN_MODE_BIT (10B329 nas::GetPlmnModeBit): the handler
            // reads one byte; a normal card's EF.AD leaves it clear.
            (3, 0x3b) if shares_ios6_answers(build) && sim.is_some() => tlv(&mut extra, 1, &[0]),
            (3, 0x20) if shares_ios6_answers(build) && sim.is_some() => extra.extend(signal_strength()),
            (3, 0x24) => tlv(&mut extra, 1, &[0, 2, 2, 0, 0]),
            (3, 0x20) => error = 13,
            (3, 0x31) => tlv(&mut extra, 1, &[0]),
            // The replies below are what iOS 6 CommCenter parses. The
            // recorded iOS 5 session reached NotInserted with the generic
            // "unsupported" answer for the same messages, so iOS 5 builds keep
            // that answer and the byte-for-byte replay continues to hold.
            (3, 0x2c) if shares_ios6_answers(build) => {
                // NAS_GET_ACCOLC. CommCenter's handler (10B329 sub_121EA4)
                // reads TLV 0x01 as a byte without checking for its presence,
                // so a bare success would crash it the same way the empty
                // 0x5557 reply did. One receive chain: access class 0.
                tlv(&mut extra, 1, &[0]);
            }
            (1, 0x0001 | 0x004d) | (5, 0x0032 | 0x0038 | 0x0039 | 0x003a) if shares_ios6_answers(build) => {}
            // PDS (service 6) is owned by locationd through the dedicated
            // "loc" interface (interface 11 on N94). 0x0000 is QMI_PDS_RESET:
            // locationd's CLQmiPdsManager::sendReset arms a reset timer and,
            // when the reply is not a success, "PDS reset timed out" runs
            // CLQmiMuxManager::triggerQmuxErrorRecovery("locationd qmux PDS
            // reset"), which makes CommCenter reset the whole baseband.
            // 0x0036 and 0xaa07 follow the reset on the same client and also
            // only need a result.
            // 0x0001 is QMI_PDS_SET_EVENT_REPORT (sendSetEventReport). Its
            // error reply is accepted while locationd is in its initial
            // state, but once the state machine has advanced (state 2, after
            // the 0x0049 success) the same 0x5e takes the fatal "Qmi Error
            // Response" path (measured in candidate 166: handleError at
            // 54.223 s with lr=0x18749d, right after the 6/0x0001 reply).
            // The remaining PDS requests locationd issues on its idle
            // no-GPS client (0x0027, 0x0021, 0x0031, 0x002d, 0x002c, 0x0057,
            // 0x0040, 0x002b, 0x003f, 0x005f) are acknowledged with a bare
            // success. In candidates 166/167 every one of them was answered
            // 0x5e, and once the manager reached state 2 the next error reply
            // took the fatal "Qmi Error Response" path. Which of these
            // handlers read a mandatory TLV is still being checked against
            // the 10B329 binary; the result-only reply is the first
            // discriminator and a missing-TLV failure shows up as
            // "mandatory TLV unavailable" in the locationd trace.
            (6, 0x0000 | 0x0001 | 0x0036 | 0xaa07 | 0x0027 | 0x0021 | 0x0031 | 0x002d | 0x002c | 0x0057 | 0x0040 | 0x002b | 0x003f | 0x005f) if has_locationd_pds(build) => {}
            // PDS_GET_GPS_SERVICE_STATE. locationd's CLQmiPdsManager::
            // handleResponse treats any error reply to 0x0049 outside its
            // whitelist as a fatal "Qmi Error Response" and resets the radio
            // (measured in candidate 164: the 0x5e reply caused the CommCenter
            // teardown). Reply success with the mandatory TLV 0x01
            // {enabled = 0, tracking state = 0} = GPS disabled.
            (6, 0x49 | 0x20) if has_locationd_pds(build) => tlv(&mut extra, 1, &[0, 0]),
            (2, 1) | (3, 2 | 3) | (9, 3) | (5, 1) => {
                // Each newly enabled NAS report is answered with one
                // indication carrying the current state, as a modem does when
                // a client registers for it. A registration that only repeats
                // the previous mask sends nothing, so repeated registrations
                // cannot turn into a notification storm.
                let mut reports = Vec::new();
                let mut changed = false;
                for (&kind, &value) in &fields {
                    let previous = self.registrations
                        .insert((interface, service, packet[5], msg, kind), value.to_vec());
                    let newly_set = previous.as_ref().is_none_or(|old| old != value);
                    changed |= newly_set;
                    if service == 3 && shares_ios6_answers(build) && value.first() == Some(&1) && newly_set
                    {
                        match (msg, kind) {
                            (3, 0x13) => reports.push(0x24),
                            (3, 0x18) => reports.push(0x4e),
                            (3, 0x19) => reports.push(0x51),
                            (3, 0x1e) => reports.push(0x61),
                            // NAS_SET_EVENT_REPORT (msg 2): 10B329 CommCenter
                            // enables the signal strength report with TLV 0x13
                            // (its IndicationRegister TLV map), the stock
                            // QMI mask is 0x10. A modem answers with one
                            // QMI_NAS_EVENT_REPORT indication (0x10) carrying
                            // the current strength in the stock report TLVs
                            // (0x18 GSM RSSI, 0x19 WCDMA RSSI + ECIO), which
                            // handleNASEventReportInd_sync parses; the
                            // registration::signalstrength model is driven by
                            // this indication, not by the polled 0x20 replies.
                            (2, 0x10 | 0x13) => reports.push(0x10),
                            // iOS 5 (9A334 / 9B206) CommCenter also enables TLV 0x12
                            // (RegRejectIndicator) on NAS_SET_EVENT_REPORT.
                            (2, 0x12) if matches!(build, "9A334" | "9B206") && loader_stage_enabled() => reports.push(0x10),
                            _ => {}
                        }
                    }
                }
                // The serving system indication is not gated by a mask on
                // 10B329 CommCenter: its IndicationRegister only enables the
                // PLMN mode bit, network time and frequency hints
                // (10B329 Request<3> TLV map), so the current serving system
                // is reported once per changed registration, as a modem does
                // when registration completes after the client registered.
                if msg == 3 && service == 3 && shares_ios6_answers(build) && sim.is_some() && changed && !reports.contains(&0x24) {
                    reports.insert(0, 0x24);
                }
                // A card launch never asks the modem to go online (that
                // request belongs to the no-card bring-up), so the
                // registration model keeps fBasebandOnline clear and drops
                // every serving-system query. A real modem announces its mode
                // through the DMS EVENT_REPORT indication when the client
                // enables the operating-mode report; the virtual modem is
                // online from the start and reports that once.
                if service == 2 && msg == 1 && shares_ios6_answers(build) && sim.is_some()
                    && fields.get(&0x14).is_some_and(|value| value.first() == Some(&1))
                    && changed
                {
                    self.indications.push_back((interface, indication(packet, 2, 0x10, &[0x14, 1, 0, 0])));
                }
                if let Some(sim) = sim {
                    for msg in reports {
                        let body = match msg {
                            0x24 => sim.serving_system(),
                            0x4e => sim.system_info(),
                            0x51 => signal_info(),
                            0x61 => sim.current_plmn_name(),
                            0x10 => {
                                // QMI_NAS_EVENT_REPORT_IND signal strength report.
                                // 10A405/10B329 CommCenter decodes TLV 0x13 as
                                // {u8 |rssi|, u8 radio} -> -(double)u8 (0x40ebb0)
                                // and TLV 0x14 as {u8 |ecio*2|, u8 radio} -> -0.5 * u8
                                // (0x40ead4); stock 0x19/0x1a are kept alongside.
                                let mut body = Vec::new();
                                tlv(&mut body, 0x13, &[SIGNAL_RSSI.unsigned_abs(), RADIO_UMTS]);
                                tlv(&mut body, 0x14, &[SIGNAL_ECIO.unsigned_abs() as u8, RADIO_UMTS]);
                                tlv(&mut body, 0x19, &[SIGNAL_RSSI as u8]);
                                tlv(&mut body, 0x1a, &SIGNAL_ECIO.to_le_bytes());
                                body
                            }
                            _ => Vec::new(),
                        };
                        self.indications.push_back((interface, indication(packet, 3, msg, &body)));
                    }
                }
            }
            (4, 0x2a) => match fields.get(&1).copied() {
                Some(&[family @ (4 | 6)]) => {
                    self.ip_families.insert((interface, packet[5]), family);
                }
                _ => error = 48,
            },
            // SIM-present experiment: the UIM answers the stock controller
            // needs on its way to "All ready!". Both callbacks require the
            // CardResult TLV 0x10 with SW1 0x90; Read Transparent then needs
            // ReadResult TLV 0x11 (u16 length + bytes, read by sub_2CEC50)
            // and Get File Attributes the layout built above. The request's
            // Read Information TLV carries offset 0 and length 0, so the whole
            // file is returned.
            (11, 0x2a) if shares_ios6_answers(build) && sim_present => {}
            (11, 0x24) if shares_ios6_answers(build) && sim_present => match uim_file_id(fields.get(&2).copied()) {
                Some(id) => {
                    tlv(&mut extra, 0x10, &[0x90, 0x00]);
                    tlv(&mut extra, 0x11, &uim_file_attributes(id, uim_file(id, sim).len()));
                }
                None => error = 48,
            },
            (11, 0x20) if shares_ios6_answers(build) && sim_present => match uim_file_id(fields.get(&2).copied()) {
                Some(id) => {
                      let data = uim_file(id, sim);
                    let mut result = (data.len() as u16).to_le_bytes().to_vec();
                    result.extend(data);
                    tlv(&mut extra, 0x10, &[0x90, 0x00]);
                    tlv(&mut extra, 0x11, &result);
                }
                None => error = 48,
            },
            (11, 0x2f) => {
                tlv(&mut extra, 0x10, &card_status(sim_present));
            }
            _ => {
                eprintln!("bb-qmi unsupported service={service:#x} msg={msg:#x}");
                error = 0x5e;
            }
        }
        let mut response = header.to_vec();
        response[3] = 0x80;
        // QMIParser (iOS 6 ATCS, QMI_CTL excluded) reads byte 6 as the message
        // type: 0 = request, 2 = response, 4 = indication, and QMux::handleReadData
        // drops anything else as "Unknown message type" (measured in candidate
        // 160: hdr+8 == 0 for every PDS reply while locationd's own requests carry
        // byte 6 == 0). The iOS 5 baseband recording also uses 2 for service
        // responses. Byte 7..8 is the transaction id and is echoed from the
        // request. QMI_CTL keeps {flags, txid, msgid, length} with 0x01 marking a
        // response.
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

    /// Drains the unsolicited frames queued by [Self::respond].
    pub fn take_indications(&mut self) -> Vec<(u8, Vec<u8>)> {
        self.indications.drain(..).collect()
    }
    pub fn has_indications(&self) -> bool {
        !self.indications.is_empty()
    }
    pub(crate) fn has_client(&self, interface: u8, service: u8, client: u8) -> bool {
        self.clients.contains(&(interface, service, client))
    }
    pub(crate) fn push_indication(&mut self, interface: u8, frame: Vec<u8>) {
        self.indications.push_back((interface, frame));
    }
    /// Builds `QMI_NAS_SYS_INFO_IND` (0x004e) and `QMI_NAS_CURRENT_PLMN_NAME_IND`
    /// (0x0061) frames for NAS clients on `interface` that registered for
    /// SysInfoEvents (TLV 0x18 = 1) / CurrentPlmnNameEvent (TLV 0x1e = 1), used
    /// when MDM9615 transitions to ONLINE over USB DMS while NAS sits on H5 UART.
    /// `self.registrations` is a `BTreeMap` and `0x18 < 0x1e`, so 0x004e always
    /// precedes 0x0061 and populates MCC/MNC before the name indication runs.
    pub(crate) fn online_nas_indications(&self, interface: u8, build: &str) -> Vec<Vec<u8>> {
        if !shares_ios6_answers(build) {
            return Vec::new();
        }
        let Some(sim) = sim_card() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (&(iface, service, cid, msg, kind), value) in &self.registrations {
            if iface == interface && service == 3 && msg == 3 && value.first() == Some(&1) {
                let dummy_req = [1, 0, 0, 0, 3, cid];
                match kind {
                    0x18 => out.push(indication(&dummy_req, 3, 0x4e, &sim.system_info())),
                    0x1e => out.push(indication(&dummy_req, 3, 0x61, &sim.current_plmn_name())),
                    _ => {}
                }
            }
        }
        out
    }
}
#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    #[test]
    fn the_ios5_firmware_package_is_a_store_only_zip_of_the_trek_members() {
        let zip = crate::pack::store_zip(&[("osbl.mbn", b"\x10\x00\x00\x00OSBL"), ("Options.plist", b"")]);
        let end = zip.len() - 22;
        assert_eq!(&zip[end..end + 4], b"PK\x05\x06", "end-of-central-directory record last");
        assert_eq!(&zip[end + 8..end + 12], &[2u8, 0, 2, 0], "two entries on this disk and in total");
        let osbl = 0;
        assert_eq!(&zip[osbl..osbl + 4], b"PK\x03\x04");
        assert_eq!(&zip[osbl + 8..osbl + 10], &0u16.to_le_bytes(), "stored, not deflated");
        assert_eq!(&zip[osbl + 18..osbl + 26], &[8, 0, 0, 0, 8, 0, 0, 0], "eight-byte body, stored");
        assert_eq!(&zip[osbl + 26..osbl + 28], &8u16.to_le_bytes(), "name length");
        assert_eq!(&zip[osbl + 30..osbl + 38], b"osbl.mbn");
        assert_eq!(&zip[osbl + 38..osbl + 46], b"\x10\x00\x00\x00OSBL");
        // CRC-32 of the nine-byte check value sits where every reader expects it.
        assert_eq!(&crate::pack::store_zip(&[("x", b"123456789")])[14..18], &0xCBF4_3926u32.to_le_bytes());
        // The iOS 5.1.1 radio boot image is not a multi-image header the OSBL
        // reader accepts (id 16), so the whole member is transferred.
        let mut member = [0u8; 64];
        member[..40].copy_from_slice(&[0x10, 0, 0, 0, 0x58, 0xf2, 0, 0, 0x68, 0xf2, 0, 0, 0x98, 0x60, 0, 0, 6, 6, 0, 0, 0xa0, 0x60, 2, 0x20, 0xf0, 0x6a, 2, 0x20, 0xcd, 0xcd, 0xcd, 0xcd, 0xf0, 0x6a, 2, 0x20, 0xc0, 0xfe, 3, 0x20]);
        assert_eq!(crate::modem_usb::Sah::from_members(Some(&member), None).image_sizes, vec![64]);
    }


    use super::*;
    #[test]
    fn dms_revision_uses_the_format_consumed_by_commcenter() {
        set_loader_stage(Some(false));
        let mut modem = Qmi::default();
        let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,2];
        let get = [1,12,0,0,2,1,0,2,0,0x23,0,0,0];
        assert!(modem.respond(0, &get, "9A334").unwrap().ends_with(&[1,0,7,0]));
        assert!(modem.respond(0, &allocate, "9A334").unwrap().ends_with(&[1,2,0,2,1]));
        let reply = modem.respond(0, &get, "9A334").unwrap();
        assert_eq!(reply[7..11], get[7..11]);
        assert_eq!(reply[3],0x80);
        // The bare version is what the stock iOS 5 session was answered with when the switch is off.
        assert_eq!(std::str::from_utf8(&reply[23..]).unwrap(), "1.0.11");
        set_loader_stage(None);
        // iOS 5 (default) & iOS 6 use the retail "<version> MM/DD/YYYY HH:MM:SS" form: the
        // iOS 5 amss-revision run answered "1.0.11 09/11/2011 12:00:28" and
        // lockdownd published "1.0.11", while the bare-version session above
        // left lockdownd's BasebandVersion empty.
        for (build, version) in [
            ("9A334", "1.0.11 09/11/2011 12:00:28"),
            ("9B206", "2.0.12 04/16/2012 23:04:27"),
            ("10A403", "3.0.04 08/15/2012 12:22:13"),
            ("10B329", "3.4.03 02/13/2013 13:39:16"),
        ] {
            let reply = modem.respond(0, &get, build).unwrap();
            assert_eq!(std::str::from_utf8(&reply[23..]).unwrap(), version);
            assert_eq!(firmware_version(build), version.split_ascii_whitespace().next().unwrap());
        }
        assert_eq!(usize::from(u16::from_le_bytes([reply[1],reply[2]]))+1,reply.len());
    }
    #[test]
    fn card_status_matches_the_recorded_empty_slot_and_the_sim_present_experiment() {
        let empty = card_status(false);
        assert_eq!(
            empty,
            vec![0xff; 8]
                .into_iter()
                .chain([1, 0, 0, 0, 0, 0, 0])
                .collect::<Vec<_>>()
        );
        let present = card_status(true);
        assert_eq!(present.len(), 0x1d);
        assert_eq!(&present[..8], &[0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&present[8..15], &[0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x01]);
        assert_eq!(&present[15..22], &[0x02, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(&present[22..], &[0x00, 0x03, 0x03, 0x0a, 0x03, 0x03, 0x0a]);

        // The default reply keeps the empty-slot TLV that the iOS 5 session
        // recorded and that the no-SIM acceptance gate expects.
        let mut modem = Qmi::default();
        let allocate_uim = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 0x0b];
        assert!(modem.respond(0, &allocate_uim, "10B329").unwrap().ends_with(&[1, 2, 0, 0x0b, 1]));
        let get = [1, 12, 0, 0, 11, 1, 0, 1, 0, 0x2f, 0, 0, 0];
        let reply = modem.respond(0, &get, "10B329").unwrap();
        assert_eq!(reply[20], 0x10);
        assert_eq!(&reply[23..], empty.as_slice());
    }
    #[test]
    fn sim_present_uim_replies_carry_card_result_and_the_parsed_tlv_layouts() {
        let card = Sim::synthetic("46000");
        let imsi = uim_file(0x6f07, Some(&card));
        let card = Sim::synthetic("46000");
        assert_eq!(imsi, [0x08, 0x64, 0x00, 0x10, 0x32, 0x54, 0x76, 0x98, 0xf0]);
        assert_eq!(uim_file(0x2fe2, Some(&card)), [0x98, 0x68, 0, 0, 0, 0, 0, 0, 0, 0x10]);
        assert_eq!(card.iccid_digits(), "89860000000000000001");
        assert_eq!(card.imsi_digits(), "460001234567890");
        let attributes = uim_file_attributes(0x6f07, imsi.len());
        assert_eq!(attributes.len(), 26);
        assert_eq!(&attributes[..9], &[9, 0, 7, 0x6f, 0, 0, 0, 0, 0]);
        assert!(attributes[9..].iter().all(|&byte| byte == 0));
        // File TLV from the 10B329 capture: EF.IMSI under 3F00/7FFF, then a
        // path that claims more bytes than the TLV carries.
        let imsi_file = [0x07, 0x6f, 4, 0, 0x3f, 0xff, 0x7f];
        assert_eq!(uim_file_id(Some(&imsi_file)), Some(0x6f07));
        assert_eq!(uim_file_id(Some(&[0x07, 0x6f, 9, 0])), None);
        assert_eq!(uim_file_id(None), None);

        // The captured requests carry the session TLV, the File TLV and, for
        // Read Transparent, Read Information {offset 0, length 0}. A service
        // header is 13 bytes, the 7-byte result TLV follows it and the
        // CardResult TLV starts at 20.
        let request = |msg: u16, body: &[u8]| -> Vec<u8> {
            let mut packet = vec![1, 0, 0, 0, 11, 1, 0, 1, 0, msg as u8, (msg >> 8) as u8];
            packet.extend((body.len() as u16).to_le_bytes());
            packet.extend(body);
            let total = (packet.len() - 1) as u16;
            packet[1..3].copy_from_slice(&total.to_le_bytes());
            packet
        };
        let mut body = Vec::new();
        tlv(&mut body, 1, &[0, 0, 0]);
        tlv(&mut body, 2, &imsi_file);
        let mut modem = Qmi::default();
        let allocate_uim = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 0x0b];
        assert!(modem.respond(5, &allocate_uim, "10B329").unwrap().ends_with(&[1, 2, 0, 0x0b, 1]));
        let reply = modem.respond_with(5, &request(0x24, &body), "10B329", Some(&card)).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert_eq!(&reply[20..25], &[0x10, 2, 0, 0x90, 0x00]);
        assert_eq!(&reply[25..28], &[0x11, 26, 0]);
        assert_eq!(&reply[28..], attributes.as_slice());
        tlv(&mut body, 3, &[0; 4]);
        let reply = modem.respond_with(5, &request(0x20, &body), "10B329", Some(&card)).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert_eq!(&reply[20..25], &[0x10, 2, 0, 0x90, 0x00]);
        assert_eq!(&reply[25..28], &[0x11, 11, 0]); // u16 length + 9 bytes.
        assert_eq!(&reply[28..30], &[9, 0]);
        assert_eq!(&reply[30..], imsi.as_slice());
        // Refresh Register only needs the result.
        let reply = modem.respond_with(5, &request(0x2a, &[1, 2, 0, 0, 0]), "10B329", Some(&card)).unwrap();
        assert_eq!(reply.len(), 20);
        // Without the experiment switch the recorded generic answer stays.
        let reply = modem.respond_with(5, &request(0x20, &body), "10B329", None).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 1, 0, 0x5e, 0]);
        assert_eq!(reply.len(), 20);
    }
    // plistlib.dumps of the keys a donor's com.apple.commcenter.plist carries.
    const DONOR_COMMCENTER: &[u8] = &[0x62, 0x70, 0x6c, 0x69, 0x73, 0x74, 0x30, 0x30, 0xd7, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0b, 0x0c, 0x0d, 0x5f, 0x10, 0x11, 0x43, 0x61, 0x72, 0x72, 0x69, 0x65, 0x72, 0x42, 0x75, 0x6e, 0x64, 0x6c, 0x65, 0x4e, 0x61, 0x6d, 0x65, 0x55, 0x49, 0x43, 0x43, 0x49, 0x44, 0x5f, 0x10, 0x18, 0x49, 0x6e, 0x74, 0x65, 0x72, 0x6e, 0x61, 0x74, 0x69, 0x6f, 0x6e, 0x61, 0x6c, 0x52, 0x6f, 0x61, 0x6d, 0x69, 0x6e, 0x67, 0x45, 0x44, 0x47, 0x45, 0x5e, 0x4c, 0x41, 0x53, 0x44, 0x4e, 0x65, 0x78, 0x74, 0x55, 0x70, 0x64, 0x61, 0x74, 0x65, 0x5a, 0x4e, 0x65, 0x78, 0x74, 0x55, 0x70, 0x64, 0x61, 0x74, 0x65, 0x5b, 0x50, 0x68, 0x6f, 0x6e, 0x65, 0x4e, 0x75, 0x6d, 0x62, 0x65, 0x72, 0x5f, 0x10, 0x17, 0x50, 0x68, 0x6f, 0x6e, 0x65, 0x4e, 0x75, 0x6d, 0x62, 0x65, 0x72, 0x43, 0x68, 0x61, 0x6e, 0x67, 0x65, 0x52, 0x65, 0x70, 0x6f, 0x72, 0x74, 0x55, 0x34, 0x36, 0x30, 0x30, 0x37, 0x5f, 0x10, 0x14, 0x38, 0x39, 0x38, 0x36, 0x30, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x30, 0x31, 0x32, 0x33, 0x34, 0x08, 0x11, 0x07, 0xea, 0x50, 0x09, 0x08, 0x17, 0x2b, 0x31, 0x4c, 0x5b, 0x66, 0x72, 0x8c, 0x92, 0xa9, 0xaa, 0xad, 0xae, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0e, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xaf];

    #[test]
    fn a_donor_dump_defines_the_card_the_virtual_modem_presents() {
        let sim = Sim::from_commcenter_plist(DONOR_COMMCENTER).unwrap();
        assert_eq!(sim.carrier, "46007");
        assert_eq!(sim.iccid_digits(), "89860012345678901234");
        assert_eq!(sim.iccid, [0x98, 0x68, 0x00, 0x21, 0x43, 0x65, 0x87, 0x09, 0x21, 0x43]);
        let imsi = sim.imsi_digits();
        assert_eq!(sim.imsi[0], 8);
        assert!(imsi.starts_with("46007") && imsi.len() == 15, "{imsi}");
        assert_eq!(Sim::from_commcenter_plist(DONOR_COMMCENTER).unwrap().imsi_digits(), imsi);
        // The same ICCID reaches EF.ICCID and the DMS query; a three-digit MNC
        // leaves nine derived subscriber digits.
        assert_eq!(uim_file(0x2fe2, Some(&sim)), sim.iccid);
        let request = [1, 12, 0, 0, 2, 1, 0, 1, 0, 0x3c, 0, 0, 0];
        let allocate_dms = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 2];
        let mut modem = Qmi::default();
        assert!(modem.respond(3, &allocate_dms, "10B329").unwrap().ends_with(&[1, 2, 0, 2, 1]));
        let reply = modem.respond_with(3, &request, "10B329", Some(&sim)).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert_eq!(&reply[20..23], &[1, 20, 0]);
        assert_eq!(&reply[23..43], b"89860012345678901234".as_slice());
        assert_eq!(reply.len(), 43);
        let reply = modem.respond_with(3, &request, "10B329", None).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 1, 0, 0x66, 0]);
        assert!(Sim::from_commcenter_plist(b"bplist00-not-really").is_err());
    }

    #[test]
    fn a_card_registers_on_its_home_network_and_reports_the_signal() {
        let sim = Sim::synthetic("46000");
        let mut modem = Qmi::default();
        let allocate_nas = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 3];
        assert!(modem.respond(3, &allocate_nas, "10B329").unwrap().ends_with(&[1, 2, 0, 3, 1]));
        // NAS_GET_SERVING_SYSTEM: registered, attached, UMTS, PLMN 460/00
        // as two little-endian integers with an empty description.
        let request = [1, 12, 0, 0, 3, 1, 0, 1, 0, 0x24, 0, 0, 0];
        let reply = modem.respond_with(3, &request, "10B329", Some(&sim)).unwrap();
        assert_eq!(&reply[13..16], &[2, 4, 0]);
        assert_eq!(reply[20..].to_vec(), sim.serving_system());
        let plmn = reply.windows(8).position(|w| w == &[0x12u8, 5, 0, 0xcc, 1, 0, 0, 0][..]).unwrap();
        assert_eq!(plmn, 40);
        assert!(reply.windows(4).any(|w| w == &[0x1d, 2, 0, 0x34][..]));
        // Without a card the recorded answer stays.
        let reply = modem.respond_with(3, &request, "10B329", None).unwrap();
        assert_eq!(&reply[13..], &[2, 4, 0, 0, 0, 0, 0, 1, 5, 0, 0, 2, 2, 0, 0]);
        // NAS_GET_SIGNAL_STRENGTH with the RSSI bit: -57 dBm on WCDMA (radio_if
        // 4 on 10B329's table). TLV 0x11 is Apple's RssiList (u16 count, then
        // {|rssi|, radio}); the model only moves when it is present.
        let request = [1, 16, 0, 0, 3, 1, 0, 1, 0, 0x20, 0, 4, 0, 0x10, 1, 0, 1];
        let reply = modem.respond_with(3, &request, "10B329", Some(&sim)).unwrap();
        assert_eq!(&reply[13..], &[2, 4, 0, 0, 0, 0, 0, 1, 2, 0, 0xc7, 4, 0x10, 4, 0, 1, 0, 0xc7, 4, 0x11, 4, 0, 1, 0, 57, 4, 0x12, 4, 0, 1, 0, 8, 4]);
        // NAS_GET_SYS_INFO: WCDMA service with the MCC/MNC as text (0xff-padded 2-digit MNC).
        let request = [1, 12, 0, 0, 3, 1, 0, 1, 0, 0x4d, 0, 0, 0];
        let reply = modem.respond_with(3, &request, "10B329", Some(&sim)).unwrap();
        assert_eq!(&reply[13..26], &[2, 4, 0, 0, 0, 0, 0, 0x13, 3, 0, 2, 2, 1]);
        let wcdma = reply.windows(3).position(|w| w == &[0x18u8, 33, 0][..]).unwrap();
        assert_eq!(&reply[wcdma + 23..wcdma + 29], b"46000\xff");
    }

    #[test]
    fn nas_registrations_are_answered_with_one_indication_each() {
        let sim = Sim::synthetic("46000");
        let mut modem = Qmi::default();
        let allocate_nas = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 3];
        modem.respond(3, &allocate_nas, "10B329").unwrap();
        // NAS_REGISTER_INDICATIONS: serving system, system info and signal
        // info events. Each newly enabled event is reported once.
        let register = [1, 24, 0, 0, 3, 1, 0, 1, 0, 0x03, 0, 12, 0, 0x13, 1, 0, 1, 0x18, 1, 0, 1, 0x19, 1, 0, 1];
        let reply = modem.respond_with(3, &register, "10B329", Some(&sim)).unwrap();
        assert_eq!(&reply[13..], &[2, 4, 0, 0, 0, 0, 0]);
        let indications = modem.take_indications();
        let expected = [
            (0x24u16, sim.serving_system()),
            (0x4e, sim.system_info()),
            (0x51, signal_info()),
        ];
        assert_eq!(indications.len(), expected.len());
        // NAS_SET_EVENT_REPORT with the signal strength indicator: one EVENT
        // REPORT indication with the current strength.
        let set_event_report = [1, 16, 0, 0, 3, 1, 0, 1, 0, 0x02, 0, 4, 0, 0x10, 1, 0, 1];
        modem.respond_with(3, &set_event_report, "10B329", Some(&sim)).unwrap();
        let indications = modem.take_indications();
        assert_eq!(indications.len(), 1);
        assert_eq!(indications[0].0, 3);
        assert_eq!(&indications[0].1[9..13], &[0x10, 0, 19, 0]);
        assert_eq!(&indications[0].1[13..], &[0x13, 2, 0, 57, 4, 0x14, 2, 0, 8, 4, 0x19, 1, 0, 0xc7, 0x1a, 2, 0, 0xf8, 0xff]);
        // A client that releases its id forgets the registrations.
        modem.respond_with(3, &register, "10B329", Some(&sim)).unwrap();
        assert!(modem.take_indications().is_empty());
        let release = [1, 16, 0, 0, 0, 0, 0, 0x20, 0x23, 0, 5, 0, 1, 2, 0, 3, 1];
        assert!(modem.respond(3, &release, "10B329").unwrap().ends_with(&[2, 4, 0, 0, 0, 0, 0, 1, 2, 0, 3, 1]));
        assert!(modem.respond(3, &allocate_nas, "10B329").unwrap().ends_with(&[1, 2, 0, 3, 1]));
        modem.respond_with(3, &register, "10B329", Some(&sim)).unwrap();
        assert_eq!(modem.take_indications().len(), 3);
        // 10B329 CommCenter's own IndicationRegister: system selection,
        // PLMN mode bit, network time and the cache period, no serving
        // system mask. The serving system is still reported once.
        let apple_register = [1, 31, 0, 0, 3, 1, 0, 1, 0, 0x03, 0, 19, 0, 0x10, 1, 0, 1, 0x23, 1, 0, 1, 0x17, 1, 0, 1, 0xc0, 4, 0, 0x3c, 0, 0, 0];
        let reply = modem.respond_with(3, &apple_register, "10B329", Some(&sim)).unwrap();
        assert_eq!(&reply[13..], &[2, 4, 0, 0, 0, 0, 0]);
        let indications = modem.take_indications();
        assert_eq!(indications.len(), 1);
        assert_eq!(&indications[0].1[9..11], &[0x24, 0]);
        assert_eq!(&indications[0].1[13..], sim.serving_system().as_slice());
        // The frequency-hint registration that follows is a different mask
        // set and is answered the same way.
        let hints = [1, 16, 0, 0, 3, 1, 0, 1, 0, 0x03, 0, 4, 0, 0xb0, 1, 0, 2];
        modem.respond_with(3, &hints, "10B329", Some(&sim)).unwrap();
        assert_eq!(modem.take_indications().len(), 1);
        modem.respond_with(3, &hints, "10B329", Some(&sim)).unwrap();
        assert!(modem.take_indications().is_empty());
        // NAS_GET_PLMN_MODE_BIT: one clear byte.
        let request = [1, 12, 0, 0, 3, 1, 0, 1, 0, 0x3b, 0, 0, 0];
        let reply = modem.respond_with(3, &request, "10B329", Some(&sim)).unwrap();
        assert_eq!(&reply[13..], &[2, 4, 0, 0, 0, 0, 0, 1, 1, 0, 0]);
        // DMS_SET_EVENT_REPORT with the operating-mode report enabled: the
        // modem announces it is online (mode 0) once, as a modem does when
        // it comes up. The registration model only queries the serving
        // system after this.
        let allocate_dms = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 2];
        modem.respond(3, &allocate_dms, "10B329").unwrap();
        let dms_event_report = [1, 16, 0, 0, 2, 1, 0, 1, 0, 0x01, 0, 4, 0, 0x14, 1, 0, 1];
        modem.respond_with(3, &dms_event_report, "10B329", Some(&sim)).unwrap();
        let indications = modem.take_indications();
        assert_eq!(indications.len(), 1);
        assert_eq!(indications[0].1, [1, 0x10, 0, 0x80, 2, 1, 4, 0, 0, 0x10, 0, 4, 0, 0x14, 1, 0, 0]);
        modem.respond_with(3, &dms_event_report, "10B329", Some(&sim)).unwrap();
        assert!(modem.take_indications().is_empty(), "reported once per registration");
        // No card, no registration to report.
        let mut empty = Qmi::default();
        empty.respond(3, &allocate_nas, "10B329").unwrap();
        empty.respond_with(3, &register, "10B329", None).unwrap();
        assert!(empty.take_indications().is_empty());
        // iOS 5 keeps its recorded exchange when the switch is explicitly off.
        set_loader_stage(Some(false));
        let mut ios5 = Qmi::default();
        ios5.respond(9, &allocate_nas, "9A334").unwrap();
        ios5.respond_with(9, &register, "9A334", Some(&sim)).unwrap();
        assert!(ios5.take_indications().is_empty());
        set_loader_stage(None);
    }

    #[test]
    fn a_real_identity_launch_without_a_dumped_card_presents_the_test_card() {
        let dir = std::env::temp_dir().join(format!("alumina-sim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lockdown = dir.join("records/private/var/root/Library/Lockdown");
        std::fs::create_dir_all(&lockdown).unwrap();
        // Virtual identity: the recorded no-card behaviour.
        assert!(sim_for_launch(false, Some(dir.join("records")).clone(), "46001").is_none());
        // Donor dump without com.apple.commcenter.plist: the test card on
        // the configured carrier; the default is China Unicom.
        let sim = sim_for_launch(true, Some(dir.join("records")), "46001").unwrap();
        assert_eq!(sim.iccid_digits(), "89860000000000000001");
        assert_eq!(sim.carrier, "46001");
        assert_eq!(sim.imsi_digits(), "460011234567890");
        assert_eq!(sim.plmn(), (460, 1));
        assert_eq!(sim_for_launch(true, None, "nonsense").unwrap().carrier, crate::settings::DEFAULT_SIM_CARRIER);
        assert_eq!(Sim::synthetic("310260").imsi_digits(), "310260123456789");
        // Donor dump with com.apple.commcenter.plist: its card, whatever the setting.
        std::fs::write(lockdown.join("com.apple.commcenter.plist"), DONOR_COMMCENTER).unwrap();
        let sim = sim_for_launch(true, Some(dir.join("records")), "46001").unwrap();
        assert_eq!(sim.carrier, "46007");
        assert_eq!(sim.iccid_digits(), "89860012345678901234");
        // A malformed dump falls back to the synthetic card rather than no card.
        std::fs::write(lockdown.join("com.apple.commcenter.plist"), b"bplist00-junk").unwrap();
        assert_eq!(sim_for_launch(true, Some(dir.join("records")), "46001").unwrap().carrier, "46001");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_three_digit_mobile_network_code_keeps_a_fifteen_digit_imsi() {
        assert_eq!(imsi_file("310", "260", "123456789"), [0x08, 0x13, 0x20, 0x06, 0x21, 0x43, 0x65, 0x87, 0xf9]);
        assert_eq!(digits(&[0x13, 0x20, 0x06, 0x21]), "31026012");
        assert_eq!(digits(&[0x64, 0x00, 0x10, 0x32, 0x54, 0x76, 0x98, 0xf0]), "460001234567890");
    }

    #[test]
    fn service_replies_carry_the_response_type_qmiparser_reads_from_byte_six() {
        // QMIParser (iOS 6 ATCS) reads byte 6 of a service message as the
        // message type and QMux::handleReadData drops everything that is not a
        // response (2) or indication (4). A request echoes byte 6 == 0 and
        // byte 7 == its transaction id; the reply must keep the transaction id
        // and change byte 6 to 2. QMI_CTL keeps its own {flags, txid, ...}
        // layout where byte 6 is the flag byte (1 = response).
        let mut modem = Qmi::default();
        for (build, version) in [("10A403", "3.0.04"), ("10B329", "3.4.03")] {
            let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,2];
            let ctl = modem.respond(0, &allocate, build).unwrap();
            assert_eq!(ctl[6], 1, "CTL response flag ({build})");
            assert_eq!(ctl[7], allocate[7], "CTL txid echoed ({build})");
            let mut get = [1,12,0,0,2,1,0,3,0,0x23,0,0,0];
            get[5] = modem.clients.iter().find(|&&(link, service, _)| link == 0 && service == 2).map(|&(_, _, cid)| cid).unwrap();
            let reply = modem.respond(0, &get, build).unwrap();
            assert_eq!(reply[6], 2, "service response type ({build})");
            assert_eq!(reply[7], 3, "service txid echoed ({build})");
            assert_eq!(reply[3], 0x80);
            assert_eq!(std::str::from_utf8(&reply[23..]).unwrap().split_ascii_whitespace().next().unwrap(), version);
        }
    }
    #[test]
    fn ios5_shares_the_ios6_dms_and_wds_answers_only_with_the_loader_switch() {
        // exp77 (2026-12-19): after the loader handshake the 9B206 guest's QMI-DMS
        // client registers with 0x7701 / 0x7702 and WDS asks 0x0001 / 0x004d on
        // interface 3. Error replies ended in "QMI Client (QMI-DMS) triggered Qmux
        // recovery: Registration timeout" and a baseband reset, so these iOS 6
        // answers are shared with 9B206 while the loader switch is on; off, the
        // stock iOS 5 answers (unsupported) stay as they were.
        let mut modem = Qmi::default();
        let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,0xe2];
        let mut request = |service: u8, client: u8, txid: u8, msg: u16, tlv: (u8, [u8; 4])| -> Vec<u8> {
            let mut request = vec![1,0,0,0,service,client,0,txid,0];
            request.extend(msg.to_le_bytes());
            request.extend([0x07, 0x00]);
            request.extend([tlv.0, 4, 0]);
            request.extend(tlv.1);
            let total = (request.len() - 1) as u16;
            request[1..3].copy_from_slice(&total.to_le_bytes());
            request
        };
        for switch in [false, true] {
            set_loader_stage(Some(switch));
            modem.clients.clear();
            modem.respond(3, &allocate, "9B206").unwrap();
            for (msg, tlv) in [(0x7701u16, (0x14u8, [0u8; 4])), (0x7702, (0x11, [2, 0, 0, 0]))] {
                let reply = modem.respond(3, &request(0xe2, 1, 1, msg, tlv), "9B206").unwrap();
                let body = &reply[13..];
                let error = u16::from_le_bytes([body[5], body[6]]);
                if switch {
                    assert_eq!(error, 0, "9B206 with the switch: 0x{msg:x} succeeds");
                    assert_eq!(&body[7..28], &[0x11,4,0,0,0,0,0, 0x12,4,0,0,0,0,0, 0x13,4,0,0,0,0,0], "three zero sensor arrays");
                } else {
                    assert_eq!(error, 0x5e, "9B206 without the switch keeps the stock iOS 5 error for 0x{msg:x}");
                }
            }
            let allocate_wds = [1,15,0,0,0,0,0,0x21,0x22,0,4,0,1,1,0,1];
            let wds_client = modem.respond(3, &allocate_wds, "9B206").unwrap()[23];
            for (msg, tlv) in [(0x0001u16, (0x13u8, [0, 1, 0, 1])), (0x004d, (0x01, [0, 0, 0, 0]))] {
                let reply = modem.respond(3, &request(1, wds_client, 1, msg, tlv), "9B206").unwrap();
                let body = &reply[13..];
                let error = u16::from_le_bytes([body[5], body[6]]);
                assert_eq!(error, if switch { 0 } else { 0x5e }, "9B206 WDS 0x{msg:x}, switch={switch}");
            }
        }
        set_loader_stage(None);
    }

    #[test]
    fn battery_temperature_queries_carry_three_equal_length_sensor_arrays() {
        // CommCenter's EURBatteryMeasurementModel registers the temperature
        // parser (sub_143DE0 -> sub_143ED8 on 10B329) as the callback of the
        // 0x7702 query. The parser reads TLV 0x11 (sensor ids), 0x12 (filtered
        // values) and 0x13 (raw values), requires all three to be present and
        // of equal length, and otherwise resets the radio with "Processing
        // Temperature Report Failed" (measured in candidate 163). The 0x7701
        // reporting-period query only reads the result. Both are answered with
        // one zero entry per array (sensor 0 = RFTemp).
        let mut modem = Qmi::default();
        for build in ["10A403", "10B329"] {
            let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,0xe2];
            modem.respond(0, &allocate, build).unwrap();
            for (msgid, txid) in [(0x7701u16, 1u8), (0x7702, 2)] {
                let mut request = vec![1,0,0,0,0xe2,1,0,txid,0];
                request.extend(msgid.to_le_bytes());
                request.extend([0x07, 0x00]);
                request.extend([if msgid == 0x7701 { 0x14 } else { 0x11 }, 4, 0]);
                request.extend([0; 4]);
                let total = (request.len() - 1) as u16;
                request[1..3].copy_from_slice(&total.to_le_bytes());
                let reply = modem.respond(0, &request, build).unwrap();
                assert_eq!(reply[3], 0x80);
                assert_eq!(reply[6], 2, "service response type ({build})");
                assert_eq!(reply[7], txid, "txid echoed ({build})");
                // result TLV 0x02 = {result flag 0 = success, error 0}.
                assert_eq!(&reply[13..20], &[2,4,0,0,0,0,0], "result TLV ({build})");
                let body = &reply[20..];
                let arrays = [0x11u8, 0x12, 0x13].map(|kind| {
                    let index = body.iter().position(|&byte| byte == kind).expect("TLV present");
                    assert_eq!(&body[index + 1..index + 3], &[4, 0], "one 4-byte entry ({build})");
                    &body[index + 3..index + 7]
                });
                assert_eq!(arrays, [[0u8; 4]; 3], "one zero entry per array ({build})");
            }
        }
    }
    #[test]
    fn set_operating_mode_success_queues_a_dms_event_report_indication() {
        // 10B329 CommCenter's handleSetOperatingModeResp (sub_FAB88) only
        // logs a result-0 reply (measured in candidate 168). The model advances
        // in sub_FAD14, reached from (a) handleDMSEventReportInd (sub_F3630)
        // reading TLV 0x14 of the DMS EVENT_REPORT indication, or (b) a
        // NO_EFFECT (0x1A) reply carrying the current mode in TLV 0x10. The
        // virtual modem is already in the requested mode, so iOS 6 builds get
        // (b) and, for the stock reader, also (a) one scheduler pass later.
        // The iOS 5 recording was answered with a plain success and its
        // byte-for-byte replay must keep that reply.
        set_loader_stage(Some(false));
        for (build, result) in [
            ("9A334", &[2u8, 4, 0, 0, 0, 0, 0][..]),
            ("10A403", &[2u8, 4, 0, 1, 0, 0x1a, 0, 0x10, 1, 0, 0][..]),
            ("10B329", &[2u8, 4, 0, 1, 0, 0x1a, 0, 0x10, 1, 0, 0][..]),
        ] {
            let mut modem = Qmi::default();
            let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,2];
            modem.respond(0, &allocate, build).unwrap();
            let request = [1,16,0,0,2,1,0,3,0,0x2e,0,4,0,1,1,0,0];
            let reply = modem.respond(0, &request, build).unwrap();
            assert_eq!(reply[6], 2, "service response type ({build})");
            assert_eq!(&reply[13..], result, "result and current-mode TLVs ({build})");
            let indications = modem.take_indications();
            if is_ios6(build) {
                assert_eq!(indications.len(), 1, "one indication ({build})");
                let (interface, frame) = &indications[0];
                assert_eq!(*interface, 0);
                assert_eq!(frame, &[1,0x10,0,0x80,2,1,4,0,0,0x10,0,4,0,0x14,1,0,0]);
                assert_eq!(usize::from(u16::from_le_bytes([frame[1], frame[2]])) + 1, frame.len());
                assert_eq!(u16::from_le_bytes([frame[11], frame[12]]), 4, "body length ({build})");
                assert_eq!(&frame[13..], &[0x14, 1, 0, 0], "TLV 0x14 = operating mode 0 ({build})");
            } else {
                assert!(indications.is_empty(), "iOS 5 keeps its recorded exchange ({build})");
            }
            assert!(modem.take_indications().is_empty(), "drained ({build})");
        }
        set_loader_stage(None);
    }
    #[test]
    fn pds_replies_succeed_on_every_build_locationd_runs_on() {
        // CLQmiPdsManager::handleResponse turns any error reply into a Qmux
        // recovery (baseband reset) on 9A334, 9B206, 10A403 and 10B329 alike,
        // so the PDS reset / event report / idle queries must succeed on all
        // four builds with identical bytes. (The iOS 6 branch is unchanged.)
        for build in ["9A334", "9B206", "10A403", "10B329"] {
            let mut modem = Qmi::default();
            let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,6];
            let reply = modem.respond(0, &allocate, build).unwrap();
            assert_eq!(&reply[12..], &[2,4,0,0,0,0,0, 1,2,0,6,1], "PDS client id ({build})");
            // QMI_PDS_RESET (0x0000): result only.
            let reset = [1,12,0,0,6,1,0,1,0,0x00,0,0,0];
            let reply = modem.respond(0, &reset, build).unwrap();
            assert_eq!(&reply[13..], &[2,4,0,0,0,0,0], "PDS reset ({build})");
            // QMI_PDS_SET_EVENT_REPORT (0x0001): result only.
            let event = [1,12,0,0,6,1,0,2,0,0x01,0,0,0];
            let reply = modem.respond(0, &event, build).unwrap();
            assert_eq!(&reply[13..], &[2,4,0,0,0,0,0], "PDS set event report ({build})");
            // QMI_PDS_GET_GPS_SERVICE_STATE (0x0049): TLV 0x01 {enabled=0, state=0}.
            let state = [1,12,0,0,6,1,0,3,0,0x49,0,0,0];
            let reply = modem.respond(0, &state, build).unwrap();
            assert_eq!(&reply[13..], &[2,4,0,0,0,0,0, 1,2,0,0,0], "PDS service state ({build})");
        }
    }
    #[test]
    fn bsp_postponement_queries_carry_activation_state_and_chip_identity() {

        // 10B329 CommCenter sub_2A030C (shared by 0xB001/0xB002/0xB003)
        // requires TLV 0x03 with length exactly 4, else __TUAssertTrigger.
        // {state=1, result=2, flag=0} is "activated, ticket not available",
        // which the postponement model maps to Ready. An error reply instead
        // takes the "Ticket rejected" path (BasebandStatus = BBRejectedTicket,
        // measured in candidate 169). 0xB001 also reads TLV 0x01 (chip id +
        // serial, 8 bytes); its absence is only logged.
        let mut modem = Qmi::default();
        for build in ["10A403", "10B329"] {
            let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,0xe2];
            modem.respond(0, &allocate, build).unwrap();
            for (msgid, txid, with_identity) in [(0xb001u16, 3u8, true), (0xb003, 4, false)] {
                let mut request = vec![1,0,0,0,0xe2,1,0,txid,0];
                request.extend(msgid.to_le_bytes());
                request.extend([0, 0]);
                let total = (request.len() - 1) as u16;
                request[1..3].copy_from_slice(&total.to_le_bytes());
                let reply = modem.respond(0, &request, build).unwrap();
                assert_eq!(reply[6], 2, "service response type ({build})");
                assert_eq!(&reply[13..20], &[2,4,0,0,0,0,0], "result TLV ({build})");
                assert_eq!(&reply[20..27], &[3,4,0,0,0,2,0], "activation state TLV ({build})");
                if with_identity {
                    assert_eq!(&reply[27..38], &[1,8,0,0x53,0x4e,0x30,0x31,0x41,0x4c,0x55,0x4d], "chip id and serial ({build})");
                } else {
                    assert_eq!(reply.len(), 27, "no optional TLVs ({build})");
                }
            }
        }
    }
    #[test]
    fn bsp_activation_status_carries_the_cards_imsi() {
        // sub_2A030C stores TLV 0x11 (8 BCD bytes, EF.IMSI minus its length
        // byte) and sub_202AF4 only proceeds past "Activated" when the
        // field is present (the +0x98 gate at 0x202D06); without it the
        // registration model's fBasebandOnline is never set (measured r21).
        let card = Sim::synthetic("46001");
        let mut modem = Qmi::default();
        let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,0xe2];
        modem.respond(0, &allocate, "10B329").unwrap();
        let request = [1,12,0,0,0xe2,1,0,4,0,3,0xb0,0,0];
        let reply = modem.respond_with(0, &request, "10B329", Some(&card)).unwrap();
        assert_eq!(&reply[13..20], &[2,4,0,0,0,0,0], "result TLV");
        assert_eq!(&reply[20..27], &[3,4,0,0,0,2,0], "activation state TLV");
        assert_eq!(&reply[27..38], &[0x11,8,0,0x64,0x00,0x11,0x32,0x54,0x76,0x98,0xf0], "IMSI 460011234567890 as BCD (low nibble first)");
        assert_eq!(reply.len(), 38);
    }
    #[test]
    fn empty_slot_and_malformed_frame_are_distinct() {
        let mut modem = Qmi::default();
        let mut allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,11];
        allocate[13] = 4;
        assert!(modem.respond(0, &allocate, "9A334").is_none());
        assert!(modem.clients.is_empty());
        allocate[13] = 1;
        modem.respond(0, &allocate, "9A334").unwrap();
        let get = [1,12,0,0,11,1,0,2,0,0x2f,0,0,0];
        let reply = modem.respond(0, &get, "9A334").unwrap();
        assert_eq!(&reply[20..23], &[0x10,15,0]);
        assert_eq!(&reply[23..31], &[255;8]);
        assert_eq!(&reply[31..], &[1,0,0,0,0,0,0]);
    }
    #[test]
    fn the_control_handshake_messages_ios6_sends_all_succeed() {
        let mut modem = Qmi::default();
        // QMI_CTL_SET_POWER_SAVE_MODE with mode zero. iOS 6 CommCenter sends
        // this between SET_DATA_FORMAT and GET_CLIENT_ID and tears the whole
        // transport down when it is refused.
        let power_save = [1,15,0,0,0,0,0,0x20,0x2a,0,4,0,1,1,0,0];
        let reply = modem.respond(0, &power_save, "10A403").unwrap();
        assert_eq!(reply.len(), 19);
        assert_eq!(&reply[12..], &[2,4,0,0,0,0,0]);
        // QMI_CTL_GET_POWER_SAVE_MODE reports the always-on virtual modem.
        let query = [1,11,0,0,0,0,0,0x20,0x2b,0,0,0];
        let reply = modem.respond(0, &query, "10A403").unwrap();
        assert_eq!(&reply[12..], &[2,4,0,0,0,0,0,1,1,0,0]);
        // QMI_CTL_SET_INSTANCE_ID echoes the requested link.
        let instance = [1,15,0,0,0,0,0,0x20,0x20,0,4,0,1,1,0,9];
        let reply = modem.respond(0, &instance, "10A403").unwrap();
        assert_eq!(&reply[12..], &[2,4,0,0,0,0,0,1,1,0,9]);
        // QMI_CTL_SET_EVENT and SET_POWER_SAVE_CONFIG carry only a result.
        for msg in [0x28u8, 0x29] {
            let request = [1,11,0,0,0,0,0,0x20,msg,0,0,0];
            let reply = modem.respond(0, &request, "10A403").unwrap();
            assert_eq!(&reply[12..], &[2,4,0,0,0,0,0]);
        }
    }
    #[test]
    fn ios6_settings_and_accolc_replies_carry_the_shape_commcenter_parses() {
        let mut modem = Qmi::default();
        let mut client_of = std::collections::BTreeMap::new();
        for service in [1u8, 3, 5] {
            // QMI_CTL_GET_CLIENT_ID with a one-byte service TLV.
            let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,service];
            let reply = modem.respond(0, &allocate, "10B329").unwrap();
            // CTL header is 12 bytes, then the 7-byte result TLV, then
            // TLV 0x01 (2 bytes) = [service, client id].
            assert_eq!(&reply[19..21], &[1, 2]);
            assert_eq!(&reply[22..24], &[service, 1]);
            client_of.insert(service, reply[23]);
        }
        // NAS_GET_ACCOLC: result TLV then a one-byte TLV 0x01. The handler
        // dereferences TLV 0x01 without a presence check.
        // Frame recorded from candidate 119 (6.1.3, tid 1).
        let mut accolc = [1,12,0,0,3,0,0,1,0,0x2c,0,0,0];
        accolc[5] = client_of[&3];
        let reply = modem.respond(0, &accolc, "10B329").unwrap();
        assert_eq!(&reply[13..], &[2,4,0,0,0,0,0, 1,1,0,0]);
        // WDS_SET_EVENT_REPORT, WDS_SET_CLIENT_IP_FAMILY_PREF and the WMS
        // settings reply with the result TLV only.
        // Requests exactly as candidate 119 recorded them (6.0 and 6.1.3).
        let frames: Vec<(u8, Vec<u8>)> = [
            [1,16,0,0,1,0,0,1,0,1,0,4,0,0x13,1,0,1].to_vec(),            // WDS_SET_EVENT_REPORT
            [1,16,0,0,1,0,0,2,0,0x4d,0,4,0,1,1,0,4].to_vec(),            // WDS_SET_CLIENT_IP_FAMILY_PREF
            [1,41,0,0,5,0,0,2,0,0x32,0,0x1d,0,1,0x1a,0,6,0,0,0,0xff,2,0,1,0xff,2,0,2,0xff,2,0,3,0xff,2,0,4,0xff,2,0,5,0xff,2].to_vec(), // WMS_SET_ROUTES
            [1,19,0,0,5,0,0,5,0,0x38,0,7,0,1,4,0,0,0,0,0].to_vec(),     // WMS_SET_RETRY_PERIOD
            [1,19,0,0,5,0,0,4,0,0x39,0,7,0,1,4,0,5,0,0,0].to_vec(),     // WMS_SET_RETRY_INTERVAL
            [1,19,0,0,5,0,0,3,0,0x3a,0,7,0,1,4,0,6,0,0,0].to_vec(),     // WMS_SET_DC_DISCONNECT_TIMER
        ].iter().map(|f| (f[4], f.to_vec())).collect();
        for (service, request) in frames {
            let mut request = request;
            request[5] = client_of[&service];
            let reply = modem.respond(0, &request, "10B329")
                .unwrap_or_else(|| panic!("no reply for {request:02x?} (len field {} vs {})", request[1], request.len() - 1));
            assert_eq!(&reply[13..], &[2,4,0,0,0,0,0], "service={service} request={request:02x?}");
        }
    }
    #[test]
    fn the_dms_requests_ios6_sends_after_the_handshake_are_answered() {
        let mut modem = Qmi::default();
        // Allocate the DMS client the same way CommCenter does.
        let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,2];
        modem.respond(0, &allocate, "10A403").unwrap();
        // DMS_GET_TIME carries a seven-byte timestamp.
        let time = [1,12,0,0,2,1,0,2,0,0x2f,0,0,0];
        let reply = modem.respond(0, &time, "10A403").unwrap();
        assert_eq!(&reply[20..23], &[1,7,0]);
        // The Apple vendor item request returns the NV status in TLV 0x01 and
        // the item byte in TLV 0x10, which is the shape sub_120710 parses.
        let item = [1,19,0,0,2,1,0,3,0,0x57,0x55,7,0,1,4,0,0xc1,1,0,0];
        let reply = modem.respond(0, &item, "10A403").unwrap();
        assert_eq!(&reply[13..], &[2,4,0,0,0,0,0, 1,4,0,0,0,0,0, 0x10,1,0,0]);
    }
    #[test]
    fn ios6_client_ids_and_ctl_sync_are_local_to_each_usb_interface() {
        // The allocation order candidate 140 recorded: CommCenter allocates
        // DMS (service 2) as client 1 on interface 9 and client 2 on
        // interface 5, then locationd allocates DMS on interface 11. Each
        // link must start its own client-id space at 1.
        let allocate_dms = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,2];
        let sync = [1,11,0,0,0,0,0,0x20,0x27,0,0,0];
        let mut modem = Qmi::default();
        for (interface, expected) in [(9u8, 1u8), (5, 1), (5, 2), (11, 1)] {
            let reply = modem.respond(interface, &allocate_dms, "10B329").unwrap();
            assert_eq!(reply[23], expected, "interface {interface}");
        }
        // A CTL SYNC on the interface CommCenter is opening next must not
        // drop the clients it already owns on other interfaces. Before the
        // per-link table existed, CommCenter re-allocated the same ids on
        // every interface and locationd shared CommCenter's namespace.
        modem.respond(7, &sync, "10B329").unwrap();
        for (interface, client) in [(9u8, 1u8), (5, 1), (5, 2), (11, 1)] {
            let get_time = [1,12,0,0,2,client,0,1,0,0x2f,0,0,0];
            let reply = modem.respond(interface, &get_time, "10B329").unwrap();
            assert_eq!(&reply[13..16], &[2,4,0], "interface {interface} client {client}");
        }
        // The iOS 5 replay depends on SYNC clearing the whole table.
        let mut ios5 = Qmi::default();
        ios5.respond(9, &allocate_dms, "9A334").unwrap();
        ios5.respond(5, &sync, "9A334").unwrap();
        let get_time = [1,12,0,0,2,1,0,1,0,0x2f,0,0,0];
        let reply = ios5.respond(9, &get_time, "9A334").unwrap();
        assert_eq!(&reply[13..16], &[2,4,0]);
    }
    #[test]
    fn endpoint_numbers_are_local_to_each_interface() {
        assert_eq!(pipe_properties(3, 0), Some([3, 0, 0, 64, 0]));
        assert_eq!(pipe_properties(3, 1), Some([1, 5, 3, 16, 9]));
        assert_eq!(pipe_properties(3, 2), None);
        assert_eq!(pipe_properties(4, 2), Some([0, 4, 2, 512, 0]));
        assert_eq!(pipe_properties(13, 0), None);
    }
    #[test]
    fn loader_queries_receive_framed_parameter_version_and_serial_replies() {
        fn payload(frame: &[u8]) -> Vec<u8> {
            assert_eq!(frame.first(), Some(&0x7e));
            assert_eq!(frame.last(), Some(&0x7e));
            let mut decoded = Vec::new();
            let mut escaped = false;
            for &byte in &frame[1..frame.len() - 1] {
                if escaped {
                    decoded.push(byte ^ 0x20);
                    escaped = false;
                } else if byte == 0x7d {
                    escaped = true;
                } else {
                    decoded.push(byte);
                }
            }
            let mut crc = 0xffffu16;
            for &byte in &decoded {
                crc ^= u16::from(byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ if crc & 1 == 1 { 0x8408 } else { 0 };
                }
            }
            assert_eq!(crc, 0xf0b8);
            decoded.truncate(decoded.len() - 2);
            decoded
        }
        assert_eq!(loader_response(&[0x7e, 7, 0xc7, 0x84, 0x7e], "1.0").map(|frame| payload(&frame)), Some(vec![8, 1, 1, 2, 0, 0, 0, 0]));
        assert_eq!(loader_response(&[0x7e, 12, 0x14, 0x3a, 0x7e], "1.0").map(|frame| payload(&frame)), Some(vec![13, 3, b'1', b'.', b'0']));
        assert_eq!(loader_response(&[0x7e, 20, 0xdd, 0xde, 0xf0, 0x7e], "1.0").map(|frame| payload(&frame)), Some(vec![20, 32, 0, 0, 0, 0]));
        let write = hdlc_frame(&[15, 0, 1, 2, 3, 0, 2, 0xaa, 0xbb]);
        assert_eq!(loader_response(&write, "1.0").map(|frame| payload(&frame)), Some(vec![2]));
        let go = hdlc_frame(&[5, 0, 0, 0, 1]);
        assert_eq!(loader_response(&go, "1.0").map(|frame| payload(&frame)), Some(vec![2]));
        let truncated_write = hdlc_frame(&[15, 0, 1, 2, 3, 0, 2, 0xaa]);
        assert!(loader_response(&truncated_write, "1.0").is_none());
        assert!(loader_response(&[0x7e, 0x0f, 0, 0, 0x7e], "1.0").is_none());
    }

    #[test]
    fn sah_transfers_the_header_only_osbl_image_and_starts_the_next_one() {
        // Header id 11 keeps header[4], which is zero here, so the guest
        // computes imageSize = 0 + 40 and expects EndOfImageTransfer at 40.
        let mut osbl = vec![0; 450_640];
        osbl[0..4].copy_from_slice(&11u32.to_le_bytes());
        let amss = vec![0; 0x800];
        let mut sah = Sah::from_members(Some(&osbl), Some(&amss));
        assert_eq!(
            sah.hello(),
            vec![
                1, 0, 0, 0, 24, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]
        );

        let mut response = vec![0; 48];
        response[0..4].copy_from_slice(&2u32.to_le_bytes());
        response[4..8].copy_from_slice(&48u32.to_le_bytes());
        response[8..12].copy_from_slice(&1u32.to_le_bytes());
        response[12..16].copy_from_slice(&1u32.to_le_bytes());
        response[20..24].copy_from_slice(&0u32.to_le_bytes());
        response[24..28].copy_from_slice(&0x9008u32.to_le_bytes());
        let mut invalid = response.clone();
        invalid[4..8].copy_from_slice(&44u32.to_le_bytes());
        assert_eq!(sah.accept(&invalid), Err(SahError::InvalidHelloResponse));

        let (event, packets) = sah.accept(&response).unwrap();
        assert_eq!(
            event,
            SahEvent::HelloResponse {
                version: 1,
                mode: 0,
                product: 0x9008,
            }
        );
        assert_eq!(packets, vec![sah_packet(3, &[0, 0, 40])]);

        let (event, packets) = sah.accept(&osbl[..40]).unwrap();
        assert_eq!(
            event,
            SahEvent::Data {
                image: 0,
                offset: 0,
                bytes: 40,
                image_size: 40,
            }
        );
        assert_eq!(packets, vec![sah_packet(4, &[0, 0])]);

        assert_eq!(sah.accept(&sah_packet(4, &[0, 0])), Err(SahError::InvalidDone));
        let (event, packets) = sah.accept(&sah_packet(5, &[])).unwrap();
        assert_eq!(event, SahEvent::Done { image: 0 });
        assert_eq!(packets, vec![sah_packet(6, &[0]), sah.hello()]);
        assert_eq!(sah.accept(&sah_packet(5, &[])), Err(SahError::InvalidHelloResponse));

        let mut response = vec![0; 48];
        response[0..4].copy_from_slice(&2u32.to_le_bytes());
        response[4..8].copy_from_slice(&48u32.to_le_bytes());
        let (_, packets) = sah.accept(&response).unwrap();
        assert_eq!(packets, vec![sah_packet(3, &[0, 0, 0x800])]);
        assert!(sah.accept(&vec![0xaa; 0x400]).unwrap().1.is_empty());
        assert_eq!(
            sah.accept(&vec![0xbb; 0x400]).unwrap().1,
            vec![sah_packet(4, &[0, 0])]
        );
        let (_, packets) = sah.accept(&sah_packet(5, &[])).unwrap();
        assert_eq!(packets, vec![sah_packet(6, &[0])]);
        assert_eq!(sah.accept(&sah_packet(5, &[])), Err(SahError::InvalidHelloResponse));
    }

    #[test]
    fn dms_nv_item_read_carries_the_status_and_data_tlv_commcenter_parses() {
        let mut modem = Qmi::default();
        let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,2];
        // CTL_GET_CLIENT_ID reply ends with TLV 0x01 = [service, client id].
        assert!(modem.respond(0, &allocate, "10B329").unwrap().ends_with(&[1, 2, 0, 2, 1]));
        for item in [6u32, 818, 1018, 3851, 58001, 58002, 1923] {
            let mut request = vec![1,19,0,0,2,1,0,1,0,0x57,0x55,7,0];
            tlv(&mut request, 1, &item.to_le_bytes());
            let reply = modem.respond(0, &request, "10B329").unwrap();
            // result TLV, then NV status 0, then one data byte.
            assert_eq!(&reply[13..20], &[2, 4, 0, 0, 0, 0, 0]);
            assert_eq!(&reply[20..27], &[1, 4, 0, 0, 0, 0, 0]);
            assert_eq!(&reply[27..30], &[0x10, 1, 0]);
            assert_eq!(usize::from(u16::from_le_bytes([reply[1], reply[2]])) + 1, reply.len());
        }
        // Without the item id the request is malformed, and the error is
        // reported in the result TLV instead of leaving CommCenter without
        // the TLV 0x01 its handler dereferences.
        let malformed = [1,12,0,0,2,1,0,1,0,0x57,0x55,0,0];
        let reply = modem.respond(0, &malformed, "10B329").unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 1, 0, 31, 0]);
    }

    #[test]
    fn recorded_ios5_session_replays_byte_for_byte() {
        // The iOS 5 session reached SIMStatus=NotInserted. Replaying every
        // request through the current responder must reproduce the exact
        // bytes that session received, so later transport fixes cannot change
        // a reply that the stock CommCenter has already been shown to accept.
        // Each USB interface owns an independent QMI client table, so the
        // recorded interfaces are replayed into separate responders.
        set_loader_stage(Some(false));
        for (interface, session) in crate::ios5_qmi_session::IOS5_RECORDED_SESSION {
            let mut modem = Qmi::default();
            for (request, recorded) in session.iter() {
                let reply = modem
                    .respond(*interface, request, "9A334")
                    .unwrap_or_else(|| panic!("no reply on interface {interface} for {request:02x?}"));
                assert_eq!(
                    reply.as_slice(),
                    *recorded,
                    "reply changed on interface {interface} for request {request:02x?}"
                );
            }
        }
        set_loader_stage(None);
    }

    #[test]
    fn sah_transfers_the_whole_osbl_member_for_the_shipped_trek_header() {
        // Trek.Release.bbfw ships header[0] = 11 and header[4] = 450600, so
        // the guest asks for the complete 450640-byte member.
        let mut osbl = vec![0; 450_640];
        osbl[0..4].copy_from_slice(&11u32.to_le_bytes());
        osbl[16..20].copy_from_slice(&450_600u32.to_le_bytes());
        let amss = vec![0; 0x800];
        let mut sah = Sah::from_members(Some(&osbl), Some(&amss));
        let mut response = vec![0; 48];
        response[0..4].copy_from_slice(&2u32.to_le_bytes());
        response[4..8].copy_from_slice(&48u32.to_le_bytes());
        let (_, packets) = sah.accept(&response).unwrap();
        assert_eq!(packets, vec![sah_packet(3, &[0, 0, 450_640])]);
        let (event, packets) = sah.accept(&osbl[..0x400]).unwrap();
        assert_eq!(
            event,
            SahEvent::Data {
                image: 0,
                offset: 0,
                bytes: 0x400,
                image_size: 450_640,
            }
        );
        assert!(packets.is_empty());
        let (event, packets) = sah.accept(&osbl[0x400..]).unwrap();
        assert_eq!(
            event,
            SahEvent::Data {
                image: 0,
                offset: 0x400,
                bytes: 450_640 - 0x400,
                image_size: 450_640,
            }
        );
        assert_eq!(packets, vec![sah_packet(4, &[0, 0])]);
    }

    #[test]
    fn sah_uses_member_lengths_and_caps_requests_at_sixteen_megabytes() {
        let osbl = vec![0; 450_640];
        let amss = vec![0; (SAH_MAX_CHUNK as usize) + 0x800];
        let mut sah = Sah::from_members(Some(&osbl), Some(&amss));
        let mut response = vec![0; 48];
        response[0..4].copy_from_slice(&2u32.to_le_bytes());
        response[4..8].copy_from_slice(&48u32.to_le_bytes());
        let (_, packets) = sah.accept(&response).unwrap();
        assert_eq!(packets, vec![sah_packet(3, &[0, 0, 450_640])]);
        let (event, packets) = sah.accept(&vec![0xaa; 450_640]).unwrap();
        assert_eq!(
            event,
            SahEvent::Data {
                image: 0,
                offset: 0,
                bytes: 450_640,
                image_size: 450_640,
            }
        );
        assert_eq!(packets, vec![sah_packet(4, &[0, 0])]);
        sah.accept(&sah_packet(5, &[])).unwrap();

        let (_, packets) = sah.accept(&response).unwrap();
        assert_eq!(packets, vec![sah_packet(3, &[0, 0, SAH_MAX_CHUNK])]);
        let (_, packets) = sah.accept(&vec![0xbb; SAH_MAX_CHUNK as usize]).unwrap();
        assert_eq!(packets, vec![sah_packet(3, &[0, SAH_MAX_CHUNK, 0x800])]);
        let (_, packets) = sah.accept(&vec![0xcc; 0x800]).unwrap();
        assert_eq!(packets, vec![sah_packet(4, &[0, 0])]);
    }
    #[test]
    fn enumerated_endpoints_match_each_interface_and_have_distinct_addresses() {
        let cfg = configuration();
        assert_eq!(u16::from_le_bytes([cfg[2], cfg[3]]) as usize, cfg.len());
        let mut seen = std::collections::BTreeSet::new();
        let mut index = 9;
        let mut count = 0;
        let mut left = 0;
        while index < cfg.len() {
            let d = &cfg[index..index + cfg[index] as usize];
            match d[1] {
                4 => {
                    assert_eq!(left, 0);
                    assert_eq!(d[2], count);
                    count += 1;
                    left = d[4];
                }
                5 => {
                    assert!(left > 0);
                    left -= 1;
                    assert!(seen.insert(d[2]));
                    assert!((1..16).contains(&(d[2] & 0x7f)));
                }
                0x24 => {
                    assert_eq!(d[3] + 1, d[4]);
                }
                _ => panic!("unexpected descriptor"),
            }
            index += d.len();
        }
        assert_eq!((count, left), (cfg[4], 0));
    }

    #[test]
    fn ios5_9b206_with_loader_stage_shares_ios6_qmi_sync_revision_bsp_dms_uim_and_nas() {
        let sim = Sim::synthetic("46007");
        let alloc = |service: u8, txid: u8| -> [u8; 16] {
            [1, 15, 0, 0, 0, 0, 0, txid, 0x22, 0, 4, 0, 1, 1, 0, service]
        };
        let req = |service: u8, client: u8, txid: u8, msg: u16, tlvs: &[u8]| -> Vec<u8> {
            let mut pkt = vec![1, 0, 0, 0, service, client, 0, txid, 0];
            pkt.extend(msg.to_le_bytes());
            pkt.extend((tlvs.len() as u16).to_le_bytes());
            pkt.extend_from_slice(tlvs);
            let total = (pkt.len() - 1) as u16;
            pkt[1..3].copy_from_slice(&total.to_le_bytes());
            pkt
        };
        let err_of = |reply: &[u8]| u16::from_le_bytes([reply[18], reply[19]]);

        set_loader_stage(Some(true));
        let mut qmi = Qmi::default();

        // 1. QMI_CTL_SYNC (0, 0x27) only clears the interface it arrives on.
        let dms_if5 = qmi.respond_with(5, &alloc(2, 1), "9B206", Some(&sim)).unwrap()[23];
        let _dms_if7 = qmi.respond_with(7, &alloc(2, 2), "9B206", Some(&sim)).unwrap()[23];
        let sync_if7 = [1, 11, 0, 0, 0, 0, 0, 3, 0x27, 0, 0, 0];
        qmi.respond_with(7, &sync_if7, "9B206", Some(&sim)).unwrap();
        assert!(qmi.clients.contains(&(5, 2, dms_if5)), "if=7 sync must not wipe if=5 client");
        assert!(!qmi.clients.iter().any(|&(link, _, _)| link == 7), "if=7 sync clears if=7");

        // 2. DMS 0x0023 revision carries 9B206 Trek-2.0.12 build timestamp; 0x0001 queues DMS 0x0010 indication.
        let rev = qmi.respond_with(5, &req(2, dms_if5, 1, 0x0023, &[]), "9B206", Some(&sim)).unwrap();
        assert_eq!(err_of(&rev), 0);
        assert_eq!(std::str::from_utf8(&rev[23..]).unwrap(), "2.0.12 04/16/2012 23:04:27");
        let dms_ev = qmi.respond_with(5, &req(2, dms_if5, 2, 0x0001, &[0x14, 1, 0, 1]), "9B206", Some(&sim)).unwrap();
        assert_eq!(err_of(&dms_ev), 0);
        let dms_inds = qmi.take_indications();
        assert_eq!(dms_inds.len(), 1);
        assert_eq!((dms_inds[0].0, dms_inds[0].1[4], u16::from_le_bytes([dms_inds[0].1[9], dms_inds[0].1[10]])), (5, 2, 0x0010));

        // 3. BSP 0xb001 / 0xb002 / 0xb003 succeed with TLV 0x03 / 0x01 / 0x11.
        let bsp = qmi.respond_with(5, &alloc(0xe2, 4), "9B206", Some(&sim)).unwrap()[23];
        for msg in [0xb001u16, 0xb002, 0xb003] {
            let reply = qmi.respond_with(5, &req(0xe2, bsp, 1, msg, &[]), "9B206", Some(&sim)).unwrap();
            assert_eq!(err_of(&reply), 0, "BSP {msg:#x} succeeds on 9B206");
            assert_eq!(&reply[20..27], &[0x03, 4, 0, 0, 0, 2, 0], "BSP {msg:#x} TLV 0x03");
            if msg == 0xb001 {
                assert_eq!(&reply[27..30], &[0x01, 8, 0], "BSP 0xb001 TLV 0x01");
            }
            if msg == 0xb003 {
                assert_eq!(&reply[27..30], &[0x11, 8, 0], "BSP 0xb003 TLV 0x11");
            }
        }

        // 4. UIM 0x2a / 0x24 / 0x20 succeed with SW1=0x90 and file data.
        let uim = qmi.respond_with(5, &alloc(11, 5), "9B206", Some(&sim)).unwrap()[23];
        let uim_2a = qmi.respond_with(5, &req(11, uim, 1, 0x002a, &[1, 2, 0, 0, 0]), "9B206", Some(&sim)).unwrap();
        assert_eq!(err_of(&uim_2a), 0);
        let imsi_file_tlv = [1, 2, 0, 0, 0, 2, 7, 0, 0x07, 0x6f, 4, 0x00, 0x3f, 0xff, 0x7f];
        let uim_24 = qmi.respond_with(5, &req(11, uim, 2, 0x0024, &imsi_file_tlv), "9B206", Some(&sim)).unwrap();
        assert_eq!(err_of(&uim_24), 0);
        assert_eq!(&uim_24[20..25], &[0x10, 2, 0, 0x90, 0x00]);
        let uim_20 = qmi.respond_with(5, &req(11, uim, 3, 0x0020, &imsi_file_tlv), "9B206", Some(&sim)).unwrap();
        assert_eq!(err_of(&uim_20), 0);
        assert_eq!(&uim_20[20..25], &[0x10, 2, 0, 0x90, 0x00]);

        // 5. NAS 0x2c / 0x34 / 0x3b / 0x20 / 0x24 and 0x0002 (TLV 0x12) / 0x0003 indications.
        let nas = qmi.respond_with(5, &alloc(3, 6), "9B206", Some(&sim)).unwrap()[23];
        for msg in [0x002cu16, 0x0034, 0x003b, 0x0020, 0x0024] {
            let reply = qmi.respond_with(5, &req(3, nas, 1, msg, &[]), "9B206", Some(&sim)).unwrap();
            assert_eq!(err_of(&reply), 0, "NAS {msg:#x} succeeds on 9B206");
        }
        let nas_ev = qmi.respond_with(5, &req(3, nas, 2, 0x0002, &[0x12, 1, 0, 1]), "9B206", Some(&sim)).unwrap();
        assert_eq!(err_of(&nas_ev), 0);
        let sig_inds = qmi.take_indications();
        assert_eq!(sig_inds.len(), 1);
        assert_eq!((sig_inds[0].0, sig_inds[0].1[4], u16::from_le_bytes([sig_inds[0].1[9], sig_inds[0].1[10]])), (5, 3, 0x0010));

        let nas_reg = qmi.respond_with(5, &req(3, nas, 3, 0x0003, &[0x10, 1, 0, 1]), "9B206", Some(&sim)).unwrap();
        assert_eq!(err_of(&nas_reg), 0);
        let ss_inds = qmi.take_indications();
        assert_eq!(ss_inds.len(), 1);
        assert_eq!((ss_inds[0].0, ss_inds[0].1[4], u16::from_le_bytes([ss_inds[0].1[9], ss_inds[0].1[10]])), (5, 3, 0x0024));

        set_loader_stage(None);
    }

    #[test]
    fn ios5_9b206_without_loader_stage_and_9a334_keep_stock_ios5_qmi_behaviour() {
        let sim = Sim::synthetic("46007");
        let alloc = |service: u8, txid: u8| -> [u8; 16] {
            [1, 15, 0, 0, 0, 0, 0, txid, 0x22, 0, 4, 0, 1, 1, 0, service]
        };
        let req = |service: u8, client: u8, txid: u8, msg: u16, tlvs: &[u8]| -> Vec<u8> {
            let mut pkt = vec![1, 0, 0, 0, service, client, 0, txid, 0];
            pkt.extend(msg.to_le_bytes());
            pkt.extend((tlvs.len() as u16).to_le_bytes());
            pkt.extend_from_slice(tlvs);
            let total = (pkt.len() - 1) as u16;
            pkt[1..3].copy_from_slice(&total.to_le_bytes());
            pkt
        };
        let err_of = |reply: &[u8]| u16::from_le_bytes([reply[18], reply[19]]);

        for (build, switch) in [("9B206", false), ("9A334", false)] {
            set_loader_stage(Some(switch));
            let mut qmi = Qmi::default();
            let dms = qmi.respond_with(5, &alloc(2, 1), build, Some(&sim)).unwrap()[23];
            let bsp = qmi.respond_with(5, &alloc(0xe2, 2), build, Some(&sim)).unwrap()[23];
            let nas = qmi.respond_with(5, &alloc(3, 3), build, Some(&sim)).unwrap()[23];
            let uim = qmi.respond_with(5, &alloc(11, 4), build, Some(&sim)).unwrap()[23];

            let rev = qmi.respond_with(5, &req(2, dms, 1, 0x0023, &[]), build, Some(&sim)).unwrap();
            assert_eq!(std::str::from_utf8(&rev[23..]).unwrap(), "1.0.11", "{build} switch={switch}");
            assert_eq!(err_of(&qmi.respond_with(5, &req(0xe2, bsp, 1, 0xb001, &[]), build, Some(&sim)).unwrap()), 0x5e);
            assert_eq!(err_of(&qmi.respond_with(5, &req(3, nas, 1, 0x002c, &[]), build, Some(&sim)).unwrap()), 0x5e);
            assert_eq!(err_of(&qmi.respond_with(5, &req(3, nas, 2, 0x0020, &[]), build, Some(&sim)).unwrap()), 13);
            assert_eq!(err_of(&qmi.respond_with(5, &req(11, uim, 1, 0x002a, &[1, 2, 0, 0, 0]), build, Some(&sim)).unwrap()), 0x5e);
            qmi.respond_with(5, &req(2, dms, 2, 0x0001, &[0x14, 1, 0, 1]), build, Some(&sim)).unwrap();
            qmi.respond_with(5, &req(3, nas, 3, 0x0002, &[0x12, 1, 0, 1]), build, Some(&sim)).unwrap();
            assert!(qmi.take_indications().is_empty(), "{build} switch={switch} queues no indications");

            // CTL SYNC clears whole table when not sharing iOS 6 answers.
            let sync_if7 = [1, 11, 0, 0, 0, 0, 0, 5, 0x27, 0, 0, 0];
            qmi.respond_with(7, &sync_if7, build, Some(&sim)).unwrap();
            assert!(qmi.clients.is_empty(), "{build} switch={switch} sync resets all");
        }

        // 6.x (10B329 / 10A403) must NOT fire NAS 0x10 indication on TLV 0x12.
        set_loader_stage(None);
        for (build, expected_rev) in [("10A403", "3.0.04 08/15/2012 12:22:13"), ("10B329", "3.4.03 02/13/2013 13:39:16")] {
            let mut qmi = Qmi::default();
            let dms = qmi.respond_with(5, &alloc(2, 1), build, Some(&sim)).unwrap()[23];
            let nas = qmi.respond_with(5, &alloc(3, 2), build, Some(&sim)).unwrap()[23];
            let rev = qmi.respond_with(5, &req(2, dms, 1, 0x0023, &[]), build, Some(&sim)).unwrap();
            assert_eq!(std::str::from_utf8(&rev[23..]).unwrap(), expected_rev);
            qmi.respond_with(5, &req(3, nas, 1, 0x0002, &[0x12, 1, 0, 1]), build, Some(&sim)).unwrap();
            assert!(qmi.take_indications().is_empty(), "{build} keeps TLV 0x12 silent");
        }
    }

    #[test]
    fn ios5_9b206_defaults_to_single_pass_loader_without_affecting_other_builds() {
        set_loader_stage(None);
        set_single_pass(None);
        set_stale_handle_alias(None);
        assert!(loader_stage_enabled(), "loader_stage defaults to on");
        assert!(single_pass_enabled(), "single_pass defaults to on");
        assert!(!stale_handle_alias_enabled(), "stale_handle_alias stays off by default");

        // 9B206 gets single-pass all-interface publication, 2.0.12 revision, and shared iOS 6 answers.
        set_ios5_9b206(true);
        set_qmi_staged(false);
        for iface in 0..=12 {
            assert!(interface_present(iface), "9B206 default publishes interface {iface}");
        }
        assert!(shares_ios6_answers("9B206"));
        assert_eq!(revision("9B206"), "2.0.12 04/16/2012 23:04:27");
        set_ios5_9b206(false);

        // 9A334 shares modern QMI answers and 1.0.11 timestamped revision; 6.x stays unchanged.
        assert!(shares_ios6_answers("9A334"));
        assert_eq!(revision("9A334"), "1.0.11 09/11/2011 12:00:28");
        assert!(shares_ios6_answers("10A403"));
        assert_eq!(revision("10A403"), "3.0.04 08/15/2012 12:22:13");
        assert!(shares_ios6_answers("10B329"));
        assert_eq!(revision("10B329"), "3.4.03 02/13/2013 13:39:16");
    }

    #[test]
    fn ios5_9a334_defaults_to_modern_qmi_answers_revision_and_nas_tlv_0x12() {
        set_loader_stage(None);
        let sim = Sim::synthetic("46007");
        let alloc = |service: u8, txid: u8| -> [u8; 16] {
            [1, 15, 0, 0, 0, 0, 0, txid, 0x22, 0, 4, 0, 1, 1, 0, service]
        };
        let req = |service: u8, client: u8, txid: u8, msg: u16, tlvs: &[u8]| -> Vec<u8> {
            let mut pkt = vec![1, 0, 0, 0, service, client, 0, txid, 0];
            pkt.extend(msg.to_le_bytes());
            pkt.extend((tlvs.len() as u16).to_le_bytes());
            pkt.extend_from_slice(tlvs);
            let total = (pkt.len() - 1) as u16;
            pkt[1..3].copy_from_slice(&total.to_le_bytes());
            pkt
        };
        let err_of = |reply: &[u8]| u16::from_le_bytes([reply[18], reply[19]]);

        let mut qmi = Qmi::default();
        // 1. QMI_CTL_SYNC only clears the interface it arrives on.
        let dms_if5 = qmi.respond_with(5, &alloc(2, 1), "9A334", Some(&sim)).unwrap()[23];
        let _dms_if7 = qmi.respond_with(7, &alloc(2, 2), "9A334", Some(&sim)).unwrap()[23];
        let sync_if7 = [1, 11, 0, 0, 0, 0, 0, 3, 0x27, 0, 0, 0];
        qmi.respond_with(7, &sync_if7, "9A334", Some(&sim)).unwrap();
        assert!(qmi.clients.contains(&(5, 2, dms_if5)), "9A334 if=7 sync must not wipe if=5");

        // 2. DMS 0x0023 revision carries 1.0.11 timestamp; 0x0001 queues DMS 0x0010 indication.
        let rev = qmi.respond_with(5, &req(2, dms_if5, 1, 0x0023, &[]), "9A334", Some(&sim)).unwrap();
        assert_eq!(err_of(&rev), 0);
        assert_eq!(std::str::from_utf8(&rev[23..]).unwrap(), "1.0.11 09/11/2011 12:00:28");
        qmi.respond_with(5, &req(2, dms_if5, 2, 0x0001, &[0x14, 1, 0, 1]), "9A334", Some(&sim)).unwrap();
        let dms_inds = qmi.take_indications();
        assert_eq!(dms_inds.len(), 1);
        assert_eq!((dms_inds[0].0, dms_inds[0].1[4], u16::from_le_bytes([dms_inds[0].1[9], dms_inds[0].1[10]])), (5, 2, 0x0010));

        // 3. BSP 0x7701 / 0x7702 / 0xb001..0xb003, WMS 0x32/0x38/0x39/0x3a, UIM 0x2a/0x24/0x20, NAS 0x2c/0x34/0x3b/0x20/0x24.
        let bsp = qmi.respond_with(3, &alloc(0xe2, 4), "9A334", Some(&sim)).unwrap()[23];
        assert_eq!(err_of(&qmi.respond_with(3, &req(0xe2, bsp, 1, 0x7701, &[0x14, 4, 0, 0, 0, 0, 0]), "9A334", Some(&sim)).unwrap()), 0);
        assert_eq!(err_of(&qmi.respond_with(3, &req(0xe2, bsp, 2, 0x7702, &[0x11, 4, 0, 0, 0, 0, 0]), "9A334", Some(&sim)).unwrap()), 0);
        assert_eq!(err_of(&qmi.respond_with(3, &req(0xe2, bsp, 3, 0xb001, &[]), "9A334", Some(&sim)).unwrap()), 0);

        let wms = qmi.respond_with(5, &alloc(5, 5), "9A334", Some(&sim)).unwrap()[23];
        for msg in [0x0032u16, 0x0038, 0x0039, 0x003a] {
            assert_eq!(err_of(&qmi.respond_with(5, &req(5, wms, 1, msg, &[]), "9A334", Some(&sim)).unwrap()), 0);
        }

        let uim = qmi.respond_with(5, &alloc(11, 6), "9A334", Some(&sim)).unwrap()[23];
        assert_eq!(err_of(&qmi.respond_with(5, &req(11, uim, 1, 0x002a, &[1, 2, 0, 0, 0]), "9A334", Some(&sim)).unwrap()), 0);
        let imsi_file_tlv = [1, 2, 0, 0, 0, 2, 7, 0, 0x07, 0x6f, 4, 0x00, 0x3f, 0xff, 0x7f];
        assert_eq!(err_of(&qmi.respond_with(5, &req(11, uim, 2, 0x0024, &imsi_file_tlv), "9A334", Some(&sim)).unwrap()), 0);
        assert_eq!(err_of(&qmi.respond_with(5, &req(11, uim, 3, 0x0020, &imsi_file_tlv), "9A334", Some(&sim)).unwrap()), 0);

        // 4. NAS 0x0002 (TLV 0x12) triggers 0x0010 signal strength indication; 0x0003 triggers 0x0024 serving system indication.
        let nas = qmi.respond_with(5, &alloc(3, 7), "9A334", Some(&sim)).unwrap()[23];
        for msg in [0x002cu16, 0x0034, 0x003b, 0x0020, 0x0024] {
            assert_eq!(err_of(&qmi.respond_with(5, &req(3, nas, 1, msg, &[]), "9A334", Some(&sim)).unwrap()), 0);
        }
        qmi.respond_with(5, &req(3, nas, 2, 0x0002, &[0x12, 1, 0, 1]), "9A334", Some(&sim)).unwrap();
        let sig_inds = qmi.take_indications();
        assert_eq!(sig_inds.len(), 1);
        assert_eq!((sig_inds[0].0, sig_inds[0].1[4], u16::from_le_bytes([sig_inds[0].1[9], sig_inds[0].1[10]])), (5, 3, 0x0010));
        qmi.respond_with(5, &req(3, nas, 3, 0x0003, &[0x10, 1, 0, 1]), "9A334", Some(&sim)).unwrap();
        let ss_inds = qmi.take_indications();
        assert_eq!(ss_inds.len(), 1);
        assert_eq!((ss_inds[0].0, ss_inds[0].1[4], u16::from_le_bytes([ss_inds[0].1[9], ss_inds[0].1[10]])), (5, 3, 0x0024));
    }
}
