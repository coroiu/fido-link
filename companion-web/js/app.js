import { createClient, NoAnswer } from './client.js';
import * as hid from './hid.js';
import { createMock, demoMode } from './mock.js';
import { Op, Status, validWifi } from './protocol.js';

// The key unit menu's choices.
const BRIGHTNESS = [[0, 'Auto'], [10, '10%'], [30, '30%'], [50, '50%'], [70, '70%'], [100, '100%']];
const SCREEN_OFF = [[15, '15 seconds'], [30, '30 seconds'], [60, '1 minute'], [300, '5 minutes']];
const REFRESH_MS = 10000;

const TEXT = {
  [Status.Ok]: 'Saved.',
  [Status.Denied]: 'Denied on the key unit. Wait 30 seconds to try again.',
  [Status.TimedOut]: 'Not confirmed in time. Wait 30 seconds to try again.',
  [Status.Interrupted]: 'Interrupted by the key unit. Try again.',
  [Status.Busy]: 'The key unit is busy. Try again shortly.',
  [Status.NotAllowed]: 'Only the key unit menu can do that.',
  [Status.BadRequest]: 'The key unit did not accept that.',
  [Status.Unsupported]: 'Update the key unit.',
  [Status.StoreFailed]: 'The key unit could not save it.',
  [Status.NoKeyUnit]: 'Can’t reach the key unit. Press a button on it to wake it.',
};
const NO_ANSWER = 'No answer. Update the key unit.';
const LOST = 'Lost the dongle. Plug it in and connect again.';

const $ = (id) => document.getElementById(id);

let client = null;
let device = null;
let timer = null;
/** Whether the message on screen is about the connection, so a good refresh clears it. */
let stale = false;

/** `kind` is how it looks: `info` for progress, `ok` or `error`. */
function say(text, kind = 'info', fromRefresh = false) {
  $('message').textContent = text;
  $('message').className = kind;
  stale = fromRefresh;
}

const fail = (text) => say(text, 'error');

function fill(select, choices) {
  select.replaceChildren(...choices.map(([value, label]) => new Option(label, value)));
}

function show(info) {
  $('device').hidden = false;
  $('version').textContent = info.version || 'Unknown';
  $('battery').textContent = info.batteryPercent === null ? 'Unknown' : `${info.batteryPercent}%`;
  $('signal').textContent = info.rssiDbm === null ? 'Unknown' : `${info.rssiDbm} dBm`;
  $('brightness').value = String(info.brightness);
  $('screen-off').value = String(info.screenOffS);
  for (const [name, on] of [['approval', info.approval], ['range-lock', info.rangeLock]]) {
    $(name).textContent = on ? 'On' : 'Off';
    $(name).className = on ? '' : 'off';
    $(`${name}-on`).hidden = on;
  }
  $('wifi').textContent = info.wifiSet ? 'Set' : 'Not set';
  $('wifi').className = info.wifiSet ? '' : 'off';
}

const failure = (error) => (error instanceof NoAnswer ? NO_ANSWER : LOST);

async function refresh() {
  const current = client;
  try {
    const answer = await current.request({ op: Op.GetInfo });
    if (current !== client) return;
    if (answer.status !== Status.Ok) return say(TEXT[answer.status], 'error', true);
    show(answer.info);
    if (stale) say('');
  } catch (error) {
    if (current === client) say(failure(error), 'error', true);
  }
}

/** Sends a change, shows how it went and returns the answer's status. */
async function change(request) {
  const current = client;
  $('controls').disabled = true;
  say('Saving…');
  try {
    const answer = await current.request(request, {
      onAsking: () => say('On the key unit, hold for 3 seconds to confirm.'),
    });
    if (current !== client) return null;
    say(TEXT[answer.status], answer.status === Status.Ok ? 'ok' : 'error');
    return answer.status;
  } catch (error) {
    if (current === client) fail(failure(error));
    return null;
  } finally {
    if (current === client) {
      await refresh();
      $('controls').disabled = false;
    }
  }
}

function start(transport) {
  client = createClient(transport);
  $('start').hidden = true;
  $('controls').disabled = false;
  say('');
  refresh();
  clearInterval(timer);
  timer = setInterval(() => {
    if (!document.hidden && !$('controls').disabled) refresh();
  }, REFRESH_MS);
}

function stop(text) {
  client = null;
  device = null;
  clearInterval(timer);
  $('device').hidden = true;
  $('start').hidden = false;
  $('password').value = '';
  fail(text);
}

async function open(chosen) {
  if (!chosen) return;
  try {
    const transport = await hid.transportFor(chosen);
    device = chosen;
    start(transport);
  } catch {
    fail('Could not open the dongle. Unplug it and try again.');
  }
}

function wire() {
  fill($('brightness'), BRIGHTNESS);
  fill($('screen-off'), SCREEN_OFF);
  $('brightness').addEventListener('change', (e) => {
    change({ op: Op.SetBrightness, percent: Number(e.target.value) });
  });
  $('screen-off').addEventListener('change', (e) => {
    change({ op: Op.SetScreenOff, seconds: Number(e.target.value) });
  });
  $('approval-on').addEventListener('click', () => change({ op: Op.ApprovalOn }));
  $('range-lock-on').addEventListener('click', () => change({ op: Op.RangeLockOn }));
  $('wifi-clear').addEventListener('click', () => change({ op: Op.ClearWifi }));
  $('wifi-form').addEventListener('submit', async (e) => {
    e.preventDefault();
    const ssid = $('ssid').value;
    const password = $('password').value;
    if (!validWifi(ssid, password)) {
      fail('Use plain characters (no accents or emoji). Password: 8 to 63, or empty.');
      return;
    }
    const status = await change({ op: Op.SetWifi, ssid, password });
    if (status === Status.Ok) $('wifi-form').reset();
    if (status === Status.Denied || status === Status.TimedOut) $('password').value = '';
  });
}

async function main() {
  // Another site's frame could trick a click here.
  if (window.top !== window.self) {
    $('start').hidden = true;
    fail('Open this page in its own tab.');
    return;
  }
  wire();

  const mode = demoMode(location);
  if (mode !== null) {
    $('demo').hidden = false;
    start(createMock({ mode }));
    return;
  }

  if (!navigator.hid) {
    fail('This browser can’t use USB devices. Use Chrome or Edge.');
    return;
  }
  $('connect').hidden = false;
  $('connect').addEventListener('click', async () => {
    try {
      await open(await hid.choose(navigator.hid));
    } catch {
      fail('Could not connect.');
    }
  });
  navigator.hid.addEventListener('disconnect', (e) => {
    if (e.device === device) stop(LOST);
  });
  await open(await hid.known(navigator.hid));
}

main();
