// Puts the site together: the pages, and the release images as separate parts
// with their manifest. Run after `cargo build --release --locked` (no
// `--features`) in dongle/ and key-unit/. Needs espflash. Flashes nothing.
//
//   node companion-web/tools/pack.mjs [out-dir]     (default: _site)
//   node companion-web/tools/pack.mjs --check       only `checkBuild`

import { execFileSync } from 'node:child_process';
import {
  cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

import {
  BOARDS, CHIP, loadImages, sha256, TABLE_LEN, TABLE_OFFSET,
} from '../js/images.js';

/** Compiled into the images when set, release builds too. They are public. */
export const SECRETS = ['WIFI_SSID', 'WIFI_PASS', 'LOG_ADDR', 'DEV_UPDATE_PUBKEY'];
const SITE = ['index.html', 'flash.html', 'style.css', 'art', 'js', 'vendor'];
const CRATES = ['dongle', 'key-unit'];

/** Throws if anything would build a secret or a development feature in. */
export function checkBuild(env, root) {
  // Set but empty counts: `option_env!` sees it.
  const set = SECRETS.filter((name) => env[name] !== undefined);
  if (set.length) throw new Error(`unset ${set.join(', ')} and build again`);
  for (const crate of CRATES) {
    const config = readFileSync(join(root, crate, '.cargo/config.toml'), 'utf8');
    const named = SECRETS.filter((name) => config.includes(name));
    if (named.length) throw new Error(`${crate}/.cargo/config.toml sets ${named.join(', ')}`);
    if (/^\s*default\s*=/m.test(readFileSync(join(root, crate, 'Cargo.toml'), 'utf8'))) {
      throw new Error(`${crate} has default features`);
    }
  }
}

/** Cuts a merged image into the board's parts. The merged image is not kept. */
export function split(board, merged) {
  const layout = BOARDS[board];
  const at = (name) => layout.parts.find((p) => p.name === name).offset;
  const app = at('app');
  const erased = (from, to) => merged.subarray(from, to).every((b) => b === 0xff);
  // Everything left out must be erased flash, `nvs` above all.
  if (merged.length <= app || !erased(TABLE_OFFSET + TABLE_LEN, app)) {
    throw new Error(`${board}: unexpected data between the parts`);
  }
  let end = TABLE_OFFSET;
  while (end > 0 && merged[end - 1] === 0xff) end--;
  const parts = {
    // Images are a multiple of 16 bytes long, and may end in 0xff.
    bootloader: merged.subarray(0, Math.ceil(end / 16) * 16),
    'partition-table': merged.subarray(TABLE_OFFSET, TABLE_OFFSET + TABLE_LEN),
    app: merged.subarray(app),
    otadata: new Uint8Array(0x2000).fill(0xff),
  };
  return layout.parts.map(({ name, offset }) => ({ name, offset, data: parts[name] }));
}

/** Writes `images/` from the parts of each board, and checks what it wrote. */
export async function writeImages(out, revision, boards) {
  const images = join(out, 'images');
  const manifest = { version: 1, revision, boards: {} };
  for (const [board, parts] of Object.entries(boards)) {
    mkdirSync(join(images, board), { recursive: true });
    manifest.boards[board] = {
      chip: CHIP,
      flashSize: BOARDS[board].imageFlashSize,
      parts: await Promise.all(parts.map(async ({ name, offset, data }) => {
        const path = `${board}/${name}.bin`;
        writeFileSync(join(images, path), data);
        return { name, path, offset, size: data.length, sha256: await sha256(data) };
      })),
    };
  }
  writeFileSync(join(images, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`);
  for (const board of Object.keys(BOARDS)) {
    await loadImages(manifest, board, async (path) => new Uint8Array(readFileSync(join(images, path))));
  }
}

function merge(root, board) {
  const temp = mkdtempSync(join(tmpdir(), 'pack-'));
  const out = join(temp, 'merged.bin');
  // The same as `espflash flash` writes for each (dongle/tools/flash.sh,
  // key-unit/.cargo/config.toml).
  const args = ['save-image', '--chip', 'esp32s3', '--merge', '--skip-padding',
    '--flash-size', BOARDS[board].imageFlashSize.toLowerCase()];
  let elf = 'target/xtensa-esp32s3-none-elf/release/dongle';
  if (board === 'key-unit') {
    elf = 'target/xtensa-esp32s3-espidf/release/key-unit';
    args.push('--partition-table', 'partitions.csv',
      '--bootloader', 'target/xtensa-esp32s3-espidf/release/bootloader.bin');
  }
  try {
    execFileSync('espflash', [...args, elf, out], { cwd: join(root, board), stdio: 'inherit' });
    return new Uint8Array(readFileSync(out));
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}

async function main() {
  const web = resolve(import.meta.dirname, '..');
  const root = resolve(web, '..');
  const out = resolve(process.argv[2] ?? join(root, '_site'));
  checkBuild(process.env, root);
  if (process.argv[2] === '--check') return;
  const boards = Object.fromEntries(Object.keys(BOARDS).map((b) => [b, split(b, merge(root, b))]));
  const revision = execFileSync('git', ['rev-parse', '--short=8', 'HEAD'], { cwd: root }).toString().trim();
  rmSync(join(out, 'images'), { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  for (const entry of SITE) cpSync(join(web, entry), join(out, entry), { recursive: true });
  await writeImages(out, revision, boards);
  console.log(`site in ${out}, revision ${revision}`);
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) await main();
