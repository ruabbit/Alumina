#!/opt/homebrew/bin/python3
"""Interactive cache prewarm: repeatedly boot an isolated guest, unlock it,
visit home-screen pages and launch their apps, then stop so the runtime JIT
cache (now covering those interactive paths) is saved. Batches are one page
per guest run: a single long session eventually exhausts the guest address
space after dozens of app launches, and an unclean guest death would lose
the whole walkthrough's cache.

Everything runs against a throwaway volume copy in --home (default
work/perf-opt/prewarm-home). Nothing in the real user profile is touched
unless --install-to is given, which copies the warmed cache directory into
an existing jit-cache directory (keeping the previous one as a .bak folder).
"""
import argparse, hashlib, json, os, re, shutil, subprocess as sp, sys, time
from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parents[2]
BUILDS = {("iPhone4,1", "6.1.3"): "10B329", ("iPhone4,1", "6.0"): "10A403",
          ("iPod4,1", "6.1.3"): "10B329", ("iPod4,1", "6.0"): "10A403",
          ("iPod5,1", "6.1.3"): "10B329", ("iPod5,1", "6.0"): "10A406",
          ("iPhone4,1", "5.0"): "9A334", ("iPhone4,1", "5.1.1"): "9B206"}
COLS = (40, 120, 200, 280)   # icon grid centers, 320x480 guest points
ROWS = (85, 175, 265, 355)
DOCK_Y = 438


class Session:
    def __init__(self, exe, qa_home, evidence, device, ios, extra_args=()):
        self.evidence = evidence
        self.evidence.mkdir(parents=True, exist_ok=True)
        for stale in self.evidence.glob("step-*.txt"): stale.unlink(missing_ok=True)
        for stale in self.evidence.glob("step-*.tmp"): stale.unlink(missing_ok=True)
        for stale in self.evidence.glob("ack-*"): stale.unlink(missing_ok=True)
        for stale in self.evidence.glob("view-*.rgba"): stale.unlink(missing_ok=True)
        for stale in self.evidence.glob("view-*.state"): stale.unlink(missing_ok=True)
        self.log_path = evidence / "guest.log"
        self.log = self.log_path.open("w")
        cmd_line = ["/usr/bin/sandbox-exec", "-p",
                    '(version 1) (allow default) (deny network-outbound (remote ip "*:*"))',
                    str(exe), "--device", device, "--ios", ios, "--offline-baseband", *extra_args,
                    "--check-display", str(ROOT / "work"), str(evidence)]
        env = {**os.environ, "HOME": str(qa_home), "ARMV7_QA_SCENE": "setup",
               "ARMV7_FRAME_TIMING": "1", "ALUMINA_BOOT_PROFILE": "1"}
        # The radio query defaults to the baseband keys; the board keys are
        # only forced when the caller has not chosen a set itself.
        env.setdefault("ALUMINA_CHECK_BOARD", "1")
        if os.environ.get("ALUMINA_RADIO_RECHECK") or os.environ.get("ARMV7_CHECK_RADIO"):
            env.pop("ALUMINA_CHECK_BOARD", None)
        self.proc = sp.Popen(cmd_line, stdout=self.log, stderr=sp.STDOUT, env=env)
        self.seq = 0

    def send(self, s, wait_s=180):
        i = self.seq; self.seq += 1
        tmp = self.evidence / f"step-{i}.tmp"
        tmp.write_text(s); tmp.replace(self.evidence / f"step-{i}.txt")
        if s == "done":
            return i
        ack = self.evidence / f"ack-{i}"
        end = time.monotonic() + wait_s
        while not ack.exists():
            if self.proc.poll() is not None:
                raise RuntimeError(f"guest exited early ({self.proc.poll()}) waiting for {s!r}")
            if time.monotonic() > end:
                raise RuntimeError(f"timeout waiting for {s!r}")
            time.sleep(0.05)
        return i

    def grab(self):
        i = self.send("frame", wait_s=120)
        raw = self.evidence / f"view-{i}.rgba"
        for _ in range(300):
            if raw.exists():
                break
            time.sleep(0.05)
        st = self.evidence / f"view-{i}.state"
        state = st.read_text().strip() if st.exists() else "unknown"
        data = raw.read_bytes()  # 640 pixels wide; the height depends on the model
        im = Image.frombytes("RGBA", (640, len(data) // 2560), data).convert("RGB")
        raw.unlink(missing_ok=True)
        small = im.resize((64, 96))
        px = list(small.get_flattened_data())
        nb = sum(1 for r, g, b in px if r > 15 or g > 15 or b > 15) / len(px)
        luma = sum((r + g + b) / 3.0 for r, g, b in px) / len(px)
        crop = im.crop((30, 64, 610, 210)); cpx = crop.load(); cw, ch = crop.size
        diffs = cnt = 0
        for y in range(0, ch, 4):
            for x in range(0, cw - 4, 4):
                a, b = cpx[x, y], cpx[x + 4, y]
                diffs += abs(a[0]-b[0]) + abs(a[1]-b[1]) + abs(a[2]-b[2]); cnt += 1
        alert = any(im.getpixel((320, y))[0] > 210 and im.getpixel((320, y))[1] > 210
                    for y in range(436, 456, 2))
        # Hash below the status bar so the changing clock does not defeat
        # same-page detection.
        body = small.crop((0, 6, 64, 96)).tobytes()
        return {"nb": nb, "luma": luma, "state": state, "edge": diffs / max(cnt, 1),
                "alert": alert, "hash": hashlib.sha256(body).hexdigest()[:12]}

    def settled(self):
        self.grab()
        time.sleep(0.8)
        return self.grab()

    def wait_until(self, pred, timeout_s, what):
        end = time.monotonic() + timeout_s
        while time.monotonic() < end:
            f = self.grab()
            if pred(f):
                return f
            if f["state"] == "asleep":
                self.send("home"); time.sleep(0.6)
            time.sleep(0.5)
        raise RuntimeError(f"timed out waiting for {what}")

    # iOS 6 first-run Setup walkthrough (iPod touch volumes boot here
    # instead of the lock screen): slide to set up, language, country,
    # Wi-Fi (+ offline confirmation alert), Location Services, Terms,
    # Diagnostics, then "Start Using" lands directly on the desktop.
    SETUP_ACTIONS = [
        "drag 30 440 290 440",
        "tap 287 35",
        "tap 160 105",
        "tap 287 35",
        "tap 287 35",
        "tap 80 305",
        "tap 287 35",
        "tap 160 355",
        "tap 287 35",
        "tap 275 450",
        "tap 217 300",
        "tap 160 180",
        "tap 287 35",
        "tap 160 420",
    ]

    def _awake_settled(self):
        f = self.settled()
        if f["nb"] < 0.02:
            self.send("home")
            time.sleep(2.0)
            f = self.settled()
        return f

    def complete_setup(self):
        for action in self.SETUP_ACTIONS:
            self.send(action)
            time.sleep(2.5)
            self._awake_settled()

    def unlock_to_desktop(self):
        self.wait_until(lambda f: f["nb"] > 0.25 and f["luma"] > 25 and f["state"] == "awake", 300, "lockscreen")
        self.send("drag 36 434 312 434")
        time.sleep(1.0)
        try:
            self.wait_until(lambda f: f["edge"] > 18 and f["state"] == "awake", 45, "desktop icons")
            return
        except RuntimeError:
            pass
        # Not an activated lock screen: run the first-run Setup walkthrough.
        self.complete_setup()
        try:
            self.wait_until(lambda f: f["edge"] > 18 and f["state"] == "awake", 240, "desktop after setup")
        except RuntimeError:
            self.send("drag 36 434 312 434")
            time.sleep(1.0)
            self.wait_until(lambda f: f["edge"] > 18 and f["state"] == "awake", 180, "desktop after setup unlock")

    def tap_app(self, x, y, app_wait):
        self.send(f"tap {x} {y}")
        waited = 0.0
        dismissed = False
        while waited < app_wait:
            time.sleep(0.7); waited += 0.7
            if self.grab()["alert"] and not dismissed:
                self.send("tap 80 240")  # alert Cancel (left button)
                dismissed = True
                time.sleep(0.6)
        self.send("home")
        time.sleep(0.9)

    def stop(self):
        try:
            self.send("done")
        except Exception:
            pass
        try:
            self.proc.wait(timeout=60)
        except Exception:
            self.proc.kill()
        self.log.close()
        return self.proc.returncode


def setup_home(qa_home, device, tag, hactivate=False):
    alumina_dir = qa_home / "Library/Application Support/Alumina"
    real_dir = Path.home() / "Library/Application Support/Alumina"
    vol_dir = alumina_dir / "volumes" / tag
    vol_dir.mkdir(parents=True, exist_ok=True)
    for name in ("systems", "ipsw"):
        dst = alumina_dir / name
        if not dst.exists() and not dst.is_symlink():
            dst.symlink_to(real_dir / name)
    src_vol = ROOT / "work/ios6-support/retail198q/home-gui/Library/Application Support/ARMv7 Runtime/Firmware" / tag / "user-volume.bin"
    if not src_vol.is_file():
        # Fall back to a copy of the real profile's volume for this firmware
        # (mutations happen on the copy only).
        src_vol = real_dir / "volumes" / tag / "user-volume.bin"
    if not src_vol.is_file():
        # Per-profile volumes (volumes/<tag>/<profile>/user-volume.bin).
        found = sorted((real_dir / "volumes" / tag).glob("*/user-volume.bin"))
        if found:
            src_vol = found[0]
    if not src_vol.is_file():
        raise SystemExit(f"activated user volume not found at {src_vol}")
    shutil.copyfile(src_vol, vol_dir / "user-volume.bin")
    if hactivate:
        entry = {}
    elif device == "iPhone4,1":
        identity = real_dir / "device" / "identity-4s.json"
        records = real_dir / "device" / "records-4s"
        entry = {"identity": str(identity), "activation_records": str(records)}
    else:
        # No donor identity for this device: the app then uses the stock
        # device tree plus virtual hactivation (a 4s donor identity does not
        # apply to the iPod tree).
        entry = {}
    (alumina_dir / "settings.json").write_text(json.dumps({"devices": {device: entry}}))
    return alumina_dir


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--home", type=Path, default=ROOT / "work/perf-opt/prewarm-home")
    ap.add_argument("--device", default="iPhone4,1")
    ap.add_argument("--ios", default="6.1.3")
    ap.add_argument("--exe", type=Path, default=Path.home() / "Applications/Alumina.app/Contents/MacOS/armv7-runtime")
    ap.add_argument("--seed-cache", type=Path, default=None,
                    help="existing <device>-<build> jit-cache dir to clone as the starting cache")
    ap.add_argument("--install-to", type=Path, default=None,
                    help="jit-cache root dir to copy the warmed cache into after a successful run")
    ap.add_argument("--app-wait", type=float, default=2.2, help="seconds to let each app run")
    ap.add_argument("--hactivate", action="store_true",
                    help="force virtual hactivation (synthetic identity, no donor identity/records)")
    ap.add_argument("--max-pages", type=int, default=6)
    args = ap.parse_args()

    build = BUILDS.get((args.device, args.ios))
    if not build:
        ap.error(f"unsupported device/ios combo {args.device} {args.ios}")
    tag = f"{args.device}-{build}"
    qa_home = args.home.resolve()
    alumina_dir = setup_home(qa_home, args.device, tag, args.hactivate)
    extra_args = ["--hactivate"] if args.hactivate else []
    jit_dir = alumina_dir / "jit-cache" / tag
    if args.seed_cache and not jit_dir.exists():
        jit_dir.parent.mkdir(parents=True, exist_ok=True)
        sp.run(["cp", "-Rc", str(args.seed_cache.resolve()), str(jit_dir)], check=True)
        print(f"seeded cache from {args.seed_cache}", flush=True)

    t0 = time.monotonic()
    tapped_total = 0
    page_hashes = []
    batch = 0
    while batch < args.max_pages:
        evidence = qa_home / f"prewarm-evidence-{batch}"
        s = Session(args.exe, qa_home, evidence, args.device, args.ios, extra_args)
        try:
            s.unlock_to_desktop()
            for _ in range(batch):
                s.send("page-left"); time.sleep(0.4)
            time.sleep(1.2)
            f = s.settled()
            if batch > 0 and f["hash"] == page_hashes[-1]:
                print(f"page {batch} does not exist (same frame as previous), stopping walk", flush=True)
                s.stop()
                break
            page_hashes.append(f["hash"])
            cells = [(x, y) for y in ROWS for x in COLS]
            if batch == 0:
                cells += [(x, DOCK_Y) for x in COLS]
            for (x, y) in cells:
                s.tap_app(x, y, args.app_wait)
                tapped_total += 1
            print(f"batch page {batch}: {len(cells)} taps done ({time.monotonic()-t0:.0f}s)", flush=True)
        finally:
            rc = s.stop()
        text = s.log_path.read_text(errors="ignore")
        saved = re.search(r"jit-cache saved (\d+) groups \((\d+) native\)", text)
        print(f"batch {batch} exit={rc} saved={saved.group(1) if saved else None}", flush=True)
        if rc != 0 or not saved:
            print(f"batch {batch} FAILED; cache from previous batches is kept in {jit_dir}", flush=True)
            return 1
        batch += 1

    # Final batch: Spotlight + Settings scrolling from the first page.
    evidence = qa_home / f"prewarm-evidence-{batch}"
    s = Session(args.exe, qa_home, evidence, args.device, args.ios, extra_args)
    try:
        s.unlock_to_desktop()
        s.send("drag 30 240 280 240")  # Spotlight
        time.sleep(2.0); s.grab()
        s.send("home"); time.sleep(0.8)
        s.tap_app(COLS[-1], ROWS[-1], 2.0)  # Settings (stock layout, page 1 last cell)
        s.send(f"tap {COLS[-1]} {ROWS[-1]}")
        time.sleep(2.0)
        for _ in range(3):
            s.send("drag 160 320 160 110"); time.sleep(1.0)
        s.send("home"); time.sleep(0.8)
    finally:
        rc = s.stop()
    text = s.log_path.read_text(errors="ignore")
    saved = re.search(r"jit-cache saved (\d+) groups \((\d+) native\)", text)
    lift = re.search(r"jit-cache loaded.*", text)
    print(f"extras batch exit={rc} saved={saved.group(1) if saved else None}", flush=True)
    if lift:
        print(lift.group(0), flush=True)
    result = {"tapped": tapped_total, "batches": batch + 1, "pages": len(page_hashes),
              "groups": int(saved.group(1)) if saved else None,
              "native": int(saved.group(2)) if saved else None,
              "wall_s": round(time.monotonic() - t0, 1)}
    (qa_home / "prewarm-result.json").write_text(json.dumps(result, indent=2))
    print(json.dumps(result), flush=True)
    if rc != 0 or not saved:
        print("prewarm FAILED; see batch guest.log files", flush=True)
        return 1
    if args.install_to:
        running = sp.run(["pgrep", "-x", "armv7-runtime"], capture_output=True, text=True).stdout.strip()
        if running:
            print(f"refusing to install cache while armv7-runtime is running (pids: {running})", flush=True)
            return 2
        dest_root = args.install_to.resolve()
        dest = dest_root / tag
        dest_root.mkdir(parents=True, exist_ok=True)
        if dest.exists():
            bak = dest_root / f"{tag}.bak-prewarm-{int(time.time())}"
            shutil.move(str(dest), str(bak))
            print(f"previous cache moved to {bak}", flush=True)
        sp.run(["cp", "-Rc", str(jit_dir), str(dest)], check=True)
        print(f"installed warmed cache to {dest}", flush=True)
    print(f"warmed cache kept at {jit_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
