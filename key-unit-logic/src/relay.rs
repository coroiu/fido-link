//! The key unit's side of the relay: reports between the link and the
//! authenticator. No I/O and no clock; the firmware moves what this hands out
//! and says what time it is. The rules are in [`bridge_core::relay`].
//!
//! When the link drops, the authenticator may still be working on requests
//! whose answers must not reach the computer later. `CTAPHID_CANCEL` is sent
//! for the `CBOR` ones, the answers are dropped, and new requests on those
//! channels wait until the old ones are finished.
//!
//! When a question is taken back, by a denial or otherwise, `CTAPHID_CANCEL`
//! goes to the authenticator and its late replies are dropped in the same way.
//!
//! While the key unit uses the authenticator itself, the relay is
//! [held](KeyRelay::hold): requests are answered `CHANNEL_BUSY`, nothing is
//! handed out and no reply is passed on.
//!
//! While the dongle is [out of range](KeyRelay::set_range), no new
//! request is taken and nothing waits for the user: a request being asked about
//! is denied, also when the authenticator has it. What else has been passed on
//! goes on to its end: its reply is relayed, and `CANCEL` still reaches it.
//!
//! With the range lock on, a lost link closes the relay at once, until the
//! control loop has found the dongle near on a later link: it may be busy for
//! seconds, and a new link must not inherit the old one's verdict.
//!
//! With approval on, which it is until
//! [`set_approval`](KeyRelay::set_approval) says otherwise, a registration or
//! sign-in is kept here until it is [on screen](KeyRelay::shown), and can be
//! [denied](KeyRelay::deny) until the authenticator has answered it: see
//! [`crate::approval`].

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::time::Duration;

use bridge_core::approval::Operation;
use bridge_core::ctaphid::{
    error_packet, Command, ErrorCode, Fragmenter, KeepaliveStatus, Packet, Report, BROADCAST_CID,
    TRANSACTION_TIMEOUT_MS,
};
use bridge_core::relay::{refusal, Outstanding};

use crate::activity::{Event, Outcome};
use crate::approval::{Ask, Due, Gate, Gated, Stop};

/// Reports held for the authenticator. The longest CTAPHID message is 129.
pub const QUEUE: usize = 130;
/// How long a given-up request is waited for after its last report. It may
/// never be answered, for instance if only part of it arrived.
pub const DRAIN_TIMEOUT: Duration = Duration::from_millis(TRANSACTION_TIMEOUT_MS as u64);

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

fn cid(report: &Report) -> u32 {
    Packet::parse(report).cid()
}

/// `CANCEL` on `channel`. An empty message: always one report.
fn cancel_report(channel: u32) -> Option<Report> {
    Fragmenter::new(channel, Command::CANCEL, &[]).ok()?.next()
}

/// How much the computer is using the authenticator, for the
/// [idle limit](crate::session::IDLE_LIMIT) of 5V.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// A request is being read or waits for the user. One that has been passed
    /// on does not count: only its reports do, the authenticator's keepalives
    /// among them, so that one it never answers does not keep 5V on.
    pub busy: bool,
    /// Reports taken from the computer or passed back to it so far, wrapping.
    pub reports: u32,
    /// The authenticator's last word on a request was that it waits for a
    /// touch.
    pub touch: bool,
    /// Registrations, sign-ins and resets that it has answered with success
    /// so far, wrapping.
    pub successes: u32,
    /// The latest of those.
    pub success: Option<Operation>,
}

/// `authenticatorMakeCredential`, `GetAssertion` and `Reset`.
const CTAP2_OPERATIONS: [(u8, Operation); 3] = [
    (0x01, Operation::Register),
    (0x02, Operation::SignIn),
    (0x07, Operation::Reset),
];
/// The `P1` of a U2F authentication that only asks about the key handle.
const U2F_CHECK_ONLY: u8 = 0x07;
/// U2F status words: done, and "touch me".
const U2F_OK: [u8; 2] = [0x90, 0x00];
const U2F_PRESENCE: [u8; 2] = [0x69, 0x85];
/// A request that waits for a touch and has had no reply for this long has
/// been given up: a keepalive, or U2F asking again, comes far more often.
const TOUCH_STALE: Duration = Duration::from_secs(1);

/// The request the authenticator is working on that may end in a success worth
/// showing.
#[derive(Clone, Copy)]
struct Watch {
    cid: u32,
    /// `CBOR`, or else `MSG` (U2F).
    cbor: bool,
    operation: Operation,
    /// It has asked for a touch. A `CBOR` success without one proves no
    /// presence: a silent pre-flight.
    touched: bool,
    /// And that was its last word.
    waiting: bool,
    /// When the authenticator last said anything about it.
    replied: Duration,
}

impl Watch {
    /// `report` as the start of a request worth watching.
    fn new(report: &Report) -> Option<Self> {
        let Packet::Init {
            cid, command, data, ..
        } = Packet::parse(report)
        else {
            return None;
        };
        let operation = if command == Command::CBOR {
            let first = data.first()?;
            CTAP2_OPERATIONS.iter().find(|(c, _)| c == first)?.1
        } else if command == Command::MSG {
            match data.get(1..3)? {
                [0x01, _] => Operation::Register,
                [0x02, p1] if *p1 != U2F_CHECK_ONLY => Operation::SignIn,
                _ => return None,
            }
        } else {
            return None;
        };
        Some(Self {
            cid,
            cbor: command == Command::CBOR,
            operation,
            touched: false,
            waiting: false,
            replied: Duration::ZERO,
        })
    }
}

#[derive(Default)]
pub struct KeyRelay {
    /// Requests need no approval. Negated so that the default asks.
    unasked: bool,
    gate: Gate,
    /// The authenticator's FIDO interface can take reports.
    open: bool,
    /// The key unit is using the authenticator itself.
    held: bool,
    /// The range lock is on.
    range_lock: bool,
    /// The [link](Self::link_drops) on which the dongle was last found near;
    /// `None` if it is not.
    near_on: Option<u32>,
    /// Links lost so far.
    link_drops: u32,
    /// [`Usage::reports`].
    reports: u32,
    watch: Option<Watch>,
    /// [`Usage::successes`] and [`Usage::success`].
    successes: u32,
    success: Option<Operation>,
    to_usb: VecDeque<Report>,
    /// `CANCEL` reports, which go ahead of everything.
    cancels: VecDeque<Report>,
    /// Requests the computer is waiting for.
    outstanding: Outstanding,
    /// Requests handed to the authenticator that it has not finished. Kept
    /// apart from `outstanding`: a request queued on the same channel says
    /// nothing about whether the one before it was sent.
    sent: Outstanding,
    /// Requests it has given up on that the authenticator has not finished.
    cancelled: Outstanding,
}

impl KeyRelay {
    pub const fn new() -> Self {
        Self {
            unasked: false,
            gate: Gate::new(),
            open: false,
            held: false,
            range_lock: false,
            near_on: None,
            link_drops: 0,
            reports: 0,
            watch: None,
            successes: 0,
            success: None,
            to_usb: VecDeque::new(),
            cancels: VecDeque::new(),
            outstanding: Outstanding::new(),
            sent: Outstanding::new(),
            cancelled: Outstanding::new(),
        }
    }

    /// A report from the dongle. Returns what to send back at once: an error
    /// when it cannot reach an authenticator, `CHANNEL_BUSY` while the relay is
    /// held, an error while the dongle is out of range, or an error for an older
    /// request given up to make room. With
    /// approval on, also the key unit's own answer to a request.
    pub fn from_link(&mut self, report: Report, now: Duration) -> Option<Report> {
        if self.held {
            // `refusal` says which reports are answered at all.
            return refusal(&report).map(|_| error_packet(cid(&report), ErrorCode::CHANNEL_BUSY));
        }
        if !self.open || self.to_usb.len() >= QUEUE {
            return refusal(&report);
        }
        if self.away() {
            // Only what belongs to a request already taken.
            let belongs = match Packet::parse(&report) {
                Packet::Init { command, .. } => command == Command::CANCEL,
                Packet::Continuation { cid, .. } => self.outstanding.owes(cid),
            };
            if !belongs {
                return refusal(&report);
            }
        }
        self.reports = self.reports.wrapping_add(1);
        let gated = if self.unasked {
            Gated::Pass
        } else {
            // An earlier request on the channel whose reply is yet to come.
            let channel = cid(&report);
            let owed = self.outstanding.owes(channel) || self.sent.owes(channel);
            self.gate.take(&report, owed, now)
        };
        match gated {
            Gated::Pass => self.pass(report),
            Gated::Reply(reply) => reply,
            Gated::Release(reports) => {
                let dropped = reports.first().and_then(|r| self.outstanding.request(r));
                self.enqueue(reports).or(dropped)
            }
            // Owed from now on, so that it is answered if the key goes away.
            Gated::Hold(first) => self.outstanding.request(&first),
            Gated::Cancel => {
                let channel = cid(&report);
                // One that the authenticator has whole is its to answer, which
                // also says if it was too late. Any other is taken back here.
                if self.gate.unsent() || self.to_usb.iter().any(|r| cid(r) == channel) {
                    let stop = self.gate.stop(Outcome::Cancelled)?;
                    self.take_back(stop, now)
                } else {
                    self.pass(report)
                }
            }
            Gated::Resync => {
                let channel = cid(&report);
                self.to_usb.retain(|r| cid(r) != channel);
                self.pass(report)
            }
        }
    }

    fn pass(&mut self, report: Report) -> Option<Report> {
        let dropped = self.outstanding.request(&report);
        self.to_usb.push_back(report);
        dropped
    }

    /// Takes a request that was being asked about back from the authenticator,
    /// as far as it got there. Returns the computer's answer.
    fn take_back(&mut self, stop: Stop, now: Duration) -> Option<Report> {
        if self.watch.is_some_and(|w| w.cid == stop.cid) {
            self.watch = None;
        }
        // U2F between two polls: nothing of this question is queued or at the
        // authenticator, and what is on its channel belongs to something else.
        if stop.reply.is_none() {
            self.gate.note(stop.event);
            return None;
        }
        self.to_usb.retain(|r| cid(r) != stop.cid);
        let until = millis(now + DRAIN_TIMEOUT);
        if self.sent.give_up_one(stop.cid, &mut self.cancelled, until) {
            if stop.cbor {
                self.cancels.extend(cancel_report(stop.cid));
            }
            self.gate.abandoned(stop.cid, stop.event);
        } else {
            self.gate.note(stop.event);
        }
        self.answer(stop.reply)
    }

    /// The key unit's own answer to a request that was owed one.
    fn answer(&mut self, reply: Option<Report>) -> Option<Report> {
        if let Some(reply) = &reply {
            self.outstanding.response(reply);
        }
        reply
    }

    /// Queues a whole message, or returns the error for one there is no room
    /// for.
    fn enqueue(&mut self, reports: Vec<Report>) -> Option<Report> {
        if self.to_usb.len() + reports.len() > QUEUE {
            let error = reports.first().and_then(refusal);
            if let Some(error) = &error {
                self.outstanding.response(error);
            }
            return error;
        }
        self.to_usb.extend(reports);
        None
    }

    /// Whether registrations and sign-ins are shown on the key unit, to be
    /// denied there. A change ends what waits for the user or is only partly
    /// read. Returns what to send to the dongle for it.
    pub fn set_approval(&mut self, on: bool, now: Duration) -> Vec<Report> {
        if self.unasked != on {
            return Vec::new();
        }
        self.unasked = !on;
        self.refuse_waiting(Outcome::Refused, now)
    }

    /// How many links have been lost, to tell one from the next.
    pub fn link_drops(&self) -> u32 {
        self.link_drops
    }

    /// Whether the range lock is on, and on which link the dongle is near, if it
    /// is: the [`link_drops`](Self::link_drops) read before its signal was.
    /// Returns what to send to the dongle: going out of range ends what waits
    /// for the user or is only partly read.
    pub fn set_range(&mut self, lock: bool, near_on: Option<u32>, now: Duration) -> Vec<Report> {
        self.range_lock = lock;
        self.near_on = near_on;
        if !self.away() {
            return Vec::new();
        }
        self.refuse_waiting(Outcome::Refused, now)
    }

    /// Answers what waits for the user or is only partly read.
    fn refuse_waiting(&mut self, outcome: Outcome, now: Duration) -> Vec<Report> {
        let partial = self.gate.drop_partial();
        let stop = self.gate.stop(outcome);
        let held = stop.and_then(|stop| self.take_back(stop, now));
        partial.into_iter().chain(held).collect()
    }

    fn away(&self) -> bool {
        self.range_lock && self.near_on != Some(self.link_drops)
    }

    /// What waits for the user, if anything.
    pub fn asking(&self) -> Option<Ask> {
        self.gate.asking()
    }

    /// How the oldest request not yet taken ended, for the
    /// [activity log](crate::activity).
    pub fn take_event(&mut self) -> Option<Event> {
        self.gate.take_event()
    }

    /// The screen shows [`asking`](Self::asking), question `id`: the request
    /// may go to the authenticator. Call on every pass that it shows. Returns
    /// an error to send to the dongle if there was no room for it.
    pub fn shown(&mut self, id: u32, now: Duration) -> Option<Report> {
        let reports = self.gate.shown(id, now)?;
        let error = self.enqueue(reports);
        if error.is_some() {
            if let Some(stop) = self.gate.stop(Outcome::Failed) {
                self.gate.note(stop.event);
            }
        }
        error
    }

    /// The user denies [`asking`](Self::asking). `id` is the one that was shown:
    /// a denial of a request that has gone, answered ones included, does
    /// nothing. Returns what to send to the dongle.
    pub fn deny(&mut self, id: u32, now: Duration) -> Option<Report> {
        let stop = self.gate.deny(id, now)?;
        self.take_back(stop, now)
    }

    /// Keepalives and timeouts of what waits for the user. Call at least every
    /// [`KEEPALIVE_PERIOD`](crate::approval::KEEPALIVE_PERIOD) and send what it
    /// returns to the dongle.
    pub fn poll(&mut self, now: Duration) -> Option<Report> {
        self.expire_cancelled(now);
        match self.gate.poll(now)? {
            Due::Report(report) => {
                // Ends the wait, unless it is a keepalive.
                self.outstanding.response(&report);
                Some(report)
            }
            Due::Stop(stop) => self.take_back(stop, now),
        }
    }

    fn expire_cancelled(&mut self, now: Duration) {
        self.cancelled.expire(millis(now));
        let cancelled = &self.cancelled;
        self.gate.give_up(|cid| cancelled.owes(cid));
    }

    /// The next report for the OUT endpoint. Take one only when it is free.
    pub fn next_to_usb(&mut self, now: Duration) -> Option<Report> {
        if self.held {
            return None;
        }
        if let Some(cancel) = self.cancels.pop_front() {
            return Some(cancel);
        }
        self.expire_cancelled(now);
        // Channels still being drained keep their place; others pass them.
        let at = self
            .to_usb
            .iter()
            .position(|r| !self.cancelled.owes(cid(r)))?;
        let report = self.to_usb.remove(at)?;
        // At most as many as `outstanding` holds, which has reported any
        // eviction to the computer already.
        let _ = self.sent.request(&report);
        self.watch_request(&report, now);
        Some(report)
    }

    /// An IN report: whether to pass it on to the dongle.
    pub fn from_usb(&mut self, report: &Report, now: Duration) -> bool {
        let cid = cid(report);
        // Also broadcast replies: they are to the key unit's own requests.
        if self.held {
            return false;
        }
        if self.cancelled.owes(cid) {
            self.cancelled.response(report);
            self.cancelled.extend(cid, millis(now + DRAIN_TIMEOUT));
            self.gate.answered_late(report);
            return false;
        }
        // As in `DongleRelay::from_key`: broadcast replies carry a nonce, and
        // several may be on their way at once, this board's own among them.
        let sent = self.sent.response(report);
        if sent {
            self.gate.answered(report);
        }
        let owed = self.outstanding.response(report);
        if sent || owed {
            self.reports = self.reports.wrapping_add(1);
            self.watch_reply(report, now);
        }
        owed || cid == BROADCAST_CID
    }

    /// Forgets a touch that is no longer being waited for.
    fn expire_watch(&mut self, now: Duration) {
        let stale = |w: Watch| w.touched && now.saturating_sub(w.replied) >= TOUCH_STALE;
        if self.watch.is_some_and(stale) {
            self.watch = None;
        }
    }

    fn watch_request(&mut self, report: &Report, now: Duration) {
        self.expire_watch(now);
        let Some(new) = Watch::new(report) else {
            return;
        };
        // One that waits for a touch stays: another channel's request meanwhile
        // is turned away as busy. U2F repeats itself while it waits.
        let keep = self
            .watch
            .is_some_and(|w| w.touched && (w.cid != new.cid || (!w.cbor && !new.cbor)));
        if !keep {
            self.watch = Some(new);
        }
    }

    /// What an IN report says about the watched request.
    fn watch_reply(&mut self, report: &Report, now: Duration) {
        self.expire_watch(now);
        let Some(watch) = self.watch.as_mut() else {
            return;
        };
        let Packet::Init {
            cid,
            command,
            len,
            data,
        } = Packet::parse(report)
        else {
            return;
        };
        if cid != watch.cid {
            return;
        }
        // Late, to an `INIT` from before the watched request.
        if command == Command::INIT {
            return;
        }
        watch.replied = now;
        if command == Command::KEEPALIVE {
            watch.waiting = data.first() == Some(&KeepaliveStatus::UP_NEEDED.0);
            watch.touched |= watch.waiting;
            return;
        }
        let succeeded = if watch.cbor && command == Command::CBOR {
            watch.touched && data.first() == Some(&0)
        } else if !watch.cbor && command == Command::MSG {
            if len == 2 && data.get(..2) == Some(&U2F_PRESENCE[..]) {
                watch.touched = true;
                watch.waiting = true;
                return;
            }
            // An error is a bare status word, so anything longer is a reply.
            len > 2 || data.get(..2) == Some(&U2F_OK[..])
        } else {
            false
        };
        if succeeded {
            self.successes = self.successes.wrapping_add(1);
            self.success = Some(watch.operation);
        }
        self.watch = None;
    }

    /// Whether a request is held up here, and how many reports have passed.
    pub fn usage(&self) -> Usage {
        Usage {
            busy: self.gate.busy(),
            reports: self.reports,
            touch: self.watch.is_some_and(|w| w.waiting),
            successes: self.successes,
            success: self.success,
        }
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    /// The key unit is about to use the authenticator itself. Returns the
    /// errors to send to the dongle for what was in flight.
    ///
    /// Call this while the authenticator is unpowered: powering it up is what
    /// ends anything it was still working on.
    pub fn hold(&mut self) -> Vec<Report> {
        self.held = true;
        self.forget()
    }

    /// The key unit is done and has switched the authenticator off. The
    /// interface counts as closed until the next [`open`](Self::open): the news
    /// of its removal may still be on its way.
    pub fn release(&mut self) {
        self.held = false;
        self.open = false;
    }

    /// The authenticator is gone. Returns the errors to send to the dongle.
    pub fn close(&mut self) -> Vec<Report> {
        self.open = false;
        self.forget()
    }

    /// Drops everything queued and owed. Returns an error for each request the
    /// computer is waiting for.
    fn forget(&mut self) -> Vec<Report> {
        // A partly read request is not owed yet. What waits for the user is.
        let partial = self.gate.drop_partial();
        let partial = partial.filter(|r| !self.outstanding.owes(cid(r)));
        if let Some(stop) = self.gate.stop(Outcome::Cancelled) {
            self.gate.note(stop.event);
        }
        // Nothing more will be heard of what was taken back.
        self.gate.give_up(|_| false);
        self.to_usb.clear();
        self.watch = None;
        self.cancels.clear();
        self.cancelled = Outstanding::new();
        self.sent = Outstanding::new();
        self.outstanding.abort().chain(partial).collect()
    }

    /// The dongle is gone: give up what it was waiting for.
    pub fn link_down(&mut self, now: Duration) {
        self.link_drops = self.link_drops.wrapping_add(1);
        // A request being asked about goes too. If the authenticator has it,
        // what it says still counts for the activity log.
        self.gate.drop_partial();
        if let Some(stop) = self.gate.stop(Outcome::Cancelled) {
            if stop.reply.is_some() && self.sent.owes(stop.cid) {
                self.gate.abandoned(stop.cid, stop.event);
            } else {
                self.gate.note(stop.event);
            }
        }
        let cancels = &mut self.cancels;
        self.sent
            .give_up(&mut self.cancelled, millis(now + DRAIN_TIMEOUT), |id| {
                cancels.extend(cancel_report(id));
            });
        // What is still queued or waiting for the user never left.
        self.watch = None;
        self.outstanding = Outstanding::new();
        self.to_usb.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::ctap2::Status;
    use bridge_core::ctaphid::{
        error_packet, init_request, keepalive_packet, ErrorCode, Exchange, KeepaliveStatus,
    };
    use bridge_core::relay::{DongleRelay, FromHost, CHANNELS};

    fn request() -> Report {
        init_request(5, &[1; 8])
    }

    /// Without approval, whose tests are in `approval`.
    fn open() -> KeyRelay {
        let mut relay = KeyRelay::new();
        relay.set_approval(false, T0);
        relay.open();
        relay
    }

    const T0: Duration = Duration::from_secs(10);

    fn message(channel: u32, command: Command, data: &[u8]) -> Vec<Report> {
        Fragmenter::new(channel, command, data).unwrap().collect()
    }

    fn cbor(tag: u8) -> Report {
        message(5, Command::CBOR, &[2, tag])[0]
    }

    fn cancel() -> Report {
        message(5, Command::CANCEL, &[])[0]
    }

    fn other(channel: u32) -> Report {
        error_packet(channel, ErrorCode::OTHER)
    }

    /// A relay whose authenticator is working on `report` when the link drops.
    fn lost(report: Report) -> KeyRelay {
        let mut relay = open();
        relay.from_link(report, T0);
        assert_eq!(relay.next_to_usb(T0), Some(report));
        relay.link_down(T0);
        relay
    }

    #[test]
    fn a_passed_on_request_counts_by_its_reports_only() {
        let mut relay = open();
        assert_eq!(relay.usage(), Usage::default());
        // Broadcast replies to the key unit's own requests are not use.
        relay.from_usb(&other(BROADCAST_CID), T0);
        assert_eq!(relay.usage(), Usage::default());
        let usage = |reports| (false, reports);
        let seen = |relay: &KeyRelay| (relay.usage().busy, relay.usage().reports);
        relay.from_link(cbor(1), T0);
        assert_eq!(seen(&relay), usage(1));
        relay.next_to_usb(T0);
        assert_eq!(seen(&relay), usage(1));
        relay.from_usb(&keepalive_packet(5, KeepaliveStatus::UP_NEEDED), T0);
        assert_eq!(seen(&relay), usage(2));
        relay.from_usb(&message(5, Command::CBOR, &[0])[0], T0);
        assert_eq!(seen(&relay), usage(3));
    }

    /// Hands `request` to the authenticator and lets `replies` come back.
    fn exchange(relay: &mut KeyRelay, request: Report, replies: &[Report]) -> (bool, u32) {
        relay.from_link(request, T0);
        while relay.next_to_usb(T0).is_some() {}
        for reply in replies {
            relay.from_usb(reply, T0);
        }
        (relay.usage().touch, relay.usage().successes)
    }

    fn keepalive(status: KeepaliveStatus) -> Report {
        keepalive_packet(5, status)
    }

    fn cbor_of(command: u8) -> Report {
        message(5, Command::CBOR, &[command])[0]
    }

    #[test]
    fn a_touch_is_asked_for_until_the_reply() {
        let mut relay = open();
        relay.set_approval(false, T0);
        let up = keepalive(KeepaliveStatus::UP_NEEDED);
        assert_eq!(exchange(&mut relay, cbor_of(2), &[up]), (true, 0));
        relay.from_usb(&keepalive(KeepaliveStatus::PROCESSING), T0);
        assert!(!relay.usage().touch);
        relay.from_usb(&up, T0);
        relay.from_usb(&message(5, Command::CBOR, &[0; 100])[0], T0);
        assert!(!relay.usage().touch);
        assert_eq!(relay.usage().successes, 1);
        assert_eq!(relay.usage().success, Some(Operation::SignIn));
    }

    #[test]
    fn only_a_touched_registration_sign_in_or_reset_counts_as_a_success() {
        let up = keepalive(KeepaliveStatus::UP_NEEDED);
        let ok = message(5, Command::CBOR, &[0])[0];
        for (command, operation) in [
            (1, Operation::Register),
            (2, Operation::SignIn),
            (7, Operation::Reset),
        ] {
            let mut relay = open();
            exchange(&mut relay, cbor_of(command), &[up, ok]);
            assert_eq!(relay.usage().success, Some(operation));
        }
        // A silent pre-flight, `getInfo`, `selection`, a refusal and an error.
        let denied = message(5, Command::CBOR, &[Status::OPERATION_DENIED.0])[0];
        for (command, replies) in [
            (2, [ok].as_slice()),
            (4, &[ok]),
            (0x0b, &[up, ok]),
            (2, &[up, denied]),
            (2, &[up, other(5), ok]),
        ] {
            let mut relay = open();
            let (touch, successes) = exchange(&mut relay, cbor_of(command), replies);
            assert_eq!((touch, successes), (false, 0), "{command} {replies:?}");
        }
    }

    #[test]
    fn u2f_asks_for_a_touch_by_status_word() {
        let mut relay = open();
        let sign = message(5, Command::MSG, &[0, 2, 3, 0, 0, 0, 0])[0];
        let presence = message(5, Command::MSG, &[0x69, 0x85])[0];
        assert_eq!(exchange(&mut relay, sign, &[presence]), (true, 0));
        // The computer asks again.
        assert_eq!(exchange(&mut relay, sign, &[]), (true, 0));
        let reply = message(5, Command::MSG, &[1; 80])[0];
        relay.from_usb(&reply, T0);
        assert_eq!((relay.usage().touch, relay.usage().successes), (false, 1));
        // A wrong key handle, and a check-only.
        let wrong = message(5, Command::MSG, &[0x6a, 0x80])[0];
        assert_eq!(exchange(&mut relay, sign, &[wrong]), (false, 1));
        let check = message(5, Command::MSG, &[0, 2, 7, 0, 0, 0, 0])[0];
        assert_eq!(exchange(&mut relay, check, &[presence]), (false, 1));
    }

    #[test]
    fn an_abandoned_u2f_request_does_not_hide_the_next_one() {
        let mut relay = open();
        let sign = message(5, Command::MSG, &[0, 2, 3, 0, 0, 0, 0])[0];
        let presence = message(5, Command::MSG, &[0x69, 0x85])[0];
        assert_eq!(exchange(&mut relay, sign, &[presence]), (true, 0));
        // Nobody touches and the computer stops asking.
        let later = T0 + TOUCH_STALE;
        let info = message(6, Command::CBOR, &[4])[0];
        relay.from_link(info, later);
        assert_eq!(relay.next_to_usb(later), Some(info));
        assert!(!relay.usage().touch);
        relay.from_usb(&message(6, Command::CBOR, &[0])[0], later);
        let sign_in = message(6, Command::CBOR, &[2])[0];
        relay.from_link(sign_in, later);
        assert_eq!(relay.next_to_usb(later), Some(sign_in));
        relay.from_usb(&keepalive_packet(6, KeepaliveStatus::UP_NEEDED), later);
        assert!(relay.usage().touch);
        relay.from_usb(&message(6, Command::CBOR, &[0])[0], later);
        assert_eq!((relay.usage().touch, relay.usage().successes), (false, 1));
    }

    #[test]
    fn a_lost_link_or_key_ends_the_wait_for_a_touch() {
        let ends: [fn(&mut KeyRelay); 3] =
            [|r| r.link_down(T0), |r| drop(r.close()), |r| drop(r.hold())];
        for end in ends {
            let mut relay = open();
            let up = keepalive(KeepaliveStatus::UP_NEEDED);
            exchange(&mut relay, cbor_of(2), &[up]);
            end(&mut relay);
            assert!(!relay.usage().touch);
        }
    }

    #[test]
    fn busy_while_the_user_is_asked() {
        let mut relay = KeyRelay::new();
        relay.open();
        // `makeCredential`, only partly read.
        let data = [1; 100];
        let first = message(5, Command::CBOR, &data)[0];
        relay.from_link(first, T0);
        assert!(relay.usage().busy);
        // `reset` waits for the user.
        let mut relay = KeyRelay::new();
        relay.open();
        relay.from_link(message(5, Command::CBOR, &[7])[0], T0);
        assert!(relay.asking().is_some());
        assert!(relay.usage().busy);
    }

    #[test]
    fn refuses_without_an_authenticator() {
        let mut relay = KeyRelay::new();
        assert_eq!(relay.from_link(request(), T0), Some(other(5)));
        assert_eq!(relay.next_to_usb(T0), None);
    }

    #[test]
    fn queues_in_order_up_to_a_bound() {
        let mut relay = open();
        for i in 0..QUEUE {
            let mut report = request();
            report[63] = i as u8;
            assert_eq!(relay.from_link(report, T0), None);
        }
        assert!(relay.from_link(request(), T0).is_some());
        assert_eq!(relay.next_to_usb(T0).map(|r| r[63]), Some(0));
        assert_eq!(relay.next_to_usb(T0).map(|r| r[63]), Some(1));
    }

    #[test]
    fn a_half_read_request_is_answered_when_approval_is_turned_off_or_the_key_goes() {
        let ends: [fn(&mut KeyRelay) -> Vec<Report>; 3] = [
            |r| r.set_approval(false, T0),
            KeyRelay::close,
            KeyRelay::hold,
        ];
        for end in ends {
            let mut relay = KeyRelay::new();
            relay.open();
            let request = message(5, Command::CBOR, &[2; 100]);
            assert_eq!(relay.from_link(request[0], T0), None);
            assert_eq!(end(&mut relay), [other(5)]);
            // The gate is empty: nothing is left to answer or to time out.
            assert!(relay.close().is_empty());
            assert_eq!(relay.poll(T0 + DRAIN_TIMEOUT), None);
        }
    }

    #[test]
    fn turning_approval_off_answers_what_waits() {
        let mut relay = KeyRelay::new();
        relay.open();
        // `authenticatorReset`, which asks.
        assert_eq!(
            relay.from_link(message(5, Command::CBOR, &[7])[0], T0),
            None
        );
        assert!(relay.asking().is_some());
        assert!(relay.set_approval(true, T0).is_empty());
        assert!(relay.asking().is_some());
        let denied = message(5, Command::CBOR, &[Status::OPERATION_DENIED.0]);
        assert_eq!(relay.set_approval(false, T0), denied);
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(relay.close().is_empty());
    }

    /// What the authenticator is handed, until there is nothing more.
    fn handed_out(relay: &mut KeyRelay) -> Vec<Report> {
        core::iter::from_fn(|| relay.next_to_usb(T0)).collect()
    }

    /// The first packets arrive while requests need no approval, the rest after.
    #[test]
    fn turning_approval_on_mid_request_keeps_the_rest_of_it_from_the_authenticator() {
        for command in [Command::CBOR, Command::MSG, Command::PING] {
            let request = message(5, command, &[1; 200]);
            for before in 1..request.len() {
                // With the first packets already handed out, or still queued.
                for hand_out in [false, true] {
                    let mut relay = open();
                    for &report in &request[..before] {
                        assert_eq!(relay.from_link(report, T0), None);
                    }
                    let mut got = Vec::new();
                    if hand_out {
                        got = handed_out(&mut relay);
                    }
                    assert!(relay.set_approval(true, T0).is_empty());
                    for &report in &request[before..] {
                        assert_eq!(relay.from_link(report, T0), None);
                    }
                    got.extend(handed_out(&mut relay));
                    assert_eq!(got, request[..before]);
                    assert_eq!(relay.asking(), None);
                    // The authenticator gives the part it has up, and the
                    // computer hears of it.
                    let timeout = error_packet(5, ErrorCode::MSG_TIMEOUT);
                    assert!(relay.from_usb(&timeout, T0));
                }
            }
        }
    }

    #[test]
    fn a_long_ping_passes_whole_with_approval_on() {
        let mut relay = KeyRelay::new();
        relay.open();
        let request = message(5, Command::PING, &[1; 200]);
        let (last, start) = request.split_last().unwrap();
        for &report in start {
            assert_eq!(relay.from_link(report, T0), None);
        }
        assert_eq!(relay.next_to_usb(T0), None);
        assert_eq!(relay.from_link(*last, T0), None);
        assert_eq!(handed_out(&mut relay), request);
        assert_eq!(relay.asking(), None);
    }

    #[test]
    fn only_owed_replies_are_passed_on() {
        let mut relay = open();
        assert!(!relay.from_usb(&cbor(0), T0));
        relay.from_link(cbor(1), T0);
        assert!(!relay.from_usb(&message(6, Command::PING, &[])[0], T0));
        let response = message(5, Command::CBOR, &[0; 100]);
        assert!(relay.from_usb(&response[0], T0));
        assert!(relay.from_usb(&response[1], T0));
        assert!(!relay.from_usb(&response[0], T0));
    }

    #[test]
    fn removing_the_authenticator_answers_what_is_owed() {
        let mut relay = open();
        relay.from_link(request(), T0);
        assert_eq!(relay.close(), [other(5)]);
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(relay.close().is_empty());
    }

    #[test]
    fn a_lost_link_cancels_cbor_and_drops_the_late_reply() {
        let mut relay = lost(cbor(0xa));
        assert_eq!(relay.next_to_usb(T0), Some(cancel()));
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(!relay.from_usb(&cbor(0xa), T0));
        assert!(relay.close().is_empty());
    }

    #[test]
    fn a_reused_channel_waits_for_the_cancelled_request() {
        let mut relay = lost(cbor(0xa));
        assert_eq!(relay.from_link(cbor(0xb), T0), None);
        relay.from_link(message(6, Command::PING, &[])[0], T0);
        assert_eq!(relay.next_to_usb(T0), Some(cancel()));
        // Another channel passes the held one.
        assert_eq!(
            relay.next_to_usb(T0),
            Some(message(6, Command::PING, &[])[0])
        );
        assert_eq!(relay.next_to_usb(T0), None);
        // Keepalives and a long reply to A are all dropped.
        let later = T0 + DRAIN_TIMEOUT - Duration::from_millis(1);
        let reply = message(5, Command::CBOR, &[0xa; 100]);
        assert!(!relay.from_usb(&reply[0], later));
        assert_eq!(relay.next_to_usb(later + DRAIN_TIMEOUT / 2), None);
        assert!(!relay.from_usb(&reply[1], later));
        assert_eq!(relay.next_to_usb(later), Some(cbor(0xb)));
        assert!(relay.from_usb(&cbor(0xb), later));
    }

    #[test]
    fn an_unanswered_cancel_stops_holding_in_the_end() {
        let mut relay = lost(message(5, Command::PING, &[0; 100])[0]);
        // Only `CBOR` is cancelled.
        assert_eq!(relay.next_to_usb(T0), None);
        relay.from_link(cbor(0xb), T0);
        assert_eq!(relay.next_to_usb(T0), None);
        assert_eq!(relay.next_to_usb(T0 + DRAIN_TIMEOUT), Some(cbor(0xb)));
    }

    #[test]
    fn a_request_that_never_left_is_not_cancelled_or_waited_for() {
        let mut relay = open();
        relay.from_link(cbor(0xa), T0);
        relay.link_down(T0);
        assert_eq!(relay.next_to_usb(T0), None);
        relay.from_link(cbor(0xb), T0);
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xb)));
    }

    #[test]
    fn a_channel_too_many_gives_up_the_oldest_out_loud() {
        let mut relay = open();
        let ping = |c| message(c, Command::PING, &[])[0];
        for channel in 1..=CHANNELS as u32 {
            assert_eq!(relay.from_link(ping(channel), T0), None);
        }
        assert_eq!(relay.from_link(ping(100), T0), Some(other(1)));
        assert!(!relay.from_usb(&ping(1), T0));
        assert!(relay.from_usb(&ping(2), T0));
        assert!(relay.from_usb(&ping(100), T0));
    }

    #[test]
    fn every_broadcast_reply_is_passed_on() {
        let mut relay = open();
        for nonce in [1, 2] {
            relay.from_link(init_request(BROADCAST_CID, &[nonce; 8]), T0);
        }
        // This board's own INIT, then the two the computer asked for.
        for nonce in [9, 1, 2] {
            assert!(relay.from_usb(&init_request(BROADCAST_CID, &[nonce; 8]), T0));
        }
    }

    #[test]
    fn a_queued_cancel_or_error_does_not_make_a_sent_request_unsent() {
        for queued in [cancel(), error_packet(5, ErrorCode::OTHER)] {
            let mut relay = open();
            relay.from_link(cbor(0xa), T0);
            assert_eq!(relay.next_to_usb(T0), Some(cbor(0xa)));
            relay.from_link(queued, T0);
            relay.link_down(T0);
            assert_eq!(relay.next_to_usb(T0), Some(cancel()));
            relay.from_link(cbor(0xb), T0);
            assert_eq!(relay.next_to_usb(T0), None);
            assert!(!relay.from_usb(&cbor(0xa), T0));
            assert_eq!(relay.next_to_usb(T0), Some(cbor(0xb)));
        }
    }

    /// Request B queued behind A on one channel says nothing about A.
    #[test]
    fn a_queued_request_does_not_hide_the_sent_one_before_it() {
        let mut relay = open();
        relay.from_link(cbor(0xa), T0);
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xa)));
        relay.from_link(cbor(0xb), T0);
        relay.link_down(T0);
        assert_eq!(relay.next_to_usb(T0), Some(cancel()));
        relay.from_link(cbor(0xc), T0);
        // Held until A is done, and A's reply goes nowhere.
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(!relay.from_usb(&cbor(0xa), T0));
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xc)));
    }

    /// The authenticator refuses B and goes on with A.
    #[test]
    fn a_busy_answer_on_the_same_channel_does_not_forget_the_request_before_it() {
        let mut relay = open();
        for tag in [0xa, 0xb, 0xc] {
            relay.from_link(cbor(tag), T0);
            assert_eq!(relay.next_to_usb(T0), Some(cbor(tag)));
        }
        assert!(relay.from_usb(&busy(5), T0));
        assert!(relay.from_usb(&busy(5), T0));
        relay.link_down(T0);
        assert_eq!(relay.next_to_usb(T0), Some(cancel()));
        relay.from_link(cbor(0xd), T0);
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(!relay.from_usb(&cbor(0xa), T0));
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xd)));
    }

    #[test]
    fn a_busy_answer_after_the_link_dropped_leaves_the_drain() {
        let mut relay = open();
        for tag in [0xa, 0xb] {
            relay.from_link(cbor(tag), T0);
            assert_eq!(relay.next_to_usb(T0), Some(cbor(tag)));
        }
        relay.link_down(T0);
        assert_eq!(relay.next_to_usb(T0), Some(cancel()));
        relay.from_link(cbor(0xc), T0);
        assert!(!relay.from_usb(&busy(5), T0));
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(!relay.from_usb(&cbor(0xa), T0));
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xc)));
    }

    #[test]
    fn a_busy_answer_to_the_only_request_ends_it() {
        let mut relay = open();
        relay.from_link(cbor(0xa), T0);
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xa)));
        assert!(relay.from_usb(&busy(5), T0));
        assert!(!relay.from_usb(&cbor(0xa), T0));
        relay.link_down(T0);
        assert_eq!(relay.next_to_usb(T0), None);
    }

    /// `INIT` aborts what came before, so there is nothing left behind it.
    #[test]
    fn init_on_a_channel_replaces_the_request_on_it() {
        let mut relay = open();
        for report in [cbor(0xa), init_request(5, &[1; 8])] {
            relay.from_link(report, T0);
            assert_eq!(relay.next_to_usb(T0), Some(report));
        }
        assert!(relay.from_usb(&busy(5), T0));
        assert!(!relay.from_usb(&cbor(0xa), T0));
    }

    #[test]
    fn a_later_request_that_is_not_refused_ends_the_channel_when_answered() {
        let mut relay = open();
        for tag in [0xa, 0xb] {
            relay.from_link(cbor(tag), T0);
            assert_eq!(relay.next_to_usb(T0), Some(cbor(tag)));
        }
        assert!(relay.from_usb(&cbor(0xb), T0));
        relay.link_down(T0);
        assert_eq!(relay.next_to_usb(T0), None);
    }

    #[test]
    fn an_answered_request_is_not_cancelled() {
        let mut relay = open();
        relay.from_link(cbor(0xa), T0);
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xa)));
        assert!(relay.from_usb(&cbor(0xa), T0));
        relay.link_down(T0);
        assert_eq!(relay.next_to_usb(T0), None);
    }

    fn busy(channel: u32) -> Report {
        error_packet(channel, ErrorCode::CHANNEL_BUSY)
    }

    #[test]
    fn a_held_relay_answers_busy_and_hands_out_nothing() {
        let mut relay = open();
        relay.hold();
        // Also once the authenticator is powered up again for the key unit.
        relay.open();
        let long = message(5, Command::CBOR, &[2; 100]);
        assert_eq!(relay.from_link(long[0], T0), Some(busy(5)));
        assert_eq!(relay.from_link(long[1], T0), None);
        assert_eq!(relay.from_link(cancel(), T0), None);
        let init = init_request(BROADCAST_CID, &[1; 8]);
        assert_eq!(relay.from_link(init, T0), Some(busy(BROADCAST_CID)));
        assert_eq!(relay.next_to_usb(T0), None);
        // Neither the key unit's own replies nor anything else goes back.
        assert!(!relay.from_usb(&init, T0));
        assert!(!relay.from_usb(&cbor(0), T0));
        // Removing the authenticator does not lift the hold.
        assert!(relay.close().is_empty());
        relay.open();
        assert_eq!(relay.from_link(cbor(1), T0), Some(busy(5)));
    }

    #[test]
    fn holding_ends_what_was_in_flight() {
        let mut relay = open();
        relay.from_link(cbor(0xa), T0);
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xa)));
        relay.from_link(message(6, Command::PING, &[])[0], T0);
        assert_eq!(relay.hold(), [other(5), other(6)]);
        relay.open();
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(!relay.from_usb(&cbor(0xa), T0));
        relay.release();
        relay.open();
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(!relay.from_usb(&cbor(0xa), T0));
    }

    #[test]
    fn holding_forgets_a_cancel_and_the_drain() {
        let mut relay = lost(cbor(0xa));
        relay.from_link(cbor(0xb), T0);
        assert_eq!(relay.hold(), [other(5)]);
        relay.release();
        relay.open();
        assert_eq!(relay.next_to_usb(T0), None);
        relay.from_link(cbor(0xc), T0);
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xc)));
    }

    #[test]
    fn a_released_relay_waits_for_the_next_authenticator() {
        let mut relay = open();
        relay.hold();
        relay.release();
        // Its removal has not been reported yet.
        assert_eq!(relay.from_link(cbor(0xa), T0), Some(other(5)));
        assert_eq!(relay.next_to_usb(T0), None);
        relay.open();
        assert_eq!(relay.from_link(cbor(0xb), T0), None);
        assert_eq!(relay.next_to_usb(T0), Some(cbor(0xb)));
    }

    #[test]
    fn a_reply_reaches_the_computer_after_a_later_request_was_refused() {
        let (a, b) = (cbor(0xa), cbor(0xb));
        let (mut dongle, mut key) = (DongleRelay::new(), open());
        dongle.link_up();
        for report in [a, b] {
            assert_eq!(dongle.from_host(&report), FromHost::Forward(None));
            key.from_link(report, T0);
            assert_eq!(key.next_to_usb(T0), Some(report));
        }
        for reply in [busy(5), cbor(0xaa)] {
            assert!(key.from_usb(&reply, T0));
            assert!(dongle.from_key(&reply));
        }
    }

    /// The reviewer's sequence, through both boards.
    #[test]
    fn a_reply_from_before_a_reconnect_never_reaches_the_computer() {
        let (a, b) = (cbor(0xa), cbor(0xb));
        let (mut dongle, mut key) = (DongleRelay::new(), open());
        dongle.link_up();
        assert_eq!(dongle.from_host(&a), FromHost::Forward(None));
        key.from_link(a, T0);
        assert_eq!(key.next_to_usb(T0), Some(a));

        assert_eq!(dongle.link_down().count(), 1);
        key.link_down(T0);
        assert_eq!(key.next_to_usb(T0), Some(cancel()));

        dongle.link_up();
        assert_eq!(dongle.from_host(&b), FromHost::Forward(None));
        key.from_link(b, T0);
        assert_eq!(key.next_to_usb(T0), None);
        assert!(!key.from_usb(&a, T0));
        assert_eq!(key.next_to_usb(T0), Some(b));

        let reply_b = cbor(0xbb);
        assert!(key.from_usb(&reply_b, T0));
        assert!(dongle.from_key(&reply_b));
        let mut host: Exchange = Exchange::new(5, Command::CBOR);
        assert!(host.on_report(&reply_b).is_ok());
    }

    /// With approval on, as it is by default.
    fn asking() -> KeyRelay {
        let mut relay = KeyRelay::new();
        relay.open();
        relay
    }

    /// A `getAssertion` for `a`.
    fn sign_in(channel: u32) -> Report {
        message(channel, Command::CBOR, &[2, 0xa1, 1, 0x61, b'a'])[0]
    }

    fn cbor_status(channel: u32, status: Status) -> Report {
        message(channel, Command::CBOR, &[status.0])[0]
    }

    #[test]
    fn out_of_range_refuses_new_requests_until_back() {
        let mut relay = open();
        assert!(relay.set_range(true, None, T0).is_empty());
        assert_eq!(relay.from_link(request(), T0), Some(other(5)));
        let long = message(5, Command::CBOR, &[2; 100]);
        assert_eq!(relay.from_link(long[0], T0), Some(other(5)));
        assert_eq!(relay.from_link(long[1], T0), None);
        assert_eq!(relay.next_to_usb(T0), None);
        assert!(relay.set_range(false, None, T0).is_empty());
        assert_eq!(relay.from_link(request(), T0), None);
        assert_eq!(relay.next_to_usb(T0), Some(request()));
    }

    #[test]
    fn out_of_range_leaves_what_was_passed_on_to_finish() {
        let mut relay = open();
        let long = message(5, Command::CBOR, &[2; 100]);
        relay.from_link(long[0], T0);
        assert_eq!(relay.next_to_usb(T0), Some(long[0]));
        assert!(relay.set_range(true, None, T0).is_empty());
        // The rest of the message, then a cancel, then the reply.
        assert_eq!(relay.from_link(long[1], T0), None);
        assert_eq!(relay.next_to_usb(T0), Some(long[1]));
        assert_eq!(relay.from_link(cancel(), T0), None);
        assert_eq!(relay.next_to_usb(T0), Some(cancel()));
        assert!(relay.from_usb(&cbor(0), T0));
    }

    #[test]
    fn going_out_of_range_denies_the_waiting_request() {
        let mut relay = asking();
        relay.from_link(sign_in(5), T0);
        let id = relay.asking().unwrap().id;
        assert_eq!(
            relay.set_range(true, None, T0),
            [cbor_status(5, Status::OPERATION_DENIED)]
        );
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.take_event().unwrap().outcome, Outcome::Refused);
        // A late tap, keepalives and a second look do nothing.
        assert_eq!(relay.deny(id, T0), None);
        assert_eq!(relay.shown(id, T0), None);
        assert_eq!(relay.poll(T0 + Duration::from_secs(1)), None);
        assert!(relay.set_range(true, None, T0).is_empty());
        assert_eq!(relay.next_to_usb(T0), None);
        // Nothing is owed any more.
        assert!(relay.close().is_empty());
    }

    #[test]
    fn going_out_of_range_ends_a_partly_read_request() {
        let mut relay = asking();
        let long = message(5, Command::CBOR, &[2; 100]);
        assert_eq!(relay.from_link(long[0], T0), None);
        assert_eq!(relay.set_range(true, None, T0), [other(5)]);
        relay.set_range(false, None, T0);
        // Its rest does not bring it back.
        relay.from_link(long[1], T0);
        assert_eq!(relay.asking(), None);
    }

    #[test]
    fn going_out_of_range_ends_a_u2f_question() {
        // Register, with 32 bytes of challenge and of application ID.
        let mut apdu = alloc::vec![0, 1, 0, 0, 0, 0, 64];
        apdu.extend([7; 64]);
        let register = message(5, Command::MSG, &apdu);
        let send = |relay: &mut KeyRelay| {
            let replies = register.iter().map(|r| relay.from_link(*r, T0));
            replies.last().flatten()
        };
        let mut relay = asking();
        send(&mut relay);
        let id = relay.asking().unwrap().id;
        relay.shown(id, T0);
        relay.set_range(true, None, T0);
        send(&mut relay);
        assert_eq!(relay.next_to_usb(T0), None);
        relay.set_range(false, None, T0);
        // Asked again, and shown again before it passes.
        send(&mut relay);
        assert!(relay.asking().is_some_and(|a| a.id != id));
        assert_eq!(relay.next_to_usb(T0), None);
    }

    #[test]
    fn a_new_link_is_out_of_range_until_found_near() {
        let mut relay = open();
        let before = relay.link_drops();
        assert!(relay.set_range(true, Some(before), T0).is_empty());
        assert_eq!(relay.from_link(request(), T0), None);
        relay.link_down(T0);
        assert_eq!(relay.from_link(request(), T0), Some(other(5)));
        // A verdict on the old link, arriving late.
        relay.set_range(true, Some(before), T0);
        assert_eq!(relay.from_link(request(), T0), Some(other(5)));
        relay.set_range(true, Some(relay.link_drops()), T0);
        assert_eq!(relay.from_link(request(), T0), None);
    }

    #[test]
    fn a_lost_link_does_not_close_the_relay_without_the_lock() {
        let mut relay = open();
        relay.link_down(T0);
        assert_eq!(relay.from_link(request(), T0), None);
    }
}
