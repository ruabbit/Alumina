"""End previous local simulator instances before rebuilding on macOS."""
import ctypes
import os
import plistlib
import signal
import subprocess
import sys
import time
from pathlib import Path


def stop_previous():
    if sys.platform != 'darwin':
        return
    project = Path(__file__).resolve().parents[2]
    proc = ctypes.CDLL('/usr/lib/libproc.dylib')
    def executable(pid):
        buf = ctypes.create_string_buffer(4096)
        if proc.proc_pidpath(pid, buf, len(buf)) <= 0:
            return None
        return Path(os.fsdecode(buf.value))

    def simulator(path):
        if not path:
            return False
        if path.parent.name == 'MacOS' and path.parent.parent.name == 'Contents':
            try:
                info = plistlib.loads((path.parent.parent/'Info.plist').read_bytes())
                return (info.get('CFBundleExecutable') == path.name and
                        (info.get('CFBundleIdentifier') == 'dev.armv7.runtime.native' or
                         (path.parent.parent.parent.name == 'ARMv7 Runtime.app' and
                          info.get('CFBundleName') == 'ARMv7 Runtime')))
            except Exception:
                # Any other bundled executable of this user (app plugins,
                # system extensions) may ship an Info.plist this parser
                # rejects, e.g. with ExpatError, which is not a ValueError.
                # It is not the simulator either way.
                return False
        return path.is_relative_to(project) and path.name in {'armv7-runtime','mac-runtime'}

    ids = subprocess.check_output(['ps','-U',str(os.getuid()),'-o','pid='], text=True).split()
    old = {int(pid): path for pid in ids if simulator(path := executable(int(pid)))}
    for pid, path in old.items():
        print(f'Stopping previous simulator {pid} ({path})', flush=True)
        if executable(pid) == path:
            try: os.kill(pid, signal.SIGTERM)
            except ProcessLookupError: pass
    for _ in range(50):
        if not any(executable(pid) == path for pid,path in old.items()):
            return
        time.sleep(0.1)
    for pid,path in old.items():
        if executable(pid) == path:
            raise SystemExit(f'Previous simulator {pid} is still running. Build stopped.')

if __name__ == '__main__':
    stop_previous()
