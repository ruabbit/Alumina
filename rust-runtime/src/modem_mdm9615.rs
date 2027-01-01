//! Virtual Qualcomm MDM9615 baseband ("Mav5") of the iPhone 5
//! (`iPhone5,1` / N41AP and `iPhone5,2` / N42AP).
//!
//! The host side drives it over the same HSIC USB function layout and QMUX
//! services as the iPhone 4s Trek modem, so the USB descriptors, the Sahara
//! data loop and the QMI answers stay in `modem_usb`. This module holds what
//! the iPhone 5 firmware (10A405, 10B329) does differently:
//!
//! - the booted product id is 0x9034 (Trek: 0x9001); the loader stays 0x9008;
//! - the IOKit baseband class is `AppleBasebandN41`;
//! - the first-stage loader is asked with DLOAD commands 0x16, 0x17 and 0x18
//!   (serial number, chip id, key hash) in place of Trek's 0x14;
//! - the second stage sends six images instead of two, and reads the SBL's
//!   Sahara version out of the Hello packet's reserved words;
//! - the firmware package and the revision string.
//!
//! Everything here is reached only through `Device::is_mdm9615_baseband`.

use anyhow::{Context, Result, ensure};

pub const PRODUCT_ID: u32 = 0x9034;
/// `BbChipID` of both boards' BuildManifest.plist.
const CHIP_ID: u32 = 0x006f_10e1;
pub const RELEASE_ARCHIVE: &str = "/usr/standalone/update/Mav5.Release.bbfw";
/// Where CommCenter's EUR4 boot controller looks for the package: firmware
/// path, prefix `Mav5-` and `personalized.zip` (10B329 0x42fa58).
pub const PERSONALIZED_ARCHIVE: &str = "/usr/local/standalone/firmware/Baseband/Mav5/Mav5-personalized.zip";
/// Members of the release archive the updater loads (BBUEUR4UpdateSource).
pub const MEMBERS: [&str; 8] = [
    "restoresbl1.mbn", "sbl1.mbn", "sbl2.mbn", "rpm.mbn", "apps.mbn", "dsp1.mbn", "dsp2.mbn", "dsp3.mbn",
];
/// The order BBUEUR4UpdateSource queues the second stage in (10B329
/// CommCenter 0x675500: image ids 0x4002, 0x4001, 0x4005, 0x4006, 0x4004 and
/// 0x4003). The programmer walks its own list and only logs the image id of a
/// read request, so the target has to ask for the images in this order.
const SECOND_STAGE: [&str; 6] = ["rpm.mbn", "sbl2.mbn", "dsp2.mbn", "dsp3.mbn", "dsp1.mbn", "apps.mbn"];

struct Firmware {
    build: &'static str,
    /// Version, build date and build time as stored next to each other in
    /// `dsp2.mbn` (0x18a81b8 region in 3.04.25, 0x18536b0 in 1.00.16).
    revision: &'static str,
    archive_sha256: &'static str,
    /// Build whose recorded QMI reply shapes in `modem_usb` this one shares.
    dialect: &'static str,
}
const FIRMWARE: [Firmware; 2] = [
    Firmware {
        build: "10A405",
        revision: "1.00.16 08/30/2012 17:16:08",
        archive_sha256: "d404850e578aeded4d9456ef723d2589d7d65873fe99e461f989080181420f11",
        dialect: "10A403",
    },
    Firmware {
        build: "10B329",
        revision: "3.04.25 01/11/2013 20:14:19",
        archive_sha256: "f511a1d36fff3116d487166e1917410cccca15043b885fae0df861d6d1500484",
        dialect: "10B329",
    },
];
fn firmware(build: &str) -> Option<&'static Firmware> {
    FIRMWARE.iter().find(|firmware| firmware.build == build)
}
/// `None` for a build whose baseband firmware has not been read.
pub fn revision(build: &str) -> Option<&'static str> {
    firmware(build).map(|firmware| firmware.revision)
}
pub fn firmware_version(build: &str) -> Option<&'static str> {
    revision(build)?.split_ascii_whitespace().next()
}
pub fn archive_sha256(build: &str) -> Option<&'static str> {
    firmware(build).map(|firmware| firmware.archive_sha256)
}
pub(crate) fn dialect(build: &str) -> Option<&'static str> {
    firmware(build).map(|firmware| firmware.dialect)
}

/// Uncompressed member sizes from a zip archive's central directory.
fn member_sizes(archive: &[u8]) -> Option<Vec<(&[u8], u32)>> {
    let half = |at: usize| Some(u16::from_le_bytes(archive.get(at..at + 2)?.try_into().ok()?) as usize);
    let word = |at: usize| Some(u32::from_le_bytes(archive.get(at..at + 4)?.try_into().ok()?));
    let end = (0..=archive.len().checked_sub(22)?).rev().take(22 + 0xffff)
        .find(|&at| archive[at..].starts_with(b"PK\x05\x06"))?;
    let mut at = word(end + 16)? as usize;
    let mut members = Vec::new();
    for _ in 0..half(end + 10)? {
        if word(at)? != 0x0201_4b50 { return None; }
        let name = half(at + 28)?;
        members.push((archive.get(at + 46..at + 46 + name)?, word(at + 24)?));
        at += 46 + name + half(at + 30)? + half(at + 32)?;
    }
    Some(members)
}

/// The Sahara session of the second stage: SBL1 is running and pulls the
/// remaining images out of the package CommCenter opened.
pub fn second_stage(archive: &[u8]) -> Result<crate::modem_usb::Sah> {
    let members = member_sizes(archive).context("Mav5 firmware archive has no readable directory")?;
    let sizes = SECOND_STAGE.iter().map(|name| {
        members.iter().find(|(member, _)| *member == name.as_bytes()).map(|(_, size)| *size)
            .with_context(|| format!("Mav5 firmware archive has no {name}"))
    }).collect::<Result<Vec<_>>>()?;
    ensure!(sizes.iter().all(|&size| size != 0), "Mav5 firmware archive has an empty image");
    Ok(crate::modem_usb::Sah::with_hello(sizes, HELLO))
}
/// SBL1's Hello after the command and length words (3.04.25 `sbl1.mbn`
/// 0x2a006dbc): version 2, lowest version 1, 0x600-byte command packets, mode,
/// SPI NOR vendor, Sahara version 3, product id and three zero words.
///
/// Mode 0 asks for the pending image. A real SBL1 first runs the "Maverick"
/// manifest exchange (mode 0x100), which authenticates the images; there is
/// nothing to authenticate here, so the session goes straight to the images.
/// The Sahara version matters: below 3 the programmer moves the booted
/// transport from HSIC to a UART (0x678294).
const HELLO: [u32; 10] = [2, 1, 0x600, 0, 0, 3, 0, 0, 0, 0];

/// First-stage loader answers. Commands Trek shares go to `modem_usb`.
pub fn loader_response(request: &[u8], loader_version: &str) -> Option<Vec<u8>> {
    let payload = crate::modem_usb::hdlc_payload(request)?;
    let response = match payload.as_slice() {
        // ETLDLOADCommandParseSerialNumberResponse: bit count, then the bits.
        [0x16] => vec![0x16, 32, 0, 0, 0, 0],
        // ETLDLOADCommandParseChipIDResponse: big-endian bit count (at least
        // 64), a serial word the caller drops, then the chip id.
        [0x17] => {
            let mut response = vec![0x17, 0, 64, 0, 0, 0, 0];
            response.extend(CHIP_ID.to_le_bytes());
            response
        }
        // ETLDLOADCommandParsePkHashResponse: big-endian bit count, then the
        // hash. No key is fused into the virtual part.
        [0x18] => {
            let mut response = vec![0x18, 0, 160];
            response.extend([0; 20]);
            response
        }
        _ => return crate::modem_usb::loader_response(request, loader_version),
    };
    Some(crate::modem_usb::hdlc_frame(&response))
}

/// Whether a launch presents a SIM. Every model does under a real identity
/// that has activation records; an iPhone 5 also does whenever its modem was
/// asked for, so that a virtual identity gets a card, signal and a carrier.
pub fn launch_has_card(device: crate::pack::Device, virtual_identity: bool, has_records: bool, modem_enabled: bool) -> bool {
    !virtual_identity && has_records || device.is_mdm9615_baseband() && modem_enabled
}

/// QMI answers: the Trek ones, plus MDM9615-specific firmware revision and
/// Apple BSP carrier-config/PRI file-transfer commands (`0xe2/0xe00d`,
/// `0xe2/0xa000` -> `0xe2/0xa001`, `0xe2/0xc001`, and committed PRI in `0xe2/0xb003`).
pub fn respond(modem: &mut crate::modem_usb::Qmi, interface: u8, packet: &[u8], build: &str) -> Option<Vec<u8>> {
    let pri = std::cell::Cell::new(None);
    respond_with_pri(modem, interface, packet, build, &pri)
}

pub fn respond_with_pri(
    modem: &mut crate::modem_usb::Qmi,
    interface: u8,
    packet: &[u8],
    build: &str,
    committed_pri: &std::cell::Cell<Option<(u8, u8, u16)>>,
) -> Option<Vec<u8>> {
    let firmware = firmware(build)?;
    if let Some(reply) = handle_mdm9615_bsp(modem, interface, packet, committed_pri) {
        return Some(reply);
    }
    let response = modem.respond(interface, packet, firmware.dialect)?;
    let response = with_revision(response, firmware.revision);
    Some(with_committed_pri(response, committed_pri.get()))
}

fn build_qmi_reply(packet: &[u8], error: u16, extra: &[u8]) -> Vec<u8> {
    let mut response = Vec::with_capacity(20 + extra.len());
    response.extend_from_slice(&packet[..13]);
    response[3] = 0x80;
    response[6] = 0x02;
    response.extend_from_slice(&[2, 4, 0]);
    response.extend_from_slice(&(u16::from(error != 0)).to_le_bytes());
    response.extend_from_slice(&error.to_le_bytes());
    response.extend_from_slice(extra);
    let body = (response.len() - 13) as u16;
    response[11..13].copy_from_slice(&body.to_le_bytes());
    let total = (response.len() - 1) as u16;
    response[1..3].copy_from_slice(&total.to_le_bytes());
    response
}

fn build_qmi_indication(service: u8, client: u8, msg: u16, body: &[u8]) -> Vec<u8> {
    let mut ind = Vec::with_capacity(13 + body.len());
    ind.extend_from_slice(&[1, 0, 0, 0x80, service, client, 4, 0, 0]);
    ind.extend_from_slice(&msg.to_le_bytes());
    ind.extend_from_slice(&(body.len() as u16).to_le_bytes());
    ind.extend_from_slice(body);
    let total = (ind.len() - 1) as u16;
    ind[1..3].copy_from_slice(&total.to_le_bytes());
    ind
}

/// Extracts `<key>PRI Revision</key><string>M.m.r</string>` from a Maverick
/// Carrier Bundle PRI plist uploaded via BSP `0xe2/0xa000`.
fn parse_pri_revision(xml: &[u8]) -> Option<(u8, u8, u16)> {
    let text = std::str::from_utf8(xml).ok()?;
    let after_key = text.split_once("<key>PRI Revision</key>")?.1;
    let after_open = after_key.split_once("<string>")?.1;
    let value = after_open.split_once("</string>")?.0.trim();
    let mut parts = value.split('.');
    let major: u8 = parts.next()?.parse().ok()?;
    let minor: u8 = parts.next()?.parse().ok()?;
    let release: u16 = parts.next()?.parse().ok()?;
    (release < 1000).then_some((major, minor, release))
}

/// Handles MDM9615-specific QMI commands that Trek does not send:
/// - Apple BSP (`0xe2`):
///   - `0xe00d` (`bsp::SetConfig`: IMSI Switch / AllowMultiPDN)
///   - `0xa000` (`QMIFileTransferModel::sendFile`: segmented PRI/PRL/DMU transfer,
///     emitting `0xe2/0xa001` `[file_type, 0]` completion indication after the final segment)
///   - `0xc001` (`bsp::restoreCarrierNV`)
/// - PDS (`0x06`, `locationd` over H5 UART):
///   - `0x0034` (`QMI_PDS_DELETE_GPS_DATA`) and `0xaa03` (Apple vendor PDS request),
///     whose `0x5e` error reply after `0x0049` trips `"locationd Qmi Error Response"` and
///     resets the baseband every ~15 s.
fn handle_mdm9615_bsp(
    modem: &mut crate::modem_usb::Qmi,
    interface: u8,
    packet: &[u8],
    committed_pri: &std::cell::Cell<Option<(u8, u8, u16)>>,
) -> Option<Vec<u8>> {
    if packet.len() < 13
        || packet[0] != 1
        || packet[3] != 0
        || packet[6] != 0
        || u16::from_le_bytes([packet[1], packet[2]]) as usize + 1 != packet.len()
    {
        return None;
    }
    let service = packet[4];
    let client = packet[5];
    let msg = u16::from_le_bytes([packet[9], packet[10]]);
    let handled = matches!(
        (service, msg),
        (0xe2, 0xa000 | 0xc001 | 0xe00d)
            | (0x06, 0x0034 | 0xaa03)
            | (0x03, 0x0033 | 0x0039 | 0x0044)
    );
    if !handled {
        return None;
    }
    let body_len = u16::from_le_bytes([packet[11], packet[12]]) as usize;
    let mut body = packet.get(13..13 + body_len)?;
    if !modem.has_client(interface, service, client) {
        return Some(build_qmi_reply(packet, 7, &[]));
    }
    match (service, msg) {
        (0xe2, 0xc001 | 0xe00d) | (0x06, 0x0034 | 0xaa03) | (0x03, 0x0033 | 0x0039) => Some(build_qmi_reply(packet, 0, &[])),
        // QMI_NAS_GET_PLMN_NAME (0x03/0x0044): TLV 0x10 packs SPN {enc, len} (2B) +
        // short name {enc, ci, spare, len} (4B) + long name {enc, ci, spare, len} (4B).
        // Empty names let CommCenter (0x1c1d1c -> 0x1bc6ec -> 0x1bc7ba) compose the
        // MCC/MNC operator name and let the Carrier Bundle display it; when custom
        // names are explicitly configured, populate them with UCS2-BE (enc = 1).
        (0x03, 0x0044) => {
            let profile = crate::modem_usb::active_profile();
            if !profile.has_custom_names() {
                Some(build_qmi_reply(packet, 0, &[0x10, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]))
            } else {
                let ucs2 = |s: &str| -> Vec<u8> {
                    let mut b = Vec::with_capacity(s.len() * 2);
                    for u in s.encode_utf16() {
                        b.extend(u.to_be_bytes());
                    }
                    b.truncate(120);
                    b
                };
                let spn = profile.effective_spn(None).map(ucs2).unwrap_or_default();
                let short = profile.effective_short_name(None).map(ucs2).unwrap_or_default();
                let long = profile.effective_long_name(None).map(ucs2).unwrap_or_default();
                let mut v = Vec::new();
                v.extend([u8::from(!spn.is_empty()), spn.len() as u8]);
                v.extend_from_slice(&spn);
                v.extend([u8::from(!short.is_empty()), 0, 0, short.len() as u8]);
                v.extend_from_slice(&short);
                v.extend([u8::from(!long.is_empty()), 0, 0, long.len() as u8]);
                v.extend_from_slice(&long);
                let mut tlv10 = Vec::with_capacity(3 + v.len());
                tlv10.push(0x10);
                tlv10.extend_from_slice(&(v.len() as u16).to_le_bytes());
                tlv10.extend_from_slice(&v);
                Some(build_qmi_reply(packet, 0, &tlv10))
            }
        }
        (0xe2, 0xa000) => {
            let mut tlv1 = None;
            while body.len() >= 3 {
                let kind = body[0];
                let len = u16::from_le_bytes([body[1], body[2]]) as usize;
                let value = body.get(3..3 + len)?;
                if kind == 1 {
                    tlv1 = Some(value);
                }
                body = &body[3 + len..];
            }
            let Some(v) = tlv1.filter(|v| v.len() >= 6) else {
                return Some(build_qmi_reply(packet, 48, &[]));
            };
            let file_type = v[0];
            let seg_idx = u16::from_le_bytes([v[2], v[3]]);
            let total_segs = u16::from_le_bytes([v[4], v[5]]);
            if file_type == 2 && seg_idx == 0 {
                if let Some(pri) = parse_pri_revision(&v[6..]) {
                    committed_pri.set(Some(pri));
                }
            }
            if total_segs > 0 && seg_idx.saturating_add(1) >= total_segs {
                let ind_body = [0x01, 2, 0, file_type, 0];
                modem.push_indication(interface, build_qmi_indication(0xe2, client, 0xa001, &ind_body));
            }
            Some(build_qmi_reply(packet, 0, &[]))
        }
        _ => None,
    }
}

/// Appends TLV 0x04 (`kActivationInfoLength` = 13 bytes) with the committed PRI
/// version to a successful `0xe2/0xb003` reply so CommCenter sees the uploaded
/// PRI after its post-transfer soft reset and does not re-push in a loop.
fn with_committed_pri(mut response: Vec<u8>, committed_pri: Option<(u8, u8, u16)>) -> Vec<u8> {
    const HEADER: usize = 13;
    const RESULT: usize = 7;
    let Some((major, minor, release)) = committed_pri else {
        return response;
    };
    let is_b003 = response.get(4) == Some(&0xe2) && response.get(9..11) == Some(&[0x03, 0xb0]);
    if !is_b003 || response.get(HEADER..HEADER + RESULT) != Some(&[2, 4, 0, 0, 0, 0, 0]) {
        return response;
    }
    let mut info = [0u8; 13];
    info[0] = major;
    info[1] = minor;
    info[2..4].copy_from_slice(&release.to_le_bytes());
    response.push(0x04);
    response.extend_from_slice(&(info.len() as u16).to_le_bytes());
    response.extend_from_slice(&info);
    let body = (response.len() - HEADER) as u16;
    response[11..13].copy_from_slice(&body.to_le_bytes());
    let total = (response.len() - 1) as u16;
    response[1..3].copy_from_slice(&total.to_le_bytes());
    response
}
/// Rewrites a successful DMS_GET_REV reply to carry `revision`.
fn with_revision(mut response: Vec<u8>, revision: &str) -> Vec<u8> {
    const HEADER: usize = 13;
    const RESULT: usize = 7;
    let is_revision = response.get(4) == Some(&2) && response.get(9..11) == Some(&[0x23, 0]);
    if !is_revision || response.get(HEADER..HEADER + RESULT) != Some(&[2, 4, 0, 0, 0, 0, 0]) {
        return response;
    }
    response.truncate(HEADER + RESULT);
    response.push(1);
    response.extend((revision.len() as u16).to_le_bytes());
    response.extend(revision.as_bytes());
    let body = (response.len() - HEADER) as u16;
    response[11..13].copy_from_slice(&body.to_le_bytes());
    let total = (response.len() - 1) as u16;
    response[1..3].copy_from_slice(&total.to_le_bytes());
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modem_usb::{Qmi, SahEvent, hdlc_frame, hdlc_payload};

    fn archive(sizes: &[(&str, usize)]) -> Vec<u8> {
        let bytes: Vec<_> = sizes.iter().map(|&(name, size)| (name, vec![0x5a; size])).collect();
        let members: Vec<_> = bytes.iter().map(|(name, data)| (*name, data.as_slice())).collect();
        crate::pack::store_zip(&members)
    }

    #[test]
    fn versions_come_from_each_builds_own_firmware() {
        assert_eq!(firmware_version("10A405"), Some("1.00.16"));
        assert_eq!(firmware_version("10B329"), Some("3.04.25"));
        assert_eq!(firmware_version("10A403"), None, "no iPhone 5 ran 10A403");
        assert_eq!(crate::modem_usb::firmware_version("10B329"), "3.4.03", "iPhone4,1 keeps its own version");
    }

    #[test]
    fn revision_reply_names_mav5_and_leaves_trek_alone() {
        let allocate = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 2];
        let get = [1, 12, 0, 0, 2, 1, 0, 2, 0, 0x23, 0, 0, 0];
        for (build, text) in [("10A405", "1.00.16 08/30/2012 17:16:08"), ("10B329", "3.04.25 01/11/2013 20:14:19")] {
            let mut modem = Qmi::default();
            // Before the client id exists the error reply passes through.
            let refused = respond(&mut modem, 3, &get, build).unwrap();
            assert!(refused.ends_with(&[1, 0, 7, 0]));
            assert!(respond(&mut modem, 3, &allocate, build).unwrap().ends_with(&[1, 2, 0, 2, 1]));
            let reply = respond(&mut modem, 3, &get, build).unwrap();
            assert_eq!(&reply[23..], text.as_bytes());
            assert_eq!(usize::from(u16::from_le_bytes([reply[1], reply[2]])) + 1, reply.len());
            assert_eq!(usize::from(u16::from_le_bytes([reply[11], reply[12]])) + 13, reply.len());
            assert_eq!(usize::from(u16::from_le_bytes([reply[21], reply[22]])), text.len());
        }
        let mut trek = Qmi::default();
        trek.respond(3, &allocate, "10B329").unwrap();
        assert_eq!(&trek.respond(3, &get, "10B329").unwrap()[23..], b"3.4.03 02/13/2013 13:39:16");
        assert!(respond(&mut Qmi::default(), 3, &allocate, "9A334").is_none(), "unknown build");
    }

    #[test]
    fn a_602_era_build_gets_the_ios6_reply_shapes() {
        // Apple's BSP 0x7701 only has its three arrays in the iOS 6 dialect.
        let mut modem = Qmi::default();
        let allocate = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 0xe2];
        assert!(respond(&mut modem, 3, &allocate, "10A405").unwrap().ends_with(&[1, 2, 0, 0xe2, 1]));
        let query = [1, 12, 0, 0, 0xe2, 1, 0, 2, 0, 0x01, 0x77, 0, 0];
        let reply = respond(&mut modem, 3, &query, "10A405").unwrap();
        assert_eq!(&reply[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert_eq!(&reply[20..], &[0x11, 4, 0, 0, 0, 0, 0, 0x12, 4, 0, 0, 0, 0, 0, 0x13, 4, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn loader_answers_the_protocol_two_queries() {
        let ask = |payload: &[u8]| hdlc_payload(&loader_response(&hdlc_frame(payload), "1.0").unwrap()).unwrap();
        assert_eq!(ask(&[0x16]), [0x16, 32, 0, 0, 0, 0]);
        let chip = ask(&[0x17]);
        assert_eq!(u16::from_be_bytes([chip[1], chip[2]]), 64);
        assert_eq!(chip[7..11], CHIP_ID.to_le_bytes());
        let hash = ask(&[0x18]);
        assert_eq!(usize::from(u16::from_be_bytes([hash[1], hash[2]])), (hash.len() - 3) * 8);
        // Shared commands, and nothing new for Trek.
        assert_eq!(ask(&[7]), [8, 1, 1, 2, 0, 0, 0, 0]);
        assert_eq!(ask(&[5, 0, 0, 0, 0]), [2]);
        assert!(crate::modem_usb::loader_response(&hdlc_frame(&[0x17]), "1.0").is_none());
        let mut corrupt = hdlc_frame(&[0x17]);
        corrupt[1] ^= 1;
        assert!(loader_response(&corrupt, "1.0").is_none());
    }

    #[test]
    fn second_stage_requests_every_image_in_the_updaters_order() {
        let sizes = [("restoresbl1.mbn", 9), ("sbl1.mbn", 8), ("sbl2.mbn", 120), ("rpm.mbn", 110),
            ("apps.mbn", 160), ("dsp1.mbn", 130), ("dsp2.mbn", 140), ("dsp3.mbn", 150), ("Options.plist", 0)];
        let mut sah = second_stage(&archive(&sizes)).unwrap();
        assert_eq!(sah.image_count(), 6);
        let words = |packet: &[u8]| packet.chunks(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect::<Vec<_>>();
        assert_eq!(words(&sah.hello()), [1, 48, 2, 1, 0x600, 0, 0, 3, 0, 0, 0, 0]);
        let mut hello_response = vec![0u8; 48];
        hello_response[0] = 2;
        hello_response[4] = 48;
        for (index, size) in [110u32, 120, 140, 150, 130, 160].into_iter().enumerate() {
            let (event, packets) = sah.accept(&hello_response).unwrap();
            assert!(matches!(event, SahEvent::HelloResponse { mode: 0, .. }));
            assert_eq!(words(&packets[0]), [3, 20, 0, 0, size], "image {index}");
            // The host may split one read over several bulk writes.
            assert!(sah.accept(&vec![0; 100]).unwrap().1.is_empty());
            let (_, packets) = sah.accept(&vec![0; size as usize - 100]).unwrap();
            assert_eq!(words(&packets[0]), [4, 16, 0, 0]);
            let (event, packets) = sah.accept(&[5, 0, 0, 0, 8, 0, 0, 0]).unwrap();
            assert_eq!(event, SahEvent::Done { image: index as u32 });
            assert_eq!(words(&packets[0]), [6, 12, 0]);
            assert_eq!(packets.len(), if index < 5 { 2 } else { 1 }, "the next Hello follows every image but the last");
            assert_eq!(sah.finished(), index == 5);
        }
    }

    #[test]
    fn a_broken_archive_is_refused() {
        assert!(second_stage(b"").is_err());
        assert!(second_stage(b"PK\x05\x06").is_err());
        assert!(second_stage(&archive(&[("sbl2.mbn", 4)])).is_err(), "missing images");
        let mut truncated = archive(&MEMBERS.map(|name| (name, 4)));
        truncated.drain(..20);
        assert!(second_stage(&truncated).is_err());
    }

    #[test]
    fn only_an_enabled_iphone5_modem_gives_a_virtual_identity_a_card() {
        use crate::pack::Device;
        for device in Device::ALL {
            let iphone5 = matches!(device, Device::IPhone5_1 | Device::IPhone5_2);
            assert_eq!(launch_has_card(device, true, false, true), iphone5, "{device:?}");
            assert_eq!(launch_has_card(device, true, true, true), iphone5, "{device:?}");
            assert!(!launch_has_card(device, true, true, false), "{device:?}: modem off");
            // A real identity with activation records is unchanged everywhere.
            assert!(launch_has_card(device, false, true, false), "{device:?}");
            assert_eq!(launch_has_card(device, false, false, true), iphone5, "{device:?}");
        }
    }

    #[test]
    fn mdm9615_bsp_config_pri_transfer_and_shutdown_mode_work_without_affecting_trek() {
        let mut modem = Qmi::default();
        let pri = std::cell::Cell::new(None);
        let alloc_e2 = [1, 15, 0, 0, 0, 0, 0, 0x20, 0x22, 0, 4, 0, 1, 1, 0, 0xe2];
        let alloc_dms = [1, 15, 0, 0, 0, 0, 0, 0x21, 0x22, 0, 4, 0, 1, 1, 0, 0x02];
        // Unregistered client is refused with error 7.
        let set_cfg = [1, 20, 0, 0, 0xe2, 1, 0, 1, 0, 0x0d, 0xe0, 8, 0, 0x10, 1, 0, 0, 0x11, 1, 0, 0];
        assert!(respond_with_pri(&mut modem, 5, &set_cfg, "10B329", &pri).unwrap().ends_with(&[1, 0, 7, 0]));

        assert!(respond_with_pri(&mut modem, 5, &alloc_e2, "10B329", &pri).unwrap().ends_with(&[1, 2, 0, 0xe2, 1]));
        assert!(respond_with_pri(&mut modem, 5, &alloc_dms, "10B329", &pri).unwrap().ends_with(&[1, 2, 0, 0x02, 1]));

        // 0xe2/0xe00d (SetConfig) and 0xe2/0xc001 (restoreCarrierNV) succeed on MDM9615.
        let r_cfg = respond_with_pri(&mut modem, 5, &set_cfg, "10B329", &pri).unwrap();
        assert_eq!(&r_cfg[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        let restore_nv = [1, 12, 0, 0, 0xe2, 1, 0, 2, 0, 0x01, 0xc0, 0, 0];
        let r_nv = respond_with_pri(&mut modem, 5, &restore_nv, "10B329", &pri).unwrap();
        assert_eq!(&r_nv[13..20], &[2, 4, 0, 0, 0, 0, 0]);

        // Trek Qmi::respond stays untouched (returns 0x5e unsupported for 0xe00d).
        let mut trek = Qmi::default();
        trek.respond(5, &alloc_e2, "10B329").unwrap();
        assert!(trek.respond(5, &set_cfg, "10B329").unwrap().ends_with(&[1, 0, 0x5e, 0]));

        // 0xe2/0xa000 two-segment Maverick PRI transfer commits 0.1.059 and emits 0xe2/0xa001 [2, 0].
        let xml = b"<dict><key>PRI Revision</key><string>0.1.059</string></dict>";
        let make_seg = |txid: u8, seg: u16, total: u16, payload: &[u8]| -> Vec<u8> {
            let mut val = vec![2, 0];
            val.extend_from_slice(&seg.to_le_bytes());
            val.extend_from_slice(&total.to_le_bytes());
            val.extend_from_slice(payload);
            let mut pkt = vec![1, 0, 0, 0, 0xe2, 1, 0, txid, 0, 0x00, 0xa0, 0, 0, 1];
            pkt.extend_from_slice(&(val.len() as u16).to_le_bytes());
            pkt.extend_from_slice(&val);
            let body = (pkt.len() - 13) as u16;
            pkt[11..13].copy_from_slice(&body.to_le_bytes());
            let tot = (pkt.len() - 1) as u16;
            pkt[1..3].copy_from_slice(&tot.to_le_bytes());
            pkt
        };
        let r0 = respond_with_pri(&mut modem, 5, &make_seg(3, 0, 2, xml), "10B329", &pri).unwrap();
        assert_eq!(&r0[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert!(modem.take_indications().is_empty());
        assert_eq!(pri.get(), Some((0, 1, 59)));
        let r1 = respond_with_pri(&mut modem, 5, &make_seg(4, 1, 2, b"</plist>"), "10B329", &pri).unwrap();
        assert_eq!(&r1[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        let inds = modem.take_indications();
        assert_eq!(inds.len(), 1);
        assert_eq!(inds[0].0, 5);
        assert_eq!(inds[0].1[4], 0xe2);
        assert_eq!(&inds[0].1[9..11], &[0x01, 0xa0]);
        assert_eq!(&inds[0].1[13..], &[0x01, 2, 0, 2, 0]);

        // After soft reset (fresh Qmi instance), 0xe2/0xb003 returns TLV 0x04 with committed PRI 0.1.059.
        let mut after_reset = Qmi::default();
        after_reset.respond(5, &alloc_e2, "10B329").unwrap();
        let b003 = [1, 12, 0, 0, 0xe2, 1, 0, 5, 0, 0x03, 0xb0, 0, 0];
        let r_b003 = respond_with_pri(&mut after_reset, 5, &b003, "10B329", &pri).unwrap();
        assert!(r_b003.ends_with(&[0x04, 13, 0, 0, 1, 59, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(usize::from(u16::from_le_bytes([r_b003[1], r_b003[2]])) + 1, r_b003.len());
        assert_eq!(usize::from(u16::from_le_bytes([r_b003[11], r_b003[12]])) + 13, r_b003.len());

        // DMS_SET_OPERATING_MODE(5 = SHUT_DOWN) succeeds cleanly with NO_EFFECT + indication.
        let shutdown = [1, 16, 0, 0, 2, 1, 0, 6, 0, 0x2e, 0, 4, 0, 1, 1, 0, 5];
        let r_sd = respond_with_pri(&mut modem, 5, &shutdown, "10B329", &pri).unwrap();
        assert_eq!(&r_sd[13..24], &[2, 4, 0, 1, 0, 0x1a, 0, 0x10, 1, 0, 5]);
        let sd_inds = modem.take_indications();
        assert_eq!(sd_inds.len(), 1);
        assert_eq!(&sd_inds[0].1[13..], &[0x14, 1, 0, 5]);

        // PDS 0x0034 and 0xaa03 succeed on MDM9615 so locationd never triggers Qmi Error Response.
        let alloc_pds = [1, 15, 0, 0, 0, 0, 0, 0x22, 0x22, 0, 4, 0, 1, 1, 0, 0x06];
        assert!(respond_with_pri(&mut modem, 1, &alloc_pds, "10B329", &pri).unwrap().ends_with(&[1, 2, 0, 0x06, 1]));
        let pds_aa03 = [1, 16, 0, 0, 6, 1, 0, 7, 0, 0x03, 0xaa, 4, 0, 1, 1, 0, 0];
        assert_eq!(&respond_with_pri(&mut modem, 1, &pds_aa03, "10B329", &pri).unwrap()[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        let pds_0034 = [1, 12, 0, 0, 6, 1, 0, 8, 0, 0x34, 0x00, 0, 0];
        assert_eq!(&respond_with_pri(&mut modem, 1, &pds_0034, "10B329", &pri).unwrap()[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        // Trek stays unchanged for 0xaa03.
        trek.respond(1, &alloc_pds, "10B329").unwrap();
        assert!(trek.respond(1, &pds_aa03, "10B329").unwrap().ends_with(&[1, 0, 0x5e, 0]));

        // NAS 0x0033 (SetSystemSelectionPreference), 0x0039 (GetOperatorNameData),
        // and 0x0044 (GetPlmnName -> TLV 0x10 10-byte empty SPN/short/long) succeed on MDM9615.
        let alloc_nas = [1, 15, 0, 0, 0, 0, 0, 0x23, 0x22, 0, 4, 0, 1, 1, 0, 0x03];
        assert!(respond_with_pri(&mut modem, 1, &alloc_nas, "10B329", &pri).unwrap().ends_with(&[1, 2, 0, 0x03, 1]));
        let set_pref = [1, 16, 0, 0, 3, 1, 0, 9, 0, 0x33, 0x00, 4, 0, 0x31, 1, 0, 1];
        assert_eq!(&respond_with_pri(&mut modem, 1, &set_pref, "10B329", &pri).unwrap()[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        let get_op = [1, 12, 0, 0, 3, 1, 0, 10, 0, 0x39, 0x00, 0, 0];
        assert_eq!(&respond_with_pri(&mut modem, 1, &get_op, "10B329", &pri).unwrap()[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        let get_plmn = [1, 19, 0, 0, 3, 1, 0, 11, 0, 0x44, 0x00, 7, 0, 1, 4, 0, 0xcc, 0x01, 0x01, 0x00];
        let r_plmn = respond_with_pri(&mut modem, 1, &get_plmn, "10B329", &pri).unwrap();
        assert_eq!(&r_plmn[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        assert_eq!(&r_plmn[20..], &[0x10, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // Trek stays unchanged for 0x03/0x0044.
        trek.respond(1, &alloc_nas, "10B329").unwrap();
        assert!(trek.respond(1, &get_plmn, "10B329").unwrap().ends_with(&[1, 0, 0x5e, 0]));

        // Registering SysInfoEvents (0x18=1) + CurrentPlmnNameEvent (0x1e=1) queues
        // QMI_NAS_SYS_INFO_IND (0x004e) before QMI_NAS_CURRENT_PLMN_NAME_IND (0x0061),
        // and online_nas_indications reproduces the same order on ONLINE transition.
        crate::modem_usb::set_sim(Some(crate::modem_usb::Sim::synthetic("46001")));
        let reg_nas = [
            1, 20, 0, 0, 3, 1, 0, 12, 0, 0x03, 0x00, 8, 0,
            0x18, 1, 0, 1,
            0x1e, 1, 0, 1,
        ];
        assert_eq!(&respond_with_pri(&mut modem, 1, &reg_nas, "10B329", &pri).unwrap()[13..20], &[2, 4, 0, 0, 0, 0, 0]);
        let reg_inds = modem.take_indications();
        let reg_msgs: Vec<u16> = reg_inds.iter().map(|(_, f)| u16::from_le_bytes([f[9], f[10]])).collect();
        assert!(reg_msgs.contains(&0x004e) && reg_msgs.contains(&0x0061));
        assert!(reg_msgs.iter().position(|&m| m == 0x004e) < reg_msgs.iter().position(|&m| m == 0x0061));
        let plmn_ind = &reg_inds.iter().find(|(_, f)| u16::from_le_bytes([f[9], f[10]]) == 0x0061).unwrap().1;
        assert_eq!(&plmn_ind[13..], &[0x11, 2, 0, 0, 0, 0x12, 4, 0, 0, 0, 0, 0, 0x13, 4, 0, 0, 0, 0, 0]);
        let online_inds = modem.online_nas_indications(1, "10B329");
        let online_msgs: Vec<u16> = online_inds.iter().map(|f| u16::from_le_bytes([f[9], f[10]])).collect();
        assert_eq!(online_msgs, vec![0x004e, 0x0061]);
        crate::modem_usb::set_sim(None);
    }

    /// `ALUMINA_MAV5_ARCHIVES=10A405=/path/a.bbfw:10B329=/path/b.bbfw` checks
    /// the shipped packages themselves.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs the iPhone 5 firmware packages"]
    fn the_shipped_packages_match_the_table_and_transfer_completely() {
        let archives = std::env::var("ALUMINA_MAV5_ARCHIVES").unwrap();
        for (build, path) in archives.split(':').map(|entry| entry.split_once('=').unwrap()) {
            let source = std::fs::read(path).unwrap();
            assert_eq!(crate::pack::asset_digest(&source), archive_sha256(build).unwrap());
            let files = crate::pack::personalized_mav5(&source).unwrap();
            assert_eq!(files.len(), 8);
            let file = |name: &str| &files.iter().find(|(path, _)| path.ends_with(&format!("/{name}"))).unwrap().1;
            let text = revision(build).unwrap().split(' ').collect::<Vec<_>>();
            let dsp2 = file("dsp2.mbn");
            for part in text {
                assert!(dsp2.windows(part.len()).any(|w| w == part.as_bytes()), "{build}: {part} is not in dsp2.mbn");
            }
            let archive = file("Mav5-personalized.zip");
            let mut sah = second_stage(archive).unwrap();
            let mut hello_response = vec![0u8; 48];
            hello_response[0] = 2;
            hello_response[4] = 48;
            for name in SECOND_STAGE {
                let image = file(name);
                let (_, mut packets) = sah.accept(&hello_response).unwrap();
                while packets[0][0] == 3 {
                    let at = |i: usize| u32::from_le_bytes(packets[0][i..i + 4].try_into().unwrap()) as usize;
                    let chunk = image[at(12)..at(12) + at(16)].to_vec();
                    packets = sah.accept(&chunk).unwrap().1;
                }
                assert_eq!(packets[0][0], 4, "{build}: {name}");
                sah.accept(&[5, 0, 0, 0, 8, 0, 0, 0]).unwrap();
            }
            assert!(sah.finished());
        }
    }
}
