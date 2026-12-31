// Writes art/pixel.ttf from the key unit's own 3x5 font (`glyph` in
// key-unit-logic/src/scene.rs), so that the pages are lettered like the screen.
//
//   node companion-web/tools/font.mjs

import { readFileSync, writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

/** Font units per device pixel. */
const PIXEL = 100;
const ADVANCE = 4 * PIXEL;
const ASCENT = 6 * PIXEL;
const DESCENT = 2 * PIXEL;

// Punctuation the pages use and the device never shows, drawn to match.
const EXTRA = {
  ' ': '00000', ',': '00024', "'": '22000', '’': '22000', '…': '00005', '!': '22202', '(': '12221', ')': '42224',
};

/** Character to five rows of three bits. Lower case looks like upper case. */
export function glyphs(source) {
  const table = source.slice(source.indexOf('fn glyph('));
  const found = [...table.slice(0, table.indexOf('_ =>')).matchAll(/'(.)' => b"([0-7]{5})"/g)];
  const all = new Map(Object.entries(EXTRA));
  for (const [, ch, rows] of found) {
    all.set(ch, rows);
    all.set(ch.toLowerCase(), rows);
  }
  return new Map([...all].sort(([a], [b]) => a.codePointAt(0) - b.codePointAt(0)));
}

const bytes = (size, fill) => {
  const out = Buffer.alloc(size);
  fill(out);
  return out;
};
const u16 = (...values) => bytes(values.length * 2, (b) => values.forEach((v, i) => b.writeUInt16BE(v & 0xffff, i * 2)));
const u32 = (...values) => bytes(values.length * 4, (b) => values.forEach((v, i) => b.writeUInt32BE(v >>> 0, i * 4)));
const pad = (b) => Buffer.concat([b, Buffer.alloc((4 - (b.length % 4)) % 4)]);

/** A square for each lit pixel. */
function outline(rows) {
  const squares = [];
  [...rows].forEach((digit, row) => {
    for (let column = 0; column < 3; column++) {
      if (Number(digit) & (4 >> column)) squares.push([column * PIXEL, (4 - row) * PIXEL]);
    }
  });
  if (!squares.length) return Buffer.alloc(0);
  const points = squares.flatMap(([x, y]) => [[x, y], [x, y + PIXEL], [x + PIXEL, y + PIXEL], [x + PIXEL, y]]);
  const deltas = (axis) => points.map((p, i) => p[axis] - (i ? points[i - 1][axis] : 0));
  const xs = points.map((p) => p[0]);
  const ys = points.map((p) => p[1]);
  return pad(Buffer.concat([
    u16(squares.length, Math.min(...xs), Math.min(...ys), Math.max(...xs), Math.max(...ys)),
    u16(...squares.map((_, i) => i * 4 + 3)),
    u16(0),
    Buffer.alloc(points.length, 1), // on the curve, 16-bit deltas
    u16(...deltas(0)),
    u16(...deltas(1)),
  ]));
}

function cmap(codes) {
  // A segment per character: there are few.
  const ends = [...codes, 0xffff];
  const n = ends.length;
  const power = 2 ** Math.floor(Math.log2(n));
  const format4 = Buffer.concat([
    u16(4, 16 + 8 * n, 0, 2 * n, 2 * power, Math.log2(power), 2 * (n - power)),
    u16(...ends), u16(0), u16(...ends),
    u16(...codes.map((code, i) => i + 1 - code), 1),
    u16(...ends.map(() => 0)),
  ]);
  return Buffer.concat([u16(0, 1, 3, 1), u32(12), format4]);
}

function names() {
  const records = [[1, 'fido-link pixel'], [2, 'Regular'], [4, 'fido-link pixel'], [6, 'fidolink-pixel']]
    .map(([id, text]) => [id, Buffer.from(text, 'utf16le').swap16()]);
  let at = 0;
  const heads = records.map(([id, text]) => {
    const head = u16(3, 1, 0x409, id, text.length, at);
    at += text.length;
    return head;
  });
  return Buffer.concat([u16(0, records.length, 6 + 12 * records.length), ...heads, ...records.map((r) => r[1])]);
}

export function font(source) {
  const all = glyphs(source);
  const codes = [...all.keys()].map((c) => c.codePointAt(0));
  // Glyph 0 stands for what is missing.
  const outlines = ['00000', ...all.values()].map(outline);
  const count = outlines.length;
  const squares = Math.max(...outlines.map((o) => (o.length ? o.readUInt16BE(0) : 0)));
  const offsets = outlines.reduce((list, o) => [...list, list.at(-1) + o.length], [0]);

  const tables = {
    'OS/2': Buffer.concat([
      u16(4, ADVANCE, 400, 5, 0),
      u16(500, 500, 0, 0, 500, 500, 0, 0, 100, 200, 0),
      Buffer.alloc(10), u32(0, 0, 0, 0), Buffer.from('NONE'),
      u16(0x40, codes[0], Math.min(codes.at(-1), 0xffff), ASCENT, -DESCENT, 0, ASCENT, DESCENT),
      u32(1, 0),
      u16(500, 500, 0, 32, 1),
    ]),
    cmap: cmap(codes),
    glyf: Buffer.concat(outlines),
    head: Buffer.concat([
      u32(0x00010000, 0x00010000, 0, 0x5f0f3cf5), u16(3, 8 * PIXEL),
      u32(0, 0, 0, 0), // no dates, so that the file only changes with the font
      u16(0, -PIXEL, 3 * PIXEL, 5 * PIXEL, 0, 8, 2, 1, 0),
    ]),
    hhea: Buffer.concat([
      u32(0x00010000),
      u16(ASCENT, -DESCENT, 0, ADVANCE, 0, 0, 3 * PIXEL, 1, 0, 0, 0, 0, 0, 0, 0, count),
    ]),
    hmtx: Buffer.concat(outlines.map((o) => u16(ADVANCE, o.length ? o.readInt16BE(2) : 0))),
    loca: u32(...offsets),
    maxp: Buffer.concat([u32(0x00010000), u16(count, squares * 4, squares, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0)]),
    name: names(),
    post: Buffer.concat([u32(0x00030000, 0), u16(-PIXEL, PIXEL), u32(1, 0, 0, 0, 0)]),
  };

  const tags = Object.keys(tables).sort();
  const power = 2 ** Math.floor(Math.log2(tags.length));
  const checksum = (b) => {
    const data = pad(b);
    let sum = 0;
    for (let i = 0; i < data.length; i += 4) sum = (sum + data.readUInt32BE(i)) >>> 0;
    return sum;
  };
  let offset = 12 + 16 * tags.length;
  let headAt = 0;
  const directory = tags.map((tag) => {
    const entry = Buffer.concat([Buffer.from(tag), u32(checksum(tables[tag]), offset, tables[tag].length)]);
    if (tag === 'head') headAt = offset;
    offset += pad(tables[tag]).length;
    return entry;
  });
  const file = Buffer.concat([
    u32(0x00010000), u16(tags.length, 16 * power, Math.log2(power), 16 * (tags.length - power)),
    ...directory, ...tags.map((tag) => pad(tables[tag])),
  ]);
  file.writeUInt32BE((0xb1b0afba - checksum(file)) >>> 0, headAt + 8);
  return file;
}

export const SOURCE = new URL('../../key-unit-logic/src/scene.rs', import.meta.url);
export const OUTPUT = new URL('../art/pixel.ttf', import.meta.url);

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  writeFileSync(OUTPUT, font(readFileSync(SOURCE, 'utf8')));
}
