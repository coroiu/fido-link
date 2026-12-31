import assert from 'node:assert/strict';
import { test } from 'node:test';

import { flashBoard } from '../js/flash.js';
import { loadImages, NVS, Refused, TABLE_LEN, TABLE_OFFSET } from '../js/images.js';
import { blankTable, boardImages, tableBytes } from './boards.js';

/** Stands in for esptool-js's ESPLoader and records what it is asked. */
function fakeLoader({ flashSize, table, chip = 'ESP32-S3', locked = false }) {
  const calls = [];
  return {
    calls,
    async main(mode) {
      calls.push(['main', mode]);
      this.chip = { CHIP_NAME: chip };
      this.secureDownloadMode = locked;
    },
    detectFlashSize: async () => flashSize,
    async readFlash(offset, size) {
      calls.push(['read', offset, size]);
      return table;
    },
    async writeFlash(options) {
      calls.push(['write', options]);
      options.fileArray.forEach((f, i) => options.reportProgress(i, f.data.length, f.data.length));
    },
  };
}

const images = async (board) => {
  const { manifest, read } = await boardImages(board);
  return loadImages(manifest, board, read);
};

const writes = (loader) => loader.calls.filter(([name]) => name === 'write').map(([, o]) => o);

test('the right board is written, and only the table is read', async () => {
  for (const [board, flashSize] of [['dongle', '4MB'], ['key-unit', '16MB']]) {
    const loader = fakeLoader({ flashSize, table: tableBytes(board) });
    const progress = [];
    await flashBoard(loader, board, await images(board), { onProgress: (p) => progress.push(p) });
    assert.deepEqual(loader.calls[0], ['main', 'no_reset']);
    assert.deepEqual(loader.calls.filter(([n]) => n === 'read'), [['read', TABLE_OFFSET, TABLE_LEN]]);
    const [options] = writes(loader);
    assert.equal(options.eraseAll, false);
    assert.deepEqual([options.flashMode, options.flashFreq, options.flashSize], ['keep', 'keep', 'keep']);
    for (const { address, data } of options.fileArray) {
      assert.ok(address + data.length <= NVS.offset || address >= NVS.offset + NVS.size);
    }
    assert.equal(progress.at(-1), 1);
  }
});

test('nothing is written to the wrong board', async () => {
  const cases = [
    ['dongle', { flashSize: '16MB', table: tableBytes('key-unit') }],
    ['key-unit', { flashSize: '4MB', table: tableBytes('dongle') }],
    ['key-unit', { flashSize: '4MB', table: blankTable() }],
    ['key-unit', { flashSize: '16MB', table: new Uint8Array(TABLE_LEN) }],
    ['key-unit', { flashSize: '16MB', table: tableBytes('key-unit'), chip: 'ESP32-C3' }],
    ['key-unit', { flashSize: '16MB', table: tableBytes('key-unit'), locked: true }],
  ];
  for (const [board, state] of cases) {
    const loader = fakeLoader(state);
    await assert.rejects(flashBoard(loader, board, await images(board)), Refused);
    assert.equal(writes(loader).length, 0);
  }
});

test('images over nvs are refused before the board is touched', async () => {
  const loader = fakeLoader({ flashSize: '4MB', table: tableBytes('dongle') });
  const merged = [{ name: 'merged', offset: 0, data: new Uint8Array(0x20000) }];
  await assert.rejects(flashBoard(loader, 'dongle', merged), /overlaps nvs/);
  assert.equal(loader.calls.length, 0);
});
