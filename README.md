<p align="center">
  <img src="docs/images/logo.png" width="144" height="144" alt="Alumina icon">
</p>

<h1 align="center">Alumina</h1>

<p align="center">
  <strong>ARMv7 / ARMv7s binary translation and Darwin userspace compatibility layer for classic 32-bit iOS.</strong>
</p>

<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

---

Alumina boots stock 32-bit iOS userland directly at `/sbin/launchd` on desktop hardware. It combines **Icicle** (ARM/Thumb/ARMv7s decoding & lifting) with **Cranelift** JIT compilation, a Rust Darwin/Mach/BSD/IOKit compatibility runtime, and OpenGL ES 2.0 rendering to run SpringBoard and stock iOS 4–6 applications at interactive frame rates.

<p align="center">
  <img src="docs/images/ios6-iphone4-home.png" width="210" alt="iPhone 4 (iOS 6.1.3) home screen running in Alumina">
  <img src="docs/images/ios6-iphone4-settings.png" width="210" alt="iPhone 4 (iOS 6.1.3) Settings showing simulated Wi-Fi">
  <img src="docs/images/ios6-ipod5-home.png" width="186" alt="iPod touch 5 (iOS 6.1.3, 4-inch Retina) home screen">
  <img src="docs/images/ios5-iphone4-home.png" width="210" alt="iPhone 4 (iOS 5.1.1) classic home screen">
</p>

## Highlights

- **Multi-device 32-bit iOS support**: Supports **iPhone 4** (`iPhone3,1` / `3,2` / `3,3`), **iPhone 4s** (`iPhone4,1`), **iPhone 5** (`iPhone5,1` / `5,2`), **iPod touch 4** (`iPod4,1`), and **iPod touch 5** (`iPod5,1`) across **3.5-inch (`640×960`)** and **4-inch (`640×1136`)** Retina displays.
- **ARMv7 & ARMv7s JIT with disk cache**: Translates ARM, Thumb-2, NEON, and Apple Swift (`ARMv7s`) binaries with persistent per-firmware JIT caches, cross-firmware read-only fallback pooling, and offline precompilation.
- **Virtual profiles & Hactivation**: Boots straight through Setup out of the box using synthetic virtual device profiles (`Hactivation`), or imports a real donor device identity and activation record via USB or local files. Every profile maintains its own isolated data volume.
- **Offline baseband simulation**: Optional `--offline-baseband` / Device panel mode simulates modem stacks per device family — Infineon ICE3 (`iPhone3,1`/`3,2`), Qualcomm Phoenix (`iPhone3,3`), Qualcomm Trek (`iPhone4,1`), and Qualcomm MDM9615 (`iPhone5,1`/`5,2`) — for carrier registration, signal bars, and `CommCenter` / `locationd` compatibility (off by default).
- **Native macOS desktop workbench**: Adaptive `Fit` display scaling for 3.5-inch and 4-inch panels, trackpad two-finger scroll/pinch/rotate gestures, Mac Wi-Fi bridging, virtual Bluetooth controller, live performance telemetry, and a collapsible guest console.

## Supported Devices & Firmware

All offered targets below have passed automated boot, reboot, and stock-app acceptance on Apple Silicon macOS:

| Device | Identifier | Display | Supported iOS Releases | Optional Offline Baseband |
| --- | --- | --- | --- | --- |
| **iPhone 4 (GSM)** | `iPhone3,1` (`N90AP`) | 3.5" `640×960` | 5.0 (`9A334`), 5.1.1 (`9B206`), 6.0 (`10A403`), 6.1.3 (`10B329`) | ICE3 (AT / DLCI) |
| **iPhone 4 (GSM Rev A)** | `iPhone3,2` (`N90bAP`) | 3.5" `640×960` | 6.0 (`10A403`), 6.1.3 (`10B329`) | ICE3 (AT / DLCI) |
| **iPhone 4 (CDMA)** | `iPhone3,3` (`N92AP`) | 3.5" `640×960` | 5.0 (`9A334`), 5.1.1 (`9B206`), 6.0 (`10A403`), 6.1.3 (`10B329`) | Phoenix (QMI / MUX) |
| **iPhone 4s** | `iPhone4,1` (`N94AP`) | 3.5" `640×960` | 5.0 (`9A334`), 5.1.1 (`9B206`), 6.0 (`10A403`), 6.1.3 (`10B329`) | Trek (DLOAD / Sahara / QMI) |
| **iPhone 5 (GSM)** | `iPhone5,1` (`N41AP`) | 4.0" `640×1136` | 6.0 (`10A405`), 6.1.3 (`10B329`) | MDM9615 (HSIC / QMI) |
| **iPhone 5 (Global)** | `iPhone5,2` (`N42AP`) | 4.0" `640×1136` | 6.0 (`10A405`), 6.1.3 (`10B329`) | MDM9615 (HSIC / QMI) |
| **iPod touch 4** | `iPod4,1` (`N81AP`) | 3.5" `640×960` | 4.1 (`8B118`), 4.3.5 (`8L1`), 5.0 (`9A334`), 5.1.1 (`9B206`), 6.0 (`10A403`), 6.1.3 (`10B329`) | — |
| **iPod touch 5** | `iPod5,1` (`N78AP`) | 4.0" `640×1136` | 6.0 (`10A406`), 6.1.3 (`10B329`) | — |

> **Platform status**: macOS on Apple Silicon (`aarch64-apple-darwin`) is the primary active development and acceptance platform. Linux (`x86_64`) and Windows (`x64`, via ANGLE) ports also exist in the repository. Guest apps can open TCP/UDP connections through the host network; legacy Apple online services depend on upstream certificate and server availability.

## Quick Start on macOS

### Prerequisites

- macOS on Apple Silicon
- Rust toolchain (`cargo`)
- Python 3.11+
- Xcode Command Line Tools
- An Apple-issued code-signing identity (`security find-identity -v -p codesigning`)

### Build & Launch

Set `ARMV7_MACOS_SIGNING_IDENTITY` to your certificate fingerprint (or store it in `~/Library/Application Support/Alumina/signing-identity`), then run from the repository root:

```sh
python3 rust-runtime/tools/run-local.py
```

The launcher compiles, signs, and installs `~/Applications/Alumina.app`, then opens it.

1. Pick a **Device** model and **iOS version** from the top toolbar and click **Run**.
2. On first run for a target, Alumina downloads the official IPSW from Apple, verifies its SHA-256 hash, extracts the root filesystem, and caches it under `~/Library/Application Support/Alumina/systems/`. Allow ~5 GB of free disk space per target during extraction.
3. Subsequent launches reuse the prepared system image, per-profile user volume, and warm JIT cache.

### Desktop Controls

- **Touch & gestures**: Click and drag for touch input; two-finger scroll in lists and SpringBoard; trackpad pinch/rotate in Photos and Maps.
- **Hardware keys**: **Home** and **Lock** buttons in the toolbar send native hardware events.
- **Display scaling**: Defaults to **Fit** (automatically adapts to window height for both 3.5" and 4" displays), with manual **50% / 75% / 100%** presets and a draggable splitter edge.
- **Device panel**: Manage virtual or imported donor profiles, switch isolated data volumes, toggle **Offline baseband**, export identity/records from a USB-connected jailbroken/SSHRD device, or precompile the JIT cache.
- **Wi-Fi panel**: Bridge host connectivity and optionally show nearby Mac Wi-Fi SSIDs (with macOS Location permission), or fall back to the simulated `ARMv7 Wi-Fi` network.

## Architecture

SpringBoard, system daemons, and apps run as unmodified 32-bit ARM Mach-O executables backed by the firmware's own frameworks and `dyld` shared cache:

| Area | Entry Points |
| --- | --- |
| **CPU & JIT** | `rust-runtime/vendor/icicle-vm/`, `rust-runtime/vendor/icicle-jit/`, [armv7s.rs](rust-runtime/src/armv7s.rs), [startup.rs](rust-runtime/src/startup.rs), [aot.rs](rust-runtime/src/aot.rs) |
| **Mach / BSD / Loader** | [mach.rs](rust-runtime/src/mach.rs), [kernel.rs](rust-runtime/src/kernel.rs), [macho.rs](rust-runtime/src/macho.rs), [threads.rs](rust-runtime/src/threads.rs) |
| **IOKit & Graphics** | [iokit.rs](rust-runtime/src/iokit.rs), [io_service.rs](rust-runtime/src/io_service.rs), [display.rs](rust-runtime/src/display.rs), [gli/](rust-runtime/src/gli/) |
| **Baseband Simulation** | [modem_usb.rs](rust-runtime/src/modem_usb.rs), [modem_ice3.rs](rust-runtime/src/modem_ice3.rs), [modem_phoenix.rs](rust-runtime/src/modem_phoenix.rs), [modem_mdm9615.rs](rust-runtime/src/modem_mdm9615.rs), [modem_h5.rs](rust-runtime/src/modem_h5.rs) |
| **Firmware, Profiles & UI** | [firmware.rs](rust-runtime/src/firmware.rs), [pack.rs](rust-runtime/src/pack.rs), [profiles.rs](rust-runtime/src/profiles.rs), [hactivate.rs](rust-runtime/src/hactivate.rs), [ui.rs](rust-runtime/src/ui.rs), [guest-input.m](rust-runtime/macos/guest-input.m) |

## Development & Testing

Run the full release test suite from the repository root:

```sh
python3 rust-runtime/tools/stop-macos-runtime.py
cargo test --release --locked --manifest-path rust-runtime/Cargo.toml
```

Build a standalone signed macOS bundle into a custom output directory:

```sh
python3 rust-runtime/tools/build-host.py --output dist
python3 rust-runtime/tools/run-local.py --install-app dist/Alumina-0.4.5-macos-arm64/Alumina.app
```

When reporting a compatibility issue, please include the device model, iOS version and build number, host OS/architecture, reproduction steps, and the relevant guest console output.
