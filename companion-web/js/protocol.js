// The companion channel's bytes. The same format as
// bridge-core/src/companion, and tested against its vectors.
//
// request: version, ID (2, big endian), operation, body
// answer:  version, ID, operation, status, body

export const VERSION = 1;
export const REPORT_LEN = 64;
const INIT_DATA_LEN = REPORT_LEN - 7;
const CONT_DATA_LEN = REPORT_LEN - 5;
export const MAX_LEN = INIT_DATA_LEN + CONT_DATA_LEN;
const CHANNEL = [0x43, 0x4f, 0x4e, 0x46]; // "CONF"
const INIT_FLAG = 0x80;
const COMMAND = 0x41;

export const MAX_SSID_LEN = 32;
export const MIN_PASSWORD_LEN = 8;
export const MAX_PASSWORD_LEN = 63;
export const MAX_VERSION_LEN = 32;

export const Op = Object.freeze({
  GetInfo: 0x01,
  SetBrightness: 0x02,
  SetScreenOff: 0x03,
  ApprovalOn: 0x10,
  RangeLockOn: 0x11,
  SetWifi: 0x12,
  ClearWifi: 0x13,
  ApprovalOff: 0x20,
  RangeLockOff: 0x21,
});

export const Status = Object.freeze({
  Ok: 0,
  Asking: 1,
  Denied: 2,
  TimedOut: 3,
  Interrupted: 4,
  Busy: 5,
  NotAllowed: 6,
  BadRequest: 7,
  Unsupported: 8,
  StoreFailed: 9,
  NoKeyUnit: 10,
});

const FLAG_APPROVAL = 1;
const FLAG_RANGE_LOCK = 2;
const FLAG_WIFI = 4;
const NO_BATTERY = 0xff;
const NO_RSSI = 127;

const printable = (text) => /^[\x20-\x7e]*$/.test(text);

/** Whether the key unit can store and show this network. */
export function validWifi(ssid, password) {
  return ssid.length >= 1 && ssid.length <= MAX_SSID_LEN
    && (password.length === 0 || password.length >= MIN_PASSWORD_LEN)
    && password.length <= MAX_PASSWORD_LEN
    && printable(ssid) && printable(password);
}

const bytesOf = (text) => new TextEncoder().encode(text);
const counted = (bytes) => [bytes.length, ...bytes];
const header = (id, op) => [VERSION, id >> 8, id & 0xff, op];

/** `request` is `{ op }` plus `percent`, `seconds`, or `ssid` and `password`. */
export function encodeRequest(id, request) {
  const { op } = request;
  let body = [];
  if (op === Op.SetBrightness) {
    const { percent } = request;
    if (!Number.isInteger(percent) || percent < 0 || percent > 100) throw new RangeError('brightness');
    body = [percent];
  } else if (op === Op.SetScreenOff) {
    const { seconds } = request;
    if (!Number.isInteger(seconds) || seconds < 0 || seconds > 0xffff) throw new RangeError('seconds');
    body = [seconds >> 8, seconds & 0xff];
  } else if (op === Op.SetWifi) {
    const { ssid, password } = request;
    if (!validWifi(ssid, password)) throw new RangeError('wifi');
    body = [...counted(bytesOf(ssid)), ...counted(bytesOf(password))];
  } else if (!Object.values(Op).includes(op)) {
    throw new RangeError('operation');
  }
  return Uint8Array.from([...header(id, op), ...body]);
}

/** A length byte and that many bytes, then the rest. `null` if cut short. */
function takeCounted(bytes) {
  if (bytes.length < 1 || bytes.length < 1 + bytes[0]) return null;
  return [bytes.subarray(1, 1 + bytes[0]), bytes.subarray(1 + bytes[0])];
}

function decodeWifi(body) {
  const ssid = takeCounted(body);
  const password = ssid && takeCounted(ssid[1]);
  if (!password || password[1].length !== 0) return null;
  // One character a byte, so that anything unprintable fails the check.
  const text = (bytes) => String.fromCharCode(...bytes);
  const wifi = { ssid: text(ssid[0]), password: text(password[0]) };
  return validWifi(wifi.ssid, wifi.password) ? wifi : null;
}

/** The device's side, for the mock: `{ id, request }` or `{ id, op, status }`. */
export function decodeRequest(message) {
  if (message.length < 4) return { id: 0, op: 0, status: Status.BadRequest };
  const [version, hi, lo, op] = message;
  const id = (hi << 8) | lo;
  const body = message.subarray(4);
  const refused = (status) => ({ id, op, status });
  if (version !== VERSION) return refused(Status.Unsupported);
  if (!Object.values(Op).includes(op)) return refused(Status.Unsupported);
  let request = null;
  if (op === Op.SetBrightness) {
    if (body.length === 1 && body[0] <= 100) request = { op, percent: body[0] };
  } else if (op === Op.SetScreenOff) {
    if (body.length === 2) request = { op, seconds: (body[0] << 8) | body[1] };
  } else if (op === Op.SetWifi) {
    const wifi = decodeWifi(body);
    if (wifi) request = { op, ...wifi };
  } else if (body.length === 0) {
    request = { op };
  }
  return request ? { id, request } : refused(Status.BadRequest);
}

function decodeInfo(body) {
  if (body.length < 6) return null;
  const [flags, battery, rssi, brightness, hi, lo] = body;
  const version = takeCounted(body.subarray(6));
  if (!version || version[1].length !== 0 || version[0].length > MAX_VERSION_LEN) return null;
  let text;
  try {
    text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(version[0]);
  } catch {
    return null;
  }
  const signed = rssi > 127 ? rssi - 256 : rssi;
  return {
    approval: (flags & FLAG_APPROVAL) !== 0,
    rangeLock: (flags & FLAG_RANGE_LOCK) !== 0,
    wifiSet: (flags & FLAG_WIFI) !== 0,
    batteryPercent: battery === NO_BATTERY ? null : battery,
    rssiDbm: signed === NO_RSSI ? null : signed,
    brightness,
    screenOffS: (hi << 8) | lo,
    version: text,
  };
}

/** `null` if it is not an answer of this version. */
export function decodeAnswer(message) {
  if (message.length < 5) return null;
  const [version, hi, lo, op, status] = message;
  if (version !== VERSION || !Object.values(Status).includes(status)) return null;
  const body = message.subarray(5);
  let info = null;
  if (op === Op.GetInfo && status === Status.Ok) {
    info = decodeInfo(body);
    if (!info) return null;
  } else if (body.length !== 0) {
    return null;
  }
  return { id: (hi << 8) | lo, op, status, info };
}

/** The device's side, for the mock. `info.version` must be short enough. */
export function encodeAnswer({ id, op, status, info = null }) {
  const out = [...header(id, op), status];
  if (info) {
    out.push(
      (info.approval ? FLAG_APPROVAL : 0)
        | (info.rangeLock ? FLAG_RANGE_LOCK : 0)
        | (info.wifiSet ? FLAG_WIFI : 0),
      info.batteryPercent ?? NO_BATTERY,
      (info.rssiDbm ?? NO_RSSI) & 0xff,
      info.brightness,
      info.screenOffS >> 8,
      info.screenOffS & 0xff,
      ...counted(bytesOf(info.version)),
    );
  }
  return Uint8Array.from(out);
}

/** A message's reports: one or two. */
export function toReports(message) {
  if (message.length > MAX_LEN) throw new RangeError('message too long');
  const first = new Uint8Array(REPORT_LEN);
  first.set(CHANNEL);
  first.set([COMMAND | INIT_FLAG, message.length >> 8, message.length & 0xff], 4);
  first.set(message.subarray(0, INIT_DATA_LEN), 7);
  if (message.length <= INIT_DATA_LEN) return [first];
  const second = new Uint8Array(REPORT_LEN);
  second.set(CHANNEL);
  second.set(message.subarray(INIT_DATA_LEN), 5); // byte 4 is sequence 0
  return [first, second];
}

/** Reports back into messages, from one direction. */
export class Inbox {
  #pending = null;

  /** Returns the message this report completes, or `null`. */
  push(report) {
    if (report.length !== REPORT_LEN || CHANNEL.some((b, i) => report[i] !== b)) return null;
    if (report[4] & INIT_FLAG) {
      // The newest message wins over an unfinished one.
      this.#pending = null;
      const length = (report[5] << 8) | report[6];
      if ((report[4] & ~INIT_FLAG) !== COMMAND || length > MAX_LEN) return null;
      const data = new Uint8Array(length);
      data.set(report.subarray(7, 7 + Math.min(length, INIT_DATA_LEN)));
      if (length <= INIT_DATA_LEN) return data;
      this.#pending = data;
      return null;
    }
    const data = this.#pending;
    if (!data) return null;
    this.#pending = null;
    if (report[4] !== 0) return null;
    data.set(report.subarray(5, 5 + data.length - INIT_DATA_LEN), INIT_DATA_LEN);
    return data;
  }
}
