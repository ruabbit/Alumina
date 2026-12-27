use sha2::{Digest,Sha256,Sha384};
use sha1::Sha1;
use std::rc::Rc;

// The index binds each dictionary range to a full executable from the verified
// iPhone4,1 9A334 restore volume. An ad-hoc signature alone proves no provenance.
const FIRMWARE_INDEX: &[u8] = include_bytes!("../resources/n94-entitlements.bin");

pub fn firmware_entitlements(image: &[u8]) -> Option<Rc<[u8]>> {
    [FIRMWARE_INDEX, include_bytes!("../resources/9B206/entitlements.bin").as_slice(),
        include_bytes!("../resources/10A403/entitlements.bin").as_slice(),
        include_bytes!("../resources/10B329/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod4,1/8B118/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod4,1/8L1/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod4,1/9A334/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod4,1/9B206/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod4,1/10A403/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPhone5,1/10A405/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPhone5,1/10B329/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPhone5,2/10A405/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPhone5,2/10B329/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod4,1/10B329/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod5,1/10A406/entitlements.bin").as_slice(),
        include_bytes!("../resources/iPod5,1/10B329/entitlements.bin").as_slice()]
        .into_iter().find_map(|index| indexed_entitlements(index, image))
}

fn indexed_entitlements(index: &[u8], image: &[u8]) -> Option<Rc<[u8]>> {
    let size = u32::try_from(image.len()).ok()?.to_be_bytes();
    let mut candidates = index.chunks_exact(44).filter(|row| row[..4] == size).peekable();
    candidates.peek()?;
    let hash = Sha256::digest(image);
    let row = candidates.find(|row| row[4..36] == hash[..])?;
    let start = u32::from_be_bytes(row[36..40].try_into().ok()?) as usize;
    let end = u32::from_be_bytes(row[40..44].try_into().ok()?) as usize;
    Some(image.get(start..end)?.into())
}

/// Return the complete embedded entitlement slot (including its big-endian
/// header). Callers bind the executable to the firmware index before using it.
pub fn entitlement_blob(file: &[u8]) -> Option<Rc<[u8]>> {
    signature_slot(file, 5, 0xfade7171).map(Rc::from)
}

/// Read the identifier in the primary CodeDirectory of a known firmware image.
pub fn signing_id(file: &[u8]) -> Option<Rc<str>> {
    let directory = signature_slot(file, 0, 0xfade0c02)?;
    let offset = u32::from_be_bytes(directory.get(20..24)?.try_into().ok()?) as usize;
    let text = std::ffi::CStr::from_bytes_until_nul(directory.get(offset..)?).ok()?.to_str().ok()?;
    (!text.is_empty()).then(|| Rc::from(text))
}

fn signature_slot(file: &[u8], index: usize, magic: usize) -> Option<&[u8]> {
    let image = crate::macho::arm_slice(file).ok()?;
    let le = |at| crate::macho::word(image, at).ok().map(|n| n as usize);
    let mut cursor: usize = 28;
    for _ in 0..le(16)? {
        let length = le(cursor + 4)?;
        if length < 8 {return None;}
        if le(cursor)? == 0x1d {
            if length < 16 {return None;}
            let signature = image.get(le(cursor+8)?..)?.get(..le(cursor+12)?)?;
            let be = |s:&[u8], at:usize| -> Option<usize> {
                Some(u32::from_be_bytes(s.get(at..at+4)?.try_into().ok()?) as usize)
            };
            if be(signature,0)? != 0xfade0cc0 {return None;}
            let signature = signature.get(..be(signature,4)?)?;
            for entry in signature.get(12..)?.get(..be(signature,8)?.checked_mul(8)?)?.chunks_exact(8) {
                if be(entry,0)? != index {continue;}
                let blob = signature.get(be(entry,4)?..)?;
                if be(blob,0)? != magic {return None;}
                let length=be(blob,4)?;
                return (length >= 8).then(|| blob.get(..length)).flatten();
            }
            return None;
        }
        cursor = cursor.checked_add(length)?;
    }
    None
}

// Darwin fsignatures_t can identify a signed slice in a universal binary.
// The primary CodeDirectory covers pages relative to that slice's start.
pub fn verify(file:&[u8],start:u64,offset:u32,size:u32)->Result<(),u32>{
    fn word(bytes:&[u8],p:usize)->Result<usize,u32>{Ok(u32::from_be_bytes(bytes.get(p..p+4).ok_or(22u32)?.try_into().unwrap())as usize)}
    let slice=file.get(usize::try_from(start).map_err(|_|22u32)?..).ok_or(22u32)?;
    let blob=slice.get(offset as usize..).and_then(|b|b.get(..size as usize)).ok_or(22u32)?;
    if word(blob,0)?!=0xfade0cc0{return Err(22);}
    let blob=blob.get(..word(blob,4)?).ok_or(22u32)?;let indexes=word(blob,8)?;let begin=12+indexes*8;if begin>blob.len(){return Err(22);}
    let mut primary=None;
    for entry in blob[12..begin].chunks_exact(8){let off=word(entry,4)?;if off<begin{return Err(22);}let sub=blob.get(off..).ok_or(22u32)?;let sub=sub.get(..word(sub,4)?).filter(|s|s.len()>=8).ok_or(22u32)?;if word(entry,0)?==0{if primary.is_some()||word(sub,0)?!=0xfade0c02{return Err(22);}primary=Some(sub);}}
    let cd=primary.filter(|p|p.len()>=44).ok_or(22u32)?;if word(cd,8)?>=0x20100&&word(cd,44)?!=0{return Err(45);}
    let limit=word(cd,32)?;let n=word(cd,28)?;let page=match cd[39]{0=>limit.max(1),v@1..=30=>1usize<<v,_=>return Err(45)};
    let size=match cd[37]{1|3=>20,2=>32,4=>48,_=>return Err(45)};if usize::from(cd[36])!=size{return Err(45);}
    let off=word(cd,16)?;if limit>offset as usize||limit.div_ceil(page)!=n||off<44{return Err(22);}let hashes=cd.get(off..off+n*size).ok_or(22u32)?;
    for (bytes,expected) in slice[..limit].chunks(page).zip(hashes.chunks_exact(size)){let matches=match cd[37]{1=>Sha1::digest(bytes).as_slice()==expected,2|3=>&Sha256::digest(bytes)[..size]==expected,_=>Sha384::digest(bytes).as_slice()==expected};if !matches{return Err(80);}}
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audited_entitlement_query_matches_live_pid_version_and_reports_required_length() -> anyhow::Result<()> {
        use crate::{machine::{Machine, reg, set}, macho, pack::Pack};
        let spec = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut pack = Pack::empty();
        pack.build = "10B329";
        let mut m = Machine::empty(pack, &spec, "/caller", false)?;
        macho::map(&mut m.vm.cpu, 0x2000, 4096, 3)?;
        let mut target = m.process.clone();
        target.pid += 1;
        target.firmware_entitlements = Some(Rc::from(b"<dict/>".as_slice()));
        let blob = [0xfa, 0xde, 0x71, 0x71, 0, 0, 0, 15, b'<', b'd', b'i', b'c', b't', b'/', b'>'];
        target.entitlement_blob = Some(Rc::from(blob.as_slice()));
        m.world.records.borrow_mut().insert(target.pid, (target.clone(), "/other".into()));
        m.put(0x2000, &target.audit_token().map(u32::to_le_bytes).concat())?;
        let call = |m: &mut Machine, size| -> anyhow::Result<u32> {
            for (i, value) in [target.pid, 7, 0x2100, size, 0x2000].into_iter().enumerate() { set(&mut m.vm.cpu, i, value); }
            m.syscall(170)?;
            Ok(reg(&m.vm.cpu, 0))
        };
        assert_eq!(call(&mut m, 8)?, 34);
        assert_eq!(m.read(0x2100, 8)?, [0, 0, 0, 0, 0, 0, 0, 15]);
        assert_eq!(call(&mut m, 15)?, 0);
        assert_eq!(m.read(0x2100, 15)?, blob);
        m.put(0x201c, &(target.image_version+1).to_le_bytes())?;
        assert_eq!(call(&mut m, 15)?, 3);
        Ok(())
    }
    #[test]
    fn entitlement_dictionary_is_bound_to_the_entire_executed_image() {
        let image = b"code<dict/>signature";
        let mut row = (image.len() as u32).to_be_bytes().to_vec();
        row.extend(Sha256::digest(image));
        row.extend(4u32.to_be_bytes());
        row.extend(11u32.to_be_bytes());
        assert_eq!(indexed_entitlements(&row, image).as_deref(), Some(b"<dict/>".as_slice()));
        for offset in [0, 5, 15] {
            let mut modified = *image;
            modified[offset] ^= 1;
            assert!(indexed_entitlements(&row, &modified).is_none());
        }
    }
    #[test]
    fn checks_the_code_page_hash_in_the_selected_slice(){
        let page=b"test page";let mut cd=vec![0u8;64];for (at,value) in [(0,0xfade0c02u32),(4,64),(8,0x20001),(16,44),(28,1),(32,page.len() as u32)]{cd[at..at+4].copy_from_slice(&value.to_be_bytes());}cd[36]=20;cd[37]=1;cd[39]=12;cd[44..].copy_from_slice(&Sha1::digest(page));
        let mut file=vec![0xaa;20];file.extend(page);file.extend([0xfade0cc0u32,84,1,0,20].map(u32::to_be_bytes).concat());file.extend(cd);
        assert_eq!(verify(&file,20,page.len()as u32,84),Ok(()));file[20]^=1;assert_eq!(verify(&file,20,page.len()as u32,84),Err(80));assert_eq!(verify(&file,20,0,14),Err(22));
    }
}
