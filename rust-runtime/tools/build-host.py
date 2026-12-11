"""Build and package Alumina for the current desktop."""
import argparse
import json
import platform
import os
import uuid
import subprocess
import tomllib
import sys
from pathlib import Path

from package import package

project = Path(__file__).resolve().parents[1]
root = project.parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--output', type=Path, default=root / 'dist')
parser.add_argument('--pack', type=Path, default=root / 'pack')
parser.add_argument('--angle-dir', type=Path, default=root / 'graphics/windows')
args = parser.parse_args()
processor = platform.machine().lower()
targets = {('Darwin', 'arm64'): 'macos-arm64', ('Linux', 'x86_64'): 'linux-x64',
           ('Windows', 'amd64'): 'windows-x64', ('Windows', 'x86_64'): 'windows-x64'}
target = targets.get((platform.system(), processor))
if not target:
    parser.error(f'unsupported build host {platform.system()} {processor}')
version = tomllib.loads((project / 'Cargo.toml').read_text())['package']['version']
if (args.output / f'Alumina-{version}-{target}').exists():
    parser.error('destination package already exists; choose a new --output directory')
if target != 'macos-arm64' and not (args.pack / 'pack.json').is_file():
    parser.error(f'expected a system pack in {args.pack}')
subprocess.run([sys.executable, project/'tools/stop-macos-runtime.py'], check=True)
subprocess.run(['cargo','build','--release','--locked','--manifest-path',project/'Cargo.toml'],check=True)
metadata = subprocess.check_output(['cargo','metadata','--no-deps','--locked','--format-version','1','--manifest-path',project/'Cargo.toml'],text=True)
binary = Path(json.loads(metadata)['target_directory']) / 'release' / ('armv7-runtime.exe' if target=='windows-x64' else 'armv7-runtime')
# Generate code with the target executable so the compiler sees its actual CPU
# layout and calling convention. The finished package embeds this trusted file.
triple = next(line.split(': ', 1)[1] for line in subprocess.check_output(
    ['rustc', '-vV'], text=True).splitlines() if line.startswith('host: '))
cache = project / 'translations' / (triple + '.bin')
staged = cache.with_suffix('.' + uuid.uuid4().hex + '.tmp')
if (project / 'translations' / 'armv7.ir').is_file():
    try:
        subprocess.run([binary, '--compile-startup-image', staged, '--reuse-embedded'], cwd=root, check=True)
        if staged.exists():
            os.replace(staged, cache)
            subprocess.run([sys.executable, project/'tools/stop-macos-runtime.py'], check=True)
            subprocess.run(['cargo', 'build', '--release', '--locked', '--manifest-path', project / 'Cargo.toml'], check=True)
    finally:
        staged.unlink(missing_ok=True)
package(target,binary,args.pack,args.output,args.angle_dir)
