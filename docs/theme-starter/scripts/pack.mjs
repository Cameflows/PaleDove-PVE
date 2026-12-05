// 零外部依赖打包脚本：将当前示例主题目录打包为可直接上传至后台的 aurora-starter.zip
import { deflateRawSync } from 'node:zlib';
import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(fileURLToPath(new URL('..', import.meta.url)));
const outZip = resolve(root, process.argv[2] || 'aurora-starter.zip');

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    table[i] = c >>> 0;
  }
  return table;
})();

function crc32(buf) {
  let crc = 0xffffffff;
  for (let i = 0; i < buf.length; i++) crc = CRC_TABLE[(crc ^ buf[i]) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

function collectFiles(dir, files = []) {
  for (const name of readdirSync(dir)) {
    if (name.startsWith('.') || name === 'scripts' || name.endsWith('.zip') || name === 'node_modules') continue;
    const full = join(dir, name);
    const st = statSync(full);
    if (st.isDirectory()) collectFiles(full, files);
    else if (st.isFile()) files.push({ path: relative(root, full).replace(/\\/g, '/'), data: readFileSync(full) });
  }
  return files;
}

const entries = collectFiles(root);
const localParts = [];
const centralParts = [];
let offset = 0;

for (const file of entries) {
  const nameBuf = Buffer.from(file.path, 'utf8');
  const rawBuf = file.data;
  const deflated = deflateRawSync(rawBuf);
  const useDeflate = deflated.length < rawBuf.length;
  const payload = useDeflate ? deflated : rawBuf;
  const method = useDeflate ? 8 : 0;
  const crc = crc32(rawBuf);

  const loc = Buffer.alloc(30);
  loc.writeUInt32LE(0x04034b50, 0);
  loc.writeUInt16LE(20, 4);
  loc.writeUInt16LE(0x0800, 6);
  loc.writeUInt16LE(method, 8);
  loc.writeUInt16LE(0, 10);
  loc.writeUInt16LE(0x0021, 12);
  loc.writeUInt32LE(crc, 14);
  loc.writeUInt32LE(payload.length, 18);
  loc.writeUInt32LE(rawBuf.length, 22);
  loc.writeUInt16LE(nameBuf.length, 26);
  loc.writeUInt16LE(0, 28);

  const cen = Buffer.alloc(46);
  cen.writeUInt32LE(0x02014b50, 0);
  cen.writeUInt16LE(20, 4);
  cen.writeUInt16LE(20, 6);
  cen.writeUInt16LE(0x0800, 8);
  cen.writeUInt16LE(method, 10);
  cen.writeUInt16LE(0, 12);
  cen.writeUInt16LE(0x0021, 14);
  cen.writeUInt32LE(crc, 16);
  cen.writeUInt32LE(payload.length, 20);
  cen.writeUInt32LE(rawBuf.length, 24);
  cen.writeUInt16LE(nameBuf.length, 28);
  cen.writeUInt16LE(0, 30);
  cen.writeUInt16LE(0, 32);
  cen.writeUInt16LE(0, 34);
  cen.writeUInt16LE(0, 36);
  cen.writeUInt32LE((0o100644 << 16) >>> 0, 38);
  cen.writeUInt32LE(offset, 42);

  localParts.push(loc, nameBuf, payload);
  centralParts.push(cen, nameBuf);
  offset += loc.length + nameBuf.length + payload.length;
}

const centralDir = Buffer.concat(centralParts);
const eocd = Buffer.alloc(22);
eocd.writeUInt32LE(0x06054b50, 0);
eocd.writeUInt16LE(entries.length, 8);
eocd.writeUInt16LE(entries.length, 10);
eocd.writeUInt32LE(centralDir.length, 12);
eocd.writeUInt32LE(offset, 16);

writeFileSync(outZip, Buffer.concat([...localParts, centralDir, eocd]));
console.log(`Packed ${entries.length} files -> ${outZip}`);
