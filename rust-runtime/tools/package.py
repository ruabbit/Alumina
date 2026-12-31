"""Assemble an offline native ARMv7 desktop app from an already built executable."""
import argparse
import json
import gzip
import hashlib
import mmap
import os
import plistlib
import shutil
import struct
import subprocess
import sys
import tomllib
from pathlib import Path

project = Path(__file__).resolve().parents[1]

def verify_translations(binary, triple):
    archive = project / 'translations' / 'armv7.ir'
    if not archive.is_file():
        return
    with binary.open('rb') as exe, archive.open('rb') as ir_file, \
         mmap.mmap(exe.fileno(), 0, access=mmap.ACCESS_READ) as contents, \
         mmap.mmap(ir_file.fileno(), 0, access=mmap.ACCESS_READ) as ir:
        if ir[:4] not in (b'IRV2',b'IRV3') or contents.find(ir) < 0:
            raise ValueError('executable does not embed the selected ARM translation archive')
        count = struct.unpack_from('<I', ir, 4)[0]
        native = archive.with_name(triple + '.bin')
        if native.exists():
            with native.open('rb') as image_file, mmap.mmap(image_file.fileno(), 0, access=mmap.ACCESS_READ) as image:
                if image[:4] != b'NAT2' or struct.unpack_from('<I', image, 36)[0] != count or contents.find(image) < 0:
                    raise ValueError('executable does not embed the matching native translation image')
                return
        # A binary built on a separate host can arrive without its intermediate image.
        pos = contents.find(b'NAT2')
        while pos >= 0 and pos + 48 <= len(contents):
            slots, relocations, code = struct.unpack_from('<III', contents, pos + 36)
            if slots == count and code and pos + 48 + 4 * slots + relocations + code <= len(contents):
                return
            pos = contents.find(b'NAT2', pos + 4)
        raise ValueError('executable lacks the native translation image for this archive')


def copy_tree(source, dest):
    if sys.platform == 'darwin':
        subprocess.run(['cp', '-cR', str(source), str(dest)], check=True)
    else:
        shutil.copytree(source, dest)


def package(target, binary, pack, dest, angle=None, host_runtime=None):
    if target == 'macos-arm64':
        identity_file = Path.home() / 'Library/Application Support/Alumina/signing-identity'
        legacy_identity_file = Path.home() / 'Library/Application Support/ARMv7 Runtime/signing-identity'
        identity = os.environ.get('ARMV7_MACOS_SIGNING_IDENTITY')
        if not identity:
            for candidate in (identity_file, legacy_identity_file):
                if candidate.is_file():
                    identity = candidate.read_text().strip()
                    break
        if not identity or identity == '-':
            raise ValueError('Set ARMV7_MACOS_SIGNING_IDENTITY to an Apple-issued signing identity, or save its fingerprint in ' + str(identity_file))
    version = tomllib.loads((project / 'Cargo.toml').read_text())['package']['version']
    triples = {'macos-arm64': 'aarch64-apple-darwin', 'linux-x64': 'x86_64-unknown-linux-gnu', 'windows-x64': 'x86_64-pc-windows-gnu'}
    verify_translations(binary, triples[target])
    if target == 'windows-x64' and (angle is None or any(not (angle / f).is_file() for f in ('libEGL.dll', 'libGLESv2.dll', 'LICENSES.chromium.html'))):
        raise ValueError('Windows needs --angle-dir with the matching EGL/GLES DLLs and LICENSES.chromium.html')
    root = dest / f'Alumina-{version}-{target}'
    root.mkdir(parents=True, exist_ok=False)
    resources = root
    executable = root / binary.name
    if target == 'macos-arm64':
        bundle = root / 'Alumina.app'
        contents = bundle / 'Contents'
        resources = contents / 'Resources'
        executable = contents / 'MacOS' / 'armv7-runtime'
        resources.mkdir(parents=True)
        executable.parent.mkdir()
        info = dict(CFBundleExecutable=executable.name, CFBundleDisplayName='Alumina',
                    CFBundleName='Alumina', CFBundleIdentifier='dev.armv7.runtime.native',
                    CFBundleIconFile='Alumina',
                    CFBundlePackageType='APPL', CFBundleShortVersionString=version.split('-')[0],
                    CFBundleVersion='1', NSHighResolutionCapable=True,
                    NSLocalNetworkUsageDescription='Allow apps in the simulated iPhone to connect to devices on your local network.',
                    NSLocationWhenInUseUsageDescription='Show nearby Wi-Fi network names in the simulated iPhone when access is allowed.',
                    NSLocationUsageDescription='Show nearby Wi-Fi network names in the simulated iPhone when access is allowed.')
        (contents / 'Info.plist').write_bytes(plistlib.dumps(info))
    shutil.copy2(binary, executable)
    mcp_src = binary.with_name('alumina-mcp.exe' if target == 'windows-x64' else 'alumina-mcp')
    mcp_dst = executable.with_name(mcp_src.name)
    if mcp_src.is_file():
        shutil.copy2(mcp_src, mcp_dst)
    copy_tree(project / 'resources', resources / 'resources')
    if target == 'macos-arm64':
        icon = project / 'resources' / 'Alumina.icns'
        if icon.is_file():
            shutil.copy2(icon, resources / 'Alumina.icns')
        copy_tree(project / 'firmware-tools', resources / 'firmware-tools')
        helper = resources / 'firmware-tools' / 'dmg'
        subprocess.run(['codesign', '--force', '--sign', identity, helper], check=True)
        if mcp_dst.is_file():
            subprocess.run(['codesign', '--force', '--sign', identity, mcp_dst], check=True)
    else:
        copy_tree(pack, resources / 'pack')
        packaged = resources / 'pack'
        manifest_path = packaged / 'pack.json'
        manifest = json.loads(manifest_path.read_bytes())
        initial = manifest['initial']
        if 'encoding' not in initial:
            name = initial['url']
            # Only remove the compressed copy when no other manifest entry refers to it.
            others = {k: v for k, v in manifest.items() if k != 'initial'}
            raw = packaged / 'initial.raw'
            subprocess.run([host_runtime or binary, '--expand-pack-initial', pack, raw], check=True)
            if raw.stat().st_size != initial['raw']:
                raise ValueError('expanded initial pack size mismatch')
            manifest['initial'] = dict(initial, url=raw.name, size=initial['raw'], encoding='raw')
            manifest_path.write_text(json.dumps(manifest, indent=2) + '\n')
            if json.dumps(name) not in json.dumps(others):
                (packaged / name).unlink()
        if 'dyldCache' not in manifest:
            raw = packaged / 'dyld.raw'
            cache = json.loads(subprocess.check_output(
                [host_runtime or binary, '--prepare-shared-cache', packaged, raw]))
            if cache is not None:
                manifest['dyldCache'] = dict(cache['asset'], url=raw.name)
                manifest_path.write_text(json.dumps(manifest, indent=2) + '\n')
                if 'unusedShard' in cache:
                    (packaged / cache['unusedShard']).unlink()
    shutil.copy2(project / 'README.md', root / 'README.md')
    notices = resources / 'licenses'
    notices.mkdir()
    if target == 'windows-x64':
        graphics = root / 'graphics'
        graphics.mkdir()
        hashes = []
        for name in ('libEGL.dll', 'libGLESv2.dll'):
            library = graphics / name
            shutil.copy2(angle / name, library)
            hashes.append(f'{hashlib.sha256(library.read_bytes()).hexdigest()}  {name}')
        (graphics / 'SHA256SUMS').write_text('\n'.join(hashes)+'\n')
        (notices / 'graphics-notices.html.gz').write_bytes(gzip.compress((angle / 'LICENSES.chromium.html').read_bytes(),mtime=0))
    metadata = json.loads(subprocess.check_output(['cargo', 'metadata', '--locked', '--format-version', '1', '--filter-platform', triples[target], '--manifest-path', str(project / 'Cargo.toml')]))
    nodes = {n['id']: n for n in metadata['resolve']['nodes']}
    packages = {p['id']: p for p in metadata['packages']}
    pending = [metadata['resolve']['root']]
    seen = set()
    summary = []
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]['deps']:
            if any(k['kind'] is None for k in dep['dep_kinds']):
                pending.append(dep['pkg'])
        info = packages[current]
        if not info['source'] and current == metadata['resolve']['root']:
            continue
        name = info['name'] + '-' + info['version']
        summary.append(f"{name}   {info['license'] or 'see package license'}   {info['repository'] or ''}")
        folder = Path(info['manifest_path']).parent
        docs = [p for p in folder.iterdir() if p.is_file() and p.name.upper().startswith(('LICENSE', 'LICENCE', 'COPYING', 'NOTICE'))]
        if not docs and 'icicle-emu' in (info['source'] or ''):
            docs = list((project / 'resources' / 'icicle').glob('LICENCE-*'))
        if docs:
            dest_dir = notices / name
            dest_dir.mkdir()
            for doc in docs:
                shutil.copy2(doc, dest_dir / doc.name)
    (notices / 'DEPENDENCIES.txt').write_text('\n'.join(sorted(summary))+'\n')
    if target == 'macos-arm64':
        subprocess.run(['codesign', '--force', '--sign', identity, str(bundle)], check=True)
        subprocess.run(['codesign', '--verify', '--strict', '-R=anchor apple generic', str(bundle)], check=True)
    print(root)
    return root


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('platform', choices=['macos-arm64', 'linux-x64', 'windows-x64'])
    parser.add_argument('binary', type=Path)
    parser.add_argument('pack', type=Path)
    parser.add_argument('destination', type=Path)
    parser.add_argument('--angle-dir', type=Path)
    parser.add_argument('--host-runtime', type=Path, help='native pack expansion tool when cross-packaging')
    args = parser.parse_args()
    if not args.binary.is_file() or (args.platform != 'macos-arm64' and not (args.pack / 'pack.json').is_file()):
        parser.error('supply a built executable and a system pack containing pack.json')
    package(args.platform, args.binary, args.pack, args.destination, args.angle_dir, args.host_runtime)
