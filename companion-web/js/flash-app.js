import { ESPLoader, Transport } from '../vendor/esptool-js-0.8.1/bundle.js';
import { flashBoard } from './flash.js';
import { BOARDS, loadImages, Refused } from './images.js';

// The ESP32-S3's own serial port, which is what download mode shows.
const PORT_FILTER = { usbVendorId: 0x303a, usbProductId: 0x1001 };

const $ = (id) => document.getElementById(id);
/** `kind` is how it looks: `info` for progress, `ok` or `error`. */
const say = (text, kind = 'info') => {
  $('message').textContent = text;
  $('message').className = kind;
};

let images = null;
let busy = false;

const board = () => document.querySelector('input[name="board"]:checked')?.value ?? null;

function ready() {
  const chosen = board();
  const confirmed = chosen !== 'key-unit' || $('safe').checked;
  $('flash').disabled = busy || !images || !confirmed;
}

async function get(path) {
  const response = await fetch(new URL(path, new URL('../images/', import.meta.url)), { cache: 'no-store' });
  if (!response.ok) throw new Error(`${path}: ${response.status}`);
  return response;
}

// Loaded and checked before the click: the port can only be asked for right
// after one.
async function load() {
  const chosen = board();
  images = null;
  $('safe').checked = false;
  for (const name of Object.keys(BOARDS)) $(`steps-${name}`).hidden = name !== chosen;
  ready();
  say('Loading…');
  try {
    const manifest = await (await get('manifest.json')).json();
    const loaded = await loadImages(manifest, chosen, async (path) => new Uint8Array(await (await get(path)).arrayBuffer()));
    if (board() !== chosen) return;
    images = loaded;
    $('revision').textContent = `Version ${manifest.revision}`;
    say('');
  } catch (error) {
    if (board() === chosen) say(error instanceof Refused ? error.message : 'Could not load the firmware.', 'error');
  }
  ready();
}

async function flash() {
  const chosen = board();
  const parts = images;
  let port;
  try {
    port = await navigator.serial.requestPort({ filters: [PORT_FILTER] });
  } catch {
    return; // Nothing picked.
  }
  busy = true;
  $('choose').disabled = true;
  ready();
  say('Checking the board…');
  const transport = new Transport(port, false);
  try {
    const loader = new ESPLoader({ transport, baudrate: 115200 });
    await flashBoard(loader, chosen, parts, {
      onProgress: (done) => say(`Flashing… ${Math.floor(100 * done)}%. Don’t unplug.`),
    });
    say('Done. Press RESET.', 'ok');
  } catch (error) {
    console.error(error);
    say(error instanceof Refused
      ? `${error.message} Nothing was written.`
      : 'Failed. Put the board in download mode again and retry.', 'error');
  } finally {
    await transport.disconnect().catch(() => {});
    busy = false;
    $('choose').disabled = false;
    // Asked again for every flash.
    $('safe').checked = false;
    ready();
  }
}

function main() {
  // Another site's frame could trick a click here.
  if (window.top !== window.self) {
    $('flasher').hidden = true;
    say('Open this page in its own tab.', 'error');
    return;
  }
  if (!navigator.serial) {
    $('flasher').hidden = true;
    say('This browser can’t flash. Use Chrome or Edge.', 'error');
    return;
  }
  for (const radio of document.querySelectorAll('input[name="board"]')) {
    radio.checked = false;
    radio.addEventListener('change', load);
  }
  $('safe').addEventListener('change', ready);
  $('flash').addEventListener('click', flash);
  window.addEventListener('beforeunload', (e) => {
    if (busy) e.preventDefault();
  });
}

main();
