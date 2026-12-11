"""Rebuild the platform entitlement index from the iPhone4,1 9A334 restore volume."""
import argparse
import concurrent.futures
import hashlib
import pathlib
import plistlib
import re
import struct
import subprocess


def entitlement_range(image):
    start = 0
    if image.startswith(bytes.fromhex("cafebabe")):
        count, = struct.unpack_from(">I", image, 4)
        arches = (struct.unpack_from(">5I", image, 8 + i * 20) for i in range(count))
        offsets = {sub & 0xffffff: pos for cpu, sub, pos, _, _ in arches if cpu == 12}
        start = next((offsets[n] for n in (9, 6, 0) if n in offsets), None)
        if start is None:
            return None
    if image[start:start + 4] != bytes.fromhex("cefaedfe"):
        return None
    _, cpu, _, kind, count, _, _ = struct.unpack_from("<7I", image, start)
    if (cpu, kind) != (12, 2):
        return None
    pos = start + 28
    for _ in range(count):
        command, size = struct.unpack_from("<II", image, pos)
        if command == 0x1d:  # LC_CODE_SIGNATURE
            break
        pos += size
    else:
        return None
    signature = start + struct.unpack_from("<I", image, pos + 8)[0]
    magic, _, slots = struct.unpack_from(">III", image, signature)
    if magic != 0xfade0cc0:
        raise ValueError("invalid embedded signature")
    for slot in range(slots):
        kind, offset = struct.unpack_from(">II", image, signature + 12 + slot * 8)
        if kind != 5:  # CSSLOT_ENTITLEMENTS
            continue
        offset += signature
        magic, length = struct.unpack_from(">II", image, offset)
        if magic != 0xfade7171:
            raise ValueError("invalid entitlement blob")
        xml = image[offset + 8:offset + length]
        head = re.search(rb"<dict(?:\s*/>|>)", xml)
        if head is None:
            raise ValueError("missing entitlement dictionary")
        end = head.end() if head[0].endswith(b"/>") else xml.rindex(b"</dict>") + 7
        # IOCFUnserialize consumes a dictionary without the plist wrapper.
        if plistlib.loads(xml[head.start():end], fmt=plistlib.FMT_XML) != plistlib.loads(xml):
            raise ValueError("dictionary differs from the embedded entitlements")
        return offset + 8 + head.start(), offset + 8 + end
    return 0, 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hfs", type=pathlib.Path)
    parser.add_argument("--hfsplus", default="hfsplus")
    parser.add_argument("--sevenzip", default="7z")
    parser.add_argument("--output", type=pathlib.Path, required=True)
    args = parser.parse_args()
    # Raw HFS volume from 038-2711-006.dmg inside the Apple 9A334 restore IPSW.
    with args.hfs.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != "f7c6a10b6ee5b5390eb4927b850c7072849ab828a91a9d1b958248bc68b49821":
            parser.error("the volume differs from the iPhone4,1 9A334 restore volume")
    catalog = subprocess.check_output([args.sevenzip, "l", "-slt", args.hfs], text=True)
    paths = []
    for record in catalog.split("\n\n"):
        if re.search(r"^Mode = -[^\n]*[xs]", record, re.M):
            paths.append(re.search(r"^Path = [^/]+(/.*)$", record, re.M)[1])

    def index(path):
        image = subprocess.check_output([args.hfsplus, args.hfs, "cat", path])
        bounds = entitlement_range(image)
        if bounds is not None:
            return struct.pack(">I32sII", len(image), hashlib.sha256(image).digest(), *bounds)

    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        rows = sorted({row for row in pool.map(index, paths) if row is not None})
    if len(rows) != 209:
        raise ValueError(f"expected 209 signed executables, found {len(rows)}")
    args.output.write_bytes(b"".join(rows))


if __name__ == "__main__":
    main()
