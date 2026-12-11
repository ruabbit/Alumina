"""Verify iOS 5 service visibility and recovery in unfiltered macOS acceptance logs."""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path


SPRINGBOARD = [
    "com.apple.springboard.services",
    "com.apple.springboard.appstatechanged",
    "com.apple.springboard.backgroundappservices",
]
EVERY_BOOT = {
    **{name: ("checkin", "lookup") for name in SPRINGBOARD},
    "com.apple.iapd.distributednotification.server": ("checkin", "lookup"),
    "com.apple.network.EAPOLController": ("checkin",),
    "com.apple.network.IPConfiguration": ("checkin",),
    "com.apple.SystemConfiguration.PPPController": ("added",),
    "com.apple.imagent.Embedded.Launched": ("added", "lookup"),
}
ON_DEMAND = {
    "GameCenter": ("com.apple.gamed.note", ("checkin", "lookup")),
    "Mail": ("com.apple.mobilemail.mailservices", ("checkin", "lookup")),
    "Music": ("com.apple.mobileipod.MPMusicPlayerMigServerExists", ("checkin",)),
    "recording-locked": ("com.apple.VoiceMemos.lockscreen", ("checkin", "lookup")),
}
NOWAKE = "com.apple.mediastream.mstreamd-nowake"
# These names are looked up by UIKit, libxpc and GraphicsServices in 9A334.
# A client probe alone does not establish that a receiver exists.
PROBES = {"com.apple.eventpump", "com.apple.xpchelper", "PurpleFBServer"}
APP_NAMES = set(
    "AppStore Calculator Calendar Camera Clock Compass Contacts GameCenter Mail Maps "
    "Messages Music Newsstand Notes Phone Photos Reminders Safari Settings Stocks Videos "
    "VoiceMemos Weather YouTube iTunes".split()
)
PREFIXES = {
    "Mach service lookup failed: ": "miss",
    "Check-in of service: ": "checkin",
    "Mach service added: ": "added",
    "Mach service lookup: ": "lookup",
}


def check(path, scenario, totals):
    events = defaultdict(list)
    failures = []
    lines = path.read_text(errors="replace").splitlines()
    for i, line in enumerate(lines):
        for prefix, event in PREFIXES.items():
            if line.startswith(prefix):
                name = line[len(prefix):]
                events[name].append((i, event))
                if event == "miss":
                    totals[name] += 1
                break
        if line.startswith("Performance:"):
            deprecated = "Performance: bootstrap_register() is deprecated. Service: "
            if line not in {deprecated + n for n in EVERY_BOOT if EVERY_BOOT[n][0] == "added"}:
                failures.append(line)
        elif "Please fix" in line or "Please add" in line:
            failures.append(line)
    required = dict(EVERY_BOOT)
    if scenario in ON_DEMAND:
        name, sequence = ON_DEMAND[scenario]
        required[name] = sequence
    for name, sequence in required.items():
        # Registration during early startup does not prove recovery from a later miss.
        states = [state for _, state in events[name]]
        last_miss = max((i for i, state in enumerate(states) if state == "miss"), default=-1)
        tail = iter(states[last_miss + 1:])
        if not all(expected in tail for expected in sequence):
            failures.append(f"{name} expected {sequence} after last miss, saw {states}")
    known = set(EVERY_BOOT) | {name for name, _ in ON_DEMAND.values()} | PROBES | {NOWAKE}
    for name, history in events.items():
        if name not in known and any(state == "miss" for _, state in history):
            failures.append(f"unclassified lookup failure for {name}")
    for i, state in events[NOWAKE]:
        if state == "miss":
            transitions = [line for line in lines[:i] if line.startswith("PID ") and
                           (line.endswith("/mstreamd exited 0") or " exec " in line and line.endswith("/mstreamd"))]
            if not transitions or not transitions[-1].endswith("/mstreamd exited 0"):
                failures.append(f"{NOWAKE} missed without a preceding clean daemon exit")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apps", type=Path)
    parser.add_argument("recording_log", type=Path)
    args = parser.parse_args()
    paths = {p.stem: p for p in args.apps.glob("*.log")}
    failures = {}
    if set(paths) != APP_NAMES:
        failures["coverage"] = sorted(set(paths) ^ APP_NAMES)
    totals = Counter()
    for name, path in sorted(paths.items()):
        errors = check(path, name, totals)
        if errors:
            failures[name] = errors
    recording = Counter()
    errors = check(args.recording_log, "recording-locked", recording)
    if errors:
        failures["recording-locked"] = errors
    print(json.dumps({"boots": len(paths), "misses": totals, "recording_misses": recording,
                      "client_probes": sorted(PROBES), "failures": failures}, indent=2))
    return bool(failures)


if __name__ == "__main__":
    raise SystemExit(main())
