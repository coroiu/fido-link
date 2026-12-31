// A dongle and key unit that exist only in the page, for tests and for `?mock`
// on localhost.
// It answers as the ADR says the real ones will; it enforces nothing real.
//
// Modes: `allow` (default), `deny`, `timeout` (the question), `offline` (no key
// unit), `old` (firmware that does not answer).

import { Inbox, Op, Status, decodeRequest, encodeAnswer, toReports } from './protocol.js';

/**
 * The demo's mode if the URL asks for it, else `null`. Only on this computer:
 * on a public site the demo could pass for a real change.
 */
export function demoMode({ hostname, search }) {
  if (hostname !== 'localhost' && hostname !== '127.0.0.1') return null;
  const mode = new URLSearchParams(search).get('mock');
  return mode === null ? null : mode || 'allow';
}

const BRIGHTNESS = [0, 10, 30, 50, 70, 100];
const SCREEN_OFF = [15, 30, 60, 300];

export function createMock({ mode = 'allow', holdMs = 2000 } = {}) {
  const inbox = new Inbox();
  const info = {
    approval: false,
    rangeLock: false,
    wifiSet: false,
    batteryPercent: 83,
    rssiDbm: -61,
    brightness: 0,
    screenOffS: 30,
    version: '0.1.0 demo',
  };
  let asking = false;

  const transport = {
    onreport: null,
    info,
    async send(report) {
      const message = inbox.push(report);
      if (message) handle(decodeRequest(message));
    },
  };

  function answer(id, op, status, body) {
    const reports = toReports(encodeAnswer({ id, op, status, info: body }));
    setTimeout(() => reports.forEach((r) => transport.onreport?.(r)), 0);
  }

  function ask(id, op, apply) {
    asking = true;
    answer(id, op, Status.Asking);
    setTimeout(() => {
      asking = false;
      if (mode === 'deny') return answer(id, op, Status.Denied);
      if (mode === 'timeout') return answer(id, op, Status.TimedOut);
      apply();
      answer(id, op, Status.Ok);
    }, holdMs);
  }

  function handle({ id, op: refusedOp, status, request }) {
    if (mode === 'old') return;
    const op = request?.op ?? refusedOp;
    if (mode === 'offline') return answer(id, op, Status.NoKeyUnit);
    if (!request) return answer(id, op, status);
    if (asking) return answer(id, op, Status.Busy);
    const set = (ok, apply) => {
      if (ok) apply();
      answer(id, op, ok ? Status.Ok : Status.BadRequest);
    };
    switch (op) {
      case Op.GetInfo:
        return answer(id, op, Status.Ok, info);
      case Op.SetBrightness:
        return set(BRIGHTNESS.includes(request.percent), () => { info.brightness = request.percent; });
      case Op.SetScreenOff:
        return set(SCREEN_OFF.includes(request.seconds), () => { info.screenOffS = request.seconds; });
      case Op.ApprovalOn:
        return ask(id, op, () => { info.approval = true; });
      case Op.RangeLockOn:
        return ask(id, op, () => { info.rangeLock = true; });
      case Op.SetWifi:
        return ask(id, op, () => { info.wifiSet = true; });
      case Op.ClearWifi:
        return ask(id, op, () => { info.wifiSet = false; });
      default:
        return answer(id, op, Status.NotAllowed);
    }
  }

  return transport;
}
