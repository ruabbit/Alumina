"""Launch development builds from the same signed macOS installation."""
import ctypes
import os
from pathlib import Path
import subprocess
import sys
import tempfile

tools = Path(__file__).resolve().parent
project = tools.parent
manifest = project / 'Cargo.toml'
binary_name = 'armv7-runtime'
requirement = 'identifier "dev.armv7.runtime.native" and anchor apple generic'


def verify(app, rule):
    subprocess.run(['codesign', '--verify', '--strict', '--deep', '-R=' + rule, app], check=True)


def install(staged, destination):
    verify(staged, requirement)
    if destination.is_symlink():
        raise ValueError(f'Expected an application directory at {destination}')
    if not destination.exists():
        staged.rename(destination)
        return

    # Refuse to replace another product or change the existing signing identity.
    verify(destination, requirement)
    result = subprocess.run(['codesign', '-d', '-r-', destination], capture_output=True, text=True, check=True)
    rules = [line.removeprefix('designated => ') for line in
             (result.stdout + '\n' + result.stderr).splitlines() if line.startswith('designated => ')]
    if len(rules) != 1:
        raise ValueError(f'Could not read the signing requirement of {destination}')
    old_rule, = rules
    verify(staged, old_rule)
    swap = ctypes.CDLL('/usr/lib/libSystem.B.dylib', use_errno=True).renamex_np
    swap.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    if swap(os.fsencode(staged), os.fsencode(destination), 2):  # RENAME_SWAP
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), str(destination))


def main():
    args = sys.argv[1:]
    cargo_args = ['--release', '--locked', '--manifest-path', str(manifest)]
    if sys.platform != 'darwin':
        return subprocess.call(['cargo', 'run', *cargo_args, '--', *args])
    from fcntl import flock, LOCK_EX
    applications = Path.home() / 'Applications'
    applications.mkdir(exist_ok=True)
    destination = applications / 'Alumina.app'
    from_package = args[:1] == ['--install-app']
    if from_package and len(args) != 2:
        raise SystemExit('Usage: run-local.py --install-app PATH_TO_SIGNED_APP')
    with (applications / '.alumina-install.lock').open('a') as lock:
        flock(lock, LOCK_EX)
        if from_package:
            source = Path(args[1]).resolve(strict=True)
            verify(source, requirement)
            if source == destination.resolve():
                return 0
        with tempfile.TemporaryDirectory(dir=applications, prefix='.alumina-') as temp:
            if from_package:
                staged = Path(temp) / 'Alumina.app'
                subprocess.run(['ditto', source, staged], check=True)
                subprocess.run([sys.executable, tools / 'stop-macos-runtime.py'], check=True)
            else:
                subprocess.run([sys.executable, tools / 'build-host.py', '--output', temp], check=True)
                staged, = Path(temp).glob('Alumina-*-macos-arm64/Alumina.app')
            install(staged, destination)
    if from_package:
        return 0
    if not args:
        os.execv('/usr/bin/open', ['open', '-a', str(destination)])
    executable = destination / 'Contents' / 'MacOS' / binary_name
    os.execv(executable, [str(executable), *args])


if __name__ == '__main__':
    sys.exit(main())
