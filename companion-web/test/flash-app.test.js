// The flasher page's own script, against a stand-in for the page.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { BOARDS } from '../js/images.js';
import { boardImages } from './boards.js';

const element = () => ({
  checked: false,
  disabled: false,
  hidden: false,
  textContent: '',
  listeners: {},
  addEventListener(type, listener) { this.listeners[type] = listener; },
});

// The ids and their first state are flash.html's.
const html = readFileSync(new URL('../flash.html', import.meta.url), 'utf8');
const ids = new Map([...html.matchAll(/<[^>]*\bid="([^"]+)"[^>]*>/g)].map(([tag, id]) => [
  id, Object.assign(element(), { disabled: /\sdisabled\b/.test(tag), hidden: /\shidden\b/.test(tag) }),
]));
const radios = Object.keys(BOARDS).map((value) => Object.assign(element(), { value }));

const files = new Map();
const manifest = { version: 1, revision: 'test', boards: {} };
for (const board of Object.keys(BOARDS)) {
  const made = await boardImages(board);
  Object.assign(manifest.boards, made.manifest.boards);
  for (const { path } of made.manifest.boards[board].parts) files.set(path, await made.read(path));
}

globalThis.document = {
  getElementById: (id) => ids.get(id),
  querySelector: () => radios.find((r) => r.checked) ?? null,
  querySelectorAll: () => radios,
};
globalThis.window = { addEventListener() {} };
window.top = window.self = window;
// A port that cannot be opened: each flash fails at once.
const port = { getInfo: () => ({}), open: async () => { throw new Error('no port'); }, close: async () => {} };
Object.defineProperty(globalThis, 'navigator', {
  configurable: true,
  value: { serial: { requestPort: async () => port } },
});
globalThis.fetch = async (url) => {
  const path = url.pathname.split('/images/')[1];
  return path === 'manifest.json' ? Response.json(manifest) : new Response(files.get(path));
};

await import('../js/flash-app.js');

const $ = (id) => ids.get(id);

async function choose(board) {
  for (const radio of radios) radio.checked = radio.value === board;
  radios.find((r) => r.checked).listeners.change();
  while ($('message').textContent === 'Loading…') await new Promise((r) => { setImmediate(r); });
  assert.equal($('message').textContent, '');
}

function confirm(checked) {
  $('safe').checked = checked;
  $('safe').listeners.change();
}

test('the key unit is not flashed before 5V off is confirmed', async (t) => {
  t.mock.method(console, 'log', () => {});
  t.mock.method(console, 'error', () => {});
  assert.equal($('flash').disabled, true);

  await choose('dongle');
  assert.equal($('flash').disabled, false);

  await choose('key-unit');
  assert.equal($('flash').disabled, true);
  confirm(true);
  assert.equal($('flash').disabled, false);
  confirm(false);
  assert.equal($('flash').disabled, true);

  // A confirmation does not outlast a change of board.
  confirm(true);
  await choose('dongle');
  await choose('key-unit');
  assert.equal($('safe').checked, false);
  assert.equal($('flash').disabled, true);

  // Nor a flash.
  confirm(true);
  await $('flash').listeners.click();
  assert.match($('message').textContent, /^Failed/);
  assert.equal($('message').className, 'error');
  assert.equal($('safe').checked, false);
  assert.equal($('flash').disabled, true);
});
