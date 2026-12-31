// One request at a time over a transport: `send(report)` and `onreport`.

import { Inbox, Status, decodeAnswer, encodeRequest, toReports } from './protocol.js';

// Longer than the dongle's own limits (5 s, and 35 s once it asks), so that a
// late `NoKeyUnit` still gets through.
export const ANSWER_TIMEOUT_MS = 6000;
export const ASKING_TIMEOUT_MS = 36000;

export class NoAnswer extends Error {}

export function createClient(transport, {
  answerTimeoutMs = ANSWER_TIMEOUT_MS,
  askingTimeoutMs = ASKING_TIMEOUT_MS,
} = {}) {
  const inbox = new Inbox();
  // A random start, so that another tab's answers are not taken for ours.
  let nextId = crypto.getRandomValues(new Uint16Array(1))[0];
  let waiting = null;
  let queue = Promise.resolve();

  transport.onreport = (report) => {
    const message = inbox.push(report);
    const answer = message && decodeAnswer(message);
    if (answer) waiting?.(answer);
  };

  async function exchange(request, onAsking) {
    const id = nextId;
    nextId = (nextId + 1) & 0xffff;
    const reports = toReports(encodeRequest(id, request));
    let timer;
    const answered = new Promise((resolve, reject) => {
      const wait = (ms) => {
        clearTimeout(timer);
        timer = setTimeout(() => reject(new NoAnswer('no answer')), ms);
      };
      waiting = (answer) => {
        if (answer.id !== id || answer.op !== request.op) return;
        if (answer.status === Status.Asking) {
          wait(askingTimeoutMs);
          onAsking?.();
        } else {
          resolve(answer);
        }
      };
      wait(answerTimeoutMs);
    });
    // Seen below, also when sending fails first.
    answered.catch(() => {});
    try {
      for (const report of reports) await transport.send(report);
      return await answered;
    } finally {
      clearTimeout(timer);
      waiting = null;
    }
  }

  return {
    /** The last answer to `request`; `onAsking` runs if a question comes first. */
    request(request, { onAsking } = {}) {
      const result = queue.then(() => exchange(request, onAsking));
      queue = result.catch(() => {});
      return result;
    },
  };
}
