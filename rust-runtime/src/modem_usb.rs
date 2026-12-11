//! USB configuration for the virtual offline N94 modem. Interface class and
//! endpoint counts follow the board profile. Endpoint addresses and CDC union
//! descriptors describe the virtual controller's own wiring.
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
fn hdlc_frame(payload: &[u8]) -> Vec<u8> {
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
fn hdlc_payload(frame: &[u8]) -> Option<Vec<u8>> {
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
        sah_packet(1, &[1, 1, 0, 0])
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
// Experiment switch for the card-present path. The acceptance gate and the
// recorded iOS 5 session both require the empty-slot answer, so this stays
// off unless the caller explicitly asks for the SIM-present experiment.
fn sim_present() -> bool {
    std::env::var_os("ALUMINA_SIM_PRESENT").is_some()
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

// EF contents of the SIM-present experiment. These are synthetic test-card
// values: GID1/GID2, EF.IMSI 46000 1234567890, EF.ICCID 89860000000000000001
// (Luhn-valid), and two zero bytes for every other file CommCenter reads.
fn uim_file(file_id: u16) -> Vec<u8> {
    match file_id {
        0x6f3e => vec![0x01, 0x02, 0x03, 0x04], // EF.GID1
        0x6f3f => vec![0x05, 0x06, 0x07, 0x08], // EF.GID2
        0x6f07 | 0x6f40 => vec![0x08, 0x64, 0x00, 0x10, 0x32, 0x54, 0x76, 0x98, 0xf0], // EF.IMSI
        0x2fe2 => vec![0x98, 0x68, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10], // EF.ICCID
        _ => vec![0, 0],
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
    ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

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
        self.respond_with(interface, packet, build, sim_present())
    }

    fn respond_with(
        &mut self,
        interface: u8,
        packet: &[u8],
        build: &str,
        sim_present: bool,
    ) -> Option<Vec<u8>> {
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
                if is_ios6(build) {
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
            (0xe2, 0x7701 | 0x7702) if is_ios6(build) => {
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
            (0xe2, 0xb001 | 0xb002 | 0xb003) if is_ios6(build) => {
                tlv(&mut extra, 0x03, &[0, 0, 2, 0]);
                if msg == 0xb001 {
                    tlv(&mut extra, 0x01, &[0x53, 0x4e, 0x30, 0x31, 0x41, 0x4c, 0x55, 0x4d]);
                }
            }
            (2, 0x3c | 0x24) => error = 102, // No ICCID or MSISDN on an empty slot.
            (2, 0x25) => error = 74, // This virtual board has no factory equipment identifiers.
            (2, 0x30) => error = 16, // No provisioned CDMA PRL.
            (2, 0x2d) => tlv(&mut extra, 1, &[self.operating_mode]),
            (2, 0x2e) => match fields.get(&1).copied() {
                Some(&[m @ (0 | 1 | 3 | 6 | 7)]) => {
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
                    if is_ios6(build) {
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
            (3, 0x24) => tlv(&mut extra, 1, &[0, 2, 2, 0, 0]),
            (3, 0x20) => error = 13,
            (3, 0x31) => tlv(&mut extra, 1, &[0]),
            // The replies below are what iOS 6 CommCenter parses. The
            // recorded iOS 5 session reached NotInserted with the generic
            // "unsupported" answer for the same messages, so iOS 5 builds keep
            // that answer and the byte-for-byte replay continues to hold.
            (3, 0x2c) if is_ios6(build) => {
                // NAS_GET_ACCOLC. CommCenter's handler (10B329 sub_121EA4)
                // reads TLV 0x01 as a byte without checking for its presence,
                // so a bare success would crash it the same way the empty
                // 0x5557 reply did. One receive chain: access class 0.
                tlv(&mut extra, 1, &[0]);
            }
            (1, 0x0001 | 0x004d) | (5, 0x0032 | 0x0038 | 0x0039 | 0x003a) if is_ios6(build) => {}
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
            (6, 0x0000 | 0x0001 | 0x0036 | 0xaa07 | 0x0027 | 0x0021 | 0x0031 | 0x002d | 0x002c | 0x0057 | 0x0040 | 0x002b | 0x003f | 0x005f) if is_ios6(build) => {}
            // PDS_GET_GPS_SERVICE_STATE. locationd's CLQmiPdsManager::
            // handleResponse treats any error reply to 0x0049 outside its
            // whitelist as a fatal "Qmi Error Response" and resets the radio
            // (measured in candidate 164: the 0x5e reply caused the CommCenter
            // teardown). Reply success with the mandatory TLV 0x01
            // {enabled = 0, tracking state = 0} = GPS disabled.
            (6, 0x49 | 0x20) if is_ios6(build) => tlv(&mut extra, 1, &[0, 0]),
            (2, 1) | (3, 2 | 3) | (9, 3) | (5, 1) => {
                for (&kind, &value) in &fields {
                    self.registrations
                        .insert((interface, service, packet[5], msg, kind), value.to_vec());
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
            (11, 0x2a) if is_ios6(build) && sim_present => {}
            (11, 0x24) if is_ios6(build) && sim_present => match uim_file_id(fields.get(&2).copied()) {
                Some(id) => {
                    tlv(&mut extra, 0x10, &[0x90, 0x00]);
                    tlv(&mut extra, 0x11, &uim_file_attributes(id, uim_file(id).len()));
                }
                None => error = 48,
            },
            (11, 0x20) if is_ios6(build) && sim_present => match uim_file_id(fields.get(&2).copied()) {
                Some(id) => {
                    let data = uim_file(id);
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
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dms_revision_uses_the_format_consumed_by_commcenter() {
        let mut modem = Qmi::default();
        let allocate = [1,15,0,0,0,0,0,0x20,0x22,0,4,0,1,1,0,2];
        let get = [1,12,0,0,2,1,0,2,0,0x23,0,0,0];
        assert!(modem.respond(0, &get, "9A334").unwrap().ends_with(&[1,0,7,0]));
        assert!(modem.respond(0, &allocate, "9A334").unwrap().ends_with(&[1,2,0,2,1]));
        let reply = modem.respond(0, &get, "9A334").unwrap();
        assert_eq!(reply[7..11], get[7..11]);
        assert_eq!(reply[3],0x80);
        // The bare version is what the stock iOS 5 session was answered with.
        assert_eq!(std::str::from_utf8(&reply[23..]).unwrap(), "1.0.11");
        // iOS 6 uses the retail "<version> MM/DD/YYYY HH:MM:SS" form: the
        // iOS 5 amss-revision run answered "1.0.11 09/11/2011 12:00:28" and
        // lockdownd published "1.0.11", while the bare-version session above
        // left lockdownd's BasebandVersion empty.
        for (build, version) in [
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
        let imsi = uim_file(0x6f07);
        assert_eq!(imsi, [0x08, 0x64, 0x00, 0x10, 0x32, 0x54, 0x76, 0x98, 0xf0]);
        assert_eq!(uim_file(0x2fe2), [0x98, 0x68, 0, 0, 0, 0, 0, 0, 0, 0x10]);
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
        let reply = modem.respond_with(5, &request(0x24, &body), "10B329", true).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert_eq!(&reply[20..25], &[0x10, 2, 0, 0x90, 0x00]);
        assert_eq!(&reply[25..28], &[0x11, 26, 0]);
        assert_eq!(&reply[28..], attributes.as_slice());
        tlv(&mut body, 3, &[0; 4]);
        let reply = modem.respond_with(5, &request(0x20, &body), "10B329", true).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert_eq!(&reply[20..25], &[0x10, 2, 0, 0x90, 0x00]);
        assert_eq!(&reply[25..28], &[0x11, 11, 0]); // u16 length + 9 bytes.
        assert_eq!(&reply[28..30], &[9, 0]);
        assert_eq!(&reply[30..], imsi.as_slice());
        // Refresh Register only needs the result.
        let reply = modem.respond_with(5, &request(0x2a, &[1, 2, 0, 0, 0]), "10B329", true).unwrap();
        assert_eq!(reply.len(), 20);
        // Without the experiment switch the recorded generic answer stays.
        let reply = modem.respond_with(5, &request(0x20, &body), "10B329", false).unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 1, 0, 0x5e, 0]);
        assert_eq!(reply.len(), 20);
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
}
