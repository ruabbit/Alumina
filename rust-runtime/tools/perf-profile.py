#!/usr/bin/env python3
"""Analyze Alumina per-frame micro-stutter & input latency traces (NDJSON `.jsonl`).

Usage:
    python3 rust-runtime/tools/perf-profile.py latest
    python3 rust-runtime/tools/perf-profile.py path/to/perf-trace.jsonl
    python3 rust-runtime/tools/perf-profile.py latest --hitch-ms 25 --top 15
    python3 rust-runtime/tools/perf-profile.py latest --chrome-trace /tmp/alumina-trace.json
"""

import argparse
import collections
import json
import math
import os
import re
import struct
import sys
from pathlib import Path

SYSCALL_NAMES = {
    # Mach traps (negative)
    -10: "mach_vm_allocate_trap",
    -11: "mach_vm_purgable_control",
    -12: "mach_vm_deallocate_trap",
    -13: "mach_vm_protect_trap",
    -14: "mach_vm_map_trap",
    -15: "mach_vm_remap_trap",
    -26: "mach_reply_port",
    -27: "thread_self_trap",
    -28: "task_self_trap",
    -29: "host_self_trap",
    -31: "mach_msg_trap",
    -32: "mach_msg_overwrite",
    -33: "semaphore_signal",
    -34: "semaphore_signal_all",
    -35: "semaphore_signal_thread",
    -36: "semaphore_wait",
    -37: "semaphore_wait_signal",
    -38: "semaphore_timedwait",
    -39: "semaphore_timedwait_signal",
    -59: "swtch_pri",
    -60: "swtch",
    -61: "thread_switch",
    -91: "mk_timer_create",
    -92: "mk_timer_destroy",
    -93: "mk_timer_arm",
    -94: "mk_timer_cancel",
    # Common Darwin BSD syscalls
    1: "exit",
    2: "fork",
    3: "read",
    4: "write",
    5: "open",
    6: "close",
    7: "wait4",
    20: "getpid",
    29: "recvfrom",
    30: "accept",
    33: "access",
    46: "sigaction",
    54: "ioctl",
    59: "execve",
    73: "munmap",
    74: "mprotect",
    75: "madvise",
    92: "fcntl",
    93: "select",
    95: "fsync",
    97: "socket",
    98: "connect",
    116: "gettimeofday",
    120: "readv",
    121: "writev",
    128: "rename",
    133: "sendto",
    153: "pread",
    154: "pwrite",
    197: "mmap",
    199: "lseek",
    202: "sysctl",
    244: "posix_spawn",
    266: "shm_open",
    294: "shared_region_check_np",
    301: "psynch_mutexwait",
    302: "psynch_mutexdrop",
    303: "psynch_cvbroad",
    304: "psynch_cvsignal",
    305: "psynch_cvwait",
    327: "issetugid",
    329: "pthread_sigmask",
    334: "semwait_signal",
    338: "stat64",
    339: "fstat64",
    340: "lstat64",
    344: "getdirentries64",
    362: "kqueue",
    363: "kevent",
    366: "bsdthread_register",
    367: "workq_open",
    368: "workq_kernreturn",
    369: "kevent64",
    396: "read_nocancel",
    397: "write_nocancel",
    398: "open_nocancel",
    399: "close_nocancel",
    407: "select_nocancel",
    413: "sendto_nocancel",
    417: "recvfrom_nocancel",
    423: "semwait_signal_nocancel",
}

INPUT_KIND_NAMES = {
    1: "touch_down",
    2: "touch_move",
    3: "touch_up",
    4: "home_down",
    5: "home_up",
    6: "lock_down",
    7: "lock_up",
    8: "pinch_down",
    9: "pinch_move",
    10: "pinch_up",
}


KNOWN_GL_SLOTS = {
    5: "glBindTexture",
    67: "glDrawElements/Arrays",
    102: "glFlush/Finish",
    301: "glTexImage2D",
    307: "glTexSubImage2D",
    596: "glCompileShader",
    600: "glUseProgram",
    672: "glBindFramebuffer",
    673: "glFramebufferTexture2D",
    960: "gliInitializeLibrary",
    966: "gliCreateContextWithShared",
    971: "gliSetInteger",
}


def load_gl_slot_names() -> dict[int, str]:
    """Best-effort parse of GLI dispatch slot names from rust-runtime/src/gli.rs."""
    names: dict[int, str] = dict(KNOWN_GL_SLOTS)
    gli_path = Path(__file__).resolve().parent.parent / "src" / "gli.rs"
    if not gli_path.is_file():
        return names
    text = gli_path.read_text(errors="replace")
    for m in re.finditer(r'\b(\d{1,3})\s*=>\s*[^,\n]*?//\s*([A-Za-z0-9_]+)', text):
        names.setdefault(int(m.group(1)), m.group(2))
    renderer_path = Path(__file__).resolve().parent.parent / "src" / "gli" / "renderer.rs"
    if renderer_path.is_file():
        rtext = renderer_path.read_text(errors="replace")
        for m in re.finditer(r'^\s*(\d{1,3})\s*=>\s*self\.([a-zA-Z0-9_]+)\(', rtext, re.M):
            names.setdefault(int(m.group(1)), m.group(2))
        for m in re.finditer(r'^\s*(\d{1,3})\s*=>\s*\{?\s*//\s*([A-Za-z0-9_]+)', rtext, re.M):
            names.setdefault(int(m.group(1)), m.group(2))
    return names


def load_shared_cache_images(device: str | None, build: str | None) -> list[tuple[int, str]]:
    """Load (base_addr, dylib_short_name) from the local Alumina system image's dyld_shared_cache."""
    if not device or not build:
        return []
    sys_dir = Path.home() / "Library/Application Support/Alumina/systems" / f"{device}-{build}"
    idx_file = sys_dir / "index.json"
    raw_file = sys_dir / "system.raw"
    if not (idx_file.is_file() and raw_file.is_file()):
        return []
    try:
        m = re.search(r'"[^"]*dyld_shared_cache[^"]*","f",\d+,\d+,\d+,\[\],\[0,(\d+)\]', idx_file.read_text(errors="replace"))
        if not m:
            return []
        off = int(m.group(1))
        with raw_file.open("rb") as f:
            f.seek(off)
            hdr = f.read(64)
            _, _, img_off, img_cnt = struct.unpack_from("<4I", hdr, 16)
            if img_cnt == 0 or img_cnt > 4096:
                return []
            f.seek(off + img_off)
            imgs_raw = f.read(img_cnt * 32)
            images = []
            for i in range(img_cnt):
                addr, _, _, path_off, _ = struct.unpack_from("<QQQII", imgs_raw, i * 32)
                f.seek(off + path_off)
                full = f.read(256).split(b"\0", 1)[0].decode("utf-8", "replace")
                short = full.rsplit("/", 1)[-1]
                images.append((addr, short))
            images.sort()
            return images
    except Exception:
        return []


def resolve_addr(addr_hex: str, images: list[tuple[int, str]]) -> str:
    if not images:
        return ""
    try:
        addr = int(addr_hex, 16)
    except ValueError:
        return ""
    if addr == 0:
        return ""
    lo, hi = 0, len(images) - 1
    match = None
    while lo <= hi:
        mid = (lo + hi) // 2
        if images[mid][0] <= addr:
            match = images[mid]
            lo = mid + 1
        else:
            hi = mid - 1
    if match and addr - match[0] < 0x400000:
        return f"{match[1]}+0x{addr - match[0]:x}"
    return ""


def find_latest_trace() -> Path:
    candidates = []
    home = Path.home()
    for base in [
        home / "Library/Application Support/Alumina/profiles",
        Path("/tmp/alumina-profiles"),
        Path.cwd(),
    ]:
        if base.is_dir():
            candidates.extend(base.glob("perf-*.jsonl"))
    if not candidates:
        raise FileNotFoundError(
            "No perf-*.jsonl trace found in ~/Library/Application Support/Alumina/profiles or /tmp/alumina-profiles"
        )
    candidates.sort(key=lambda p: p.stat().st_mtime, reverse=True)
    return candidates[0]


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    k = (len(s) - 1) * (pct / 100.0)
    f = math.floor(k)
    c = math.ceil(k)
    if f == c:
        return s[int(k)]
    return s[f] + (s[c] - s[f]) * (k - f)


def classify_event(ev: dict) -> str:
    jit = ev.get("lift_ms", 0.0) + ev.get("jit_compile_ms", 0.0) + ev.get("jit_link_ms", 0.0) + ev.get("restore_ms", 0.0)
    gl = ev.get("gl_ms", 0.0)
    pbo = ev.get("pbo_copy_ms", 0.0)
    vm = ev.get("vm_ms", 0.0)
    exec_ms = ev.get("exec_fork_ms", 0.0)
    sys_ms = ev.get("mach_ms", 0.0) + ev.get("bsd_ms", 0.0)
    swap = ev.get("swap_ms", 0.0)
    collect = ev.get("collect_ms", 0.0)
    buckets = [
        ("JIT-STALL", jit),
        ("GL-READBACK" if pbo >= gl * 0.45 and pbo >= 4.0 else "GL-GPU", gl),
        ("VM-CPU", vm),
        ("EXEC-SPIKE", exec_ms),
        ("SYSCALL", sys_ms),
        ("SWAP", swap),
        ("COLLECT", collect),
    ]
    buckets.sort(key=lambda x: x[1], reverse=True)
    return buckets[0][0] if buckets[0][1] > 0.5 else "OTHER"


def export_chrome_trace(records: list[dict], out_path: Path) -> None:
    events = []
    for r in records:
        typ = r.get("type")
        t_us = int(r.get("t_ms", 0.0) * 1000)
        if typ in ("frame", "stall"):
            dur_us = max(100, int(r.get("wall_ms", 0.0) * 1000))
            start_us = max(0, t_us - dur_us)
            tag = classify_event(r)
            events.append({
                "name": f"{typ}#{r.get('seq', 0)} [{tag}] {r.get('wall_ms', 0):.1f}ms",
                "cat": typ,
                "ph": "X",
                "pid": 1,
                "tid": 1 if typ == "frame" else 2,
                "ts": start_us,
                "dur": dur_us,
                "args": {
                    "wall_ms": r.get("wall_ms"),
                    "guest_ms": r.get("guest_ms"),
                    "vm_ms": r.get("vm_ms"),
                    "lift_ms": r.get("lift_ms"),
                    "jit_compile_ms": r.get("jit_compile_ms"),
                    "gl_ms": r.get("gl_ms"),
                    "pbo_copy_ms": r.get("pbo_copy_ms"),
                    "swap_ms": r.get("swap_ms"),
                    "mach_ms": r.get("mach_ms"),
                    "bsd_ms": r.get("bsd_ms"),
                    "exec_fork_ms": r.get("exec_fork_ms"),
                    "idle_ms": r.get("idle_ms"),
                    "sync_compiles": r.get("sync_compiles"),
                    "procs": r.get("procs"),
                    "execs": r.get("execs"),
                },
            })
            # Counter track for frame_ms and breakdown
            events.append({
                "name": "FrameBreakdownMs",
                "ph": "C",
                "pid": 1,
                "tid": 10,
                "ts": t_us,
                "args": {
                    "vm_ms": r.get("vm_ms", 0.0),
                    "jit_ms": round(r.get("lift_ms", 0.0) + r.get("jit_compile_ms", 0.0) + r.get("jit_link_ms", 0.0), 2),
                    "gl_ms": r.get("gl_ms", 0.0),
                    "sys_ms": round(r.get("mach_ms", 0.0) + r.get("bsd_ms", 0.0) + r.get("exec_fork_ms", 0.0), 2),
                },
            })
        elif typ == "ui_frame":
            dur_us = max(50, int(r.get("egui_ms", 0.0) * 1000))
            events.append({
                "name": f"ui_upload#{r.get('seq', 0)} ({r.get('rows', 0)}r)",
                "cat": "ui",
                "ph": "X",
                "pid": 1,
                "tid": 3,
                "ts": max(0, t_us - dur_us),
                "dur": dur_us,
                "args": r,
            })
        elif typ == "input":
            kind_name = INPUT_KIND_NAMES.get(r.get("kind"), str(r.get("kind")))
            events.append({
                "name": f"{r.get('phase')}:{r.get('source')}:{kind_name} ({r.get('x')},{r.get('y')})",
                "cat": "input",
                "ph": "i",
                "s": "g",
                "pid": 1,
                "tid": 4,
                "ts": t_us,
                "args": r,
            })
    out_path.write_text(json.dumps({"traceEvents": events}))


def analyze(path: Path, hitch_ms: float, top_n: int, as_json: bool, chrome_trace: Path | None) -> int:
    records = []
    with path.open("r", encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                records.append(json.loads(line))
            except json.JSONDecodeError:
                continue

    if chrome_trace is not None:
        export_chrome_trace(records, chrome_trace)

    meta = next((r for r in records if r.get("type") == "meta"), {})
    frames = [r for r in records if r.get("type") == "frame"]
    stalls = [r for r in records if r.get("type") == "stall"]
    ui_frames = [r for r in records if r.get("type") == "ui_frame"]
    inputs = [r for r in records if r.get("type") == "input"]
    gl_names = load_gl_slot_names()
    dsc_images = load_shared_cache_images(meta.get("device"), meta.get("build"))

    # Distinguish active frames from static-screen idle intervals (where >70% was host idle sleep).
    active_frames = [
        f for f in frames
        if (f.get("wall_ms", 0.0) - f.get("idle_ms", 0.0)) >= 3.0 or f.get("wall_ms", 0.0) <= 25.0
    ]
    busy_ms_list = [max(0.0, f.get("wall_ms", 0.0) - f.get("idle_ms", 0.0)) for f in active_frames]
    wall_ms_list = [f.get("wall_ms", 0.0) for f in active_frames]

    # Hitches: frames whose wall_ms >= hitch_ms AND non-idle busy time >= hitch_ms * 0.6
    hitches = [
        f for f in frames
        if f.get("wall_ms", 0.0) >= hitch_ms
        and (f.get("wall_ms", 0.0) - f.get("idle_ms", 0.0)) >= max(16.0, hitch_ms * 0.6)
    ]
    all_spikes = hitches + stalls

    # Aggregate breakdown across all spikes
    cats = collections.Counter()
    pbo_total = 0.0
    sync_compiles_total = 0
    lift_misses_total = 0
    assist_cnt_total = 0
    exclusive_cnt_total = 0
    proc_agg = collections.defaultdict(lambda: [0.0, 0.0, 0.0, 0.0, 0])  # ms, vm, sys, gl, icount
    gl_agg = collections.defaultdict(lambda: [0.0, 0])
    sc_agg = collections.defaultdict(lambda: [0.0, 0])
    pc_agg = collections.Counter()
    exec_events = []
    cause_counts = collections.Counter()

    for ev in all_spikes:
        cause_counts[classify_event(ev)] += 1
        cats["VM exec (pure JIT)"] += ev.get("vm_ms", 0.0)
        cats["Sleigh lift"] += ev.get("lift_ms", 0.0)
        cats["Sync JIT compile+link"] += ev.get("jit_compile_ms", 0.0) + ev.get("jit_link_ms", 0.0)
        cats["Cache IR restore"] += ev.get("restore_ms", 0.0)
        cats["GL / GPU total"] += ev.get("gl_ms", 0.0)
        cats["Display swap"] += ev.get("swap_ms", 0.0)
        cats["Mach IPC"] += ev.get("mach_ms", 0.0)
        cats["BSD syscalls"] += ev.get("bsd_ms", 0.0)
        cats["Fork / Exec"] += ev.get("exec_fork_ms", 0.0)
        cats["ARM assist_instruction"] += ev.get("assist_ms", 0.0)
        cats["ARM exclusive (ldrex)"] += ev.get("exclusive_ms", 0.0)
        cats["Thread switch"] += ev.get("switch_ms", 0.0)
        cats["Outer scheduler loop"] += ev.get("loop_ms", 0.0)
        cats["Async compile collect"] += ev.get("collect_ms", 0.0)
        cats["Other / Unaccounted"] += ev.get("other_ms", 0.0)
        pbo_total += ev.get("pbo_copy_ms", 0.0)
        sync_compiles_total += ev.get("sync_compiles", 0)
        lift_misses_total += ev.get("lift_misses", 0)
        assist_cnt_total += ev.get("assist_cnt", 0)
        exclusive_cnt_total += ev.get("exclusive_cnt", 0)
        for p in ev.get("procs", []):
            key = p.get("name") or f"pid{p.get('pid')}"
            row = proc_agg[key]
            row[0] += p.get("ms", 0.0)
            row[1] += p.get("vm_ms", 0.0)
            row[2] += p.get("sys_ms", 0.0)
            row[3] += p.get("gl_ms", 0.0)
            row[4] += p.get("icount", 0)
        for slot, ms, cnt in ev.get("gl_slots", []):
            gl_agg[slot][0] += ms
            gl_agg[slot][1] += cnt
        for sc_id, ms, cnt in ev.get("syscalls_top", []):
            sc_agg[sc_id][0] += ms
            sc_agg[sc_id][1] += cnt
        for pid, pc, lr, cnt in ev.get("pcs", []):
            pc_agg[(pid, pc, lr)] += cnt
        for pid, name in ev.get("execs", []):
            exec_events.append((ev.get("t_ms", 0.0), pid, name, ev.get("wall_ms", 0.0)))

    # Input latency & keyboard-zone audit
    points_h = float(meta.get("points_h") or 480.0)
    kb_top_y = points_h - 216.0
    pending_queued = collections.deque()
    input_latencies = []
    kb_touches = []
    edge_clamps = 0
    input_sources = collections.Counter()
    for ev in inputs:
        phase = ev.get("phase")
        kind = ev.get("kind")
        if phase == "queued":
            input_sources[ev.get("source", "?")] += 1
            pending_queued.append((kind, ev.get("t_ms", 0.0), ev.get("x", 0.0), ev.get("y", 0.0), ev.get("source", "?")))
            if kind == 1 and ev.get("y", 0.0) >= kb_top_y:
                kb_touches.append(ev)
            if kind in (1, 2, 3) and ev.get("x", 0.0) >= 318.0:
                edge_clamps += 1
        elif phase == "read":
            for i, (qk, qt, _, _, _) in enumerate(pending_queued):
                if qk == kind:
                    input_latencies.append(max(0.0, ev.get("t_ms", 0.0) - qt))
                    del pending_queued[i]
                    break

    duration_s = (records[-1].get("t_ms", 0.0) / 1000.0) if records else 0.0
    total_wall_active = sum(wall_ms_list)
    total_guest_active = sum(f.get("guest_ms", 0.0) for f in active_frames)
    avg_fps_active = (len(active_frames) * 1000.0 / total_wall_active) if total_wall_active > 0 else 0.0

    summary = {
        "file": str(path),
        "meta": meta,
        "duration_s": round(duration_s, 2),
        "frames_total": len(frames),
        "frames_active": len(active_frames),
        "stalls": len(stalls),
        "hitches": len(hitches),
        "hitch_threshold_ms": hitch_ms,
        "active_fps": round(avg_fps_active, 2),
        "frame_wall_ms": {
            "p50": round(percentile(wall_ms_list, 50), 2),
            "p90": round(percentile(wall_ms_list, 90), 2),
            "p95": round(percentile(wall_ms_list, 95), 2),
            "p99": round(percentile(wall_ms_list, 99), 2),
            "max": round(max(wall_ms_list, default=0.0), 2),
        },
        "frame_busy_ms": {
            "p50": round(percentile(busy_ms_list, 50), 2),
            "p95": round(percentile(busy_ms_list, 95), 2),
            "max": round(max(busy_ms_list, default=0.0), 2),
        },
        "clock_ratio": round(total_guest_active / total_wall_active, 3) if total_wall_active > 0 else 0.0,
        "spike_causes": dict(cause_counts),
        "spike_breakdown_ms": {k: round(v, 2) for k, v in cats.most_common()},
        "spike_pbo_copy_ms": round(pbo_total, 2),
        "spike_sync_compiles": sync_compiles_total,
        "spike_lift_misses": lift_misses_total,
        "input_events": len(inputs),
        "input_latency_ms": {
            "p50": round(percentile(input_latencies, 50), 2),
            "p95": round(percentile(input_latencies, 95), 2),
            "max": round(max(input_latencies, default=0.0), 2),
        },
        "kb_zone_touch_downs": len(kb_touches),
        "right_edge_clamps": edge_clamps,
    }

    if as_json:
        print(json.dumps(summary, indent=2, ensure_ascii=False))
        return 0

    print(f"=== Alumina Performance Profile: {path.name} ===")
    print(
        f"Device: {meta.get('device', '?')} ({meta.get('build', '?')})  "
        f"Screen: {meta.get('screen_w', '?')}x{meta.get('screen_h', '?')}  "
        f"Host: {meta.get('os', '?')}/{meta.get('arch', '?')}  "
        f"Duration: {duration_s:.1f}s"
    )
    ge25 = sum(1 for f in active_frames if f.get("wall_ms", 0.0) >= 25.0)
    ge50 = sum(1 for f in active_frames if f.get("wall_ms", 0.0) >= 50.0)
    ge100 = sum(1 for f in active_frames if f.get("wall_ms", 0.0) >= 100.0)
    ge250 = sum(1 for f in active_frames if f.get("wall_ms", 0.0) >= 250.0)
    print(
        f"Frames: {len(frames)} total ({len(active_frames)} active, avg {avg_fps_active:.1f} FPS, "
        f"clock ratio {summary['clock_ratio']:.2f}x)"
    )
    print(
        f"Frame wall_ms: p50={summary['frame_wall_ms']['p50']:.1f}  "
        f"p90={summary['frame_wall_ms']['p90']:.1f}  "
        f"p95={summary['frame_wall_ms']['p95']:.1f}  "
        f"p99={summary['frame_wall_ms']['p99']:.1f}  "
        f"max={summary['frame_wall_ms']['max']:.1f}"
    )
    print(
        f"Hitches (active): >=25ms:{ge25}  >=50ms:{ge50}  >=100ms:{ge100}  >=250ms:{ge250}  "
        f"| Active stalls (>250ms no frame): {len(stalls)}"
    )

    if all_spikes:
        total_spike_ms = sum(cats.values()) or 1.0
        print(f"\n--- Micro-Stutter Attribution ({len(hitches)} hitches >= {hitch_ms:.0f}ms + {len(stalls)} stalls, {total_spike_ms:.0f} ms busy) ---")
        print("Dominant cause counts:", ", ".join(f"{k}={v}" for k, v in cause_counts.most_common()))
        for label, ms in cats.most_common():
            if ms < 0.5:
                continue
            extra = ""
            if label == "GL / GPU total" and pbo_total > 0:
                extra = f"  (of which PBO copy = {pbo_total:.1f} ms)"
            elif label == "Sync JIT compile+link":
                extra = f"  ({sync_compiles_total} sync compiles)"
            elif label == "Sleigh lift":
                extra = f"  ({lift_misses_total} misses)"
            elif label == "ARM assist_instruction" and assist_cnt_total > 0:
                extra = f"  ({assist_cnt_total} traps)"
            elif label == "ARM exclusive (ldrex)" and exclusive_cnt_total > 0:
                extra = f"  ({exclusive_cnt_total} ops)"
            print(f"  {label:<24} {ms:8.1f} ms  ({ms * 100.0 / total_spike_ms:5.1f}%){extra}")

        print("\n--- Top Guest Processes During Hitches/Stalls ---")
        for name, (ms, vm, sy, gl, ic) in sorted(proc_agg.items(), key=lambda kv: kv[1][0], reverse=True)[:8]:
            mips = (ic / 1e6) / (ms / 1000.0) if ms > 0 else 0.0
            print(
                f"  {name:<26} {ms:8.1f} ms  (vm {vm:6.1f}, sys {sy:5.1f}, gl {gl:5.1f})  "
                f"{ic/1e6:6.2f}M instr ({mips:4.1f} MIPS)"
            )

        if gl_agg:
            print("\n--- Top GL Dispatch Slots During Hitches/Stalls ---")
            for slot, (ms, cnt) in sorted(gl_agg.items(), key=lambda kv: kv[1][0], reverse=True)[:8]:
                gname = gl_names.get(slot, f"slot_{slot}")
                print(f"  slot {slot:<4} ({gname:<24}) {ms:8.1f} ms  x{cnt:<6} (avg {ms/max(cnt,1):.3f} ms)")

        if sc_agg:
            print("\n--- Top Syscalls During Hitches/Stalls ---")
            for sc_id, (ms, cnt) in sorted(sc_agg.items(), key=lambda kv: kv[1][0], reverse=True)[:8]:
                sname = SYSCALL_NAMES.get(sc_id, f"sys_{sc_id}")
                print(f"  {sc_id:>4} ({sname:<24}) {ms:8.1f} ms  x{cnt:<6} (avg {ms/max(cnt,1):.3f} ms)")

        if pc_agg:
            print("\n--- Top Hot Guest PC/LR Buckets During Hitches/Stalls ---")
            for (pid, pc, lr), cnt in pc_agg.most_common(10):
                pc_sym = resolve_addr(pc, dsc_images)
                lr_sym = resolve_addr(lr, dsc_images)
                sym = f"  [{pc_sym or '?'} <- {lr_sym or '?'}]" if dsc_images else ""
                print(f"  pid={pid:<4} pc=0x{pc}  lr=0x{lr}  samples={cnt:<6}{sym}")

        if exec_events:
            print(f"\n--- Process Execs Observed During Hitches/Stalls ({len(exec_events)}) ---")
            for t_ms, pid, name, w_ms in exec_events[:12]:
                print(f"  t={t_ms/1000:6.2f}s  pid={pid:<4} {name:<28} (window {w_ms:.1f} ms)")

    if ui_frames:
        p2u = [u.get("present_to_ui_ms", 0.0) for u in ui_frames]
        up = [u.get("upload_ms", 0.0) for u in ui_frames]
        df = [u.get("diff_ms", 0.0) for u in ui_frames]
        avg_rows = sum(u.get("rows", 0) for u in ui_frames) / len(ui_frames)
        print(f"\n--- Host UI / Texture Upload ({len(ui_frames)} frames) ---")
        print(f"  present->UI: p50={percentile(p2u,50):.2f}ms  p95={percentile(p2u,95):.2f}ms  max={max(p2u):.2f}ms")
        print(f"  diff_ms:     p50={percentile(df,50):.2f}ms  p95={percentile(df,95):.2f}ms  max={max(df):.2f}ms")
        print(f"  upload_ms:   p50={percentile(up,50):.2f}ms  p95={percentile(up,95):.2f}ms  max={max(up):.2f}ms  (avg {avg_rows:.0f} rows)")

    if inputs:
        print(f"\n--- Input / Touch Trace ({len(inputs)} events, sources={dict(input_sources)}) ---")
        if input_latencies:
            print(
                f"  queue->inputd: p50={percentile(input_latencies,50):.1f}ms  "
                f"p95={percentile(input_latencies,95):.1f}ms  max={max(input_latencies):.1f}ms"
            )
        print(f"  touch_down in keyboard band (y >= {kb_top_y:.0f}pt): {len(kb_touches)}  |  right-edge clamps (x>=318): {edge_clamps}")
        if kb_touches:
            for ev in kb_touches[:8]:
                print(f"    t={ev.get('t_ms',0)/1000:6.2f}s  source={ev.get('source')}  down at ({ev.get('x')}, {ev.get('y')})")

    if all_spikes:
        ranked = sorted(all_spikes, key=lambda e: e.get("wall_ms", 0.0) - e.get("idle_ms", 0.0), reverse=True)
        print(f"\n--- Top {min(top_n, len(ranked))} Worst Hitches / Stalls ---")
        for i, ev in enumerate(ranked[:top_n], 1):
            tag = classify_event(ev)
            busy = ev.get("wall_ms", 0.0) - ev.get("idle_ms", 0.0)
            jit = ev.get("lift_ms", 0.0) + ev.get("jit_compile_ms", 0.0) + ev.get("jit_link_ms", 0.0) + ev.get("restore_ms", 0.0)
            procs_str = " ".join(f"{p['name']}:{p['ms']:.0f}ms" for p in ev.get("procs", [])[:3])
            exec_str = (" exec=" + ",".join(n for _, n in ev.get("execs", []))) if ev.get("execs") else ""
            print(
                f"  #{i:<2} t={ev.get('t_ms',0)/1000:6.2f}s {ev.get('type'):<5} seq={ev.get('seq',0):<5} "
                f"wall={ev.get('wall_ms',0):6.1f}ms (busy={busy:6.1f}ms, guest={ev.get('guest_ms',0):5.1f}ms) [{tag}]"
            )
            print(
                f"      vm={ev.get('vm_ms',0):.1f} jit={jit:.1f}(sync={ev.get('sync_compiles',0)},miss={ev.get('lift_misses',0)}) "
                f"gl={ev.get('gl_ms',0):.1f}(pbo={ev.get('pbo_copy_ms',0):.1f},r={ev.get('gl_reads',0)}) "
                f"swap={ev.get('swap_ms',0):.1f} mach={ev.get('mach_ms',0):.1f} bsd={ev.get('bsd_ms',0):.1f} "
                f"exec={ev.get('exec_fork_ms',0):.1f} | {procs_str}{exec_str}"
            )

    if chrome_trace is not None:
        print(f"\nChrome/Perfetto trace exported to: {chrome_trace}")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="Analyze Alumina per-frame micro-stutter & input traces")
    ap.add_argument("trace", nargs="?", default="latest", help="Path to perf-*.jsonl or 'latest'")
    ap.add_argument("--hitch-ms", type=float, default=33.0, help="Frame wall_ms threshold for hitches (default: 33)")
    ap.add_argument("--top", type=int, default=12, help="Number of worst hitches/stalls to display")
    ap.add_argument("--chrome-trace", type=Path, default=None, help="Export Chrome/Perfetto JSON trace")
    ap.add_argument("--json", action="store_true", help="Output summary as JSON")
    args = ap.parse_args()

    trace_path = find_latest_trace() if args.trace == "latest" else Path(args.trace)
    if not trace_path.is_file():
        print(f"Trace file not found: {trace_path}", file=sys.stderr)
        return 1
    return analyze(trace_path, args.hitch_ms, args.top, args.json, args.chrome_trace)


if __name__ == "__main__":
    raise SystemExit(main())
