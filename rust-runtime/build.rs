use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};
fn digest_tree(path: &Path, digest: &mut Sha256, only_rust: bool) {
    if path.is_dir() {
        let mut children = fs::read_dir(path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        children.sort();
        for child in children {
            digest_tree(&child, digest, only_rust);
        }
    } else if !only_rust
        || (path.extension().is_some_and(|ext| ext == "rs")
            && path.file_name().is_some_and(|name| name != "tests.rs"))
    {
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = fs::read(path).unwrap();
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
}
fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        let obj = out.join("wifi.o");
        let launch_cache = out.join("launch-cache.o");
        println!("cargo:rerun-if-changed=macos/launch-cache.m");
        let guest_input = out.join("guest-input.o");
        let open_panel = out.join("open-panel.o");
        println!("cargo:rerun-if-changed=macos/guest-input.m");
        println!("cargo:rerun-if-changed=macos/open-panel.m");
        println!("cargo:rerun-if-changed=macos/wifi.m");
        let arch = if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") { "arm64" } else { "x86_64" };
        assert!(Command::new("xcrun").args(["clang", "-arch", arch, "-fobjc-arc", "-c", "macos/wifi.m", "-o"]).arg(&obj).status().unwrap().success());
        assert!(Command::new("xcrun").args(["clang", "-arch", arch, "-fobjc-arc", "-c", "macos/open-panel.m", "-o"]).arg(&open_panel).status().unwrap().success());
        assert!(Command::new("xcrun").args(["clang", "-arch", arch, "-fobjc-arc", "-c", "macos/guest-input.m", "-o"]).arg(&guest_input).status().unwrap().success());
        assert!(Command::new("xcrun").args(["clang", "-arch", arch, "-fobjc-arc", "-c", "macos/launch-cache.m", "-o"]).arg(&launch_cache).status().unwrap().success());
        assert!(Command::new("ar").arg("rcs").arg(out.join("libarmv7wifi.a")).arg(obj).arg(open_panel).arg(guest_input).arg(launch_cache).status().unwrap().success());
        println!("cargo:rustc-link-search=native={}", out.display());
        println!("cargo:rustc-link-lib=static=armv7wifi");
        for framework in ["AppKit", "Foundation", "CoreWLAN", "CoreLocation"] {println!("cargo:rustc-link-lib=framework={framework}");}
    }
    let mut sha = Sha256::new();
    // NOTE: build.rs itself is deliberately not hashed; the enumerated inputs
    // below plus the JIT entry ABI tag define the compiler build identity.
    for path in [
        "Cargo.lock",
        "src/neon.rs",
        "src/cpu_config.rs",
        "resources/ARM",
    ] {
        digest_tree(Path::new(path), &mut sha, false);
    }
    let archive_path = PathBuf::from("translations/armv7.ir");
    println!("cargo:rerun-if-changed={}", archive_path.display());
    let archive_input = if archive_path.is_file() {
        digest_tree(&archive_path, &mut sha, false);
        archive_path.canonicalize().unwrap()
    } else {
        let empty = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("empty-armv7.ir");
        fs::write(&empty, []).unwrap();
        empty
    };
    println!("cargo:rustc-env=ARMV7_BUILT_ARCHIVE={}", archive_input.display());
    // Only inputs that determine guest code generation belong in this hash:
    // the Cranelift translator, its host runtime helpers, the SLEIGH lifter
    // and builder, and guest memory layout. Cache management, persistence
    // formats, fallback pooling, and statistics (shared_lifts, archive
    // export, NativeImage I/O, VM plumbing) are deliberately excluded so
    // fixing them cannot invalidate every saved cache; NativeImage::identity
    // additionally binds Cpu/TLB layout offsets and translator flags.
    // Bump the ABI tag when the JIT entry/block encoding changes.
    for path in [
        "vendor/icicle-jit/src/translate",
        "vendor/icicle-jit/src/runtime.rs",
        "vendor/icicle-vm/src/builder.rs",
        "vendor/icicle-mem/src",
        "vendor/sleigh-runtime/src",
    ] {
        digest_tree(Path::new(path), &mut sha, true);
    }
    sha.update(b"icicle-jit-entry-abi-v1");
    let mut frontend = Sha256::new();
    for path in [
        "Cargo.lock",
        "src/neon.rs",
        "vendor/icicle-vm/src/builder.rs",
        "resources/ARM",
        "vendor/sleigh-runtime/src",
    ] {
        digest_tree(Path::new(path), &mut frontend, false);
    }
    println!("cargo:rerun-if-changed=translations/lifter.sha256");
    let expected = fs::read_to_string("translations/lifter.sha256").unwrap_or_default();
    let lifter_hash = format!("{:x}", frontend.finalize());
    println!("cargo:rustc-env=ARMV7_LIFTER_HASH={lifter_hash}");
    println!(
        "cargo:rustc-env=ARMV7_MATCHING_LIFTER={}",
        if expected.trim() == lifter_hash {
            "yes"
        } else {
            "no"
        }
    );
    let target = env::var("TARGET").unwrap();
    sha.update(&target);
    sha.update(
        Command::new(env::var_os("RUSTC").unwrap())
            .arg("-vV")
            .output()
            .unwrap()
            .stdout,
    );
    println!("cargo:rustc-env=ARMV7_COMPILER_BUILD={:x}", sha.finalize());
    let path = PathBuf::from("translations").join(format!("{target}.bin"));
    println!("cargo:rerun-if-changed={}", path.display());
    let input = if path.is_file() {
        path.canonicalize().unwrap()
    } else {
        let empty = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("empty-native.bin");
        fs::write(&empty, []).unwrap();
        empty
    };
    println!("cargo:rustc-env=ARMV7_BUILT_IMAGE={}", input.display());
}
