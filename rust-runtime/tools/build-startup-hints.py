"""Assemble recorded ARM translation groups for this version of the lifter."""
import argparse
import hashlib
from pathlib import Path
import struct
import tempfile
import zlib

project = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('recordings', nargs='+', type=Path, help='binary streams captured with ARMV7_TRAIN_LIFTS')
parser.add_argument('--base', type=Path, help='extend the current verified portable image, retaining its slot numbers')
parser.add_argument('--output', type=Path, default=project / 'translations')
args = parser.parse_args()


def tree_digest(paths):
    digest = hashlib.sha256()

    def visit(path):
        if path.is_dir():
            for child in sorted(path.iterdir()):
                visit(child)
        else:
            data = path.read_bytes()
            digest.update(len(data).to_bytes(8, 'little'))
            digest.update(data)

    for path in paths:
        visit(project / path)
    return digest.digest()


def save(path, data):
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
        out.write(data)
        tmp = Path(out.name)
    tmp.replace(path)


def source_bytes(payload):
    # bincode's default varint length precedes the source instruction bytes.
    prefix = payload[0]
    if prefix < 251:
        start, length = 1, prefix
    elif prefix == 251:
        start, length = 3, int.from_bytes(payload[1:3], 'little')
    else:
        raise ValueError('invalid source length in translation')
    if not 1 <= length <= 512 or start+length > len(payload):
        raise ValueError('incomplete source in translation')
    return payload[start:start+length]

groups = {}
if args.base:
    data = args.base.read_bytes()
    magic, count, page_count = struct.unpack_from('<4sII',data)
    if magic not in (b'IRV2',b'IRV3'): raise ValueError('unsupported base archive')
    records = [None] * count
    for page, offset, length in struct.iter_unpack('<III',data[12:12+12*page_count]):
        raw = zlib.decompress(data[offset:offset+length])
        pos = 0
        while pos < len(raw):
            addr, context, size, slot = struct.unpack_from('<QQII',raw,pos)
            payload = raw[pos+24:pos+20+size]
            if slot>=count or records[slot] is not None or addr>>12!=page or len(payload)+4!=size:
                raise ValueError('invalid base record')
            records[slot] = ((addr,context,source_bytes(payload)),payload)
            pos += 20+size
    if any(r is None for r in records): raise ValueError('missing base slot')
    groups.update(records)
    if len(groups)!=count: raise ValueError('duplicate translation in base')
    del records, data
for file in args.recordings:
    with file.open('rb') as source:
        while header := source.read(20):
            address, context, size = struct.unpack('<QQI', header)
            if not 0 < size <= 16 << 20:
                raise ValueError(f'invalid IR size {size} in {file}')
            payload = source.read(size)
            if len(payload) != size:
                raise ValueError(f'incomplete record in {file}')
            groups.setdefault((address, context, source_bytes(payload)),payload)
if not groups:
    raise ValueError('no recorded translation groups')
pages = {}
for slot, ((address, context, _), payload) in enumerate(groups.items()):
    page = pages.setdefault(address >> 12, bytearray())
    page.extend(struct.pack('<QQII', address, context, len(payload) + 4, slot))
    page.extend(payload)
chunks = [(page, zlib.compress(raw, 2)) for page, raw in sorted(pages.items())]
header = bytearray(struct.pack('<4sII', b'IRV3', len(groups), len(chunks)))
offset = len(header) + 12 * len(chunks)
for page, chunk in chunks:
    header.extend(struct.pack('<III', page, offset, len(chunk)))
    offset += len(chunk)
args.output.mkdir(parents=True, exist_ok=True)
save(args.output / 'armv7.ir', header + b''.join(chunk for _, chunk in chunks))
save(args.output / 'lifter.sha256', tree_digest(['Cargo.lock', 'src/neon.rs', 'vendor/icicle-vm/src/builder.rs', 'resources/ARM', 'vendor/sleigh-runtime/src']).hex().encode() + b'\n')
save(args.output / 'spec.sha256', tree_digest(['resources/ARM']))
print(f'Wrote {len(groups)} groups across {len(chunks)} pages')
