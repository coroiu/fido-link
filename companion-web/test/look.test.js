import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { font, glyphs, OUTPUT, SOURCE } from '../tools/font.mjs';

const read = (path) => readFileSync(new URL(path, import.meta.url), 'utf8');

test('the font is the device\u2019s own', () => {
  const source = readFileSync(SOURCE, 'utf8');
  assert.equal(glyphs(source).get('a'), '25755');
  // Run `node companion-web/tools/font.mjs` after changing `glyph`.
  assert.ok(font(source).equals(readFileSync(OUTPUT)));
});

test('the font has every character the pages say in it', () => {
  const known = glyphs(readFileSync(SOURCE, 'utf8'));
  for (const name of ['../index.html', '../flash.html']) {
    // Sentences (`.hint`, lists) are set in the system's monospace.
    const text = read(name)
      .replace(/<(ol|noscript|code)[\s\S]*?<\/\1>/g, '')
      .replace(/<p class="hint"[\s\S]*?<\/p>/g, '')
      .replace(/<[^>]*>/g, '')
      .replace(/\s+/g, ' ');
    assert.deepEqual([...text].filter((c) => !known.has(c)), [], name);
  }
});

test('the style loads nothing from elsewhere', () => {
  const css = read('../style.css');
  for (const [, url] of css.matchAll(/url\("([^"]*)"\)/g)) assert.match(url, /^(\.\/|data:)/);
  assert.doesNotMatch(css, /@import/);
});

test('the inks are the device\u2019s', () => {
  const rgb = [...readFileSync(SOURCE, 'utf8').matchAll(/Ink::(\w+) => \(0x(\w\w), 0x(\w\w), 0x(\w\w)\)/g)];
  const inks = new Map(rgb.map(([, name, r, g, b]) => [name.toLowerCase(), `#${r}${g}${b}`]));
  const used = [...read('../style.css').matchAll(/--([a-z]+): (#[0-9a-f]{6})/g)];
  assert.ok(used.length > 8);
  for (const [, name, value] of used) assert.equal(value, inks.get(name), name);
});

test('the WiFi password is not shown', () => {
  assert.match(read('../index.html'), /<input id="password"[^>]*class="secret"/);
  assert.match(read('../style.css'), /^\.secret \{[^}]*-webkit-text-security: disc;/m);
});

test('a ticked box shows in forced colours', () => {
  const forced = read('../style.css').split('@media (forced-colors: active)')[1];
  assert.match(forced, /input\[type="checkbox"\][^{]*\{ appearance: auto; \}/);
});

test('errors, success and what is off each have their own look', () => {
  const css = read('../style.css');
  assert.match(css, /#message\.error:not\(:empty\) \{ background: var\(--bad\);/);
  assert.match(css, /#message\.ok:not\(:empty\) \{ color: var\(--ok\); \}/);
  assert.match(css, /strong\.off \{ color: var\(--metal\); \}/);
  assert.match(css, /\.note \{[^}]*background: var\(--gold\);/);
});
