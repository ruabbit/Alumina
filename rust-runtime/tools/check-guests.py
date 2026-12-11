"""Run the iOS guest regression programs against a native executable."""
import argparse
import subprocess
from pathlib import Path

p = argparse.ArgumentParser(description=__doc__)
p.add_argument('binary', type=Path)
p.add_argument('pack', type=Path)
args = p.parse_args()
checks = [
    ('hello_static_arm', 42, ['hello from armv7 (static, arm)']),
    ('hello_static_thumb', 42, ['hello from armv7 (static, thumb)']),
    ('hello_dyn', 7, ['malloc+snprintf ok, sqrt(2)=1.414214']),
    ('procs', 0, ['waitpid=child, exit=3', 'spawn: err=0', 'ppid ok: 1', 'exit=4', 'same pid', 'exec: exit=5']),
    ('machipc', 0, ['reply 0 id 4342 value 42', 'ool copied, port right received, reply bits 0x12, send 0, child exit 0']),
]
for interp in [False, True]:
    for guest, expected, messages in checks:
        command = [str(args.binary.resolve()), '--pack', str(args.pack.resolve()), '--run', '/Developer/host/' + guest]
        if interp:
            command.append('--interp')
        run = subprocess.run(command, capture_output=True, text=True, timeout=120)
        if run.returncode != expected or any(line not in run.stdout for line in messages):
            raise SystemExit(f'{guest} failed ({run.returncode})\n{run.stdout}\n{run.stderr}')
        print(f'{"Interpreter" if interp else "JIT"} {guest} exited {expected}; verified guest output', flush=True)
