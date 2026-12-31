// Against the vectors bridge-core writes, so that the Rust and JavaScript
// codecs cannot drift apart unnoticed.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import {
  Inbox, MAX_LEN, Op, Status, decodeAnswer, decodeRequest, encodeAnswer, encodeRequest, toReports,
} from '../js/protocol.js';

const bytes = (hex) => Uint8Array.from(hex === '-' ? [] : Buffer.from(hex, 'hex'));

const vectors = readFileSync(new URL('../../bridge-core/tests/vectors/companion.txt', import.meta.url), 'utf8')
  .split('\n')
  .filter((line) => line && !line.startsWith('#'))
  .map((line) => {
    const [kind, name, message, ...rest] = line.split(' ');
    return { kind, name, message: bytes(message), rest };
  });
const of = (kind) => vectors.filter((v) => v.kind === kind);

const wifi = (ssid, password) => ({ op: Op.SetWifi, ssid, password });
const requests = {
  'get-info': { op: Op.GetInfo },
  'set-brightness': { op: Op.SetBrightness, percent: 70 },
  'set-brightness-automatic': { op: Op.SetBrightness, percent: 0 },
  'set-screen-off': { op: Op.SetScreenOff, seconds: 300 },
  'approval-on': { op: Op.ApprovalOn },
  'range-lock-on': { op: Op.RangeLockOn },
  'set-wifi': wifi('Home net', 'correct horse'),
  'set-wifi-open': wifi('Cafe', ''),
  'set-wifi-longest': wifi('n'.repeat(32), 'p'.repeat(63)),
  'clear-wifi': { op: Op.ClearWifi },
  'approval-off': { op: Op.ApprovalOff },
  'range-lock-off': { op: Op.RangeLockOff },
};

const unknown = {
  approval: false, rangeLock: false, wifiSet: false, batteryPercent: null,
  rssiDbm: null, brightness: 0, screenOffS: 0, version: '',
};
const info = (id, changes) => ({ id, op: Op.GetInfo, status: Status.Ok, info: { ...unknown, ...changes } });
const answers = {
  info: info(0x1234, {
    approval: true, rangeLock: true, wifiSet: true, batteryPercent: 83,
    rssiDbm: -61, screenOffS: 30, version: '0.1.0 abc1234',
  }),
  'info-unknown': info(2, {}),
  'info-longest': info(3, { version: 'v'.repeat(32) }),
  ...Object.fromEntries(Object.entries(Status).map(([name, status]) => [
    `status-${name.toLowerCase()}`,
    { id: 0x1234, op: Op.ApprovalOn, status, info: null },
  ])),
};

function carried(reports) {
  const inbox = new Inbox();
  const got = reports.map((r) => inbox.push(r));
  assert.ok(got.slice(0, -1).every((m) => m === null));
  return got.at(-1);
}

test('there is a case here for every vector, and no other', () => {
  const names = (kind) => of(kind).map((v) => v.name).sort();
  assert.deepEqual(names('request'), Object.keys(requests).sort());
  assert.deepEqual(names('answer'), Object.keys(answers).sort());
  assert.ok(of('malformed').length > 0);
  assert.equal(vectors.length, of('request').length + of('answer').length + of('malformed').length);
});

for (const { name, message, rest } of of('request')) {
  test(`request ${name}`, () => {
    assert.deepEqual(encodeRequest(0x1234, requests[name]), message);
    assert.deepEqual(toReports(message), rest.map(bytes));
    assert.deepEqual(carried(rest.map(bytes)), message);
    assert.deepEqual(decodeRequest(message), { id: 0x1234, request: requests[name] });
  });
}

for (const { name, message, rest } of of('answer')) {
  test(`answer ${name}`, () => {
    assert.deepEqual(decodeAnswer(message), answers[name]);
    assert.deepEqual(encodeAnswer(answers[name]), message);
    assert.deepEqual(toReports(message), rest.map(bytes));
    assert.deepEqual(carried(rest.map(bytes)), message);
  });
}

for (const { name, message, rest } of of('malformed')) {
  test(`malformed ${name}`, () => {
    const [, hi = 0, lo = 0, op = 0] = message.length >= 4 ? message : [];
    assert.deepEqual(decodeRequest(message), { id: (hi << 8) | lo, op, status: Number(rest[0]) });
  });
}

test('what the device would refuse is not sent', () => {
  for (const request of [
    wifi('', ''), wifi('n'.repeat(33), ''), wifi('a', '1234567'), wifi('a', 'p'.repeat(64)),
    wifi('a\n', ''), wifi('café', ''), wifi('a', 'pässword'),
    { op: Op.SetBrightness, percent: 101 }, { op: Op.SetScreenOff, seconds: 65536 }, { op: 0x7f },
  ]) {
    assert.throws(() => encodeRequest(1, request), RangeError, JSON.stringify(request));
  }
});

test('answers that cannot be read are ignored', () => {
  for (const hex of [
    '', '01123410', '0212341000', '011234100b', '011234100000',
    '0112340100', '01123401000753c300001e', '01123401000753c300001e01', '01123401000753c300001e0000', '01123401000753c300001e01ff',
  ]) {
    assert.equal(decodeAnswer(bytes(hex || '-')), null, hex);
  }
});

test('the newest message wins, and strays are ignored', () => {
  const long = toReports(encodeRequest(1, requests['set-wifi-longest']));
  const short = toReports(encodeRequest(2, { op: Op.GetInfo }));
  const inbox = new Inbox();
  assert.equal(inbox.push(long[0]), null);
  assert.equal(decodeRequest(inbox.push(short[0])).id, 2);
  assert.equal(inbox.push(long[1]), null);

  for (const [at, value] of [[0, 1], [4, 0xc0], [6, MAX_LEN + 1]]) {
    const report = short[0].slice();
    report[at] = value;
    assert.equal(new Inbox().push(report), null, `byte ${at}`);
  }
  const wrongSequence = long[1].slice();
  wrongSequence[4] = 1;
  inbox.push(long[0]);
  assert.equal(inbox.push(wrongSequence), null);
  assert.equal(inbox.push(long[1]), null);
});
