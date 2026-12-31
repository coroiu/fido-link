// What may be written to which board. The offsets are those of
// key-unit/partitions.csv and of espflash's default table (the dongle). The
// manifest is checked against them and never chooses them.

export const SECTOR = 0x1000;
export const TABLE_OFFSET = 0x8000;
export const TABLE_LEN = 0xc00;
/** Pairing and settings. Never read, never written. */
export const NVS = Object.freeze({ offset: 0x9000, size: 0x6000 });
export const CHIP = 'ESP32-S3';

const MB = 0x100000;
export const FLASH_BYTES = Object.freeze({ '4MB': 4 * MB, '8MB': 8 * MB, '16MB': 16 * MB });

// [type, subtype, offset, size]; a size of null is any.
const nvs = [1, 0x02, NVS.offset, NVS.size];

export const BOARDS = Object.freeze({
  dongle: {
    label: 'Dongle',
    // Flash sizes a board may have, and the one the image is built for.
    flashSizes: ['4MB', '8MB'],
    imageFlashSize: '4MB',
    table: [nvs, [1, 0x01, 0xf000, 0x1000], [0, 0x00, 0x10000, null]],
    // In the order written: the table last, so that a board that was
    // interrupted is still recognised.
    parts: [
      { name: 'bootloader', offset: 0, max: TABLE_OFFSET },
      { name: 'app', offset: 0x10000, max: 4 * MB - 0x10000 },
      { name: 'partition-table', offset: TABLE_OFFSET, max: SECTOR },
    ],
  },
  'key-unit': {
    label: 'Key unit',
    flashSizes: ['16MB'],
    imageFlashSize: '16MB',
    table: [
      nvs,
      [1, 0x00, 0xf000, 0x2000],
      [1, 0x01, 0x11000, 0x1000],
      [0, 0x10, 0x20000, 0x600000],
      [0, 0x11, 0x620000, 0x600000],
    ],
    parts: [
      { name: 'bootloader', offset: 0, max: TABLE_OFFSET },
      { name: 'app', offset: 0x20000, max: 0x600000 },
      // Blank, so that the app just written is the one that boots.
      { name: 'otadata', offset: 0xf000, max: 0x2000 },
      { name: 'partition-table', offset: TABLE_OFFSET, max: SECTOR },
    ],
  },
});

export class Refused extends Error {}

const blank = (bytes) => bytes.every((b) => b === 0xff);

/** The entries of a binary partition table, or `null` if it is not one. */
export function parseTable(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const entries = [];
  for (let at = 0; at + 32 <= bytes.length; at += 32) {
    const magic = view.getUint16(at);
    // The end, or the checksum entry before it.
    if (magic === 0xffff || magic === 0xebeb) return entries.length ? entries : null;
    if (magic !== 0xaa50) return null;
    entries.push([bytes[at + 2], bytes[at + 3], view.getUint32(at + 4, true), view.getUint32(at + 8, true)]);
  }
  return null;
}

const tableIs = (entries, board) => entries.length === BOARDS[board].table.length
  && BOARDS[board].table.every((want, i) => want.every((v, j) => v === null || v === entries[i][j]));

/**
 * Throws `Refused` unless a board with this flash and table may take `board`'s
 * images: it has that board's table, or an erased one, and a fitting flash.
 */
export function checkBoard(board, flashSize, table) {
  const { label, flashSizes } = BOARDS[board];
  const entries = parseTable(table);
  const other = entries && Object.keys(BOARDS).find((name) => name !== board && tableIs(entries, name));
  if (other) throw new Refused(`This is the ${BOARDS[other].label.toLowerCase()}, not the ${label.toLowerCase()}.`);
  if (!flashSizes.includes(flashSize)) {
    throw new Refused(`Not the ${label.toLowerCase()}: its flash size is ${flashSize ?? 'unknown'}.`);
  }
  const erased = table.length === TABLE_LEN && blank(table);
  if (!erased && !(entries && tableIs(entries, board))) {
    throw new Refused('Unknown board. It has other software on it.');
  }
}

const sectors = (offset, size) => [
  Math.floor(offset / SECTOR) * SECTOR,
  Math.ceil((offset + size) / SECTOR) * SECTOR,
];

/** Throws if writing these would erase `nvs` or one another. */
export function checkRanges(parts) {
  const taken = [{ name: 'nvs', range: sectors(NVS.offset, NVS.size) }];
  for (const { name, offset, size } of parts) {
    if (!Number.isInteger(offset) || !Number.isInteger(size) || offset < 0 || size <= 0 || offset % SECTOR) {
      throw new Refused(`Bad range for ${name}.`);
    }
    const range = sectors(offset, size);
    const hit = taken.find((t) => range[0] < t.range[1] && t.range[0] < range[1]);
    if (hit) throw new Refused(`${name} overlaps ${hit.name}.`);
    taken.push({ name, range });
  }
}

/** The parts of `board` in the manifest, in writing order. */
export function checkManifest(manifest, board) {
  if (manifest?.version !== 1) throw new Refused('Unknown manifest version.');
  const entry = manifest.boards?.[board];
  const layout = BOARDS[board];
  if (entry?.chip !== CHIP || entry.flashSize !== layout.imageFlashSize || !Array.isArray(entry.parts)) {
    throw new Refused('Bad manifest.');
  }
  if (entry.parts.length !== layout.parts.length) throw new Refused('Bad manifest: wrong parts.');
  const parts = layout.parts.map(({ name, offset, max }) => {
    const part = entry.parts.find((p) => p.name === name);
    if (!part || part.offset !== offset || !(part.size <= max)) throw new Refused(`Bad manifest: ${name}.`);
    if (part.path !== `${board}/${name}.bin` || !/^[0-9a-f]{64}$/.test(part.sha256)) {
      throw new Refused(`Bad manifest: ${name}.`);
    }
    return part;
  });
  checkRanges(parts);
  return parts;
}

export async function sha256(bytes) {
  const digest = await crypto.subtle.digest('SHA-256', bytes);
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
}

/** Throws unless the bytes are what the manifest and the layout say. */
export async function checkPart(board, part, data) {
  const bad = () => new Refused(`Bad image: ${part.name}.`);
  if (data.length !== part.size || await sha256(data) !== part.sha256) throw bad();
  if (part.name === 'otadata') {
    if (data.length !== 0x2000 || !blank(data)) throw bad();
  } else if (part.name === 'partition-table') {
    const entries = parseTable(data);
    if (!entries || !tableIs(entries, board)) throw bad();
  } else if (data[0] !== 0xe9) {
    throw bad();
  }
}

/**
 * The checked images of `board`. `read` takes a path relative to the manifest
 * and returns its bytes.
 */
export async function loadImages(manifest, board, read) {
  return Promise.all(checkManifest(manifest, board).map(async (part) => {
    const data = await read(part.path);
    await checkPart(board, part, data);
    return { name: part.name, offset: part.offset, data };
  }));
}
