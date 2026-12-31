import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import {
  BOARDS, checkBoard, checkManifest, checkPart, checkRanges, loadImages, NVS, parseTable, Refused,
  sha256, TABLE_LEN,
} from '../js/images.js';
import { blankTable, boardImages, tableBytes } from './boards.js';

const refused = (fn, pattern) => assert.throws(fn, (e) => e instanceof Refused && pattern.test(e.message));

test('each board takes its own table, or an erased one', () => {
  checkBoard('dongle', '4MB', tableBytes('dongle'));
  checkBoard('dongle', '8MB', tableBytes('dongle', 0x7f0000));
  checkBoard('dongle', '4MB', blankTable());
  checkBoard('key-unit', '16MB', tableBytes('key-unit'));
  checkBoard('key-unit', '16MB', blankTable());
});

test('the other board is refused', () => {
  refused(() => checkBoard('dongle', '16MB', tableBytes('key-unit')), /This is the key unit/);
  refused(() => checkBoard('key-unit', '4MB', tableBytes('dongle')), /This is the dongle/);
  // Whatever the flash says.
  refused(() => checkBoard('dongle', '4MB', tableBytes('key-unit')), /key unit/);
  refused(() => checkBoard('dongle', '16MB', blankTable()), /flash size is 16MB/);
  refused(() => checkBoard('key-unit', '8MB', blankTable()), /flash size is 8MB/);
  refused(() => checkBoard('key-unit', undefined, tableBytes('key-unit')), /unknown/);
});

test('other tables are refused', () => {
  const moved = tableBytes('key-unit');
  new DataView(moved.buffer).setUint32(4, 0x10000, true); // nvs elsewhere
  refused(() => checkBoard('key-unit', '16MB', moved), /Unknown board/);
  refused(() => checkBoard('key-unit', '16MB', new Uint8Array(TABLE_LEN)), /Unknown board/);
  refused(() => checkBoard('key-unit', '16MB', blankTable().subarray(0, 32)), /Unknown board/);
  assert.equal(parseTable(blankTable()), null);
});

test('the key unit table here is the one in partitions.csv', () => {
  const csv = readFileSync(new URL('../../key-unit/partitions.csv', import.meta.url), 'utf8');
  const rows = csv.split('\n').filter((l) => l.trim() && !l.startsWith('#'))
    .map((l) => l.split(',').map((f) => f.trim()));
  assert.deepEqual(
    rows.map((r) => [Number(r[3]), Number(r[4])]),
    BOARDS['key-unit'].table.map((e) => [e[2], e[3]]),
  );
});

test('no part may touch nvs or another part', () => {
  const at = (offset, size, name = 'x') => ({ name, offset, size });
  checkRanges([at(0, NVS.offset), at(NVS.offset + NVS.size, 1)]);
  refused(() => checkRanges([at(0, NVS.offset + 1)]), /overlaps nvs/); // the sector is erased
  refused(() => checkRanges([at(0, 0x100000)]), /overlaps nvs/); // a merged image
  refused(() => checkRanges([at(NVS.offset, 0x1000)]), /overlaps nvs/);
  refused(() => checkRanges([at(0xe000, 0x2000)]), /overlaps nvs/);
  refused(() => checkRanges([at(0x10000, 0x2000, 'a'), at(0x11000, 1, 'b')]), /b overlaps a/);
  refused(() => checkRanges([at(0x10100, 1)]), /Bad range/); // not on a sector
  refused(() => checkRanges([at(0x10000, 0)]), /Bad range/);
  for (const board of Object.values(BOARDS)) {
    checkRanges(board.parts.map((p) => at(p.offset, p.max, p.name)));
  }
});

test('a good manifest loads, in writing order', async () => {
  for (const board of Object.keys(BOARDS)) {
    const { manifest, read } = await boardImages(board);
    const images = await loadImages(manifest, board, read);
    assert.deepEqual(images.map((i) => i.name), BOARDS[board].parts.map((p) => p.name));
    assert.equal(images.at(-1).name, 'partition-table');
  }
});

test('the manifest does not choose offsets, paths or parts', async () => {
  const { manifest } = await boardImages('key-unit');
  const changed = (change) => {
    const copy = structuredClone(manifest);
    change(copy.boards['key-unit'], copy);
    return () => checkManifest(copy, 'key-unit');
  };
  const app = (e) => e.parts.find((p) => p.name === 'app');
  refused(changed((e) => { app(e).offset = NVS.offset; }), /app/);
  // Clear of nvs and every other part, and still not where the app goes.
  refused(changed((e) => { app(e).offset = 0x30000; }), /app/);
  refused(changed((e) => { app(e).size = 0x600001; }), /app/);
  refused(changed((e) => { app(e).path = 'https://example.org/app.bin'; }), /app/);
  refused(changed((e) => { app(e).path = 'dongle/app.bin'; }), /app/);
  refused(changed((e) => { delete app(e).sha256; }), /app/);
  refused(changed((e) => e.parts.pop()), /wrong parts/);
  refused(changed((e) => e.parts.push({ name: 'nvs', offset: NVS.offset, size: NVS.size })), /wrong parts/);
  refused(changed((e) => { e.parts[0] = app(e); }), /bootloader|app/);
  refused(changed((e) => { e.flashSize = '8MB'; }), /Bad manifest/);
  refused(changed((e) => { e.chip = 'ESP32'; }), /Bad manifest/);
  refused(changed((e, m) => { m.version = 2; }), /version/);
  refused(() => checkManifest({ version: 1, boards: {} }, 'dongle'), /Bad manifest/);
});

test('the bytes must be what the manifest and the board say', async () => {
  const check = async (board, name, data, hashOf = data) => {
    const part = { name, size: data.length, sha256: await sha256(hashOf) };
    return checkPart(board, part, data);
  };
  const app = Uint8Array.of(0xe9, 1, 2);
  await check('dongle', 'app', app);
  await assert.rejects(check('dongle', 'app', app, Uint8Array.of(0xe9, 1, 3)), Refused);
  await assert.rejects(check('dongle', 'app', Uint8Array.of(0, 1, 2)), Refused);
  await assert.rejects(check('dongle', 'partition-table', tableBytes('key-unit')), Refused);
  await assert.rejects(check('key-unit', 'partition-table', blankTable()), Refused);
  await assert.rejects(check('key-unit', 'otadata', new Uint8Array(0x2000)), Refused);
  await assert.rejects(check('key-unit', 'otadata', new Uint8Array(0x3000).fill(0xff)), Refused);
});

test('the checked-in esptool-js is the recorded one', () => {
  const at = (name) => new URL(`../vendor/esptool-js-0.8.1/${name}`, import.meta.url);
  const hash = createHash('sha256').update(readFileSync(at('bundle.js'))).digest('hex');
  assert.ok(readFileSync(at('SOURCE.txt'), 'utf8').includes(hash));
});

test('the pages load nothing from elsewhere', () => {
  for (const name of ['index.html', 'flash.html']) {
    const html = readFileSync(new URL(`../${name}`, import.meta.url), 'utf8');
    assert.match(html, /http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'self';/);
    // Only the flasher fetches, and only from its own site.
    const connect = html.match(/connect-src ([^;"]*)/)?.[1];
    assert.equal(connect, name === 'flash.html' ? "'self'" : undefined);
    // Relative only: the site is served under /fido-link/.
    for (const [, url] of html.matchAll(/(?:src|href)="([^"]*)"/g)) {
      assert.match(url, /^(\.\/|data:)/, url);
    }
  }
});
