use crate::macho::word;
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
fn mac_address(text: &str) -> Option<[u8; 6]> {
    let mut address = [0u8; 6];
    if text.split(':').count() != 6 {
        return None;
    }
    for (byte, part) in address.iter_mut().zip(text.split(':')) {
        if part.len() != 2 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    Some(address)
}
#[derive(Default)]
pub struct DeviceTree {
    pub nodes: Vec<Node>,
}
pub struct Node {
    props: BTreeMap<String, Vec<u8>>,
    children: Vec<usize>,
    parent: Option<usize>,
}
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.split(|b| *b == 0).next().unwrap_or_default()).into_owned()
}
impl DeviceTree {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut tree = Self::default();
        tree.read_node(data, &mut 0, None, 0)?;
        Ok(tree)
    }
    fn read_node(
        &mut self,
        buf: &[u8],
        at: &mut usize,
        parent: Option<usize>,
        depth: usize,
    ) -> Result<usize> {
        ensure!(depth <= 128, "device tree is too deep");
        let count = word(buf, *at)?;
        let children = word(buf, *at + 4)?;
        *at += 8;
        let mut props = BTreeMap::new();
        for _ in 0..count {
            let key = text(buf.get(*at..*at + 32).context("truncated property name")?);
            let n = (word(buf, *at + 32)? & 0x7fffffff) as usize;
            *at += 36;
            let bytes = buf.get(*at..*at + n).context("truncated property")?;
            props.insert(key, bytes.into());
            *at += n.next_multiple_of(4);
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            props,
            children: vec![],
            parent,
        });
        for _ in 0..children {
            let child = self.read_node(buf, at, Some(id), depth + 1)?;
            self.nodes[id].children.push(child);
        }
        Ok(id)
    }
    // The restore tree reserves these slots for the factory configuration.
    pub fn populate_n94_identity(&mut self) {
        self.populate_device_identity(crate::pack::Device::IPhone4_1);
    }
    pub fn populate_device_identity(&mut self, device: crate::pack::Device) {
        let Some(root) = self.nodes.first_mut() else { return };
        let defaults = match device {
            crate::pack::Device::IPhone4_1 => [
                ("model-number", "MD234"), ("region-info", "LL/A"), ("serial-number", "SIMN94000001"),
            ],
            crate::pack::Device::IPod4_1 => [
                ("model-number", "MC540"), ("region-info", "LL/A"), ("serial-number", "SIMN81000001"),
            ],
        };
        for (key, value) in defaults {
            if let Some(slot) = root.props.get_mut(key)
                && value.len() < slot.len() && slot.iter().all(|byte| *byte == 0) {
                slot[..value.len()].copy_from_slice(value.as_bytes());
            }
        }
    }
    /// Mirror a donor device's factory identity into the restore tree. The JSON
    /// maps tree paths ("IODeviceTree:/chosen") to property values. Strings fill
    /// the NUL-padded slot, numbers are little endian in the slot's own width,
    /// booleans are 32 bit, and "aa:bb:cc:dd:ee:ff" denotes a MAC address.
    pub fn apply_identity(&mut self, identity: &serde_json::Value) -> Result<()> {
        let object = identity
            .as_object()
            .context("device identity must map tree paths to properties")?;
        for (path, properties) in object {
            let node = self
                .find(path)
                .with_context(|| format!("device identity path {path} is not in the tree"))?;
            let properties = properties
                .as_object()
                .with_context(|| format!("device identity {path} must be an object"))?;
            for (key, value) in properties {
                let bytes: Vec<u8> = if let Some(text) = value.as_str() {
                    if let Some(mac) = mac_address(text) {
                        mac.to_vec()
                    } else {
                        ensure!(
                            !text.contains('\0') && !text.is_empty(),
                            "device identity {path}/{key} is not a valid string"
                        );
                        let mut bytes = text.as_bytes().to_vec();
                        bytes.push(0);
                        bytes
                    }
                } else if let Some(flag) = value.as_bool() {
                    u32::from(flag).to_le_bytes().to_vec()
                } else if let Some(number) = value.as_u64() {
                    ensure!(number > 0, "device identity {path}/{key} must be positive");
                    let width = if number <= u32::MAX as u64 { 4 } else { 8 };
                    number.to_le_bytes()[..width].to_vec()
                } else {
                    bail!("device identity {path}/{key} must be a string, number or boolean");
                };
                let props = &mut self.nodes[node].props;
                match props.get_mut(key) {
                    Some(slot) => {
                        ensure!(
                            bytes.len() <= slot.len(),
                            "device identity {path}/{key} does not fit its {} byte slot",
                            slot.len()
                        );
                        slot.fill(0);
                        slot[..bytes.len()].copy_from_slice(&bytes);
                    }
                    None => {
                        props.insert(key.clone(), bytes);
                    }
                }
            }
        }
        Ok(())
    }
    /// Publish the boot display scale for the iPhone 4s Retina framebuffer.
    pub fn populate_n94_display(&mut self) {
        if let Some(chosen) = self.find("IODeviceTree:/chosen")
            && let Some(scale) = self.nodes[chosen].props.get_mut("display-scale")
            && scale.as_slice() == [0; 4] {
            scale.copy_from_slice(&2u32.to_le_bytes());
        }
    }
    /// Board firmware normally populates these fields before publishing the tree.
    pub fn set_default_address(&mut self, path: &str, address: [u8; 6]) {
        if let Some(index) = self.find(path)
            && let Some(mac) = self.nodes[index].props.get_mut("local-mac-address")
            && mac.as_slice() == [0; 6] {
            mac.copy_from_slice(&address);
        }
    }
    pub fn platform_serial(&self) -> Option<&str> {
        let bytes = self.nodes.first()?.props.get("serial-number")?.split(|b| *b == 0).next()?;
        std::str::from_utf8(bytes).ok().filter(|s| !s.is_empty())
    }
    pub fn properties(&self, node: usize) -> &BTreeMap<String, Vec<u8>> {
        &self.nodes[node].props
    }
    pub fn find(&self, path: &str) -> Option<usize> {
        let mut n = 0;
        self.nodes.first()?;
        for part in path
            .strip_prefix("IODeviceTree:/")?
            .split('/')
            .filter(|p| !p.is_empty())
        {
            n = *self.nodes[n].children.iter().find(|&&i| {
                let node = &self.nodes[i];
                let name = node.props.get("name").map(|v| text(v)).unwrap_or_default();
                part == name
                    || node
                        .props
                        .get("AAPL,unit-string")
                        .is_some_and(|v| part == format!("{name}@{}", text(v)))
            })?;
        }
        Some(n)
    }
    pub fn neighbors(&self, index: usize, parents: bool) -> Vec<usize> {
        let node = &self.nodes[index];
        if parents { node.parent.into_iter().collect() } else { node.children.clone() }
    }
    pub fn path(&self, mut index: usize) -> Option<String> {
        let mut parts = Vec::new();
        while let Some(parent) = self.nodes.get(index)?.parent {
            let node = &self.nodes[index];
            let mut name = text(node.props.get("name")?);
            if let Some(unit) = node.props.get("AAPL,unit-string") { name.push('@'); name.push_str(&text(unit)); }
            parts.push(name);
            index = parent;
        }
        parts.reverse();
        Some(format!("IODeviceTree:/{}", parts.join("/")))
    }
    pub fn property(&self, mut n: usize, key: &str, recursive: bool) -> Option<&[u8]> {
        loop {
            let node = self.nodes.get(n)?;
            if let Some(b) = node.props.get(key) {
                return Some(b);
            }
            if !recursive {
                return None;
            }
            n = node.parent?;
        }
    }
}
pub fn mig_string(req: &[u8], at: usize) -> Option<(String, usize)> {
    let n = word(req, at + 4).ok()? as usize;
    let b = req.get(at + 8..at + 8 + n)?;
    if n == 0 {
        return None;
    }
    Some((text(b), at + 8 + n.next_multiple_of(4)))
}
pub fn xml_data(data: &[u8]) -> Vec<u8> {
    let mut out = b"<data>".to_vec();
    out.extend(base64(data));
    out.extend(b"</data>\0");
    out
}
pub fn base64(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for part in data.chunks(3) {
        let bits = (u32::from(part[0]) << 16)
            | (u32::from(*part.get(1).unwrap_or(&0)) << 8)
            | u32::from(*part.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if i > part.len() {
                b'='
            } else {
                ABC[(bits >> shift & 63) as usize]
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, props: &[(&str, &[u8])], children: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend((props.len() as u32 + 1).to_le_bytes());
        out.extend((children.len() as u32).to_le_bytes());
        let name = format!("{name}\0");
        for (key, value) in std::iter::once(("name", name.as_bytes())).chain(props.iter().copied()) {
            let mut slot = [0u8; 32];
            slot[..key.len()].copy_from_slice(key.as_bytes());
            out.extend(slot);
            out.extend((value.len() as u32).to_le_bytes());
            out.extend(value);
            out.extend([0; 3][..(4 - value.len() % 4) % 4].iter());
        }
        for child in children {
            out.extend(child);
        }
        out
    }

    #[test]
    fn mac_address_parser_accepts_only_six_hex_octets() {
        assert_eq!(mac_address("44:d8:84:39:78:0c"), Some([0x44, 0xd8, 0x84, 0x39, 0x78, 0x0c]));
        assert_eq!(mac_address("44:D8:84:39:78:0C"), Some([0x44, 0xd8, 0x84, 0x39, 0x78, 0x0c]));
        for rejected in ["", "N94AP", "44:d8:84:39:78", "44:d8:84:39:78:0c:0e", "44:d8:84:39:78:0", "44:dg:84:39:78:0c"] {
            assert_eq!(mac_address(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn donor_identity_fills_the_factory_slots_without_overflowing_them() -> Result<()> {
        let chosen = node("chosen", &[("unique-chip-id", &[0; 8]), ("chip-id", &[0; 4]), ("production-cert", &[0; 4]), ("die-id", &[0; 8])], &[]);
        let wlan = node("wlan", &[("local-mac-address", &[0; 6])], &[]);
        let ehci = node("usb-ehci", &[], &[wlan]);
        let usb = node("usb-complex", &[], &[ehci]);
        let bluetooth = node("bluetooth", &[("local-mac-address", &[0; 6])], &[]);
        let uart = node("uart3", &[], &[bluetooth]);
        let arm = node("arm-io", &[], &[usb, uart]);
        let root = node(
            "device-tree",
            &[("serial-number", &[0; 16]), ("mlb-serial-number", &[0; 32])],
            &[chosen, arm],
        );
        let mut tree = DeviceTree::parse(&root)?;
        let identity: serde_json::Value = serde_json::json!({
            "IODeviceTree:/": {"serial-number": "C37H3N3NDTC0", "mlb-serial-number": "C072027TN8RDR42D"},
            "IODeviceTree:/chosen": {
                "unique-chip-id": 4003045371145u64,
                "die-id": 4196307795703570496u64,
                "chip-id": 35136,
                "production-cert": true,
            },
            "IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan": {"local-mac-address": "44:d8:84:39:78:0c"},
            "IODeviceTree:/arm-io/uart3/bluetooth": {"local-mac-address": "44:d8:84:39:78:0d"},
        });
        tree.apply_identity(&identity)?;

        let root = &tree.nodes[0].props;
        assert_eq!(&root["serial-number"][..13], b"C37H3N3NDTC0\0");
        assert!(root["serial-number"][13..].iter().all(|byte| *byte == 0));
        assert_eq!(text(&root["mlb-serial-number"]), "C072027TN8RDR42D");
        let chosen = tree.find("IODeviceTree:/chosen").unwrap();
        assert_eq!(tree.properties(chosen)["unique-chip-id"], 4003045371145u64.to_le_bytes());
        assert_eq!(tree.properties(chosen)["die-id"], 4196307795703570496u64.to_le_bytes());
        assert_eq!(tree.properties(chosen)["chip-id"], 35136u32.to_le_bytes());
        assert_eq!(tree.properties(chosen)["production-cert"], 1u32.to_le_bytes());
        let wlan = tree.find("IODeviceTree:/arm-io/usb-complex/usb-ehci/wlan").unwrap();
        assert_eq!(tree.properties(wlan)["local-mac-address"], [0x44, 0xd8, 0x84, 0x39, 0x78, 0x0c]);
        let bluetooth = tree.find("IODeviceTree:/arm-io/uart3/bluetooth").unwrap();
        assert_eq!(tree.properties(bluetooth)["local-mac-address"], [0x44, 0xd8, 0x84, 0x39, 0x78, 0x0d]);
        assert_eq!(tree.platform_serial(), Some("C37H3N3NDTC0"));

        let too_long: serde_json::Value = serde_json::json!({"IODeviceTree:/": {"serial-number": "0123456789abcdef0"}});
        assert!(tree.apply_identity(&too_long).is_err());
        let missing: serde_json::Value = serde_json::json!({"IODeviceTree:/nope": {"serial-number": "C37H3N3NDTC0"}});
        assert!(tree.apply_identity(&missing).is_err());
        let zero: serde_json::Value = serde_json::json!({"IODeviceTree:/chosen": {"unique-chip-id": 0}});
        assert!(tree.apply_identity(&zero).is_err());
        Ok(())
    }
}
