// Made-up boards and images for the tests.

import { BOARDS, CHIP, sha256, TABLE_LEN } from '../js/images.js';

export const blankTable = () => new Uint8Array(TABLE_LEN).fill(0xff);

/** `board`'s partition table in binary. `anySize` fills in the free size. */
export function tableBytes(board, anySize = 0x3f0000) {
  const table = blankTable();
  const view = new DataView(table.buffer);
  BOARDS[board].table.forEach(([type, subtype, offset, size], i) => {
    const at = i * 32;
    table.fill(0, at, at + 32);
    view.setUint16(at, 0xaa50);
    table[at + 2] = type;
    table[at + 3] = subtype;
    view.setUint32(at + 4, offset, true);
    view.setUint32(at + 8, size ?? anySize, true);
  });
  view.setUint16(BOARDS[board].table.length * 32, 0xebeb);
  return table;
}

export function partData(board, name) {
  if (name === 'partition-table') return tableBytes(board);
  if (name === 'otadata') return new Uint8Array(0x2000).fill(0xff);
  return new Uint8Array(name === 'app' ? 0x5000 : 0x1000).fill(0xe9);
}

export async function boardImages(board) {
  const files = new Map();
  const parts = [];
  for (const { name, offset } of BOARDS[board].parts) {
    const data = partData(board, name);
    const path = `${board}/${name}.bin`;
    files.set(path, data);
    parts.push({ name, path, offset, size: data.length, sha256: await sha256(data) });
  }
  const entry = { chip: CHIP, flashSize: BOARDS[board].imageFlashSize, parts };
  return { manifest: { version: 1, revision: 'test', boards: { [board]: entry } }, read: async (p) => files.get(p) };
}
