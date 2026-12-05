import { deflateRawSync, inflateRawSync } from 'node:zlib';
import { mkdir, writeFile } from 'node:fs/promises';
import { dirname, resolve, sep } from 'node:path';
import { THEME_MAX_UNCOMPRESSED_BYTES, THEME_MAX_ZIP_ENTRIES } from '../shared/index.ts';
import { badRequest } from './errors.ts';
import { t } from '../i18n/index.ts';

const EOCD_SIG = 0x06054b50;
const CEN_SIG = 0x02014b50;
const LOC_SIG = 0x04034b50;

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    table[i] = c >>> 0;
  }
  return table;
})();

export function crc32(buf: Buffer): number {
  let crc = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    crc = CRC_TABLE[(crc ^ buf[i]!) & 0xff]! ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

export interface ZipEntry {
  /** 规范化后的相对路径（使用 / 分隔，不含前导 /） */
  path: string;
  data: Buffer;
}

function normalizeEntryPath(rawName: string): string | null {
  if (!rawName || rawName.includes('\0')) throw badRequest(t('theme.invalidZipPath'));
  const normalized = rawName.replace(/\\/g, '/').replace(/^\/+/, '');
  if (!normalized || normalized.endsWith('/')) return null;
  if (/^[A-Za-z]:/.test(normalized)) throw badRequest(t('theme.invalidZipPath'));
  const segments = normalized.split('/');
  if (segments.some((seg) => !seg || seg === '.' || seg === '..')) throw badRequest(t('theme.invalidZipPath'));
  // 忽略 macOS 打包自动生成的系统元数据文件
  if (segments[0] === '__MACOSX' || segments.at(-1) === '.DS_Store') return null;
  return segments.join('/');
}

/**
 * 解析 ZIP 缓冲区，校验路径安全、软链接、条目数量、解压后总大小与 CRC32
 */
export function parseZipBuffer(
  zip: Buffer,
  limits = { maxEntries: THEME_MAX_ZIP_ENTRIES, maxUncompressedBytes: THEME_MAX_UNCOMPRESSED_BYTES },
): ZipEntry[] {
  if (zip.length < 22) throw badRequest(t('theme.invalidZip'));

  const minEocdOffset = Math.max(0, zip.length - 65_557);
  let eocdOffset = -1;
  for (let pos = zip.length - 22; pos >= minEocdOffset; pos--) {
    if (zip.readUInt32LE(pos) === EOCD_SIG) {
      const commentLen = zip.readUInt16LE(pos + 20);
      if (pos + 22 + commentLen === zip.length) {
        eocdOffset = pos;
        break;
      }
    }
  }
  if (eocdOffset < 0) throw badRequest(t('theme.invalidZip'));

  const totalEntries = zip.readUInt16LE(eocdOffset + 10);
  const centralDirSize = zip.readUInt32LE(eocdOffset + 12);
  const centralDirOffset = zip.readUInt32LE(eocdOffset + 16);
  if (totalEntries === 0xffff || centralDirSize === 0xffffffff || centralDirOffset === 0xffffffff) {
    throw badRequest(t('theme.invalidZip'));
  }
  if (totalEntries > limits.maxEntries) throw badRequest(t('theme.zipTooManyFiles'));
  if (centralDirOffset + centralDirSize > eocdOffset) throw badRequest(t('theme.invalidZip'));

  const entries: ZipEntry[] = [];
  let totalBytes = 0;
  let cursor = centralDirOffset;
  const centralEnd = centralDirOffset + centralDirSize;

  for (let i = 0; i < totalEntries && cursor < centralEnd; i++) {
    if (cursor + 46 > centralEnd || zip.readUInt32LE(cursor) !== CEN_SIG) {
      throw badRequest(t('theme.invalidZip'));
    }
    const flags = zip.readUInt16LE(cursor + 8);
    if (flags & 0x01) throw badRequest(t('theme.encryptedZipUnsupported'));
    const method = zip.readUInt16LE(cursor + 10);
    const expectedCrc = zip.readUInt32LE(cursor + 16);
    const compressedSize = zip.readUInt32LE(cursor + 20);
    const uncompressedSize = zip.readUInt32LE(cursor + 24);
    const nameLen = zip.readUInt16LE(cursor + 28);
    const extraLen = zip.readUInt16LE(cursor + 30);
    const commentLen = zip.readUInt16LE(cursor + 32);
    const externalAttr = zip.readUInt32LE(cursor + 38);
    const localOffset = zip.readUInt32LE(cursor + 42);

    if (cursor + 46 + nameLen + extraLen + commentLen > centralEnd) {
      throw badRequest(t('theme.invalidZip'));
    }
    const rawName = zip.subarray(cursor + 46, cursor + 46 + nameLen).toString('utf8');
    cursor += 46 + nameLen + extraLen + commentLen;

    // 拒绝符号链接（Unix mode S_IFLNK = 0o120000）
    const unixType = (externalAttr >>> 16) & 0o170000;
    if (unixType === 0o120000) throw badRequest(t('theme.invalidZipPath'));
    if (unixType === 0o040000 || rawName.endsWith('/')) continue;

    const cleanPath = normalizeEntryPath(rawName);
    if (!cleanPath) continue;

    if (uncompressedSize > limits.maxUncompressedBytes - totalBytes) {
      throw badRequest(t('theme.zipTooLarge'));
    }

    if (localOffset + 30 > zip.length || zip.readUInt32LE(localOffset) !== LOC_SIG) {
      throw badRequest(t('theme.invalidZip'));
    }
    const localNameLen = zip.readUInt16LE(localOffset + 26);
    const localExtraLen = zip.readUInt16LE(localOffset + 28);
    const dataStart = localOffset + 30 + localNameLen + localExtraLen;
    const dataEnd = dataStart + compressedSize;
    if (dataStart < 0 || dataEnd > centralDirOffset) throw badRequest(t('theme.invalidZip'));

    const compressed = zip.subarray(dataStart, dataEnd);
    const remainingBudget = limits.maxUncompressedBytes - totalBytes;
    let data: Buffer;
    if (method === 0) {
      data = Buffer.from(compressed);
    } else if (method === 8) {
      try {
        data = inflateRawSync(compressed, { maxOutputLength: remainingBudget });
      } catch (err) {
        if ((err as { code?: string }).code === 'ERR_BUFFER_TOO_LARGE') {
          throw badRequest(t('theme.zipTooLarge'));
        }
        throw badRequest(t('theme.invalidZip'));
      }
    } else {
      throw badRequest(t('theme.unsupportedZipMethod'));
    }

    if (data.length !== uncompressedSize || crc32(data) !== expectedCrc) {
      throw badRequest(t('theme.invalidZip'));
    }
    totalBytes += data.length;
    entries.push({ path: cleanPath, data });
  }

  return entries;
}

/**
 * 若整个压缩包被包在单一顶层文件夹中且根目录不含主题清单，则自动剥离该顶层目录前缀
 */
export function unwrapSingleRootFolder(entries: ZipEntry[], manifestNames: readonly string[]): ZipEntry[] {
  const hasRootManifest = entries.some((e) => !e.path.includes('/') && manifestNames.includes(e.path));
  if (hasRootManifest || !entries.length) return entries;
  const firstSlash = entries[0]!.path.indexOf('/');
  if (firstSlash <= 0) return entries;
  const rootPrefix = entries[0]!.path.slice(0, firstSlash + 1);
  if (!entries.every((e) => e.path.startsWith(rootPrefix) && e.path.length > rootPrefix.length)) return entries;
  const stripped = entries.map((e) => ({ path: e.path.slice(rootPrefix.length), data: e.data }));
  const hasStrippedManifest = stripped.some((e) => !e.path.includes('/') && manifestNames.includes(e.path));
  return hasStrippedManifest ? stripped : entries;
}

/** 将已校验的条目安全写入目标目录（二次校验目标绝对路径防越界） */
export async function writeZipEntries(targetDir: string, entries: ZipEntry[]): Promise<void> {
  const root = resolve(targetDir);
  await mkdir(root, { recursive: true });
  for (const entry of entries) {
    const dest = resolve(root, entry.path);
    if (!dest.startsWith(root + sep)) throw badRequest(t('theme.invalidZipPath'));
    await mkdir(dirname(dest), { recursive: true });
    await writeFile(dest, entry.data);
  }
}

/** 生成标准 ZIP 缓冲区（用于示例打包与集成测试） */
export function createZipBuffer(files: Array<{ path: string; data: Buffer | string }>): Buffer {
  const localParts: Buffer[] = [];
  const centralParts: Buffer[] = [];
  let offset = 0;

  for (const file of files) {
    const cleanPath = file.path.replace(/\\/g, '/').replace(/^\/+/, '');
    const nameBuf = Buffer.from(cleanPath, 'utf8');
    const rawBuf = typeof file.data === 'string' ? Buffer.from(file.data, 'utf8') : file.data;
    const compressed = deflateRawSync(rawBuf);
    const useDeflate = compressed.length < rawBuf.length;
    const payload = useDeflate ? compressed : rawBuf;
    const method = useDeflate ? 8 : 0;
    const crc = crc32(rawBuf);

    const localHeader = Buffer.alloc(30);
    localHeader.writeUInt32LE(LOC_SIG, 0);
    localHeader.writeUInt16LE(20, 4); // version needed
    localHeader.writeUInt16LE(0x0800, 6); // UTF-8 flag
    localHeader.writeUInt16LE(method, 8);
    localHeader.writeUInt16LE(0, 10);
    localHeader.writeUInt16LE(0x0021, 12);
    localHeader.writeUInt32LE(crc, 14);
    localHeader.writeUInt32LE(payload.length, 18);
    localHeader.writeUInt32LE(rawBuf.length, 22);
    localHeader.writeUInt16LE(nameBuf.length, 26);
    localHeader.writeUInt16LE(0, 28);

    const centralHeader = Buffer.alloc(46);
    centralHeader.writeUInt32LE(CEN_SIG, 0);
    centralHeader.writeUInt16LE(20, 4);
    centralHeader.writeUInt16LE(20, 6);
    centralHeader.writeUInt16LE(0x0800, 8);
    centralHeader.writeUInt16LE(method, 10);
    centralHeader.writeUInt16LE(0, 12);
    centralHeader.writeUInt16LE(0x0021, 14);
    centralHeader.writeUInt32LE(crc, 16);
    centralHeader.writeUInt32LE(payload.length, 20);
    centralHeader.writeUInt32LE(rawBuf.length, 24);
    centralHeader.writeUInt16LE(nameBuf.length, 28);
    centralHeader.writeUInt16LE(0, 30);
    centralHeader.writeUInt16LE(0, 32);
    centralHeader.writeUInt16LE(0, 34);
    centralHeader.writeUInt16LE(0, 36);
    centralHeader.writeUInt32LE((0o100644 << 16) >>> 0, 38);
    centralHeader.writeUInt32LE(offset, 42);

    localParts.push(localHeader, nameBuf, payload);
    centralParts.push(centralHeader, nameBuf);
    offset += localHeader.length + nameBuf.length + payload.length;
  }

  const centralDir = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(EOCD_SIG, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(files.length, 8);
  eocd.writeUInt16LE(files.length, 10);
  eocd.writeUInt32LE(centralDir.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  return Buffer.concat([...localParts, centralDir, eocd]);
}
