// Recreate the 9A334 layout and simulator overlay from the previous expanded pack.
// Usage: node build-firmware-layout.mjs EXISTING_PACK OUTPUT_DIRECTORY
import { readFileSync, writeFileSync, mkdirSync, openSync, readSync, closeSync } from 'node:fs';
import { join } from 'node:path';
import { brotliCompressSync, brotliDecompressSync, constants } from 'node:zlib';
import { createHash } from 'node:crypto';

const [source, output] = process.argv.slice(2);
if (!source || !output) throw Error('Expected expanded pack directory and output directory');
const manifest = JSON.parse(readFileSync(join(source, 'pack.json')));
const descriptor = manifest.index;
const indexBytes = readFileSync(join(source, descriptor.url));
if (createHash('sha256').update(indexBytes).digest('hex') !== '547900152a0cf53189c3dbf179b8253924b52b275c7df81b3bc40654b6349f10' || manifest.initial.encoding !== 'raw') {
    throw Error('Expected the expanded iPhone4,1 9A334 pack');
}
const index = JSON.parse(brotliDecompressSync(indexBytes));
let systemBytes = 0;
let overlayBytes = 0;
for (const tree of index.trees) {
    for (const entry of tree.entries) {
        if (entry[1] !== 'f') continue;
        if (tree.name === 'root') {
            entry[5] = [];
            entry[6] = [0, systemBytes];
            systemBytes += entry[4];
        } else {
            overlayBytes = Math.max(overlayBytes, entry[5] + entry[4]);
        }
    }
}
if (systemBytes !== 1367424749 || overlayBytes !== 13550397) throw Error('Unexpected 9A334 layout');
index.shards = [{url: 'system.raw', encoding: 'raw', size: systemBytes}];
const overlay = Buffer.alloc(overlayBytes);
const fd = openSync(join(source, manifest.initial.url), 'r');
try {
    if (readSync(fd, overlay, 0, overlayBytes, 0) !== overlayBytes) throw Error('Incomplete overlay');
} finally { closeSync(fd); }
if (createHash('sha256').update(overlay).digest('hex') !== '00e2380b00b567e053fab7c08dafaf73bd3f8fd1fcc4a640ddd317f30dde17d8') throw Error('Unexpected simulator overlay');
mkdirSync(output, {recursive: true});
for (const [key, data] of [['index', Buffer.from(JSON.stringify(index))], ['initial', overlay]]) {
    const url = `${key}.br`;
    const compressed = brotliCompressSync(data, {params: {[constants.BROTLI_PARAM_QUALITY]: 5}});
    manifest[key] = {url, raw: data.length, size: compressed.length};
    writeFileSync(join(output, url), compressed);
}
delete manifest.dyldCache;
writeFileSync(join(output, 'pack.json'), JSON.stringify(manifest, null, 2) + '\n');
