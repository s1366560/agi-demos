#!/usr/bin/env node
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const iconsDir = path.resolve(__dirname, '../apps/desktop/build/icons');

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n += 1) {
    let c = n;
    for (let k = 0; k < 8; k += 1) {
      c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    }
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i += 1) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const typeBuf = Buffer.from(type, 'ascii');
  const lenBuf = Buffer.alloc(4);
  lenBuf.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([typeBuf, data]);
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([lenBuf, body, crcBuf]);
}

function encodePngRgba(width, height, rgba) {
  const stride = width * 4;
  const raw = Buffer.alloc((stride + 1) * height);
  for (let y = 0; y < height; y += 1) {
    const rowOut = y * (stride + 1);
    raw[rowOut] = 0;
    rgba.copy(raw, rowOut + 1, y * stride, (y + 1) * stride);
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const idat = zlib.deflateSync(raw, { level: 9 });
  return Buffer.concat([
    signature,
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', idat),
    pngChunk('IEND', Buffer.alloc(0)),
  ]);
}

function roundedRectSdf(px, py, cx, cy, hx, hy, radius) {
  const dx = Math.abs(px - cx) - (hx - radius);
  const dy = Math.abs(py - cy) - (hy - radius);
  const out = Math.hypot(Math.max(dx, 0), Math.max(dy, 0));
  const inside = Math.min(Math.max(dx, dy), 0);
  return out + inside - radius;
}

function inDiamond(px, py, cx, cy, rx, ry) {
  return Math.abs(px - cx) / rx + Math.abs(py - cy) / ry <= 1.0;
}

function lerp(a, b, t) {
  return a + (b - a) * Math.max(0, Math.min(1, t));
}

function blend(dst, srcR, srcG, srcB, srcA) {
  const a = srcA;
  const inv = 1 - a;
  dst[0] = srcR * a + dst[0] * inv;
  dst[1] = srcG * a + dst[1] * inv;
  dst[2] = srcB * a + dst[2] * inv;
  dst[3] = a + dst[3] * inv;
}

function sampleIcon(u, v) {
  // Coordinates in 512x512 virtual design space matching icon.svg.
  const x = u * 512;
  const y = v * 512;
  const px = [0, 0, 0, 0];

  const bgDist = roundedRectSdf(x, y, 256, 256, 232, 232, 104);
  if (bgDist <= 4) {
    const t = Math.max(0, Math.min(1, ((x - 24) + (y - 24)) / 928));
    if (bgDist <= 0) {
      blend(px, lerp(15, 30, t), lerp(23, 41, t), lerp(42, 59, t), 1.0);
    }
    if (bgDist >= -4 && bgDist <= 4) {
      blend(px, 51, 65, 85, 1.0);
    }
  }

  // Bottom isometric stack layer (#4F46E5 -> #6366F1)
  if (inDiamond(x, y, 256, 358, 148, 74)) {
    const t = (x - 108) / 296;
    blend(px, lerp(79, 99, t), lerp(70, 102, t), lerp(229, 241, t), 0.95);
  }

  // Middle isometric stack layer (#0284C7 -> #38BDF8)
  if (inDiamond(x, y, 256, 278, 148, 74)) {
    const t = (x - 108) / 296;
    blend(px, lerp(2, 56, t), lerp(132, 189, t), lerp(199, 248, t), 0.96);
  }

  // Top isometric stack layer (#14B8A6 -> #5EEAD4)
  if (inDiamond(x, y, 256, 186, 148, 74)) {
    const t = (x - 108) / 296;
    blend(px, lerp(20, 94, t), lerp(184, 234, t), lerp(166, 212, t), 1.0);
  }

  // Illuminated apex node (#F8FAFC)
  if (Math.hypot(x - 256, y - 186) <= 24) {
    blend(px, 248, 250, 252, 1.0);
  }

  return px;
}

function renderIconPng(size) {
  const rgba = Buffer.alloc(size * size * 4);
  const sub = size <= 64 ? 4 : 2;
  const invCount = 1 / (sub * sub);
  for (let y = 0; y < size; y += 1) {
    for (let x = 0; x < size; x += 1) {
      let r = 0;
      let g = 0;
      let b = 0;
      let a = 0;
      for (let sy = 0; sy < sub; sy += 1) {
        for (let sx = 0; sx < sub; sx += 1) {
          const s = sampleIcon((x + (sx + 0.5) / sub) / size, (y + (sy + 0.5) / sub) / size);
          r += s[0] * s[3];
          g += s[1] * s[3];
          b += s[2] * s[3];
          a += s[3];
        }
      }
      const alpha = a * invCount;
      const off = (y * size + x) * 4;
      if (alpha > 0) {
        rgba[off] = Math.round(Math.min(255, (r * invCount) / alpha));
        rgba[off + 1] = Math.round(Math.min(255, (g * invCount) / alpha));
        rgba[off + 2] = Math.round(Math.min(255, (b * invCount) / alpha));
        rgba[off + 3] = Math.round(Math.min(255, alpha * 255));
      }
    }
  }
  return encodePngRgba(size, size, rgba);
}

function buildIco(entries) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0); // reserved
  header.writeUInt16LE(1, 2); // type = ICO
  header.writeUInt16LE(entries.length, 4);

  const dirEntries = [];
  let offset = 6 + entries.length * 16;
  for (const { size, png } of entries) {
    const entry = Buffer.alloc(16);
    entry[0] = size >= 256 ? 0 : size;
    entry[1] = size >= 256 ? 0 : size;
    entry[2] = 0; // palette colors
    entry[3] = 0; // reserved
    entry.writeUInt16LE(1, 4); // planes
    entry.writeUInt16LE(32, 6); // bits per pixel
    entry.writeUInt32LE(png.length, 8);
    entry.writeUInt32LE(offset, 12);
    dirEntries.push(entry);
    offset += png.length;
  }
  return Buffer.concat([header, ...dirEntries, ...entries.map((e) => e.png)]);
}

function buildIcns(chunks) {
  const blocks = chunks.map(({ type, png }) => {
    const hdr = Buffer.alloc(8);
    hdr.write(type, 0, 4, 'ascii');
    hdr.writeUInt32BE(8 + png.length, 4);
    return Buffer.concat([hdr, png]);
  });
  const totalLen = 8 + blocks.reduce((acc, b) => acc + b.length, 0);
  const fileHdr = Buffer.alloc(8);
  fileHdr.write('icns', 0, 4, 'ascii');
  fileHdr.writeUInt32BE(totalLen, 4);
  return Buffer.concat([fileHdr, ...blocks]);
}

function main() {
  fs.mkdirSync(iconsDir, { recursive: true });

  const pngBySize = new Map();
  for (const size of [16, 32, 48, 64, 128, 256, 512]) {
    pngBySize.set(size, renderIconPng(size));
  }

  fs.writeFileSync(path.join(iconsDir, 'icon.png'), pngBySize.get(512));

  const ico = buildIco(
    [16, 32, 48, 64, 128, 256].map((size) => ({ size, png: pngBySize.get(size) })),
  );
  fs.writeFileSync(path.join(iconsDir, 'icon.ico'), ico);

  const icns = buildIcns([
    { type: 'ic07', png: pngBySize.get(128) },
    { type: 'ic08', png: pngBySize.get(256) },
    { type: 'ic09', png: pngBySize.get(512) },
  ]);
  fs.writeFileSync(path.join(iconsDir, 'icon.icns'), icns);

  console.log(`Generated desktop icons in ${iconsDir}`);
}

main();
