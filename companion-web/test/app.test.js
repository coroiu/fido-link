// The settings page's own script, on the mock device and a stand-in page.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const element = () => ({
  value: '',
  textContent: '',
  className: '',
  disabled: false,
  hidden: false,
  listeners: {},
  addEventListener(type, listener) { this.listeners[type] = listener; },
  replaceChildren() {},
  reset() {},
});

const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
const ids = new Map([...html.matchAll(/\bid="([^"]+)"/g)].map(([, id]) => [id, element()]));
const $ = (id) => ids.get(id);

globalThis.Option = class {};
globalThis.document = { getElementById: $, hidden: false };
globalThis.window = {};
window.top = window.self = window;
globalThis.location = { hostname: 'localhost', search: '?mock=deny' };

const until = async (done) => {
  while (!done()) await new Promise((r) => { setTimeout(r, 10); });
};

test('off is not marked as fine, and a failure does not look like a save', async (t) => {
  t.mock.method(globalThis, 'setInterval', () => 0);
  await import('../js/app.js');
  await until(() => $('approval').textContent);
  assert.equal($('approval').className, 'off');
  assert.equal($('range-lock').className, 'off');
  assert.equal($('wifi').className, 'off');

  $('brightness').listeners.change({ target: { value: '50' } });
  await until(() => $('message').textContent === 'Saved.');
  assert.equal($('message').className, 'ok');
  await until(() => !$('controls').disabled);

  $('wifi-form').listeners.submit({ preventDefault() {} });
  await until(() => $('message').textContent.startsWith('Use plain'));
  assert.equal($('message').className, 'error');

  // The mock denies the question after its hold.
  $('approval-on').listeners.click();
  await until(() => $('message').textContent.startsWith('Denied'));
  assert.equal($('message').className, 'error');
});
