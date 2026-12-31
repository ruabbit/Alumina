//! Isolated in-memory developer overlay for OpenSSH, core CLI utilities, and optional Cydia/dpkg.
//!
//! Injects OpenSSH (`sshd`, `scp`, `sftp-server`, `ssh`, `sftp`, `ssh-keygen`),
//! OpenSSL `libcrypto.0.9.8.dylib`, minimal shell/coreutils (`/bin/sh`,
//! `/bin/bash`, `ls`, `cat`, `uname`, `uicache`, `uiopen`, etc.), and
//! optionally `Cydia.app` + `dpkg` + `apt` libraries (`--cydia`) strictly into
//! `Pack`'s in-memory overlay without modifying the read-only `system.raw`
//! image or persisting system binaries into `user-volume.bin`.
//!
//! Only activated when `--ssh`, `--dev-overlay`, or `--cydia` is explicitly
//! passed; default non-dev boots remain byte-for-byte identical.
use crate::pack::Pack;
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, Default)]
pub struct DevOverlayConfig {
    /// OpenSSH + core CLI utilities (`--ssh` / `--ssh-port` / `--ssh-authorized-key` / `--dev-overlay`).
    pub enabled: bool,
    /// Optional Cydia.app + dpkg + apt developer overlay (`--cydia`).
    pub cydia: bool,
    pub source_dir: Option<PathBuf>,
    pub authorized_key_file: Option<PathBuf>,
}

impl DevOverlayConfig {
    pub fn any_enabled(&self) -> bool {
        self.enabled || self.cydia
    }
}

#[derive(Debug, Default)]
pub struct DevOverlaySummary {
    pub files_injected: usize,
    pub symlinks_injected: usize,
    pub authorized_keys: usize,
    pub cydia_injected: bool,
    pub source_dir: PathBuf,
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const OPENSSH_MEMBERS: &[&str] = &[
    "./usr/sbin/sshd",
    "./usr/bin/scp",
    "./usr/bin/ssh",
    "./usr/bin/sftp",
    "./usr/bin/ssh-keygen",
    "./usr/libexec/sftp-server",
    "./private/etc/ssh/moduli",
    "./private/etc/ssh/ssh_config",
];

const OPENSSL_MEMBERS: &[&str] = &[
    "./usr/lib/libcrypto.0.9.8.dylib",
    "./usr/lib/libssl.0.9.8.dylib",
    "./usr/lib/libcrypto.dylib",
    "./usr/lib/libssl.dylib",
];

const FREEZE_MEMBERS: &[&str] = &[
    "./bin/bash",
    "./bin/sh",
    "./bin/ls",
    "./bin/cat",
    "./bin/uname",
    "./bin/echo",
    "./bin/pwd",
    "./bin/mkdir",
    "./bin/rm",
    "./bin/cp",
    "./bin/mv",
    "./bin/chmod",
    "./bin/chown",
    "./bin/grep",
    "./bin/egrep",
    "./bin/fgrep",
    "./bin/sed",
    "./bin/touch",
    "./bin/date",
    "./bin/sleep",
    "./bin/kill",
    "./bin/ln",
    "./bin/stty",
    "./bin/tar",
    "./bin/gzip",
    "./bin/uncompress",
    "./bin/gunzip",
    "./bin/true",
    "./bin/false",
    "./bin/dd",
    "./bin/readlink",
    "./bin/rmdir",
    "./bin/sync",
    "./bin/mktemp",
    "./usr/bin/uicache",
    "./usr/bin/uiopen",
    "./usr/bin/sw_vers",
    "./usr/bin/killall",
    "./usr/bin/find",
    "./usr/bin/xargs",
    "./usr/bin/dirname",
    "./usr/bin/which",
    "./usr/bin/df",
    "./usr/bin/clear",
    "./usr/bin/reset",
    "./usr/bin/ldid",
    "./usr/lib/libncurses.5.dylib",
    "./usr/lib/libncurses.dylib",
    "./usr/lib/libcurses.dylib",
    "./usr/lib/libreadline.6.0.dylib",
    "./usr/lib/libreadline.6.dylib",
    "./usr/lib/libreadline.dylib",
    "./usr/lib/libhistory.6.0.dylib",
    "./usr/lib/libhistory.6.dylib",
    "./usr/lib/libhistory.dylib",
];

/// Optional Cydia.app + dpkg + apt developer overlay extracted from `freeze.tar.gz`.
/// Intentionally omits `./Library/LaunchDaemons/com.saurik.Cydia.Startup.plist`
/// (which attempts to stash `/Applications` on a read-only rootfs).
const CYDIA_FREEZE_MEMBERS: &[&str] = &[
    "./Applications/Cydia.app",
    "./usr/bin/dpkg",
    "./usr/bin/dpkg-deb",
    "./usr/bin/dpkg-query",
    "./usr/bin/dpkg-trigger",
    "./usr/bin/dpkg-divert",
    "./usr/bin/dpkg-statoverride",
    "./usr/bin/dpkg-split",
    "./usr/bin/dpkg-maintscript-helper",
    "./usr/bin/apt-key",
    "./usr/bin/gpg",
    "./usr/bin/gpgv",
    "./usr/bin/gpg-zip",
    "./usr/bin/gpgsplit",
    "./usr/bin/lzma",
    "./usr/bin/unlzma",
    "./usr/bin/lzmadec",
    "./usr/bin/lzmainfo",
    "./usr/bin/tar",
    "./usr/bin/diff",
    "./usr/bin/cmp",
    "./usr/bin/gssc",
    "./usr/bin/sbdidlaunch",
    "./usr/sbin/sysctl",
    "./bin/bzip2",
    "./bin/bzip2recover",
    "./usr/lib/libapt-pkg.dylib",
    "./usr/lib/libapt-pkg.dylib.4.6",
    "./usr/lib/libapt-pkg.dylib.4.6.0",
    "./usr/lib/libapt-inst.dylib",
    "./usr/lib/libapt-inst.dylib.1.1",
    "./usr/lib/libapt-inst.dylib.1.1.0",
    "./usr/lib/liblzmadec.dylib",
    "./usr/lib/liblzmadec.0.dylib",
    "./usr/lib/liblzmadec.0.0.0.dylib",
    "./usr/lib/apt",
    "./usr/lib/dpkg",
    "./usr/libexec/cydia",
    "./usr/libexec/gnupg",
    "./usr/share/dpkg",
    "./private/etc/apt",
    "./private/etc/dpkg",
    "./private/var/lib/dpkg",
    "./private/var/lib/cydia",
    "./private/var/lib/apt",
    "./private/var/cache/apt",
    "./private/var/root/Media/Cydia",
];

const SSHD_CONFIG: &[u8] = br#"Port 22
ListenAddress 0.0.0.0
Protocol 2
HostKey /etc/ssh/ssh_host_ed25519_key
HostKey /etc/ssh/ssh_host_rsa_key
PermitRootLogin yes
PasswordAuthentication yes
PermitEmptyPasswords no
PubkeyAuthentication yes
AuthorizedKeysFile /etc/ssh/authorized_keys .ssh/authorized_keys
UsePrivilegeSeparation no
StrictModes no
UseDNS no
PrintMotd no
PrintLastLog no
Subsystem sftp /usr/libexec/sftp-server
"#;

const SSHD_LAUNCHD_PLIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>com.openssh.sshd</string>
	<key>ProgramArguments</key>
	<array>
		<string>/usr/sbin/sshd</string>
		<string>-D</string>
		<string>-e</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
</dict>
</plist>
"#;

const DEV_PROFILE: &[u8] = br#"export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export TERM=${TERM:-xterm-256color}
export HOME=${HOME:-/var/root}
"#;

/// Resolve the directory containing `openssh.tar.gz`, `openssl.tar.gz`, and/or `freeze.tar.gz`.
pub fn resolve_source_dir_for(
    explicit: Option<&Path>,
    need_ssh: bool,
    need_cydia: bool,
) -> Result<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(p) = explicit {
        candidates.push(p.to_path_buf());
    }
    if let Some(env) = std::env::var_os("ALUMINA_DEV_OVERLAY_DIR") {
        candidates.push(PathBuf::from(env));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let h = PathBuf::from(home);
        candidates.push(h.join("Projects/Legacy-iOS-Kit/resources/jailbreak"));
        candidates.push(h.join("Library/Application Support/Alumina/dev-overlay"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(here) = exe.parent()
    {
        candidates.push(here.join("../Resources/dev-overlay"));
    }
    for dir in &candidates {
        let ssh_ok = !need_ssh
            || (dir.join("openssh.tar.gz").is_file() && dir.join("openssl.tar.gz").is_file());
        let cydia_ok = !need_cydia || dir.join("freeze.tar.gz").is_file();
        if ssh_ok && cydia_ok {
            return Ok(dir.clone());
        }
    }
    bail!(
        "dev overlay archives (openssh.tar.gz / openssl.tar.gz / freeze.tar.gz) not found; pass --dev-overlay DIR or set ALUMINA_DEV_OVERLAY_DIR (checked: {:?})",
        candidates
    );
}

fn extract_members(archive: &Path, dest: &Path, members: &[&str]) -> Result<()> {
    let mut cmd = Command::new("/usr/bin/tar");
    cmd.arg("-xzf").arg(archive).arg("-C").arg(dest);
    for m in members {
        cmd.arg(m);
    }
    let output = cmd
        .output()
        .with_context(|| format!("run tar on {}", archive.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("tar extract {} failed: {}", archive.display(), stderr.trim());
    }
    Ok(())
}

fn inject_staged_tree(
    pack: &mut Pack,
    root: &Path,
    rel: &str,
    summary: &mut DevOverlaySummary,
) -> Result<()> {
    let cur = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let mut entries: Vec<_> = fs::read_dir(&cur)?.collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name.to_str().context("non-UTF8 overlay entry")?;
        if name == ".DS_Store" || name.starts_with("._") {
            continue;
        }
        let child_rel = if rel.is_empty() {
            name.to_owned()
        } else {
            format!("{rel}/{name}")
        };
        let guest_path = canonical_guest_path(&format!("/{child_rel}"));
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let target = target.to_str().context("non-UTF8 symlink target")?;
            pack.inject_dev_symlink(&guest_path, target)?;
            summary.symlinks_injected += 1;
        } else if meta.is_dir() {
            pack.ensure_dev_dir(&guest_path, meta.permissions().mode() & 0o777)?;
            inject_staged_tree(pack, root, &child_rel, summary)?;
        } else if meta.is_file() {
            // Preserve existing dpkg/cydia database state already restored from user-volume.bin.
            let preserve_existing = matches!(
                guest_path.as_str(),
                "/private/var/lib/dpkg/status"
                    | "/private/var/lib/dpkg/available"
                    | "/private/var/lib/cydia/metadata.plist"
            );
            if preserve_existing && pack.stat(&guest_path).is_some() {
                continue;
            }
            let bytes = fs::read(&path)?;
            let mode = meta.permissions().mode() & 0o7777;
            pack.inject_dev_file(&guest_path, &bytes, mode)?;
            summary.files_injected += 1;
        }
    }
    Ok(())
}

fn canonical_guest_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/etc/") {
        format!("/private/etc/{rest}")
    } else if path == "/etc" {
        "/private/etc".into()
    } else if let Some(rest) = path.strip_prefix("/var/") {
        format!("/private/var/{rest}")
    } else if path == "/var" {
        "/private/var".into()
    } else {
        path.to_owned()
    }
}

fn generate_host_keys(key_dir: &Path) -> Result<Vec<(&'static str, Vec<u8>, u32)>> {
    let mut out = Vec::new();
    for (kind, bits, pem, fname, guest_priv, guest_pub) in [
        (
            "ed25519",
            None,
            false,
            "ssh_host_ed25519_key",
            "/private/etc/ssh/ssh_host_ed25519_key",
            "/private/etc/ssh/ssh_host_ed25519_key.pub",
        ),
        (
            "rsa",
            Some("2048"),
            true,
            "ssh_host_rsa_key",
            "/private/etc/ssh/ssh_host_rsa_key",
            "/private/etc/ssh/ssh_host_rsa_key.pub",
        ),
    ] {
        let priv_path = key_dir.join(fname);
        let pub_path = key_dir.join(format!("{fname}.pub"));
        if !priv_path.is_file() {
            let mut cmd = Command::new("/usr/bin/ssh-keygen");
            cmd.args(["-q", "-t", kind, "-N", "", "-f"]).arg(&priv_path);
            if pem {
                cmd.args(["-m", "PEM"]);
            }
            if let Some(b) = bits {
                cmd.args(["-b", b]);
            }
            let status = cmd
                .status()
                .with_context(|| format!("run ssh-keygen for {kind} host key"))?;
            ensure!(status.success(), "ssh-keygen failed for {kind} host key");
        }
        let priv_bytes = fs::read(&priv_path)?;
        let pub_bytes = fs::read(&pub_path).unwrap_or_default();
        out.push((guest_priv, priv_bytes, 0o600));
        if !pub_bytes.is_empty() {
            out.push((guest_pub, pub_bytes, 0o644));
        }
    }
    Ok(out)
}

fn collect_authorized_keys(explicit: Option<&Path>) -> Result<(Vec<u8>, usize)> {
    let mut lines = Vec::new();
    if let Some(path) = explicit {
        let text = fs::read_to_string(path)
            .with_context(|| format!("read --ssh-authorized-key {}", path.display()))?;
        for line in text.lines() {
            let t = line.trim();
            if !t.is_empty() && !t.starts_with('#') {
                lines.push(t.to_owned());
            }
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        let ssh_dir = PathBuf::from(home).join(".ssh");
        for name in ["id_ed25519.pub", "id_rsa.pub", "id_ecdsa.pub"] {
            let p = ssh_dir.join(name);
            if let Ok(text) = fs::read_to_string(&p) {
                for line in text.lines() {
                    let t = line.trim();
                    if !t.is_empty() && !t.starts_with('#') {
                        lines.push(t.to_owned());
                    }
                }
            }
        }
    }
    let count = lines.len();
    let mut bytes = lines.join("\n").into_bytes();
    if !bytes.is_empty() {
        bytes.push(b'\n');
    }
    Ok((bytes, count))
}

/// Inject OpenSSH / core CLI utilities and/or optional Cydia/dpkg overlay into `pack`'s in-memory overlay.
pub fn inject_openssh_overlay(
    pack: &mut Pack,
    config: &DevOverlayConfig,
    key_cache_dir: Option<&Path>,
) -> Result<DevOverlaySummary> {
    ensure!(config.any_enabled(), "dev overlay is disabled");
    let source_dir =
        resolve_source_dir_for(config.source_dir.as_deref(), config.enabled, config.cydia)?;
    let mut rand = [0u8; 8];
    let _ = getrandom::fill(&mut rand);
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    let staging = std::env::temp_dir().join(format!("alumina-dev-overlay-{suffix}"));
    fs::create_dir_all(&staging)?;
    let _guard = TempDirGuard(staging.clone());

    if config.enabled {
        extract_members(&source_dir.join("openssh.tar.gz"), &staging, OPENSSH_MEMBERS)?;
    }
    let openssl = source_dir.join("openssl.tar.gz");
    if openssl.is_file() {
        extract_members(&openssl, &staging, OPENSSL_MEMBERS)?;
    }
    let freeze = source_dir.join("freeze.tar.gz");
    if freeze.is_file() {
        extract_members(&freeze, &staging, FREEZE_MEMBERS)?;
        if config.cydia {
            extract_members(&freeze, &staging, CYDIA_FREEZE_MEMBERS)?;
        }
    } else if config.cydia {
        bail!("--cydia requires freeze.tar.gz in {}", source_dir.display());
    }

    let mut summary = DevOverlaySummary {
        source_dir,
        cydia_injected: config.cydia,
        ..Default::default()
    };
    inject_staged_tree(pack, &staging, "", &mut summary)?;

    pack.inject_dev_file("/private/etc/profile", DEV_PROFILE, 0o644)?;
    summary.files_injected += 1;

    if config.enabled {
        // Generate or reuse host SSH keys on the host so guest boot never blocks on ARMv7 keygen.
        let key_dir = if let Some(cache) = key_cache_dir {
            fs::create_dir_all(cache)?;
            cache.to_path_buf()
        } else {
            let d = staging.join("_host_keys");
            fs::create_dir_all(&d)?;
            d
        };
        for (guest_path, bytes, mode) in generate_host_keys(&key_dir)? {
            pack.inject_dev_file(guest_path, &bytes, mode)?;
            summary.files_injected += 1;
        }

        // Configure sshd, authorized_keys, /private/var/empty, and launchd daemon plist.
        pack.inject_dev_file("/private/etc/ssh/sshd_config", SSHD_CONFIG, 0o644)?;
        summary.files_injected += 1;

        let (auth_bytes, auth_count) = collect_authorized_keys(config.authorized_key_file.as_deref())?;
        if !auth_bytes.is_empty() {
            pack.inject_dev_file("/private/etc/ssh/authorized_keys", &auth_bytes, 0o600)?;
            summary.files_injected += 1;
            summary.authorized_keys = auth_count;
        }

        pack.ensure_dev_dir("/private/var/empty", 0o755)?;
        pack.inject_dev_file(
            "/System/Library/LaunchDaemons/com.openssh.sshd.plist",
            SSHD_LAUNCHD_PLIST,
            0o644,
        )?;
        summary.files_injected += 1;
    }

    if config.cydia {
        // Prevent Cydia from attempting to stash /Applications on a read-only system.raw.
        pack.inject_dev_file("/.cydia_no_stash", b"", 0o644)?;
        summary.files_injected += 1;

        if pack.stat("/User").is_none() {
            pack.inject_dev_symlink("/User", "/var/mobile")?;
            summary.symlinks_injected += 1;
        }
        pack.ensure_dev_dir("/private/var/lib/cydia", 0o755)?;
        if pack.stat("/private/var/lib/cydia/firmware.ver").is_none() {
            pack.inject_dev_file("/private/var/lib/cydia/firmware.ver", b"6\n", 0o644)?;
            summary.files_injected += 1;
        }
        pack.ensure_dev_dir("/private/var/lib/dpkg/triggers", 0o755)?;
        pack.ensure_dev_dir("/private/var/lib/dpkg/updates", 0o755)?;
        pack.ensure_dev_dir("/private/var/log/apt", 0o755)?;
        if let Ok(cydo_bytes) = pack.file("/usr/libexec/cydia/cydo").map(|b| b.to_vec()) {
            // Ensure cydo keeps setuid-root mode even if host tar stripped SUID bits.
            pack.inject_dev_file("/usr/libexec/cydia/cydo", &cydo_bytes, 0o4755)?;
        }
        // Invalidate installd's cached app map so SpringBoard discovers /Applications/Cydia.app immediately.
        let _ = pack.unlink(
            "/private/var/mobile/Library/Caches/com.apple.mobile.installation.plist",
            false,
        );
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_guest_path_maps_etc_and_var() {
        assert_eq!(canonical_guest_path("/etc/ssh/sshd_config"), "/private/etc/ssh/sshd_config");
        assert_eq!(canonical_guest_path("/var/root/.ssh"), "/private/var/root/.ssh");
        assert_eq!(canonical_guest_path("/usr/sbin/sshd"), "/usr/sbin/sshd");
    }

    #[test]
    fn dev_overlay_injects_in_memory_without_persisting_system_paths() -> Result<()> {
        let mut pack = Pack::empty();
        pack.ensure_dev_dir("/private/etc/ssh", 0o755)?;
        pack.inject_dev_file("/private/etc/ssh/sshd_config", SSHD_CONFIG, 0o644)?;
        pack.inject_dev_file("/bin/bash", b"fake-bash", 0o755)?;
        pack.inject_dev_symlink("/bin/sh", "bash")?;
        pack.inject_dev_file(
            "/System/Library/LaunchDaemons/com.openssh.sshd.plist",
            SSHD_LAUNCHD_PLIST,
            0o644,
        )?;

        assert_eq!(&*pack.file("/bin/sh")?, b"fake-bash");
        assert_eq!(&*pack.file("/private/etc/ssh/sshd_config")?, SSHD_CONFIG);
        assert!(pack.stat("/System/Library/LaunchDaemons/com.openssh.sshd.plist").is_some());
        // None of these dev overlay paths are marked persistent for user-volume.bin.
        assert!(!crate::pack::persistent("/bin/bash"));
        assert!(!crate::pack::persistent("/bin/sh"));
        assert!(!crate::pack::persistent("/private/etc/ssh/sshd_config"));
        assert!(!crate::pack::persistent("/System/Library/LaunchDaemons/com.openssh.sshd.plist"));
        Ok(())
    }

    #[test]
    fn cydia_config_is_opt_in_and_excludes_startup_stash_daemon() {
        let default_cfg = DevOverlayConfig::default();
        assert!(!default_cfg.any_enabled());
        assert!(!default_cfg.cydia);
        assert!(
            !CYDIA_FREEZE_MEMBERS
                .iter()
                .any(|m| m.contains("Cydia.Startup.plist")),
            "Cydia.Startup.plist must never be extracted into read-only rootfs overlay"
        );
        assert!(!crate::pack::persistent("/Applications/Cydia.app/Cydia"));
        assert!(!crate::pack::persistent("/usr/bin/dpkg"));
        assert!(!crate::pack::persistent("/.cydia_no_stash"));
        assert!(!crate::pack::persistent("/private/var/lib/dpkg/status"));
        assert!(!crate::pack::persistent("/private/var/lib/cydia/firmware.ver"));
        assert!(!crate::pack::persistent("/private/var/lib/apt/lists"));
        assert!(!crate::pack::persistent("/private/var/cache/apt/archives"));
        assert!(!crate::pack::persistent("/private/var/log/apt/term.log"));
        assert!(!crate::pack::persistent("/private/var/root/Media/Cydia/AutoInstall"));
    }
}
