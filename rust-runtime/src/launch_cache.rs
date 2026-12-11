use crate::{machine::Machine, macho::copy_in, pack::Device};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::ffi::{CString, c_char};

unsafe extern "C" {
    fn alumina_launch_cache(original: *const u8, capacity: usize, paths: *const *const c_char,
        contents: *const *const u8, lengths: *const usize, count: usize, output: *mut u8) -> usize;
}

pub(crate) fn install(m: &mut Machine, file: &[u8]) -> Result<()> {
    // Location and digest of __TEXT,__xpcd_cache in each verified 10B329
    // shared cache. launchctl reads the section length from the Mach-O header.
    let (start, length, size_field, expected_sha) = match m.pack.device {
        Device::IPhone4_1 => (
            0x137e8usize,
            83990usize,
            0x130bcu32,
            "c74df3cbe5ba9019d2366700d71215aa0f65a4d6d96fbf7883455c67be53153e",
        ),
        Device::IPod4_1 => (
            0x14280usize,
            73088usize,
            0x130bcu32,
            "749c7e3f7e197fb4253ea7c17b358f8aa7d793ae5be979798c120a2acd779e4e",
        ),
    };
    const GUEST: u32 = 0x30000000;
    const DIR: &str = "/System/Library/LaunchDaemons";
    let original = file.get(start..start + length).context("missing launch job cache")?;
    ensure!(format!("{:x}", Sha256::digest(original)) == expected_sha, "unexpected 10B329 launch job cache");
    let mut paths = Vec::new();
    let mut contents = Vec::new();
    for (name, _) in m.pack.list(DIR) {
        if !name.ends_with(".plist") { continue; }
        let path = format!("{DIR}/{name}");
        contents.push(m.pack.file(&path)?);
        paths.push(CString::new(path)?);
    }
    let names: Vec<_> = paths.iter().map(|s| s.as_ptr()).collect();
    let pointers: Vec<_> = contents.iter().map(|s| s.as_ptr()).collect();
    let lengths: Vec<_> = contents.iter().map(|s| s.len()).collect();
    let mut rebuilt = vec![0; length];
    // All input slices and C strings remain live through the synchronous call.
    let size = unsafe { alumina_launch_cache(original.as_ptr(), length, names.as_ptr(), pointers.as_ptr(), lengths.as_ptr(), names.len(), rebuilt.as_mut_ptr()) };
    ensure!((1..=length).contains(&size), "could not rebuild 10B329 launch daemon catalog");
    copy_in(&mut m.vm.cpu, GUEST + start as u32, &rebuilt, icicle_vm::cpu::mem::perm::NONE)?;
    copy_in(&mut m.vm.cpu, GUEST + size_field, &(size as u32).to_le_bytes(), icicle_vm::cpu::mem::perm::NONE)
}
