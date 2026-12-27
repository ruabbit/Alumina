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
        Device::IPhone3_1 => (
            0x13d3cusize,
            82625usize,
            0x130bcu32,
            "3f9200fb60ec095920d898247a4e48559283cd783081388f221528b2d00609da",
        ),
        Device::IPhone3_2 => (
            0x13d38usize,
            82631usize,
            0x130bcu32,
            "b8436866182ee007fe25350b0ec7e5e37bdcc81833d97e54a26f4ce172f10c96",
        ),
        Device::IPhone3_3 => (
            0x13d3cusize,
            82625usize,
            0x130bcu32,
            "e7430890d89fec71c7df9c4b5886ff71e8550ee1ac3580434b4502c3b7d16bfd",
        ),
        Device::IPhone5_1 => (
            0x137ccusize,
            84020usize,
            0x130bcu32,
            "491b1f4208fa111916f44136a8756225af41c2ca184c4bb06b17c0cc574fcb01",
        ),
        Device::IPhone5_2 => (
            0x137ccusize,
            84020usize,
            0x130bcu32,
            "a39e2c3d24d0178b7ed4a790e46a8a05fca90cc605e2a676389087c7444a445a",
        ),
        Device::IPod5_1 => (
            0x13a9cusize,
            83297usize,
            0x130bcu32,
            "467e0f0fb2c395e5b8fe845840145a6e4d4f077a512f0f94a3f98aa5d74d83cf",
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
