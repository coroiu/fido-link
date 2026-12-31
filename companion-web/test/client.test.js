import assert from 'node:assert/strict';
import { test } from 'node:test';

import { createClient, NoAnswer } from '../js/client.js';
import { choose, FILTER, known, transportFor } from '../js/hid.js';
import { createMock, demoMode } from '../js/mock.js';
import { Op, Status, encodeAnswer, toReports } from '../js/protocol.js';

const connect = (options) => {
  const mock = createMock({ holdMs: 5, ...options });
  return { mock, client: createClient(mock, { answerTimeoutMs: 50, askingTimeoutMs: 100 }) };
};

test('settings are read and set', async () => {
  const { client } = connect();
  assert.equal((await client.request({ op: Op.SetBrightness, percent: 50 })).status, Status.Ok);
  assert.equal((await client.request({ op: Op.SetScreenOff, seconds: 7 })).status, Status.BadRequest);
  const { info } = await client.request({ op: Op.GetInfo });
  assert.equal(info.brightness, 50);
  assert.equal(info.screenOffS, 30);
});

test('a confirmed change asks first', async () => {
  const { client } = connect();
  let asked = 0;
  const answer = await client.request(
    { op: Op.SetWifi, ssid: 'n'.repeat(32), password: 'p'.repeat(63) },
    { onAsking: () => asked++ },
  );
  assert.equal(answer.status, Status.Ok);
  assert.equal(asked, 1);
  assert.equal((await client.request({ op: Op.GetInfo })).info.wifiSet, true);
});

test('a question is waited for longer than an answer', async () => {
  const { client } = connect({ holdMs: 75 }); // between the 50 and the 100
  assert.equal((await client.request({ op: Op.ApprovalOn })).status, Status.Ok);
});

test('the demo is only for this computer', () => {
  const at = (hostname, search) => demoMode({ hostname, search });
  for (const host of ['localhost', '127.0.0.1']) {
    assert.equal(at(host, '?mock'), 'allow');
    assert.equal(at(host, '?mock=deny'), 'deny');
    assert.equal(at(host, ''), null);
  }
  for (const host of ['coroiu.github.io', 'localhost.example.com', '127.0.0.1.example.com', '']) {
    assert.equal(at(host, '?mock'), null, host);
  }
});

test('a refused change changes nothing', async () => {
  for (const [mode, status] of [['deny', Status.Denied], ['timeout', Status.TimedOut]]) {
    const { client, mock } = connect({ mode });
    assert.equal((await client.request({ op: Op.ApprovalOn })).status, status);
    assert.equal(mock.info.approval, false);
  }
});

test('what only the key unit may do is not allowed', async () => {
  const { client } = connect();
  for (const op of [Op.ApprovalOff, Op.RangeLockOff]) {
    assert.equal((await client.request({ op })).status, Status.NotAllowed);
  }
});

test('no key unit, and a key unit that says nothing', async () => {
  const offline = connect({ mode: 'offline' });
  assert.equal((await offline.client.request({ op: Op.GetInfo })).status, Status.NoKeyUnit);
  const old = connect({ mode: 'old' });
  await assert.rejects(old.client.request({ op: Op.GetInfo }), NoAnswer);
  // And the next request still goes out.
  await assert.rejects(old.client.request({ op: Op.GetInfo }), NoAnswer);
});

test('one request is in flight, and only its answer counts', async () => {
  const sent = [];
  const transport = { send: async (report) => sent.push(report) };
  const client = createClient(transport, { answerTimeoutMs: 200 });
  const reply = (id, op, status) => toReports(encodeAnswer({ id, op, status }))
    .forEach((r) => transport.onreport(r));
  const tick = () => new Promise((resolve) => setImmediate(resolve));
  const first = client.request({ op: Op.ApprovalOn });
  const second = client.request({ op: Op.ClearWifi });
  await tick();
  assert.equal(sent.length, 1);
  const id = (sent[0][8] << 8) | sent[0][9];
  reply((id + 7) & 0xffff, Op.ApprovalOn, Status.Denied); // another tab's
  reply(id, Op.RangeLockOn, Status.Denied);
  reply(id, Op.ApprovalOn, Status.Ok);
  assert.equal((await first).status, Status.Ok);
  await tick();
  assert.equal(sent.length, 2);
  reply((id + 1) & 0xffff, Op.ClearWifi, Status.Busy);
  assert.equal((await second).status, Status.Busy);
});

test('a failed send is reported', async () => {
  const client = createClient({ send: async () => { throw new Error('gone'); } }, { answerTimeoutMs: 10 });
  await assert.rejects(client.request({ op: Op.GetInfo }), /gone/);
});

function fakeDevice(usagePage) {
  return {
    vendorId: FILTER.vendorId,
    productId: FILTER.productId,
    collections: [{ usagePage, usage: 1 }],
    opened: false,
    sent: [],
    async open() { this.opened = true; },
    async sendReport(id, data) { this.sent.push([id, data]); },
  };
}

test('only the vendor interface of the dongle is used', async () => {
  const fido = fakeDevice(0xf1d0);
  const vendor = fakeDevice(FILTER.usagePage);
  const hid = {
    getDevices: async () => [fido, vendor],
    requestDevice: async ({ filters }) => {
      assert.deepEqual(filters, [FILTER]);
      return [];
    },
  };
  assert.equal(await known(hid), vendor);
  assert.equal(await choose(hid), null);

  const transport = await transportFor(vendor);
  const got = [];
  transport.onreport = (r) => got.push(r);
  await transport.send(new Uint8Array(64));
  assert.equal(vendor.sent[0][0], 0);
  vendor.oninputreport({ data: new DataView(new Uint8Array(64).fill(3).buffer) });
  vendor.oninputreport({ data: new DataView(new Uint8Array(8).buffer) });
  assert.deepEqual(got, [new Uint8Array(64).fill(3)]);
});
