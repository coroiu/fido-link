// The dongle's vendor HID interface, over WebHID.

import { REPORT_LEN } from './protocol.js';

// Never the FIDO interface, which WebHID blocks anyway.
export const FILTER = Object.freeze({ vendorId: 0x1209, productId: 0x0001, usagePage: 0xff4c, usage: 0x01 });

const isDongle = (device) => device.vendorId === FILTER.vendorId
  && device.productId === FILTER.productId
  && device.collections.some((c) => c.usagePage === FILTER.usagePage && c.usage === FILTER.usage);

export async function transportFor(device) {
  if (!device.opened) await device.open();
  const transport = {
    device,
    onreport: null,
    // No report ID, so 0.
    send: (report) => device.sendReport(0, report),
  };
  device.oninputreport = ({ data }) => {
    if (data.byteLength !== REPORT_LEN) return;
    transport.onreport?.(new Uint8Array(data.buffer, data.byteOffset, data.byteLength));
  };
  return transport;
}

/** A dongle the user has allowed before, or `null`. */
export async function known(hid) {
  return (await hid.getDevices()).find(isDongle) ?? null;
}

/** Asks the user to pick one. `null` if they do not. Needs a click. */
export async function choose(hid) {
  return (await hid.requestDevice({ filters: [FILTER] })).find(isDongle) ?? null;
}
