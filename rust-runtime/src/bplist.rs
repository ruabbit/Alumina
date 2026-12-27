//! Reader for the binary property lists (bplist00) a real-device dump
//! carries. Every object type the format defines is decoded; callers pick the
//! keys they need from the top-level dictionary.
use anyhow::{Context, Result, bail, ensure};

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(u64),
    Real(f64),
    Date(f64),
    Data(Vec<u8>),
    Str(String),
    Uid(u64),
    Array(Vec<Value>),
    Dict(Vec<(String, Value)>),
}

struct Parser<'a> {
    bytes: &'a [u8],
    offsets: &'a [u8],
    offset_size: usize,
    ref_size: usize,
}

impl<'a> Parser<'a> {
    fn uint(&self, bytes: &[u8]) -> u64 {
        bytes.iter().fold(0, |value, &byte| (value << 8) | u64::from(byte))
    }
    fn offset(&self, index: usize) -> Result<usize> {
        let entry = self.offsets.get(index * self.offset_size..(index + 1) * self.offset_size)
            .context("object offset")?;
        Ok(self.uint(entry) as usize)
    }
    fn length(&self, marker: u8, cursor: &mut usize) -> Result<usize> {
        let info = usize::from(marker & 0x0f);
        if info != 0x0f {
            return Ok(info);
        }
        match self.bytes.get(*cursor) {
            Some(&next) if next >> 4 == 0x1 => {
                let size = 1usize << (next & 0x0f);
                let int = self.bytes.get(*cursor + 1..*cursor + 1 + size).context("extended length")?;
                *cursor += 1 + size;
                Ok(self.uint(int) as usize)
            }
            _ => bail!("invalid extended length"),
        }
    }
    fn reference(&self, slot: usize) -> Result<usize> {
        let entry = self.bytes.get(slot..slot + self.ref_size).context("object reference")?;
        Ok(self.uint(entry) as usize)
    }
    fn object(&self, index: usize) -> Result<Value> {
        let start = self.offset(index)?;
        let marker = *self.bytes.get(start).context("object marker")?;
        let mut cursor = start + 1;
        Ok(match marker >> 4 {
            0x0 => match marker & 0x0f {
                0x0 => Value::Null,
                0x8 => Value::Bool(false),
                0x9 => Value::Bool(true),
                _ => bail!("simple type {marker:#x}"),
            },
            0x1 | 0x2 | 0x3 => {
                let size = 1usize << (marker & 0x0f);
                let raw = self.bytes.get(cursor..cursor + size).context("scalar body")?;
                match marker >> 4 {
                    0x1 => Value::Int(self.uint(raw)),
                    0x2 => Value::Real(f64::from_bits(self.uint(raw))),
                    _ => Value::Date(f64::from_bits(self.uint(raw))),
                }
            }
            0x4 | 0x5 | 0x6 => {
                let units = self.length(marker, &mut cursor)?;
                let size = if marker >> 4 == 0x6 { units * 2 } else { units };
                let raw = self.bytes.get(cursor..cursor + size).context("string or data body")?;
                match marker >> 4 {
                    0x4 => Value::Data(raw.to_vec()),
                    0x5 => Value::Str(String::from_utf8_lossy(raw).into_owned()),
                    _ => {
                        let wide: Vec<u16> = raw.chunks_exact(2)
                            .map(|pair| u16::from_be_bytes([pair[0], pair[1]])).collect();
                        Value::Str(String::from_utf16(&wide)?)
                    }
                }
            }
            0x8 => {
                let size = usize::from(marker & 0x0f) + 1;
                Value::Uid(self.uint(self.bytes.get(cursor..cursor + size).context("uid body")?))
            }
            0xa | 0xc => {
                let count = self.length(marker, &mut cursor)?;
                self.bytes.get(cursor..cursor + count * self.ref_size).context("array references")?;
                Value::Array((0..count).map(|item| self.object(self.reference(cursor + item * self.ref_size)?)).collect::<Result<Vec<_>>>()?)
            }
            0xd => {
                let count = self.length(marker, &mut cursor)?;
                self.bytes.get(cursor..cursor + count * self.ref_size * 2).context("dictionary references")?;
                let mut entries = Vec::with_capacity(count);
                for item in 0..count {
                    let key = self.object(self.reference(cursor + item * self.ref_size)?)?;
                    let value = self.object(self.reference(cursor + (item + count) * self.ref_size)?)?;
                    match key {
                        Value::Str(name) => entries.push((name, value)),
                        _ => bail!("dictionary key is not a string"),
                    }
                }
                Value::Dict(entries)
            }
            _ => bail!("object type {:#x}", marker >> 4),
        })
    }
}

/// Parses a complete binary plist and returns its top object.
pub fn parse(bytes: &[u8]) -> Result<Value> {
    ensure!(bytes.len() >= 8 + 32 && bytes.starts_with(b"bplist00"), "not a binary plist");
    let trailer = &bytes[bytes.len() - 32..];
    let (offset_size, ref_size) = (usize::from(trailer[6]), usize::from(trailer[7]));
    ensure!((1..=8).contains(&offset_size) && (1..=8).contains(&ref_size), "trailer sizes");
    let objects = usize::try_from(u64::from_be_bytes(trailer[8..16].try_into().unwrap()))?;
    let top = usize::try_from(u64::from_be_bytes(trailer[16..24].try_into().unwrap()))?;
    let table = usize::try_from(u64::from_be_bytes(trailer[24..32].try_into().unwrap()))?;
    let offsets = bytes.get(table..).and_then(|rest| rest.get(..objects * offset_size)).context("offset table")?;
    ensure!(top < objects, "top object out of range");
    Parser { bytes, offsets, offset_size, ref_size }.object(top)
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(entries) => entries.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(text) => Some(text),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // plistlib.dumps({CarrierBundleName: "46007", ICCID: "8986 0011 2233 4455 6677",
    // InternationalRoamingEDGE: false, Count: 130, "当": "中文"}, FMT_BINARY)
    const SAMPLE: &[u8] = &[0x62, 0x70, 0x6c, 0x69, 0x73, 0x74, 0x30, 0x30, 0xd5, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x5f, 0x10, 0x11, 0x43, 0x61, 0x72, 0x72, 0x69, 0x65, 0x72, 0x42, 0x75, 0x6e, 0x64, 0x6c, 0x65, 0x4e, 0x61, 0x6d, 0x65, 0x55, 0x43, 0x6f, 0x75, 0x6e, 0x74, 0x55, 0x49, 0x43, 0x43, 0x49, 0x44, 0x5f, 0x10, 0x18, 0x49, 0x6e, 0x74, 0x65, 0x72, 0x6e, 0x61, 0x74, 0x69, 0x6f, 0x6e, 0x61, 0x6c, 0x52, 0x6f, 0x61, 0x6d, 0x69, 0x6e, 0x67, 0x45, 0x44, 0x47, 0x45, 0x61, 0x5f, 0x53, 0x55, 0x34, 0x36, 0x30, 0x30, 0x37, 0x10, 0x82, 0x5f, 0x10, 0x18, 0x38, 0x39, 0x38, 0x36, 0x20, 0x30, 0x30, 0x31, 0x31, 0x20, 0x32, 0x32, 0x33, 0x33, 0x20, 0x34, 0x34, 0x35, 0x35, 0x20, 0x36, 0x36, 0x37, 0x37, 0x08, 0x62, 0x4e, 0x2d, 0x65, 0x87, 0x08, 0x13, 0x27, 0x2d, 0x33, 0x4e, 0x51, 0x57, 0x59, 0x74, 0x75, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7a];

    #[test]
    fn decodes_the_object_types_a_carrier_plist_uses() {
        let root = parse(SAMPLE).unwrap();
        assert_eq!(root.get("CarrierBundleName").and_then(Value::as_str), Some("46007"));
        assert_eq!(root.get("ICCID").and_then(Value::as_str), Some("8986 0011 2233 4455 6677"));
        assert_eq!(root.get("InternationalRoamingEDGE"), Some(&Value::Bool(false)));
        assert_eq!(root.get("Count"), Some(&Value::Int(130)));
        assert_eq!(root.get("当").and_then(Value::as_str), Some("中文"));
        assert_eq!(root.get("Missing"), None);
        assert!(parse(b"<plist/>").is_err());
        assert!(parse(&SAMPLE[..SAMPLE.len() - 1]).is_err());
    }
}
