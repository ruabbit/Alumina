//! Local activation short circuit for classic 32-bit iOS `lockdownd`.
//!
//! Two activation paths are supported without touching the firmware image or
//! code signatures on disk:
//!
//! * **Virtual Hactivation (`Mode::Always`)** keeps the retail board identity
//!   (`N94AP` / `N81AP`) and patches `/usr/libexec/lockdownd` in memory on
//!   `exec`, verified by the binary's SHA-256 and expected original bytes:
//!   - `8B118` (4.1), `8L1` (4.3.5), `9A334` (5.0), `9B206` (5.1.1) and
//!     `10B329` (6.1.3) already ship Apple's built-in `Short circuiting
//!     activation state to Activated` branch in `dealwith_activation`. A 2- or
//!     4-byte patch forces that existing branch unconditionally.
//!   - `10A403` (6.0) removed that branch, so it branches from the prologue of
//!     `dealwith_activation` (0xEEE4) into a small Thumb-2 code cave on the page
//!     after `__LINKEDIT` (`CAVE_HINT`) that performs the same four ark writes
//!     and Darwin notification as `10B329`.
//! * **Development board (`Mode::DevBoardOnly`, `--dev-board`)** preserves the
//!   historical `10A403` patch gated on `ShouldHactivate` (hw.model ending in
//!   `"DEV"`), leaving the other builds untouched because their stock binaries
//!   already short-circuit on `DEV`.
//!
//! In Real Donor Dump mode this module is never invoked and `lockdownd` runs
//! completely unmodified.
use crate::{machine::Machine, macho::{Image, copy_in, map}};
use anyhow::{Context, Result, bail, ensure};
use icicle_vm::cpu::mem::{AllocLayout, perm};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Gate `10A403` on `ShouldHactivate` (used by `--dev-board`).
    DevBoardOnly,
    /// Unconditionally short-circuit activation on retail boards (`N94AP`/`N81AP`).
    Always,
}

struct InlinePatch {
    build: &'static str,
    sha256: &'static str,
    va: u32,
    original: &'static [u8],
    replacement: &'static [u8],
}

/// Verified in-memory patches for builds whose stock `lockdownd` already
/// contains the `Short circuiting activation state to Activated` branch.
/// Every listed build shares one byte-identical `/usr/libexec/lockdownd`
/// binary across `iPhone4,1` and `iPod4,1` (where applicable).
const INLINE_PATCHES: &[InlinePatch] = &[
    // iOS 4.1 (8B118, iPod4,1): `beq 0x8946` -> `nop`, fall into 0x88e0 short circuit.
    InlinePatch {
        build: "8B118",
        sha256: "27980c08557538e7a11d6a3fd423f6dfc3f88621812f8d44415c1fb0c855c5fa",
        va: 0x088de,
        original: &[0x32, 0xd0],
        replacement: &[0x00, 0xbf],
    },
    // iOS 4.3.5 (8L1, iPod4,1): `bl 0x93ac` -> `movs r0, #1; movs r0, #1`, taking `cbnz r0, 0x9740`.
    InlinePatch {
        build: "8L1",
        sha256: "c4988d95fa560f2711fc553659d40254a2eb17b8694e9bc6f9f0a04706ec1635",
        va: 0x09736,
        original: &[0xff, 0xf7, 0x39, 0xfe],
        replacement: &[0x01, 0x20, 0x01, 0x20],
    },
    // iOS 5.0 (9A334, iPhone4,1 & iPod4,1): `bl 0xc474` (`is_fpga`) -> `movs r0, #1; movs r0, #1`.
    InlinePatch {
        build: "9A334",
        sha256: "391e6f7af4d83a57f5b998b3bd3cf3d8ffba05c269ff5e00537179f21a270b1b",
        va: 0x0c898,
        original: &[0xff, 0xf7, 0xec, 0xfd],
        replacement: &[0x01, 0x20, 0x01, 0x20],
    },
    // iOS 5.1.1 (9B206, iPhone4,1 & iPod4,1): `bl 0xc59c` (`is_fpga`) -> `movs r0, #1; movs r0, #1`.
    InlinePatch {
        build: "9B206",
        sha256: "bac1d37df1587685787aab68e97f561af711566fa950caa29d0e8eb529977710",
        va: 0x0c932,
        original: &[0xff, 0xf7, 0x33, 0xfe],
        replacement: &[0x01, 0x20, 0x01, 0x20],
    },
    // iOS 6.1.3 (10B329, iPhone4,1 & iPod4,1): `bl 0x1bca0` (`ShouldHactivate`) -> `movs r0, #1; movs r0, #1`.
    InlinePatch {
        build: "10B329",
        sha256: "04d029e707cae62d09029a87ac9051b911a484870a0dc172d070bb42e631433f",
        va: 0x0f226,
        original: &[0x0c, 0xf0, 0x3b, 0xfd],
        replacement: &[0x01, 0x20, 0x01, 0x20],
    },
    // iOS 6.1.3 armv7s (10B329, iPhone5,1 & iPhone5,2): `bl 0x1bcb4` (`ShouldHactivate`) -> `movs r0, #1; movs r0, #1`.
    InlinePatch {
        build: "10B329",
        sha256: "74a854a2195794093af4e95f1a89eea37b6ad8a9a6047db4cf75c9e9504610eb",
        va: 0x0f32a,
        original: &[0x0c, 0xf0, 0xc3, 0xfc],
        replacement: &[0x01, 0x20, 0x01, 0x20],
    },
];

/// SHA-256 of `/usr/libexec/lockdownd` in the 10A403 root filesystem (shared by iPhone4,1 and iPod4,1, and by iPod5,1 10A406).
const LOCKDOWND_10A403_SHA256: &str = "72612d4b81c28f5638df8dc54ee5e5b7352316455c56d70cb0f512d04a937bc5";
/// The armv7s build of the same source in 10A405 (shared by iPhone5,1 and iPhone5,2).
const LOCKDOWND_10A405_SHA256: &str = "ecb3e46cedceb255ee423fd455f7291b1abca7c72ed9c35c32fdf0c9d7500230";
/// Where the armv7s build keeps the code and pointer slots named below. Each
/// routine was matched over its first 60 instructions, each stub and slot by
/// its symbol; the CFStrings and `C_DEALWITH` have the same address in both.
/// The device-type record is not mapped, so `DevBoardOnly` is refused.
fn armv7s_address(address: u32) -> u32 {
    match address {
        DEALWITH => 0xEFE0,
        LOGGER => 0x138A4,
        ARK_MARK => 0xC7F8,
        ARK_SET => 0xC274,
        NL_BOOLEAN_TRUE => 0x85688,
        NL_BOOLEAN_FALSE => 0x856D0,
        same => same,
    }
}
/// `__TEXT` vmaddr; the guest maps lockdownd without a slide.
const TEXT_BASE: u32 = 0x1000;
/// `dealwith_activation`; its first two instructions are displaced.
const DEALWITH: u32 = 0xEEE4;
const RESUME: u32 = 0xEEE8;
/// `push {r4-r7,lr}; add r7, sp, #0xc`
const ORIGINAL: [u8; 4] = [0xF0, 0xB5, 0x03, 0xAF];
/// First page after `__LINKEDIT` (0x8E000 + 0xC000).
const CAVE_HINT: u32 = 0x9_B000;
const CAVE_SIZE: u64 = 4096;
/// Mach-O protection bits used by `macho::map` and the region table.
const READ_EXECUTE: u32 = 1 | 4;

// Static addresses inside the verified lockdownd image.
/// The device-type record: a `dispatch_once_t` followed by the fields that
/// `__get_device_type_internal_block_invoke_0` (0x1BA08) fills.
const DEVICE_TYPE: u32 = 0x8D1E0;
/// The block literal every accessor passes to `dispatch_once` (invoke 0x1BA09).
const DEVICE_BLOCK: u32 = 0x8CC68;
const SHOULD_HACTIVATE: u32 = 0x8D1EF; // high byte of word_8D1EE
/// `dispatch_once` symbol stub, entered in ARM mode.
const DISPATCH_ONCE: u32 = 0x84DD4;
/// lockdownd's logger: `sub_137B4(int flag, const char *function, CFStringRef format, ...)`.
const LOGGER: u32 = 0x137B4;
/// CFString `"%s"`.
const PERCENT_S: u32 = 0x88400;
const CF_ACTIVATED: u32 = 0x8A950;
const CF_ACTIVATION_STATE: u32 = 0x884C0;
const CF_LOCKDOWN_CACHE: u32 = 0x89F80;
const CF_ACKNOWLEDGED: u32 = 0x893D0;
const CF_BRICK_STATE: u32 = 0x88980;
const CF_BRICK_NOTIFY: u32 = 0x896B0;
/// `__nl_symbol_ptr` slots of `_kCFBooleanTrue` and `_kCFBooleanFalse`.
const NL_BOOLEAN_TRUE: u32 = 0x8568C;
const NL_BOOLEAN_FALSE: u32 = 0x856D4;
const C_DEALWITH: u32 = 0x591D9;
const ARK_MARK: u32 = 0xC6E0;
const ARK_SET: u32 = 0xC158;
const GET_DARWIN_CENTER: u32 = 0x84A84;
const POST_NOTIFICATION: u32 = 0x84A88;
const MESSAGE: &[u8] = b"Short circuiting activation state to Activated.";

pub(crate) fn install(m: &mut Machine, file: &[u8], image: &Image, mode: Mode) -> Result<()> {
    let digest = format!("{:x}", Sha256::digest(file));
    if digest == LOCKDOWND_10A403_SHA256 {
        return install_10a403(m, file, image, mode, |address| address);
    }
    if digest == LOCKDOWND_10A405_SHA256 {
        ensure!(mode == Mode::Always, "the DEV board gate is not mapped for the armv7s lockdownd");
        return install_10a403(m, file, image, mode, armv7s_address);
    }
    if let Some(patch) = INLINE_PATCHES.iter().find(|entry| entry.sha256 == digest) {
        if mode == Mode::DevBoardOnly {
            // Stock 8B118/8L1/9A334/9B206/10B329 binaries already short-circuit
            // on DEV boards without any in-memory patch.
            return Ok(());
        }
        return install_inline(m, file, image, patch);
    }
    bail!("unexpected lockdownd digest {digest} for local activation short circuit");
}

fn install_inline(m: &mut Machine, file: &[u8], image: &Image, patch: &InlinePatch) -> Result<()> {
    ensure!(image.header == TEXT_BASE, "lockdownd is slid; cannot patch {}", patch.build);
    let site = (patch.va - TEXT_BASE) as usize;
    ensure!(
        file.get(site..site + patch.original.len()) == Some(patch.original),
        "unexpected {} lockdownd bytes at {:#x}",
        patch.build,
        patch.va
    );
    copy_in(&mut m.vm.cpu, patch.va, patch.replacement, perm::NONE)?;
    Ok(())
}

fn install_10a403(m: &mut Machine, file: &[u8], image: &Image, mode: Mode, layout: fn(u32) -> u32) -> Result<()> {
    let dealwith = layout(DEALWITH);
    ensure!(image.header == TEXT_BASE, "lockdownd is slid; cannot patch it");
    let site = (dealwith - TEXT_BASE) as usize;
    ensure!(file.get(site..site + 4) == Some(&ORIGINAL[..]), "unexpected dealwith_activation prologue");
    let cave = m
        .vm
        .cpu
        .mem
        .find_free_memory(AllocLayout {
            addr: Some(CAVE_HINT.into()),
            size: CAVE_SIZE,
            align: 4096,
        })
        .context("no address space for the lockdownd short circuit")?;
    // B.W and BL reach ±16 MiB; anything else means the hint was not honoured.
    ensure!(
        cave.abs_diff(u64::from(dealwith)) < 1 << 24 && cave % 4 == 0,
        "lockdownd short circuit mapped out of branch range at {cave:#x}"
    );
    let (routine, branch) = build_mode(cave as u32, mode, layout)?;
    map(&mut m.vm.cpu, cave as u32, CAVE_SIZE, READ_EXECUTE)?;
    copy_in(&mut m.vm.cpu, cave as u32, &routine, perm::NONE)?;
    copy_in(&mut m.vm.cpu, dealwith, &branch, perm::NONE)?;
    m.regions.record(cave, CAVE_SIZE, 0, READ_EXECUTE, 1, false);
    Ok(())
}

/// Returns the routine for `base` and the branch that replaces `DEALWITH`.
#[cfg(test)]
fn build(base: u32) -> Result<(Vec<u8>, Vec<u8>)> {
    build_mode(base, Mode::DevBoardOnly, |address| address)
}

fn build_mode(base: u32, mode: Mode, layout: fn(u32) -> u32) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut c = Cave {
        base,
        layout,
        bytes: Vec::new(),
        fixups: Vec::new(),
        labels: [0; 3],
        literals: Vec::new(),
    };
    // The displaced prologue, then keep the ark (r0) in r4.
    c.emit(&[0xB5F0, 0xAF03, 0x4604]); // push {r4-r7,lr}; add r7, sp, #0xc; mov r4, r0
    if mode == Mode::DevBoardOnly {
        // Five pushed registers leave sp at 4 mod 8; every public interface
        // needs it 8-byte aligned, so pad for the one call made before the
        // short circuit's own frame is set up.
        c.emit(&[0xB081]); // sub sp, #4
        // Run the device-type block unless it already ran; a completed
        // dispatch_once returns at once, and the call only clobbers r0-r3, ip.
        c.load(0, Value::Address(DEVICE_TYPE));
        c.load(1, Value::Address(DEVICE_BLOCK));
        c.jump(Branch::Blx, Value::Address(DISPATCH_ONCE));
        c.emit(&[0xB001]); // add sp, #4: the frame dealwith_activation expects
        // Gate on ShouldHactivate, like 10B329's accessor: bit 0 decides.
        c.load(0, Value::Address(SHOULD_HACTIVATE));
        c.emit(&[0x7800]); // ldrb r0, [r0]
        c.emit(&[0x0840]); // lsrs r0, r0, #1  (C = ShouldHactivate)
        c.branch_if_clear(Label::NotDev);
        c.jump(Branch::B, Value::Label(Label::ShortCircuit));
        c.mark(Label::NotDev);
        c.emit(&[0x4620]); // mov r0, r4
        c.jump(Branch::B, Value::Address(RESUME));
    }

    c.mark(Label::ShortCircuit);
    // The prologue left sp at 4 mod 8; the padding added here stays until
    // the epilogue, so every call below sees an 8-byte aligned sp.
    c.emit(&[0xB081]); // sub sp, #4
    // log(0, "dealwith_activation", "%s", message), lockdownd's own logger
    c.emit(&[0x2000]); // movs r0, #0
    c.load(1, Value::Address(C_DEALWITH));
    c.load(2, Value::Address(PERCENT_S));
    c.load(3, Value::Label(Label::Message));
    c.jump(Branch::Bl, Value::Address(LOGGER));

    c.emit(&[0x4620, 0x2100]); // mov r0, r4; movs r1, #0
    c.load(2, Value::Address(CF_ACTIVATION_STATE));
    c.emit(&[0x2301]);
    c.jump(Branch::Bl, Value::Address(ARK_MARK));
    c.ark_set(&[Value::Number(0), Value::Address(CF_ACTIVATION_STATE), Value::Address(CF_ACTIVATED)]);
    c.ark_set(&[
        Value::Address(CF_LOCKDOWN_CACHE),
        Value::Address(CF_ACTIVATION_STATE),
        Value::Address(CF_ACTIVATED),
    ]);
    c.ark_set(&[Value::Number(0), Value::Address(CF_ACKNOWLEDGED), Value::Boolean(NL_BOOLEAN_TRUE)]);
    c.ark_set(&[Value::Number(0), Value::Address(CF_BRICK_STATE), Value::Boolean(NL_BOOLEAN_FALSE)]);

    // The fifth argument (deliverImmediately) goes on the stack; keep the
    // stack 8-byte aligned at both CoreFoundation calls.
    c.emit(&[0xB082]); // sub sp, #8
    c.jump(Branch::Blx, Value::Address(GET_DARWIN_CENTER));
    c.emit(&[0x2101]); // movs r1, #1
    c.load(2, Value::Address(CF_BRICK_NOTIFY));
    c.emit(&[0x9100, 0x2300, 0x4611]); // str r1, [sp]; movs r3, #0; mov r1, r2
    c.jump(Branch::Blx, Value::Address(POST_NOTIFICATION));
    c.emit(&[0xB002, 0xB001, 0xBDF0]); // add sp, #8; add sp, #4; pop {r4-r7, pc}

    c.align();
    // Fourteen pool words precede the log text, which sits right after them.
    let message_at = c.pc() + 14u32 * 4;
    for value in [
        DEVICE_TYPE,
        DEVICE_BLOCK,
        SHOULD_HACTIVATE,
        CF_ACTIVATED,
        PERCENT_S,
        C_DEALWITH,
        CF_ACTIVATION_STATE,
        CF_LOCKDOWN_CACHE,
        CF_ACKNOWLEDGED,
        CF_BRICK_STATE,
        CF_BRICK_NOTIFY,
        NL_BOOLEAN_TRUE,
        NL_BOOLEAN_FALSE,
        message_at,
    ] {
        c.literal(value);
    }
    c.mark(Label::Message);
    c.bytes.extend_from_slice(MESSAGE);
    c.bytes.push(0);
    c.align();

    let branch = branch_bytes(layout(DEALWITH), base, Branch::B);
    Ok((c.resolve()?, branch.to_vec()))
}

#[derive(Clone, Copy)]
enum Label {
    NotDev,
    ShortCircuit,
    Message,
}

#[derive(Clone, Copy)]
enum Value {
    Address(u32),
    Number(u16),
    /// A `__nl_symbol_ptr` slot: load the bound address, then the object.
    Boolean(u32),
    Label(Label),
}

#[derive(Clone, Copy, PartialEq)]
enum Branch {
    B,
    Bl,
    Blx,
}

enum Fixup {
    /// `ldr.w rX, [pc, #imm12]`
    Load { at: u32, register: u8, value: Value },
    /// `b.w`, `bl` or `blx` to a 32-bit target
    Jump { at: u32, target: Value, branch: Branch },
    /// 16-bit `bcc` to a label
    BranchIfClear { at: u32, target: Label },
}

struct Cave {
    base: u32,
    layout: fn(u32) -> u32,
    bytes: Vec<u8>,
    fixups: Vec<Fixup>,
    labels: [u32; 3],
    /// Literal pool: (value, address of the word)
    literals: Vec<(u32, u32)>,
}

impl Cave {
    fn pc(&self) -> u32 {
        self.base + self.bytes.len() as u32
    }
    fn emit(&mut self, halfwords: &[u16]) {
        for halfword in halfwords {
            self.bytes.extend_from_slice(&halfword.to_le_bytes());
        }
    }
    fn align(&mut self) {
        while self.bytes.len() % 4 != 0 {
            self.emit(&[0xBF00]);
        }
    }
    fn mark(&mut self, label: Label) {
        self.labels[label as usize] = self.pc();
    }
    fn load(&mut self, register: u8, value: Value) {
        self.align();
        let at = self.pc();
        self.bytes.extend_from_slice(&[0; 4]);
        self.fixups.push(Fixup::Load { at, register, value });
    }
    fn jump(&mut self, branch: Branch, target: Value) {
        let at = self.pc();
        self.bytes.extend_from_slice(&[0; 4]);
        self.fixups.push(Fixup::Jump { at, target, branch });
    }
    fn branch_if_clear(&mut self, target: Label) {
        let at = self.pc();
        self.bytes.extend_from_slice(&[0; 2]);
        self.fixups.push(Fixup::BranchIfClear { at, target });
    }
    /// `sub_C158(ark, domain, key, value)`; the ark is kept in r4.
    fn ark_set(&mut self, domain_key_value: &[Value; 3]) {
        self.emit(&[0x4620]); // mov r0, r4
        for (index, value) in domain_key_value.iter().enumerate() {
            match value {
                Value::Number(n) => {
                    self.emit(&[0x2100 | n]); // movs r1, #n
                }
                Value::Address(_) | Value::Label(_) => {
                    self.load(index as u8 + 1, *value);
                }
                Value::Boolean(slot) => {
                    let register = index as u8 + 1;
                    self.load(register, Value::Address(*slot));
                    // ldr rX, [rX]; ldr rX, [rX]: the slot holds the bound
                    // address, and that address holds the CFBoolean itself.
                    let ldr = 0x6800 | (u16::from(register) << 3) | u16::from(register);
                    self.emit(&[ldr, ldr]);
                }
            }
        }
        self.jump(Branch::Bl, Value::Address(ARK_SET));
    }
    fn literal(&mut self, value: u32) {
        self.align();
        let value = (self.layout)(value);
        self.literals.push((value, self.pc()));
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }
    fn label(&self, label: Label) -> u32 {
        self.labels[label as usize]
    }
    fn resolve(mut self) -> Result<Vec<u8>> {
        for fixup in &self.fixups {
            let at = (fixup.at() - self.base) as usize;
            match *fixup {
                Fixup::Load { register, value, .. } => {
                    // Load through the pool word that holds the address, so the
                    // instruction itself never depends on where the text lives.
                    let address = match value {
                        Value::Address(address) => (self.layout)(address),
                        Value::Label(label) => self.label(label),
                        Value::Number(_) | Value::Boolean(_) => unreachable!("only addresses are loaded"),
                    };
                    let target = self
                        .literals
                        .iter()
                        .find(|(v, _)| *v == address)
                        .map_or(address, |(_, at)| *at);
                    let offset = i64::from(target) - i64::from(fixup.pc_aligned());
                    ensure!(offset >= 0 && offset % 4 == 0 && offset < 4096, "short-circuit literal out of range");
                    let halfwords = [0xF8DFu16, (u16::from(register) << 12) | offset as u16];
                    for (index, halfword) in halfwords.iter().enumerate() {
                        self.bytes[at + index * 2..at + index * 2 + 2].copy_from_slice(&halfword.to_le_bytes());
                    }
                }
                Fixup::Jump { target, branch, .. } => {
                    let target = match target {
                        Value::Address(address) => (self.layout)(address),
                        Value::Label(label) => self.label(label),
                        Value::Number(_) | Value::Boolean(_) => unreachable!("only addresses are call targets"),
                    };
                    self.bytes[at..at + 4].copy_from_slice(&branch_bytes(fixup.at(), target, branch));
                }
                Fixup::BranchIfClear { target, .. } => {
                    let offset = i64::from(self.label(target)) - i64::from(fixup.at() + 4);
                    ensure!((-256..256).contains(&offset) && offset % 2 == 0, "short-circuit bcc out of range");
                    // carry clear == ShouldHactivate clear
                    let halfword = 0xD300u16 | ((offset as u16) >> 1) & 0xFF;
                    self.bytes[at..at + 2].copy_from_slice(&halfword.to_le_bytes());
                }
            }
        }
        Ok(self.bytes)
    }
}

trait FixupAt {
    fn at(&self) -> u32;
    /// The PC value a literal load uses: Align(address + 4, 4).
    fn pc_aligned(&self) -> u32 {
        (self.at() + 4) & !3
    }
}
impl FixupAt for Fixup {
    fn at(&self) -> u32 {
        match *self {
            Fixup::Load { at, .. } | Fixup::Jump { at, .. } | Fixup::BranchIfClear { at, .. } => at,
        }
    }
}

/// `b.w` (B), `bl` (BL) or `blx` (BLX) from `at` to `target`.
/// BLX enters ARM code, so it measures from `Align(at + 4, 4)` and needs a
/// word-aligned offset.
fn branch_bytes(at: u32, target: u32, branch: Branch) -> [u8; 4] {
    let pc = if branch == Branch::Blx { (at + 4) & !3 } else { at + 4 };
    let offset = i64::from(target) - i64::from(pc);
    debug_assert!(offset % 2 == 0 && (-1 << 24..1 << 24).contains(&offset));
    debug_assert!(branch != Branch::Blx || offset % 4 == 0);
    let immediate = ((offset >> 1) & 0x1FF_FFFF) as u32;
    let sign = (immediate >> 23) & 1;
    let (i1, i2) = ((immediate >> 22) & 1, (immediate >> 21) & 1);
    let (j1, j2) = ((i1 ^ 1) ^ sign, (i2 ^ 1) ^ sign);
    let first = 0xF000u16 | ((sign << 10) as u16) | ((immediate >> 11) as u16 & 0x3FF);
    let second = match branch {
        Branch::B => 0x9000u16,
        Branch::Bl => 0xD000,
        Branch::Blx => 0xC000,
    } | ((j1 as u16) << 13)
        | (u16::from(branch != Branch::Blx) << 12)
        | ((j2 as u16) << 11)
        | (immediate as u16 & 0x7FF);
    let mut out = [0; 4];
    out[..2].copy_from_slice(&first.to_le_bytes());
    out[2..].copy_from_slice(&second.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The routine was first assembled by hand and cross-checked with
    /// llvm-objdump, arm-none-eabi-objdump and arm-none-eabi-as; this digest
    /// pins the exact bytes that were reviewed.
    const ROUTINE_SHA256: &str = "7a9940e2ab065fc48e9345cbe1faa2caf4454968f79b42af2c37da88d4cef932";
    const ROUTINE_LEN: usize = 288;
    /// Offset of the literal pool (fourteen words, then the log text).
    const LITERAL_POOL: usize = 0xB8;
    const BRANCHES: &[(usize, u32)] = &[
        (0x10, 0x84DD4), // blx dispatch_once
        (0x22, 0x9B02C), // b.w ShortCircuit
        (0x28, 0xEEE8),  // b.w back into dealwith_activation
        (0x3C, 0x137B4), // bl lockdownd's logger
        (0x4A, 0xC6E0),  // bl ark mark
        (0x5C, 0xC158),  // bl ark set (0, ActivationState, Activated)
        (0x70, 0xC158),  // bl ark set (lockdown_cache, ...)
        (0x84, 0xC158),  // bl ark set (0, ActivationStateAcknowledged, true)
        (0x98, 0xC158),  // bl ark set (0, BrickState, false)
        (0x9E, 0x84A84), // blx CFNotificationCenterGetDarwinNotifyCenter
        (0xAE, 0x84A88), // blx CFNotificationCenterPostNotification
    ];

    /// Decodes the absolute target of the 32-bit Thumb `b.w`/`bl`/`blx` at
    /// `at`, following the ARM ARM pseudocode for the T4/T1/T2 encodings.
    fn branch_target(at: u32, bytes: &[u8]) -> u32 {
        let first = u16::from_le_bytes([bytes[0], bytes[1]]);
        let second = u16::from_le_bytes([bytes[2], bytes[3]]);
        let sign = u32::from((first >> 10) & 1);
        let i1 = u32::from((second >> 13) & 1) ^ 1 ^ sign;
        let i2 = u32::from((second >> 11) & 1) ^ 1 ^ sign;
        let is_blx = second & 0x1000 == 0;
        // BLX stores imm10L in second[10:1] with second[0] == 0.
        let low = if is_blx { u32::from(second & 0x7FE) << 1 } else { u32::from(second & 0x7FF) << 1 };
        let immediate = (sign << 24) | (i1 << 23) | (i2 << 22) | (u32::from(first & 0x3FF) << 12) | low;
        let immediate = (immediate << 7) as i32 >> 7;
        let pc = if is_blx { (at + 4) & !3 } else { at + 4 };
        (i64::from(pc) + i64::from(immediate)) as u32
    }

    #[test]
    fn routine_is_the_reviewed_sequence_and_is_position_independent() {
        let (routine, branch) = build(0x9B000).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(&routine)), ROUTINE_SHA256);
        assert_eq!(routine.len(), ROUTINE_LEN);
        // b.w 0x9b000 at 0xeee4, decoded by arm-none-eabi-objdump.
        assert_eq!(branch, [0x8C, 0xF0, 0x8C, 0xB8]);
        assert_eq!(branch_target(DEALWITH, &branch), 0x9B000);
        // Every 32-bit branch in the routine, as decoded by objdump for base 0x9B000.
        // (offset, target); targets inside the cave are relative to the base.
        for (offset, target) in BRANCHES {
            let at = 0x9B000 + *offset as u32;
            assert_eq!(branch_target(at, &routine[*offset..*offset + 4]), *target, "branch at {at:#x}");
        }
        let (moved, moved_branch) = build(0x9C000).unwrap();
        // Nothing in the routine depends on its own address except the
        // PC-relative literal loads and the local labels; the literal pool
        // and the log text are byte-identical and every branch still reaches
        // the same absolute target.
        // The pool differs only in the one word that points at the log text.
        assert_eq!(&moved[LITERAL_POOL..LITERAL_POOL + 13 * 4], &routine[LITERAL_POOL..LITERAL_POOL + 13 * 4]);
        assert_eq!(&moved[LITERAL_POOL + 14 * 4..], &routine[LITERAL_POOL + 14 * 4..]);
        assert_eq!(moved[0x20..0x26], routine[0x20..0x26]);
        let moved_text = u32::from_le_bytes(moved[LITERAL_POOL + 13 * 4..LITERAL_POOL + 14 * 4].try_into().unwrap());
        assert_eq!(moved_text, (LITERAL_POOL + 14 * 4) as u32 + 0x9C000);
        for (offset, target) in BRANCHES {
            let at = 0x9C000 + *offset as u32;
            let expected = if (0x9B000..0x9B200).contains(target) { target - 0x9B000 + 0x9C000 } else { *target };
            assert_eq!(branch_target(at, &moved[*offset..*offset + 4]), expected, "moved branch at {at:#x}");
        }
        assert_ne!(moved, routine);
        assert_ne!(moved_branch, branch);
        assert_eq!(branch_target(DEALWITH, &moved_branch), 0x9C000);
    }

    #[test]
    fn reviewed_routine_logs_and_applies_the_10b329_writes() {
        let routine = build(0x9B000).unwrap().0;
        let halfword = |at: usize| u16::from_le_bytes([routine[at], routine[at + 1]]);
        // push {r4-r7,lr}; add r7, sp, #0xc; mov r4, r0
        assert_eq!(&routine[0..6], &[0xF0, 0xB5, 0x03, 0xAF, 0x04, 0x46]);
        // sub sp, #4 around dispatch_once, so the call sees sp 8-byte aligned.
        assert_eq!(routine[0x06..0x08], [0x81, 0xB0]);
        assert_eq!(routine[0x14..0x16], [0x01, 0xB0]);
        // ldrb r0, [r0]; lsrs r0, r0, #1; bcc NotDev
        assert_eq!(halfword(0x1C), 0x7800);
        assert_eq!(halfword(0x1E), 0x0840);
        assert_eq!(halfword(0x20), 0xD301);
        // NotDev: mov r0, r4 then back into dealwith_activation.
        assert_eq!(halfword(0x26), 0x4620);
        // ShortCircuit: sub sp, #4 (alignment); movs r0, #0 (the logger's flag).
        // Every call below happens with sp 8-byte aligned.
        assert_eq!(halfword(0x2C), 0xB081);
        assert_eq!(halfword(0x2E), 0x2000);
        // add sp, #8; add sp, #4; pop {r4-r7, pc}
        assert_eq!(routine[0xB2..0xB8], [0x02, 0xB0, 0x01, 0xB0, 0xF0, 0xBD]);
        // Literal pool, in source order.
        let literal = |index: usize| u32::from_le_bytes(routine[LITERAL_POOL + index * 4..LITERAL_POOL + 4 + index * 4].try_into().unwrap());
        assert_eq!(literal(0), DEVICE_TYPE);
        assert_eq!(literal(1), DEVICE_BLOCK);
        assert_eq!(literal(2), SHOULD_HACTIVATE);
        assert_eq!(literal(4), PERCENT_S);
        assert_eq!(literal(12), NL_BOOLEAN_FALSE);
        let message_at = LITERAL_POOL + 14 * 4;
        assert_eq!(literal(13), (message_at + 0x9B000) as u32);
        assert_eq!(&routine[message_at..message_at + MESSAGE.len()], MESSAGE);
        assert_eq!(routine[message_at + MESSAGE.len()], 0);
    }

    #[test]
    fn installed_routine_is_rejected_for_another_lockdownd() -> Result<()> {
        let mut m = crate::machine::Machine::empty(
            crate::pack::Pack::empty(),
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
            "/usr/libexec/lockdownd",
            false,
        )?;
        let file = vec![0u8; 620_160];
        let image = Image {
            header: TEXT_BASE,
            entry: 0,
            flags: 0,
            dyld: None,
            minimum_ios: 0,
            text: None,
        };
        let error = install(&mut m, &file, &image, Mode::Always).unwrap_err().to_string();
        assert!(error.contains("unexpected lockdownd digest"), "{error}");
        Ok(())
    }

    #[test]
    fn the_armv7s_routine_differs_only_in_the_mapped_addresses() -> Result<()> {
        let (a5, _) = build_mode(0x9B000, Mode::Always, |address| address)?;
        let (a6, branch) = build_mode(0x9B000, Mode::Always, armv7s_address)?;
        assert_eq!(branch_target(armv7s_address(DEALWITH), &branch), 0x9B000);
        assert_eq!(a5.len(), a6.len());
        let words = |bytes: &[u8]| bytes.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect::<Vec<_>>();
        for (old, new) in [(NL_BOOLEAN_TRUE, 0x85688), (NL_BOOLEAN_FALSE, 0x856D0), (C_DEALWITH, C_DEALWITH), (CF_ACTIVATED, CF_ACTIVATED)] {
            let at = words(&a5).iter().position(|w| *w == old).expect("pool word");
            assert_eq!(words(&a6)[at], new);
        }
        Ok(())
    }

    #[test]
    fn inline_patch_table_is_well_formed_and_verifies_original_bytes() -> Result<()> {
        assert_eq!(INLINE_PATCHES.len(), 6);
        for patch in INLINE_PATCHES {
            assert_eq!(patch.sha256.len(), 64, "{}", patch.build);
            assert!(patch.va > TEXT_BASE && patch.va % 2 == 0, "{}", patch.build);
            assert_eq!(patch.original.len(), patch.replacement.len(), "{}", patch.build);
            assert_ne!(patch.original, patch.replacement, "{}", patch.build);
            let page = patch.va & !0xfff;
            let site = (patch.va - TEXT_BASE) as usize;
            let mut m = crate::machine::Machine::empty(
                crate::pack::Pack::empty(),
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
                "/usr/libexec/lockdownd",
                false,
            )?;
            map(&mut m.vm.cpu, page, 4096, READ_EXECUTE)?;
            let mut file = vec![0u8; site + patch.original.len() + 16];
            file[site..site + patch.original.len()].copy_from_slice(patch.original);
            copy_in(&mut m.vm.cpu, patch.va, patch.original, perm::NONE)?;
            let image = Image {
                header: TEXT_BASE,
                entry: 0,
                flags: 0,
                dyld: None,
                minimum_ios: 0,
                text: None,
            };
            install_inline(&mut m, &file, &image, patch)?;
            assert_eq!(m.read(patch.va, patch.replacement.len())?, patch.replacement, "{}", patch.build);
            // Mismatched original bytes must be rejected.
            file[site] ^= 0xff;
            assert!(install_inline(&mut m, &file, &image, patch).is_err(), "{}", patch.build);
        }
        Ok(())
    }

    #[test]
    fn unconditional_10a403_routine_activates_without_dev_board_flag() -> Result<()> {
        const STACK: u32 = 0x7F_0000;
        const STOP: u32 = 0x7E_1000;
        const ARK: u32 = 0x1234_5678;
        const CENTER: u32 = 0x7F00_0000;
        const TRUE_OBJECT: u32 = 0x1111_1111;
        const FALSE_OBJECT: u32 = 0x2222_2222;
        for jit in [false, true] {
            let mut m = crate::machine::Machine::empty(
                crate::pack::Pack::empty(),
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
                "/usr/libexec/lockdownd",
                jit,
            )?;
            let (routine, branch) = build_mode(0x9B000, Mode::Always, |address| address)?;
            assert_eq!(branch_target(DEALWITH, &branch), 0x9B000);
            map(&mut m.vm.cpu, 0x9_B000, 4096, READ_EXECUTE)?;
            copy_in(&mut m.vm.cpu, 0x9_B000, &routine, perm::NONE)?;
            // Retail board: SHOULD_HACTIVATE is explicitly 0.
            map(&mut m.vm.cpu, 0x85_000, 4096, 3)?;
            map(&mut m.vm.cpu, 0x8D_000, 4096, 3)?;
            copy_in(&mut m.vm.cpu, SHOULD_HACTIVATE, &[0], perm::NONE)?;
            copy_in(&mut m.vm.cpu, NL_BOOLEAN_TRUE, &0x85_900u32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, NL_BOOLEAN_FALSE, &0x85_904u32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, 0x85_900, &TRUE_OBJECT.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, 0x85_904, &FALSE_OBJECT.to_le_bytes(), perm::NONE)?;
            map(&mut m.vm.cpu, 0x84_000, 4096, READ_EXECUTE)?;
            copy_in(&mut m.vm.cpu, POST_NOTIFICATION, &0xE12F_FF1Eu32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, GET_DARWIN_CENTER, &0xE59F_0000u32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, GET_DARWIN_CENTER + 8, &CENTER.to_le_bytes(), perm::NONE)?;
            map(&mut m.vm.cpu, 0xC_000, 4096, READ_EXECUTE)?;
            map(&mut m.vm.cpu, 0x13_000, 4096, READ_EXECUTE)?;
            for stub in [LOGGER, ARK_MARK, ARK_SET] {
                copy_in(&mut m.vm.cpu, stub, &0x4770u16.to_le_bytes(), perm::NONE)?;
            }
            map(&mut m.vm.cpu, STACK, 0x10_000, 3)?;
            map(&mut m.vm.cpu, STOP, 4096, 7)?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x9_B001);
            crate::machine::set(&mut m.vm.cpu, 13, STACK + 0x10_000);
            crate::machine::set(&mut m.vm.cpu, 14, STOP);
            crate::machine::set(&mut m.vm.cpu, 0, ARK);
            crate::machine::set(&mut m.vm.cpu, 4, 0xDEAD_BEEF);

            let stubs = [DISPATCH_ONCE, LOGGER, ARK_MARK, ARK_SET, GET_DARWIN_CENTER, POST_NOTIFICATION];
            let mut calls = Vec::new();
            let mut previous = None;
            let mut steps = 0;
            loop {
                let pc = m.vm.cpu.read_pc() as u32;
                if pc == STOP { break; }
                ensure!(steps < 400, "jit={jit}: unconditional routine did not return (pc={pc:#x})");
                if stubs.contains(&pc) && previous.is_some_and(|at| (0x9_B000..0x9_B200).contains(&at)) {
                    let sp = crate::machine::reg(&m.vm.cpu, 13);
                    assert_eq!(sp % 8, 0, "jit={jit}: sp={sp:#x} at {pc:#x}");
                    calls.push(pc);
                }
                m.vm.step(1);
                previous = Some(pc);
                steps += 1;
            }
            assert!(!calls.contains(&DISPATCH_ONCE), "jit={jit}: retail hactivate must not gate on dispatch_once");
            assert_eq!(calls.iter().filter(|&&pc| pc == ARK_SET).count(), 4);
            assert!(calls.contains(&POST_NOTIFICATION));
            assert_eq!(crate::machine::reg(&m.vm.cpu, 13), STACK + 0x10_000);
            assert_eq!(crate::machine::reg(&m.vm.cpu, 4), 0xDEAD_BEEF);
        }
        Ok(())
    }

    /// Runs the whole gate in the emulator with the device-type byte set and
    /// clear, with `dispatch_once` stubbed to return at once.
    #[test]
    fn gate_selects_the_short_circuit_only_for_a_dev_board() -> Result<()> {
        const STACK: u32 = 0x7F_0000;
        const ARK: u32 = 0x1234_5678;
        let short_circuit = BRANCHES.iter().find(|(offset, _)| *offset == 0x22).unwrap().1;
        for jit in [false, true] {
            for byte in [1u8, 0u8, 2u8, 3u8] {
                let mut m = crate::machine::Machine::empty(
                    crate::pack::Pack::empty(),
                    &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
                    "/usr/libexec/lockdownd",
                    jit,
                )?;
                let (routine, _) = build(0x9B000)?;
                map(&mut m.vm.cpu, 0x9_B000, 4096, READ_EXECUTE)?;
                copy_in(&mut m.vm.cpu, 0x9_B000, &routine, perm::NONE)?;
                // dispatch_once: bx lr (ARM), leaving the record untouched.
                map(&mut m.vm.cpu, 0x84_000, 4096, READ_EXECUTE)?;
                copy_in(&mut m.vm.cpu, DISPATCH_ONCE, &0xE12F_FF1Eu32.to_le_bytes(), perm::NONE)?;
                map(&mut m.vm.cpu, 0x8D_000, 4096, 3)?;
                copy_in(&mut m.vm.cpu, DEVICE_TYPE, &(-1i32).to_le_bytes(), perm::NONE)?;
                copy_in(&mut m.vm.cpu, SHOULD_HACTIVATE, &[byte], perm::NONE)?;
                map(&mut m.vm.cpu, 0x7F_0000, 0x10_000, 3)?;
                (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x9_B001);
                crate::machine::set(&mut m.vm.cpu, 13, STACK + 0x10_000);
                crate::machine::set(&mut m.vm.cpu, 0, ARK);
                crate::machine::set(&mut m.vm.cpu, 4, 0xDEAD_BEEF);
                let mut steps = 0;
                while steps < 24 {
                    let pc = m.vm.cpu.read_pc() as u32;
                    if pc == RESUME || pc == short_circuit {
                        break;
                    }
                    m.vm.step(1);
                    steps += 1;
                }
                let pc = m.vm.cpu.read_pc() as u32;
                if byte & 1 == 1 {
                    assert_eq!(pc, short_circuit, "jit={jit} byte={byte:#x}");
                    // The prologue frame is intact and r4 keeps the ark; the
                    // caller's r4 is the first word of the frame.
                    assert_eq!(crate::machine::reg(&m.vm.cpu, 4), ARK);
                    assert_eq!(crate::machine::reg(&m.vm.cpu, 13), STACK + 0x10_000 - 20);
                    let saved = u32::from_le_bytes(m.read(STACK + 0x10_000 - 20, 4)?.try_into().unwrap());
                    assert_eq!(saved, 0xDEAD_BEEF);
                } else {
                    assert_eq!(pc, RESUME, "jit={jit} byte={byte:#x}");
                    // dealwith_activation resumes with the ark in r0 and the
                    // frame its own prologue would have built.
                    assert_eq!(crate::machine::reg(&m.vm.cpu, 0), ARK);
                    assert_eq!(crate::machine::reg(&m.vm.cpu, 13), STACK + 0x10_000 - 20);
                    assert_eq!(crate::machine::reg(&m.vm.cpu, 7), STACK + 0x10_000 - 20 + 12);
                    let saved = u32::from_le_bytes(m.read(STACK + 0x10_000 - 20, 4)?.try_into().unwrap());
                    assert_eq!(saved, 0xDEAD_BEEF);
                }
                assert!(steps > 0);
            }
        }
        Ok(())
    }

    /// Runs the short circuit end to end with every callee stubbed to return
    /// at once, recording the arguments at each call site. This is the check
    /// that the literal loads hand the callees real pointers: the first two
    /// builds crashed because `ldr r0, =msg` loaded the text itself.
    #[test]
    fn short_circuit_passes_real_pointers_to_its_callees() -> Result<()> {
        const STACK: u32 = 0x7F_0000;
        const STOP: u32 = 0x7E_1000;
        const ARK: u32 = 0x1234_5678;
        const CENTER: u32 = 0x7F00_0000;
        const TRUE_OBJECT: u32 = 0x1111_1111;
        const FALSE_OBJECT: u32 = 0x2222_2222;
        const MESSAGE_AT: u32 = LITERAL_POOL as u32 + 14 * 4;
        /// (callee, sp, r0, r1, r2, r3, [sp])
        type Call = (u32, u32, [u32; 5]);

        for jit in [false, true] {
            let mut m = crate::machine::Machine::empty(
                crate::pack::Pack::empty(),
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources"),
                "/usr/libexec/lockdownd",
                jit,
            )?;
            let (routine, _) = build(0x9B000)?;
            map(&mut m.vm.cpu, 0x9_B000, 4096, READ_EXECUTE)?;
            copy_in(&mut m.vm.cpu, 0x9_B000, &routine, perm::NONE)?;

            // lockdownd's data: the device-type record with ShouldHactivate
            // set, and the two non-lazy CFBoolean slots.
            map(&mut m.vm.cpu, 0x85_000, 4096, 3)?;
            map(&mut m.vm.cpu, 0x8D_000, 4096, 3)?;
            copy_in(&mut m.vm.cpu, DEVICE_TYPE, &0u32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, SHOULD_HACTIVATE, &[1], perm::NONE)?;
            copy_in(&mut m.vm.cpu, NL_BOOLEAN_TRUE, &0x85_900u32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, NL_BOOLEAN_FALSE, &0x85_904u32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, 0x85_900, &TRUE_OBJECT.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, 0x85_904, &FALSE_OBJECT.to_le_bytes(), perm::NONE)?;

            // Symbol stubs, all entered in ARM mode by `blx`.
            map(&mut m.vm.cpu, 0x84_000, 4096, READ_EXECUTE)?;
            for stub in [DISPATCH_ONCE, POST_NOTIFICATION] {
                copy_in(&mut m.vm.cpu, stub, &0xE12F_FF1Eu32.to_le_bytes(), perm::NONE)?; // bx lr
            }
            // One instruction only: its `bx lr` would sit on POST_NOTIFICATION.
            // ldr r0, [pc] reads the word at 0x84A8C, right after that stub.
            copy_in(&mut m.vm.cpu, GET_DARWIN_CENTER, &0xE59F_0000u32.to_le_bytes(), perm::NONE)?;
            copy_in(&mut m.vm.cpu, GET_DARWIN_CENTER + 8, &CENTER.to_le_bytes(), perm::NONE)?;
            // Internal callees, entered in Thumb mode by `bl`.
            map(&mut m.vm.cpu, 0xC_000, 4096, READ_EXECUTE)?;
            map(&mut m.vm.cpu, 0x13_000, 4096, READ_EXECUTE)?;
            for stub in [LOGGER, ARK_MARK, ARK_SET] {
                copy_in(&mut m.vm.cpu, stub, &0x4770u16.to_le_bytes(), perm::NONE)?; // bx lr
            }

            map(&mut m.vm.cpu, STACK, 0x10_000, 3)?;
            map(&mut m.vm.cpu, STOP, 4096, 7)?;
            (m.vm.cpu.arch.on_boot)(&mut m.vm.cpu, 0x9_B001);
            crate::machine::set(&mut m.vm.cpu, 13, STACK + 0x10_000);
            crate::machine::set(&mut m.vm.cpu, 14, STOP);
            crate::machine::set(&mut m.vm.cpu, 0, ARK);
            crate::machine::set(&mut m.vm.cpu, 4, 0xDEAD_BEEF);

            let stubs = [DISPATCH_ONCE, LOGGER, ARK_MARK, ARK_SET, GET_DARWIN_CENTER, POST_NOTIFICATION];
            let mut calls: Vec<Call> = Vec::new();
            // Only a call made straight from the routine counts: the
            // get-center stub returns through the post stub's `bx lr`.
            let mut previous = None;
            let mut steps = 0;
            loop {
                let pc = m.vm.cpu.read_pc() as u32;
                if pc == STOP {
                    break;
                }
                ensure!(steps < 400, "jit={jit}: short circuit did not return (pc={pc:#x})");
                if stubs.contains(&pc) && previous.is_some_and(|at| (0x9_B000..0x9_B200).contains(&at)) {
                    let sp = crate::machine::reg(&m.vm.cpu, 13);
                    let fifth = u32::from_le_bytes(m.read(sp, 4)?.try_into().unwrap());
                    calls.push((
                        pc,
                        sp,
                        [
                            crate::machine::reg(&m.vm.cpu, 0),
                            crate::machine::reg(&m.vm.cpu, 1),
                            crate::machine::reg(&m.vm.cpu, 2),
                            crate::machine::reg(&m.vm.cpu, 3),
                            fifth,
                        ],
                    ));
                }
                m.vm.step(1);
                previous = Some(pc);
                steps += 1;
            }

            let callee = |pc: u32| {
                calls
                    .iter()
                    .find(|(at, ..)| *at == pc)
                    .map(|(_, sp, args)| (*sp, *args))
                    .unwrap_or_else(|| panic!("jit={jit}: {pc:#x} was never called"))
            };
            // AAPCS: sp is a multiple of 8 at every public call.
            for (pc, sp, _) in &calls {
                assert_eq!(sp % 8, 0, "jit={jit}: sp={sp:#x} at {pc:#x}");
            }
            let once = callee(DISPATCH_ONCE).1;
            assert_eq!(&once[..2], &[DEVICE_TYPE, DEVICE_BLOCK]);

            // lockdownd's logger(0, "dealwith_activation", "%s", message)
            let log = callee(LOGGER).1;
            assert_eq!(log, [0, C_DEALWITH, PERCENT_S, 0x9B000 + MESSAGE_AT, 0]);
            let text = m.read(log[3], MESSAGE.len() + 1)?;
            assert_eq!(&text[..MESSAGE.len()], MESSAGE, "jit={jit}: the message pointer does not address the text");
            assert_eq!(text[MESSAGE.len()], 0);

            assert_eq!(callee(ARK_MARK).1, [ARK, 0, CF_ACTIVATION_STATE, 1, 0]);
            let writes: Vec<[u32; 5]> = calls.iter().filter(|(at, ..)| *at == ARK_SET).map(|(_, _, args)| *args).collect();
            assert_eq!(
                writes,
                vec![
                    [ARK, 0, CF_ACTIVATION_STATE, CF_ACTIVATED, 0],
                    [ARK, CF_LOCKDOWN_CACHE, CF_ACTIVATION_STATE, CF_ACTIVATED, 0],
                    [ARK, 0, CF_ACKNOWLEDGED, TRUE_OBJECT, 0],
                    [ARK, 0, CF_BRICK_STATE, FALSE_OBJECT, 0],
                ],
                "jit={jit}"
            );
            // CFNotificationCenterPostNotification(center, name, name, NULL, 1)
            assert_eq!(callee(POST_NOTIFICATION).1, [CENTER, CF_BRICK_NOTIFY, CF_BRICK_NOTIFY, 0, 1]);
            // The frame is unwound and the caller's r4 is back.
            assert_eq!(crate::machine::reg(&m.vm.cpu, 13), STACK + 0x10_000);
            assert_eq!(crate::machine::reg(&m.vm.cpu, 4), 0xDEAD_BEEF);
            assert_eq!(calls.len(), 9);
        }
        Ok(())
    }
}
