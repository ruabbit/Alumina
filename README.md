# Alumina

Alumina combines ARM binary translation with a Darwin compatibility layer for classic 32-bit iOS userland.

Alumina runs user-space programs from iPhone firmware on a desktop. Its current device profile uses the retail iPhone 4s board identity (`N94AP`). The long-term goal is to run the wider family of 32-bit iOS releases.

<p>
  <img src="docs/images/ios-5-home.png" width="240" alt="iOS 5.0 home screen running in Alumina">
  <img src="docs/images/ios-5-settings.png" width="240" alt="The original iOS 5.0 Settings app showing the simulated Wi-Fi connection">
</p>

## Compatibility

| Guest firmware | Device | Tested on Apple Silicon |
| --- | --- | --- |
| iOS 5.0 (9A334) | iPhone 4s (`iPhone4,1`) | Dynamic ARM programs run. Offline Setup reached Wi-Fi selection on a fresh volume. |
| iOS 5.1.1 (9B206) | iPhone 4s (`iPhone4,1`) | Dynamic ARM programs run. Offline Setup reached Wi-Fi selection on a fresh volume. |
| iOS 6.0 (10A403) | iPhone 4s (`iPhone4,1`) | Activates offline with a device identity and its activation record, then reaches the home screen and Settings. Without a record, offline Setup stops at **Connect to iTunes**. |
| iOS 6.1.3 (10B329) | iPhone 4s (`iPhone4,1`) | Activates offline with a device identity and its activation record, then reaches the home screen and Settings. Without a record, offline Setup stops at **Connect to iTunes**. |

The iOS 5 screenshots above and earlier tests that reached Settings used the previous `N94DEV` board profile.

macOS on Apple Silicon is the current test platform. Linux and Windows ports exist and were last tested on an earlier build. Guest apps can open TCP and UDP connections through the host. Online features still depend on the original client and service. The App Store can report a secure connection error, and Maps can open without loading map tiles.

## Run on macOS

Building the desktop app requires Rust with Cargo, Python 3.11 or later, the Xcode Command Line Tools, and an Apple-issued code-signing identity. To list available identities, run `security find-identity -v -p codesigning`. Set `ARMV7_MACOS_SIGNING_IDENTITY` to your certificate fingerprint, then run the launcher from the project root.

```sh
python3 rust-runtime/tools/run-local.py
```

The launcher installs the signed app at `~/Applications/Alumina.app`. On first launch, choose an iOS version, leave `/sbin/launchd` selected, and click **Run**. Alumina downloads the matching IPSW from Apple, verifies it, and prepares the guest filesystem. Allow about 5 GB of free space for installation. Subsequent launches reuse the installed firmware.

Click and drag to interact with the guest screen. Two-finger scrolling works in lists and on the home screen. In Photos, use the trackpad to pinch or rotate. The **Home** and **Sleep / Wake** buttons send the corresponding device events. The guest console stays visible alongside the display.

The **Device** button opens the options for the selected system. **Offline baseband** attaches the packaged iPhone 4s modem with no SIM inserted. It is on by default for iOS 6, which needs it to report its baseband version and SIM status, and off for iOS 5. **Device identity** loads the factory properties of a real iPhone from a JSON file. **Activation record** loads the record that iPhone exported, as a `Lockdown` folder, an `activation_records` folder or a single `activation_record.plist`. The panel shows the identity's serial number and UDID and whether the record belongs to it. A record is copied into the data volume when the volume is first created, so change it before the first launch or erase the data volume first. Alumina keeps these choices in `~/Library/Application Support/ARMv7 Runtime/Firmware/settings.json`.

## How it works

SpringBoard and the apps it launches are ARM Mach-O binaries. Alumina uses Icicle to decode ARM and Thumb instructions and Cranelift to generate host machine code. When guest code sends a Mach message, opens a file, or talks to an IOKit device, Alumina handles the request in its Rust runtime. The guest uses its original frameworks and `dyld` shared cache. Alumina boots directly into user space at `/sbin/launchd`.

The [Mach implementation](rust-runtime/src/mach.rs), [Mach-O loader](rust-runtime/src/macho.rs), and [IOKit implementation](rust-runtime/src/iokit.rs) are useful entry points for working on compatibility. The [macOS input adapter](rust-runtime/macos/guest-input.m) translates trackpad gestures and keyboard input into guest events.

## Working on Alumina

Run the Rust tests from the project root.

```sh
python3 rust-runtime/tools/stop-macos-runtime.py
cargo test --release --locked --manifest-path rust-runtime/Cargo.toml
```

For a compatibility report, include the iOS version and build number, host OS and architecture, steps to reproduce, and the relevant guest console lines. An issue that starts in one app and surfaces in another is easiest to reproduce with the full sequence of taps.
