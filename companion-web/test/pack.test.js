import assert from 'node:assert/strict';
import {
  mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { BOARDS, NVS } from '../js/images.js';
import { checkBuild, SECRETS, split, writeImages } from '../tools/pack.mjs';
import { partData } from './boards.js';

const root = fileURLToPath(new URL('../..', import.meta.url));

/** An image as `espflash save-image --merge --skip-padding` lays it out. */
function merged(board) {
  const parts = BOARDS[board].parts.filter((p) => p.name !== 'otadata');
  const app = parts.find((p) => p.name === 'app');
  const image = new Uint8Array(app.offset + partData(board, 'app').length).fill(0xff);
  for (const { name, offset } of parts) image.set(partData(board, name), offset);
  return image;
}

test('a build with a secret set is refused, set but empty too', () => {
  checkBuild({}, root);
  for (const name of SECRETS) {
    assert.throws(() => checkBuild({ [name]: '' }, root), new RegExp(name));
  }
});

test('a secret or a default feature in the crates is refused', () => {
  const temp = mkdtempSync(join(tmpdir(), 'pack-test-'));
  const write = (path, text) => {
    mkdirSync(dirname(join(temp, path)), { recursive: true });
    writeFileSync(join(temp, path), text);
  };
  const clean = () => {
    for (const crate of ['dongle', 'key-unit']) {
      write(`${crate}/.cargo/config.toml`, '[env]\nMCU = "esp32s3"\n');
      write(`${crate}/Cargo.toml`, '[features]\ndev = []\n');
    }
  };
  try {
    clean();
    checkBuild({}, temp);
    for (const crate of ['dongle', 'key-unit']) {
      for (const name of SECRETS) {
        clean();
        write(`${crate}/.cargo/config.toml`, `[env]\n${name} = "x"\n`);
        assert.throws(() => checkBuild({}, temp), new RegExp(`${crate}.*${name}`));
      }
      clean();
      write(`${crate}/Cargo.toml`, '[features]\ndefault = ["dev"]\ndev = []\n');
      assert.throws(() => checkBuild({}, temp), /default features/);
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});

test('a merged image is cut into parts that leave nvs out', async () => {
  const out = mkdtempSync(join(tmpdir(), 'pack-test-'));
  try {
    const boards = Object.fromEntries(Object.keys(BOARDS).map((b) => [b, split(b, merged(b))]));
    await writeImages(out, 'test', boards); // checks what it wrote
    const manifest = JSON.parse(readFileSync(join(out, 'images/manifest.json'), 'utf8'));
    for (const [board, { parts }] of Object.entries(manifest.boards)) {
      for (const { name, offset, size } of parts) {
        assert.ok(offset + size <= NVS.offset || offset >= NVS.offset + NVS.size, `${board} ${name}`);
      }
      assert.equal(parts.some((p) => p.name === 'otadata'), board === 'key-unit');
    }
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});

test('data where nvs is stops the packing', () => {
  const image = merged('dongle');
  image[NVS.offset + 5] = 0;
  assert.throws(() => split('dongle', image), /unexpected data/);
});
