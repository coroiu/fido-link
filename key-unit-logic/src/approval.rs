//! Watches a registration or sign-in from the computer from the moment it is
//! asked until the authenticator has answered it, part of
//! [`KeyRelay`](crate::relay::KeyRelay). No I/O and no clock. Which requests ask
//! is [`bridge_core::approval`]'s; payloads and sites are never logged. How each
//! request ended is handed to the control loop for the
//! [activity log](crate::activity).
//!
//! **Touching the authenticator is what allows a request.** The key unit only
//! shows it, with a way to deny. Nothing of it reaches the authenticator until
//! the control loop says that the screen shows it, so that the authenticator
//! never asks for a touch that the screen does not explain.
//!
//! `CTAPHID_CBOR`, `CTAPHID_MSG` and `CTAPHID_PING` messages are reassembled
//! here first, so the authenticator sees nothing of one until all of it has been
//! read. Any other continuation packet is dropped: it could belong to a request
//! whose start was passed on while approval was off.
//!
//! A request on a channel that still waits for a reply is answered
//! `CHANNEL_BUSY`, whatever it is (`INIT` and `CANCEL` aside): the
//! authenticator's next reply there must be the one to the request on screen.
//!
//! Only `PING`, `MSG`, `CBOR`, `LOCK`, `WINK`, `INIT` and `CANCEL` reach the
//! authenticator; vendor and other commands are refused. After a denial or a
//! timeout nothing is asked for a moment, and what would ask is refused, so
//! that the computer cannot keep a question on screen.
//!
//! - **CTAP2**: until it is on screen the request waits, with `UPNEEDED`
//!   keepalives to the computer; then the authenticator has it and sends its
//!   own. Deny answers `OPERATION_DENIED`, silence `USER_ACTION_TIMEOUT`, and
//!   the relay sends `CTAPHID_CANCEL` to the authenticator and drops whatever
//!   it says. Other requests meanwhile are answered `CHANNEL_BUSY`.
//! - **U2F**: nothing can wait; the computer asks again and again. Until the
//!   request is on screen it is told "conditions not satisfied" (user presence
//!   needed) here; after that the same message, on its channel, passes one at a
//!   time. A denied one is told "conditions not satisfied" here for as long as
//!   it is repeated.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use bridge_core::approval::{self, Class, Operation, Site};
use bridge_core::ctap2::Status;
use bridge_core::ctaphid::{
    error_packet, keepalive_packet, Command, ErrorCode, Fragmenter, KeepaliveStatus, Packet,
    Reassembler, Report, TRANSACTION_TIMEOUT_MS,
};

use crate::activity::{Event, Outcome};

/// How long the user has.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(30);
pub const KEEPALIVE_PERIOD: Duration = Duration::from_millis(100);
/// Longest `CBOR`, `MSG` or `PING` request taken. More than a YubiKey accepts.
pub const MAX_REQUEST: usize = 4096;
/// Longest wait for the next packet of a request.
const FRAGMENT_TIMEOUT: Duration = Duration::from_millis(TRANSACTION_TIMEOUT_MS as u64);
/// A U2F request not repeated for this long has been given up.
const U2F_ABANDONED: Duration = Duration::from_secs(3);
/// A denied U2F request does not ask again while it is repeated within this.
const U2F_REFUSED: Duration = Duration::from_secs(5);
/// Nothing is asked for this long after a denial or a timeout.
pub const DENIAL_PAUSE: Duration = Duration::from_secs(3);
/// U2F status words.
const PRESENCE_NEEDED: [u8; 2] = [0x69, 0x85];
const U2F_OK: [u8; 2] = [0x90, 0x00];
const WRONG_LENGTH: [u8; 2] = [0x67, 0x00];
const UNSUPPORTED: [u8; 2] = [0x6d, 0x00];
/// Denied U2F messages remembered.
const REFUSALS: usize = 4;
/// Ended requests held for the control loop, which takes them every pass.
const ENDED: usize = 8;
/// `CTAP2_ERR_ACTION_TIMEOUT`: the authenticator gave up waiting for a touch.
const ACTION_TIMEOUT: u8 = 0x3a;

/// What the user is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// Tells this request from any other.
    pub id: u32,
    pub operation: Operation,
    pub site: Name,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Name {
    /// The relying party ID.
    Domain(String),
    /// U2F: the start of the application ID's hash.
    Hash([u8; 4]),
    /// The request is about the authenticator, not a site.
    Key,
}

impl From<Site<'_>> for Name {
    fn from(site: Site<'_>) -> Self {
        match site {
            Site::RpId(id) => Name::Domain(id.into()),
            Site::AppIdHash(&[a, b, c, d, ..]) => Name::Hash([a, b, c, d]),
            Site::Key => Name::Key,
        }
    }
}

/// What the relay is to do with a report.
pub(crate) enum Gated {
    /// Relay it as it is.
    Pass,
    /// Nothing reaches the authenticator; send this to the computer, if any.
    Reply(Option<Report>),
    /// A whole message for the authenticator.
    Release(Vec<Report>),
    /// Now waiting to be shown. The first report of the request.
    Hold(Report),
    /// The computer cancels the request that is being asked about.
    Cancel,
    /// Relay it, and drop what is still queued for its channel: it ends the
    /// request that was being asked about.
    Resync,
}

/// A request that is over before the authenticator answered it, for the relay to
/// take back.
pub(crate) struct Stop {
    pub(crate) cid: u32,
    /// `CBOR`, which `CTAPHID_CANCEL` stops; or else U2F.
    pub(crate) cbor: bool,
    /// The computer's answer, if it waits for one.
    pub(crate) reply: Option<Report>,
    pub(crate) event: Event,
}

/// What [`Gate::poll`] finds due.
pub(crate) enum Due {
    /// For the computer.
    Report(Report),
    /// The user had long enough.
    Stop(Stop),
}

enum Waiting {
    Ctap2 {
        cid: u32,
        /// Until it is on screen; empty once passed on.
        reports: Vec<Report>,
        deadline: Duration,
        keepalive: Duration,
    },
    U2f {
        request: U2fRequest,
        deadline: Duration,
        /// When the computer last asked.
        asked: Duration,
        /// On screen: the message may pass.
        shown: bool,
        /// Passed on and not yet answered.
        in_flight: bool,
    },
}

/// One U2F message on one channel.
struct U2fRequest {
    cid: u32,
    message: Vec<u8>,
}

/// A denied U2F message, on any channel.
struct Refusal {
    message: Vec<u8>,
    until: Duration,
}

/// Puts a new question, with its own `id`.
fn ask(
    ids: &mut u32,
    slot: &mut Option<(Ask, Waiting)>,
    operation: Operation,
    site: Name,
    waiting: Waiting,
) {
    *ids = ids.wrapping_add(1);
    let id = *ids;
    *slot = Some((
        Ask {
            id,
            operation,
            site,
        },
        waiting,
    ));
}

#[derive(Default)]
pub(crate) struct Gate {
    partial: Reassembler<MAX_REQUEST>,
    /// When the last packet of the partial message came.
    last_packet: Duration,
    waiting: Option<(Ask, Waiting)>,
    refused: VecDeque<Refusal>,
    /// Requests taken back from the authenticator that it has not answered yet:
    /// what it says decides how they are noted.
    stopping: VecDeque<(u32, Event)>,
    ids: u32,
    /// Nothing is asked before this.
    quiet_until: Duration,
    /// How requests ended, not yet taken.
    ended: VecDeque<Event>,
}

/// Notes how a request ended, pushing out the oldest note if nobody took it.
fn note(ended: &mut VecDeque<Event>, event: Event) {
    if ended.len() >= ENDED {
        ended.pop_front();
    }
    ended.push_back(event);
}

/// A message of one report.
fn single(cid: u32, command: Command, data: &[u8]) -> Option<Report> {
    Fragmenter::new(cid, command, data).ok()?.next()
}

fn status(cid: u32, status: Status) -> Option<Report> {
    single(cid, Command::CBOR, &[status.0])
}

/// Whether a reply's first packet says that the authenticator did it: signed,
/// registered or reset.
fn succeeded(command: Command, len: u16, data: &[u8]) -> bool {
    if command == Command::CBOR {
        data.first() == Some(&0)
    } else {
        // A U2F error is a bare status word, so anything longer is a reply.
        command == Command::MSG && (len > 2 || data.starts_with(&U2F_OK))
    }
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Self {
            partial: Reassembler::new(),
            last_packet: Duration::ZERO,
            waiting: None,
            refused: VecDeque::new(),
            stopping: VecDeque::new(),
            ids: 0,
            quiet_until: Duration::ZERO,
            ended: VecDeque::new(),
        }
    }

    /// Forgets a partly read request, returning the error for it.
    pub(crate) fn drop_partial(&mut self) -> Option<Report> {
        let partial = self
            .partial
            .pending_cid()
            .map(|cid| error_packet(cid, ErrorCode::OTHER));
        self.partial.reset();
        partial
    }

    /// Takes the question back, if there is one, to be noted as `outcome`.
    pub(crate) fn stop(&mut self, outcome: Outcome) -> Option<Stop> {
        let (ask, waiting) = self.waiting.take()?;
        let (cid, cbor, reply) = match waiting {
            Waiting::Ctap2 { cid, .. } => {
                let answer = match outcome {
                    Outcome::TimedOut => Status::USER_ACTION_TIMEOUT,
                    Outcome::Cancelled => Status::KEEPALIVE_CANCEL,
                    _ => Status::OPERATION_DENIED,
                };
                (cid, true, status(cid, answer))
            }
            Waiting::U2f {
                request, in_flight, ..
            } => {
                let cid = request.cid;
                // Only a message that was passed on is still unanswered.
                let reply = in_flight
                    .then(|| single(cid, Command::MSG, &PRESENCE_NEEDED))
                    .flatten();
                (cid, false, reply)
            }
        };
        Some(Stop {
            cid,
            cbor,
            reply,
            event: Event::new(ask.operation, ask.site, outcome),
        })
    }

    /// Takes the question back for a denial or a timeout, after which nothing is
    /// asked for a moment and a U2F message stays refused.
    fn refuse(&mut self, outcome: Outcome, now: Duration) -> Option<Stop> {
        self.quiet_until = now + DENIAL_PAUSE;
        if let Some((_, Waiting::U2f { request, .. })) = &self.waiting {
            if self.refused.len() >= REFUSALS {
                self.refused.pop_front();
            }
            self.refused.push_back(Refusal {
                message: request.message.clone(),
                until: now + U2F_REFUSED,
            });
        }
        self.stop(outcome)
    }

    /// Notes how a request ended.
    pub(crate) fn note(&mut self, event: Event) {
        note(&mut self.ended, event);
    }

    /// The request on `cid` was taken back from the authenticator: note it once
    /// that has said what it did.
    pub(crate) fn abandoned(&mut self, cid: u32, event: Event) {
        if self.stopping.len() >= ENDED {
            if let Some((_, oldest)) = self.stopping.pop_front() {
                self.note(oldest);
            }
        }
        self.stopping.push_back((cid, event));
    }

    /// A report for a request that was taken back. A success means the user was
    /// too late to stop the authenticator, though the computer gets nothing.
    pub(crate) fn answered_late(&mut self, report: &Report) {
        let Packet::Init {
            cid,
            command,
            len,
            data,
        } = Packet::parse(report)
        else {
            return;
        };
        if command == Command::KEEPALIVE {
            return;
        }
        let Some(at) = self.stopping.iter().position(|(c, _)| *c == cid) else {
            return;
        };
        if let Some((_, mut event)) = self.stopping.remove(at) {
            if succeeded(command, len, data) {
                event.outcome = Outcome::Withheld;
            }
            self.note(event);
        }
    }

    /// Notes the requests taken back that are no longer waited for.
    pub(crate) fn give_up(&mut self, waited_for: impl Fn(u32) -> bool) {
        let mut at = 0;
        while let Some(&(cid, _)) = self.stopping.get(at) {
            if waited_for(cid) {
                at += 1;
            } else if let Some((_, event)) = self.stopping.remove(at) {
                self.note(event);
            }
        }
    }

    /// The oldest ended request not yet taken.
    pub(crate) fn take_event(&mut self) -> Option<Event> {
        self.ended.pop_front()
    }

    /// Whether a request is being read or waits for the user.
    pub(crate) fn busy(&self) -> bool {
        self.partial.pending_cid().is_some() || self.waiting.is_some()
    }

    pub(crate) fn asking(&self) -> Option<Ask> {
        self.waiting.as_ref().map(|(ask, _)| ask.clone())
    }

    /// Whether a CTAP2 request is still waiting to be shown.
    pub(crate) fn unsent(&self) -> bool {
        matches!(&self.waiting, Some((_, Waiting::Ctap2 { reports, .. })) if !reports.is_empty())
    }

    /// The channel of the CTAP2 request that is being asked about.
    fn held_channel(&self) -> Option<u32> {
        match self.waiting {
            Some((_, Waiting::Ctap2 { cid, .. })) => Some(cid),
            _ => None,
        }
    }

    /// A report on its way to the authenticator. `owed`: a reply is still to
    /// come on its channel.
    pub(crate) fn take(&mut self, report: &Report, owed: bool, now: Duration) -> Gated {
        match Packet::parse(report) {
            Packet::Init { cid, command, .. } => self.start(report, cid, command, owed, now),
            Packet::Continuation { cid, .. } if self.partial.pending_cid() == Some(cid) => {
                self.collect(report, now)
            }
            Packet::Continuation { .. } => Gated::Reply(None),
        }
    }

    fn start(
        &mut self,
        report: &Report,
        cid: u32,
        command: Command,
        owed: bool,
        now: Duration,
    ) -> Gated {
        if command == Command::INIT {
            // Resynchronises its channel: what was there is over.
            if self.partial.pending_cid() == Some(cid) {
                self.partial.reset();
            }
            if self.held_channel() == Some(cid) {
                if let Some(stop) = self.stop(Outcome::Cancelled) {
                    self.note(stop.event);
                }
                return Gated::Resync;
            }
            return Gated::Pass;
        }
        if command == Command::CANCEL {
            if self.held_channel() == Some(cid) {
                return Gated::Cancel;
            }
            // A partial request is not being processed: nothing to cancel.
            return Gated::Pass;
        }
        if command == Command::ERROR {
            // Not the computer's to send, and never answered.
            return Gated::Reply(None);
        }
        // One transaction a channel: a reply says nothing of which request it
        // answers, so an earlier one's would end the question about this one.
        if self.held_channel().is_some() || owed {
            return Gated::Reply(Some(error_packet(cid, ErrorCode::CHANNEL_BUSY)));
        }
        if [Command::CBOR, Command::MSG, Command::PING].contains(&command) {
            return self.collect(report, now);
        }
        if ![Command::LOCK, Command::WINK].contains(&command) {
            if self.partial.pending_cid() == Some(cid) {
                self.partial.reset();
            }
            return Gated::Reply(Some(error_packet(cid, ErrorCode::INVALID_CMD)));
        }
        match self.partial.pending_cid() {
            Some(pending) if pending == cid => {
                self.partial.reset();
                Gated::Reply(Some(error_packet(cid, ErrorCode::INVALID_SEQ)))
            }
            Some(_) => Gated::Reply(Some(error_packet(cid, ErrorCode::CHANNEL_BUSY))),
            None => Gated::Pass,
        }
    }

    /// Adds a packet to the request being read, and acts on a whole one.
    fn collect(&mut self, report: &Report, now: Duration) -> Gated {
        self.last_packet = now;
        let message = match self.partial.push(report) {
            Ok(Some(message)) => message,
            Ok(None) => return Gated::Reply(None),
            Err(e) => return Gated::Reply(Some(error_packet(e.cid, e.code))),
        };
        let (cid, command) = (message.cid, message.command);
        let class = if command == Command::PING {
            Class::Forward
        } else if command == Command::MSG {
            approval::u2f(message.data)
        } else {
            approval::ctap2(message.data)
        };
        let reports = || -> Vec<Report> {
            // It fitted the framing on the way in.
            Fragmenter::new(cid, command, message.data)
                .map(Iterator::collect)
                .unwrap_or_default()
        };
        match class {
            Class::Forward => Gated::Release(reports()),
            Class::Invalid if command == Command::MSG => {
                Gated::Reply(single(cid, command, &WRONG_LENGTH))
            }
            Class::Invalid => Gated::Reply(status(cid, Status::INVALID_CBOR)),
            Class::Unsupported if command == Command::MSG => {
                Gated::Reply(single(cid, command, &UNSUPPORTED))
            }
            Class::Unsupported => Gated::Reply(status(cid, Status::INVALID_COMMAND)),
            Class::Ask(operation, site) if command == Command::MSG => {
                let presence = || Gated::Reply(single(cid, command, &PRESENCE_NEEDED));
                if let Some(refusal) = self
                    .refused
                    .iter_mut()
                    .find(|r| r.message == message.data && now < r.until)
                {
                    refusal.until = now + U2F_REFUSED;
                    return presence();
                }
                match &mut self.waiting {
                    Some((
                        _,
                        Waiting::U2f {
                            request,
                            asked,
                            shown,
                            in_flight,
                            ..
                        },
                    )) if request.cid == cid && request.message == message.data => {
                        *asked = now;
                        if *shown && !*in_flight {
                            *in_flight = true;
                            return Gated::Release(reports());
                        }
                    }
                    Some(_) => {}
                    None if now < self.quiet_until => {}
                    None => {
                        let waiting = Waiting::U2f {
                            request: U2fRequest {
                                cid,
                                message: message.data.into(),
                            },
                            deadline: now + APPROVAL_TIMEOUT,
                            asked: now,
                            shown: false,
                            in_flight: false,
                        };
                        let site = site.into();
                        ask(&mut self.ids, &mut self.waiting, operation, site, waiting);
                    }
                }
                presence()
            }
            Class::Ask(operation, site) if now < self.quiet_until => {
                let event = Event::new(operation, site.into(), Outcome::Refused);
                note(&mut self.ended, event);
                Gated::Reply(status(cid, Status::OPERATION_DENIED))
            }
            // The authenticator has a U2F message and may yet sign it: that
            // question stays until it has answered.
            Class::Ask(..)
                if matches!(
                    self.waiting,
                    Some((
                        _,
                        Waiting::U2f {
                            in_flight: true,
                            ..
                        }
                    ))
                ) =>
            {
                Gated::Reply(Some(error_packet(cid, ErrorCode::CHANNEL_BUSY)))
            }
            Class::Ask(operation, site) => {
                let reports = reports();
                let Some(&first) = reports.first() else {
                    return Gated::Reply(None);
                };
                let site = site.into();
                let waiting = Waiting::Ctap2 {
                    cid,
                    reports,
                    deadline: now + APPROVAL_TIMEOUT,
                    keepalive: now,
                };
                // Takes the place of a U2F question.
                if let Some(stop) = self.stop(Outcome::Cancelled) {
                    self.note(stop.event);
                }
                ask(&mut self.ids, &mut self.waiting, operation, site, waiting);
                Gated::Hold(first)
            }
        }
    }

    /// The screen shows question `id`. Returns the request to pass on, if it
    /// was waiting for that.
    pub(crate) fn shown(&mut self, id: u32, now: Duration) -> Option<Vec<Report>> {
        match self.waiting.as_mut().filter(|(ask, _)| ask.id == id) {
            Some((
                _,
                Waiting::Ctap2 {
                    reports, deadline, ..
                },
            )) if now < *deadline && !reports.is_empty() => Some(core::mem::take(reports)),
            Some((_, Waiting::U2f { shown, .. })) => {
                *shown = true;
                None
            }
            _ => None,
        }
    }

    /// The user denies question `id`. Nothing for one that has gone.
    pub(crate) fn deny(&mut self, id: u32, now: Duration) -> Option<Stop> {
        let (_, waiting) = self.waiting.as_ref().filter(|(ask, _)| ask.id == id)?;
        let (Waiting::Ctap2 { deadline, .. } | Waiting::U2f { deadline, .. }) = waiting;
        // Too late, whatever the screen still showed.
        let outcome = if now < *deadline {
            Outcome::Denied
        } else {
            Outcome::TimedOut
        };
        self.refuse(outcome, now)
    }

    /// What is due: to the computer, or a question whose time is up.
    pub(crate) fn poll(&mut self, now: Duration) -> Option<Due> {
        if let Some(cid) = self.partial.pending_cid() {
            if now.saturating_sub(self.last_packet) >= FRAGMENT_TIMEOUT {
                self.partial.reset();
                return Some(Due::Report(error_packet(cid, ErrorCode::MSG_TIMEOUT)));
            }
        }
        match &mut self.waiting {
            Some((
                _,
                Waiting::Ctap2 {
                    cid,
                    reports,
                    deadline,
                    keepalive,
                },
            )) => {
                if now >= *deadline {
                    self.refuse(Outcome::TimedOut, now).map(Due::Stop)
                } else if !reports.is_empty() && now >= *keepalive {
                    // Once passed on, the authenticator sends its own.
                    *keepalive = now + KEEPALIVE_PERIOD;
                    let status = KeepaliveStatus::UP_NEEDED;
                    Some(Due::Report(keepalive_packet(*cid, status)))
                } else {
                    None
                }
            }
            Some((
                _,
                Waiting::U2f {
                    deadline,
                    asked,
                    in_flight,
                    ..
                },
            )) => {
                if now >= *deadline {
                    self.refuse(Outcome::TimedOut, now).map(Due::Stop)
                } else if !*in_flight && now.saturating_sub(*asked) >= U2F_ABANDONED {
                    self.stop(Outcome::Cancelled).map(Due::Stop)
                } else {
                    None
                }
            }
            None => None,
        }
    }

    /// A report from the authenticator on its way to the computer: its answer
    /// ends the question. A reply to `INIT` is none: one may come late, to an
    /// `INIT` from before the request.
    pub(crate) fn answered(&mut self, report: &Report) {
        let Packet::Init {
            cid,
            command,
            len,
            data,
        } = Packet::parse(report)
        else {
            return;
        };
        if command == Command::KEEPALIVE || command == Command::INIT {
            return;
        }
        let done = succeeded(command, len, data);
        let outcome = match self.waiting.as_mut() {
            Some((
                _,
                Waiting::Ctap2 {
                    cid: asked,
                    reports,
                    ..
                },
            )) if *asked == cid && reports.is_empty() => {
                let code = data.first().copied().filter(|_| command == Command::CBOR);
                match code {
                    _ if done => Outcome::Succeeded,
                    Some(ACTION_TIMEOUT) => Outcome::TimedOut,
                    Some(c) if c == Status::USER_ACTION_TIMEOUT.0 => Outcome::TimedOut,
                    Some(c) if c == Status::KEEPALIVE_CANCEL.0 => Outcome::Cancelled,
                    _ => Outcome::Failed,
                }
            }
            Some((
                _,
                Waiting::U2f {
                    request, in_flight, ..
                },
            )) if request.cid == cid && *in_flight => {
                let waits =
                    command == Command::MSG && len == 2 && data.starts_with(&PRESENCE_NEEDED);
                if waits || command == Command::ERROR {
                    *in_flight = false;
                    return;
                }
                if done {
                    Outcome::Succeeded
                } else {
                    Outcome::Failed
                }
            }
            _ => return,
        };
        if let Some(stop) = self.stop(outcome) {
            self.note(stop.event);
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use bridge_core::ctaphid::{init_request, BROADCAST_CID};

    use super::*;
    use crate::relay::KeyRelay;

    const T0: Duration = Duration::from_secs(100);
    const CID: u32 = 5;

    fn after(ms: u64) -> Duration {
        T0 + Duration::from_millis(ms)
    }

    fn message(cid: u32, command: Command, data: &[u8]) -> Vec<Report> {
        Fragmenter::new(cid, command, data).unwrap().collect()
    }

    /// `getAssertion` for `a.io` with `extra` more bytes of an unknown entry,
    /// and `up` if given.
    fn assertion(extra: u8, up: Option<bool>) -> Vec<u8> {
        let mut data = vec![0x02, 0xa2, 0x01, 0x64];
        data.extend(b"a.io");
        data.extend([0x02, 0x58, extra]);
        data.extend(core::iter::repeat_n(7, extra.into()));
        if let Some(up) = up {
            data[1] = 0xa3;
            data.extend([0x05, 0xa1, 0x62, b'u', b'p', 0xf4 + u8::from(up)]);
        }
        data
    }

    fn open() -> KeyRelay {
        let mut relay = KeyRelay::new();
        relay.open();
        relay
    }

    fn send(relay: &mut KeyRelay, reports: &[Report], now: Duration) -> Vec<Report> {
        reports
            .iter()
            .filter_map(|r| relay.from_link(*r, now))
            .collect()
    }

    fn to_key(relay: &mut KeyRelay) -> Vec<Report> {
        core::iter::from_fn(|| relay.next_to_usb(T0)).collect()
    }

    fn answer(cid: u32, status: Status) -> Report {
        message(cid, Command::CBOR, &[status.0])[0]
    }

    /// A relay asking about a request of several reports.
    fn asking() -> (KeyRelay, Vec<Report>, u32) {
        let mut relay = open();
        let request = message(CID, Command::CBOR, &assertion(200, None));
        assert!(request.len() > 3);
        assert!(send(&mut relay, &request, T0).is_empty());
        let ask = relay.asking().unwrap();
        assert_eq!(ask.operation, Operation::SignIn);
        assert_eq!(ask.site, Name::Domain("a.io".into()));
        (relay, request, ask.id)
    }

    #[test]
    fn nothing_reaches_the_key_until_it_is_on_screen() {
        let (mut relay, request, id) = asking();
        assert!(to_key(&mut relay).is_empty());
        // Another question's being shown does not count.
        assert_eq!(relay.shown(id + 1, T0), None);
        assert!(to_key(&mut relay).is_empty());
        assert_eq!(relay.shown(id, after(10)), None);
        assert_eq!(to_key(&mut relay), request);
        // Said again on every pass, and passed on once.
        assert_eq!(relay.shown(id, after(20)), None);
        assert!(to_key(&mut relay).is_empty());
        // Asked about until the key answers; its keepalives are its own.
        assert_eq!(relay.poll(after(1000)), None);
        assert!(relay.from_usb(&up_needed(), after(1000)));
        assert!(relay.usage().busy);
        assert!(relay.asking().is_some());
        assert!(relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(relay.asking(), None);
        assert_eq!(outcomes(&mut relay), [Outcome::Succeeded]);
    }

    fn up_needed() -> Report {
        keepalive_packet(CID, KeepaliveStatus::UP_NEEDED)
    }

    fn cancel_of(cid: u32) -> Report {
        message(cid, Command::CANCEL, &[])[0]
    }

    /// Asking, with the request on screen and all of it at the key.
    fn at_the_key() -> (KeyRelay, Vec<Report>, u32) {
        let (mut relay, request, id) = asking();
        relay.shown(id, T0);
        assert_eq!(to_key(&mut relay), request);
        (relay, request, id)
    }

    #[test]
    fn what_the_key_says_ends_the_question() {
        for (status, outcome) in [
            (Status(0), Outcome::Succeeded),
            (Status::OPERATION_DENIED, Outcome::Failed),
            (Status::USER_ACTION_TIMEOUT, Outcome::TimedOut),
            (Status(ACTION_TIMEOUT), Outcome::TimedOut),
            (Status::KEEPALIVE_CANCEL, Outcome::Cancelled),
        ] {
            let (mut relay, ..) = at_the_key();
            assert!(relay.from_usb(&answer(CID, status), T0));
            assert_eq!(relay.asking(), None);
            assert_eq!(outcomes(&mut relay), [outcome], "{status:?}");
        }
        let (mut relay, ..) = at_the_key();
        assert!(relay.from_usb(&error_packet(CID, ErrorCode::CHANNEL_BUSY), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Failed]);
    }

    /// A reply does not say which request it answers: an earlier one's must not
    /// end the question about a later one.
    #[test]
    fn nothing_is_taken_on_a_channel_that_waits_for_a_reply() {
        let info = message(CID, Command::CBOR, &[4]);
        let sign_in = message(CID, Command::CBOR, &assertion(0, None));
        let busy = error_packet(CID, ErrorCode::CHANNEL_BUSY);
        for handed_over in [false, true] {
            let mut relay = open();
            assert!(send(&mut relay, &info, T0).is_empty());
            if handed_over {
                assert_eq!(to_key(&mut relay), info);
            }
            assert_eq!(send(&mut relay, &sign_in, T0), [busy]);
            assert_eq!(relay.asking(), None);
            // Nor a second one that needs no question, nor a `WINK`.
            for other in [&info, &message(CID, Command::WINK, &[])] {
                assert_eq!(send(&mut relay, other, T0), [busy]);
            }
            if !handed_over {
                assert_eq!(to_key(&mut relay), info);
            }
            assert!(relay.from_usb(&answer(CID, Status(0)), T0));
            assert_eq!(relay.take_event(), None);
            // Once answered, it is asked about.
            assert!(send(&mut relay, &sign_in, T0).is_empty());
            assert!(relay.asking().is_some());
        }
    }

    /// As a browser does it, waiting for each reply.
    #[test]
    fn get_info_a_pre_flight_and_a_sign_in_follow_on_one_channel() {
        let mut relay = open();
        for silent in [
            message(CID, Command::CBOR, &[4]),
            message(CID, Command::CBOR, &assertion(100, Some(false))),
        ] {
            assert!(send(&mut relay, &silent, T0).is_empty());
            assert_eq!(to_key(&mut relay), silent);
            // A reply of two reports.
            for report in message(CID, Command::CBOR, &[0; 100]) {
                assert!(relay.from_usb(&report, T0));
            }
        }
        let sign_in = message(CID, Command::CBOR, &assertion(0, None));
        assert!(send(&mut relay, &sign_in, T0).is_empty());
        let id = relay.asking().unwrap().id;
        relay.shown(id, T0);
        assert_eq!(to_key(&mut relay), sign_in);
        assert!(relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Succeeded]);
    }

    #[test]
    fn deny_stops_the_key_and_drops_what_it_says() {
        let (mut relay, _, id) = at_the_key();
        assert_eq!(
            relay.deny(id, after(1000)),
            Some(answer(CID, Status::OPERATION_DENIED))
        );
        assert_eq!(relay.asking(), None);
        assert_eq!(to_key(&mut relay), [cancel_of(CID)]);
        // Noted once the key has said what it did.
        assert_eq!(relay.take_event(), None);
        assert!(!relay.from_usb(&up_needed(), T0));
        assert_eq!(relay.take_event(), None);
        assert!(!relay.from_usb(&answer(CID, Status::KEEPALIVE_CANCEL), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Denied]);
        // Twice is nothing.
        assert_eq!(relay.deny(id, after(1100)), None);
        assert!(relay.close().is_empty());
    }

    /// The touch beat the `CANCEL`: the reply is still not passed on, and the
    /// log does not call it denied.
    #[test]
    fn a_touch_that_beats_deny_is_not_passed_on_and_not_called_denied() {
        let (mut relay, _, id) = at_the_key();
        relay.deny(id, T0);
        let signature = message(CID, Command::CBOR, &[0; 100]);
        for report in &signature {
            assert!(!relay.from_usb(report, T0));
        }
        assert_eq!(outcomes(&mut relay), [Outcome::Withheld]);
    }

    /// The reply is here before the tap: it goes on, and the tap does nothing.
    #[test]
    fn deny_after_the_reply_does_nothing() {
        let (mut relay, _, id) = at_the_key();
        let signature = message(CID, Command::CBOR, &[0; 100]);
        assert!(relay.from_usb(&signature[0], T0));
        assert_eq!(relay.deny(id, T0), None);
        assert!(relay.from_usb(&signature[1], T0));
        assert!(to_key(&mut relay).is_empty());
        assert_eq!(outcomes(&mut relay), [Outcome::Succeeded]);
    }

    #[test]
    fn a_key_that_never_answers_the_cancel_is_noted_in_the_end() {
        let (mut relay, _, id) = at_the_key();
        relay.deny(id, T0);
        assert_eq!(to_key(&mut relay), [cancel_of(CID)]);
        assert_eq!(relay.poll(after(2999)), None);
        assert_eq!(relay.take_event(), None);
        assert_eq!(relay.poll(after(3000)), None);
        assert_eq!(outcomes(&mut relay), [Outcome::Denied]);
        // So is one that leaves, or that a menu job takes.
        let ends: [fn(&mut KeyRelay); 2] = [|r| drop(r.close()), |r| drop(r.hold())];
        for end in ends {
            let (mut relay, _, id) = at_the_key();
            relay.deny(id, T0);
            end(&mut relay);
            assert_eq!(outcomes(&mut relay), [Outcome::Denied]);
        }
    }

    /// Deny while the request is still on its way out of the OUT endpoint.
    #[test]
    fn deny_part_way_to_the_key_stops_the_rest_and_cancels() {
        let (mut relay, request, id) = asking();
        relay.shown(id, T0);
        assert_eq!(relay.next_to_usb(T0), Some(request[0]));
        relay.deny(id, T0);
        assert_eq!(to_key(&mut relay), [cancel_of(CID)]);
        // Before any of it was handed over, there is nothing to cancel.
        let (mut relay, _, id) = asking();
        relay.shown(id, T0);
        assert_eq!(
            relay.deny(id, T0),
            Some(answer(CID, Status::OPERATION_DENIED))
        );
        assert!(to_key(&mut relay).is_empty());
        assert_eq!(outcomes(&mut relay), [Outcome::Denied]);
    }

    #[test]
    fn the_next_request_on_the_channel_waits_for_the_stopped_one() {
        let (mut relay, _, id) = at_the_key();
        relay.deny(id, T0);
        let info = message(CID, Command::CBOR, &[4]);
        assert!(send(&mut relay, &info, T0).is_empty());
        assert_eq!(to_key(&mut relay), [cancel_of(CID)]);
        assert!(!relay.from_usb(&answer(CID, Status::KEEPALIVE_CANCEL), T0));
        assert_eq!(to_key(&mut relay), info);
        assert!(relay.from_usb(&answer(CID, Status(0)), T0));
    }

    #[test]
    fn a_partial_request_is_not_passed_on_and_times_out() {
        let mut relay = open();
        let request = message(CID, Command::CBOR, &assertion(200, None));
        assert!(send(&mut relay, &request[..2], T0).is_empty());
        assert!(to_key(&mut relay).is_empty());
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.poll(after(2999)), None);
        assert_eq!(
            relay.poll(after(3000)),
            Some(error_packet(CID, ErrorCode::MSG_TIMEOUT))
        );
        assert!(relay.close().is_empty());
    }

    #[test]
    fn a_silent_request_passes_at_once() {
        let mut relay = open();
        let request = message(CID, Command::CBOR, &assertion(100, Some(false)));
        assert!(send(&mut relay, &request, T0).is_empty());
        assert_eq!(relay.asking(), None);
        assert_eq!(to_key(&mut relay), request);
    }

    #[test]
    fn the_computer_is_kept_waiting_with_keepalives() {
        let (mut relay, ..) = asking();
        let keepalive = keepalive_packet(CID, KeepaliveStatus::UP_NEEDED);
        assert_eq!(relay.poll(T0), Some(keepalive));
        assert_eq!(relay.poll(after(99)), None);
        assert_eq!(relay.poll(after(100)), Some(keepalive));
        assert_eq!(relay.poll(after(29_999)), Some(keepalive));
    }

    #[test]
    fn denial_and_silence_answer_and_reach_nothing() {
        let (mut relay, _, id) = asking();
        assert_eq!(
            relay.deny(id, T0),
            Some(answer(CID, Status::OPERATION_DENIED))
        );
        assert!(to_key(&mut relay).is_empty());
        assert!(relay.close().is_empty());

        let (mut relay, _, id) = asking();
        assert_eq!(
            relay.poll(T0 + APPROVAL_TIMEOUT),
            Some(answer(CID, Status::USER_ACTION_TIMEOUT))
        );
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.shown(id, T0 + APPROVAL_TIMEOUT), None);
        assert!(to_key(&mut relay).is_empty());
        assert!(relay.close().is_empty());

        // On screen too late, before the timeout was noticed.
        let (mut relay, _, id) = asking();
        assert_eq!(relay.shown(id, T0 + APPROVAL_TIMEOUT), None);
        assert!(to_key(&mut relay).is_empty());

        // A key that is never touched: it is stopped, and a touch that still
        // gets there is not passed on.
        let (mut relay, ..) = at_the_key();
        assert_eq!(
            relay.poll(T0 + APPROVAL_TIMEOUT),
            Some(answer(CID, Status::USER_ACTION_TIMEOUT))
        );
        assert_eq!(to_key(&mut relay), [cancel_of(CID)]);
        assert!(!relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Withheld]);
    }

    #[test]
    fn the_computer_can_cancel_what_the_key_has() {
        let (mut relay, ..) = at_the_key();
        let cancel = cancel_of(CID);
        assert_eq!(relay.from_link(cancel, T0), None);
        assert_eq!(to_key(&mut relay), [cancel]);
        // The key has the last word, also if it was touched first.
        assert!(relay.asking().is_some());
        assert!(relay.from_usb(&answer(CID, Status::KEEPALIVE_CANCEL), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Cancelled]);

        let (mut relay, ..) = at_the_key();
        relay.from_link(cancel, T0);
        assert!(relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Succeeded]);

        // Only part of it got there: answered here, and stopped.
        let (mut relay, request, id) = asking();
        relay.shown(id, T0);
        assert_eq!(relay.next_to_usb(T0), Some(request[0]));
        assert_eq!(
            relay.from_link(cancel, T0),
            Some(answer(CID, Status::KEEPALIVE_CANCEL))
        );
        assert_eq!(to_key(&mut relay), [cancel]);
    }

    #[test]
    fn init_ends_a_question_and_keeps_the_rest_of_it_from_the_key() {
        let (mut relay, request, id) = asking();
        relay.shown(id, T0);
        assert_eq!(relay.next_to_usb(T0), Some(request[0]));
        let init = init_request(CID, &[1; 8]);
        assert_eq!(relay.from_link(init, T0), None);
        assert_eq!(to_key(&mut relay), [init]);
        assert_eq!(relay.asking(), None);
    }

    #[test]
    fn a_lost_link_cancels_and_still_notes_a_touch() {
        let (mut relay, ..) = at_the_key();
        relay.link_down(T0);
        assert_eq!(relay.asking(), None);
        assert_eq!(to_key(&mut relay), [cancel_of(CID)]);
        assert!(!relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Withheld]);
    }

    #[test]
    fn going_out_of_range_or_a_menu_job_takes_the_question_from_the_key() {
        let (mut relay, ..) = at_the_key();
        assert_eq!(
            relay.set_range(true, None, T0),
            [answer(CID, Status::OPERATION_DENIED)]
        );
        assert_eq!(to_key(&mut relay), [cancel_of(CID)]);
        assert!(!relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Withheld]);

        let (mut relay, ..) = at_the_key();
        assert_eq!(relay.close(), [error_packet(CID, ErrorCode::OTHER)]);
        assert!(!relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Cancelled]);
    }

    #[test]
    fn cancel_ends_the_question() {
        let (mut relay, _, id) = asking();
        let cancel = message(CID, Command::CANCEL, &[]);
        assert_eq!(
            send(&mut relay, &cancel, T0),
            [answer(CID, Status::KEEPALIVE_CANCEL)]
        );
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.shown(id, T0), None);
        assert!(to_key(&mut relay).is_empty());
        // Answered: nothing is owed any more.
        assert!(relay.close().is_empty());
    }

    #[test]
    fn others_are_told_busy_and_init_resynchronises() {
        let (mut relay, _, id) = asking();
        for command in [Command::CBOR, Command::PING] {
            assert_eq!(
                send(&mut relay, &message(6, command, &[4]), T0),
                [error_packet(6, ErrorCode::CHANNEL_BUSY)]
            );
        }
        // A new channel can be had meanwhile.
        let init = init_request(BROADCAST_CID, &[1; 8]);
        assert_eq!(relay.from_link(init, T0), None);
        assert_eq!(to_key(&mut relay), [init]);
        // `INIT` on the channel drops what waited there.
        let init = init_request(CID, &[1; 8]);
        assert_eq!(relay.from_link(init, T0), None);
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.shown(id, T0), None);
        assert_eq!(to_key(&mut relay), [init]);
    }

    /// `getInfo`, `INIT` without waiting, the `getInfo` reply, a sign-in, and
    /// only then the reply to that `INIT`.
    #[test]
    fn a_late_init_reply_does_not_end_the_question() {
        let mut relay = open();
        let info = message(CID, Command::CBOR, &[4]);
        assert!(send(&mut relay, &info, T0).is_empty());
        assert_eq!(to_key(&mut relay), info);
        let init = init_request(CID, &[1; 8]);
        assert_eq!(relay.from_link(init, T0), None);
        assert_eq!(to_key(&mut relay), [init]);
        assert!(relay.from_usb(&answer(CID, Status(0)), T0));

        let request = message(CID, Command::CBOR, &assertion(0, None));
        assert!(send(&mut relay, &request, T0).is_empty());
        let id = relay.asking().unwrap().id;
        relay.shown(id, T0);
        assert_eq!(to_key(&mut relay), request);
        relay.from_usb(&message(CID, Command::INIT, &[0; 17])[0], T0);
        assert_eq!(relay.asking().map(|a| a.id), Some(id));
        assert_eq!(outcomes(&mut relay), []);

        assert!(relay.from_usb(&answer(CID, Status(0)), T0));
        assert_eq!(relay.asking(), None);
        assert_eq!(outcomes(&mut relay), [Outcome::Succeeded]);
    }

    #[test]
    fn an_answer_to_an_earlier_question_does_nothing() {
        let (mut relay, request, old) = asking();
        send(&mut relay, &message(CID, Command::CANCEL, &[]), T0);
        send(&mut relay, &request, T0);
        assert_eq!(relay.shown(old, T0), None);
        assert!(to_key(&mut relay).is_empty());
        assert!(relay.asking().is_some_and(|a| a.id != old));
    }

    #[test]
    fn a_lost_key_or_link_drops_the_question() {
        let (mut relay, _, id) = asking();
        assert_eq!(relay.close(), [error_packet(CID, ErrorCode::OTHER)]);
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.shown(id, T0), None);

        let (mut relay, ..) = asking();
        relay.link_down(T0);
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.poll(T0), None);
        assert!(to_key(&mut relay).is_empty());

        let (mut relay, ..) = asking();
        relay.hold();
        assert_eq!(relay.asking(), None);
    }

    #[test]
    fn a_request_that_cannot_be_read_is_refused() {
        let mut relay = open();
        assert_eq!(
            send(&mut relay, &message(CID, Command::CBOR, &[2, 0xff]), T0),
            [answer(CID, Status::INVALID_CBOR)]
        );
        assert!(to_key(&mut relay).is_empty());
        let long = message(CID, Command::CBOR, &[0; MAX_REQUEST + 1]);
        assert_eq!(
            relay.from_link(long[0], T0),
            Some(error_packet(CID, ErrorCode::INVALID_LEN))
        );
    }

    #[test]
    fn with_approval_off_everything_passes() {
        let mut relay = open();
        relay.set_approval(false, T0);
        let request = message(CID, Command::CBOR, &assertion(100, None));
        assert!(send(&mut relay, &request, T0).is_empty());
        assert_eq!(relay.asking(), None);
        assert_eq!(to_key(&mut relay), request);
    }

    fn u2f_sign() -> Vec<Report> {
        let mut apdu = vec![0, 2, 3, 0, 0, 0, 65];
        apdu.extend([1; 32]);
        apdu.extend([0xab; 32]);
        apdu.push(0);
        message(CID, Command::MSG, &apdu)
    }

    fn presence() -> Report {
        message(CID, Command::MSG, &PRESENCE_NEEDED)[0]
    }

    /// A relay with `u2f_sign` on screen.
    fn u2f_shown() -> (KeyRelay, u32) {
        let mut relay = open();
        assert_eq!(send(&mut relay, &u2f_sign(), T0), [presence()]);
        let id = relay.asking().unwrap().id;
        relay.shown(id, T0);
        (relay, id)
    }

    #[test]
    fn u2f_passes_once_on_screen_one_at_a_time_until_the_key_answers() {
        let mut relay = open();
        let request = u2f_sign();
        assert_eq!(send(&mut relay, &request, T0), [presence()]);
        let ask = relay.asking().unwrap();
        assert_eq!(ask.site, Name::Hash([0xab; 4]));
        // Asking again is the same question, and waits for the screen.
        assert_eq!(send(&mut relay, &request, after(500)), [presence()]);
        assert_eq!(relay.asking().map(|a| a.id), Some(ask.id));
        assert!(to_key(&mut relay).is_empty());

        assert_eq!(relay.shown(ask.id, after(600)), None);
        assert!(send(&mut relay, &request, after(700)).is_empty());
        assert_eq!(to_key(&mut relay), request);
        // Not touched yet.
        assert!(relay.from_usb(&presence(), T0));
        assert!(relay.asking().is_some());
        assert!(send(&mut relay, &request, after(800)).is_empty());
        assert_eq!(to_key(&mut relay), request);
        let signature = message(CID, Command::MSG, &[1; 80]);
        assert!(relay.from_usb(&signature[0], T0));
        assert_eq!(relay.asking(), None);
        assert!(relay.from_usb(&signature[1], T0));
        assert_eq!(outcomes(&mut relay), [Outcome::Succeeded]);
        assert_eq!(send(&mut relay, &request, after(900)), [presence()]);
        assert!(relay.asking().is_some_and(|a| a.id != ask.id));
    }

    #[test]
    fn a_u2f_denial_between_polls_reaches_nothing_and_holds() {
        let (mut relay, id) = u2f_shown();
        // Nothing of the computer's is waiting for an answer.
        assert_eq!(relay.deny(id, after(100)), None);
        assert_eq!(outcomes(&mut relay), [Outcome::Denied]);
        // Polls well past the pause, and from another channel.
        for ms in [200, 4_000, 8_000, 12_000, 16_000] {
            assert_eq!(send(&mut relay, &u2f_sign(), after(ms)), [presence()]);
            assert_eq!(relay.asking(), None);
        }
        let other = u2f_message(6, 1, 3);
        assert_eq!(send(&mut relay, &other, after(16_100)).len(), 1);
        assert_eq!(relay.asking(), None);
        assert!(to_key(&mut relay).is_empty());
        // Once the computer has stopped for a while, it is a new request.
        send(&mut relay, &u2f_sign(), after(30_000));
        assert!(relay.asking().is_some());
    }

    #[test]
    fn a_u2f_denial_while_the_key_has_the_poll_answers_it_and_drops_the_reply() {
        for (reply, outcome) in [
            (presence(), Outcome::Denied),
            (message(CID, Command::MSG, &[1; 40])[0], Outcome::Withheld),
        ] {
            let (mut relay, id) = u2f_shown();
            send(&mut relay, &u2f_sign(), T0);
            assert_eq!(to_key(&mut relay), u2f_sign());
            assert_eq!(relay.deny(id, T0), Some(presence()));
            // U2F has no `CANCEL`.
            assert!(to_key(&mut relay).is_empty());
            assert!(!relay.from_usb(&reply, T0));
            assert_eq!(outcomes(&mut relay), [outcome]);
            assert_eq!(send(&mut relay, &u2f_sign(), after(100)), [presence()]);
            assert!(to_key(&mut relay).is_empty());
        }
    }

    #[test]
    fn taking_back_a_u2f_question_between_polls_leaves_its_channel_alone() {
        let ping = message(CID, Command::PING, &[1]);
        let (mut relay, id) = u2f_shown();
        assert!(send(&mut relay, &ping, T0).is_empty());
        assert_eq!(relay.deny(id, T0), None);
        assert_eq!(to_key(&mut relay), ping);
        assert!(relay.from_usb(&ping[0], T0));

        // Given up by the computer, with its next request not yet answered.
        let (mut relay, _) = u2f_shown();
        send(&mut relay, &ping, T0);
        assert_eq!(to_key(&mut relay), ping);
        assert_eq!(relay.poll(after(3000)), None);
        assert_eq!(relay.asking(), None);
        assert!(relay.from_usb(&ping[0], T0));
    }

    #[test]
    fn a_ctap2_request_does_not_take_over_while_the_key_has_a_u2f_poll() {
        let (mut relay, _) = u2f_shown();
        send(&mut relay, &u2f_sign(), T0);
        let other = message(6, Command::CBOR, &assertion(0, None));
        assert_eq!(
            send(&mut relay, &other, T0),
            [error_packet(6, ErrorCode::CHANNEL_BUSY)]
        );
        assert_eq!(relay.asking().unwrap().site, Name::Hash([0xab; 4]));
    }

    fn u2f_message(cid: u32, challenge: u8, p1: u8) -> Vec<Report> {
        let mut apdu = vec![0, 2, p1, 0, 0, 0, 65];
        apdu.extend([challenge; 32]);
        apdu.extend([0xab; 32]);
        apdu.push(0);
        message(cid, Command::MSG, &apdu)
    }

    #[test]
    fn only_that_message_on_that_channel_passes() {
        for other in [
            u2f_message(CID, 2, 3),
            u2f_message(CID, 1, 8),
            u2f_message(6, 1, 3),
        ] {
            let (mut relay, _) = u2f_shown();
            send(&mut relay, &other, T0);
            assert!(to_key(&mut relay).is_empty());
        }
        let (mut relay, _) = u2f_shown();
        for _ in 0..4 {
            send(&mut relay, &u2f_sign(), T0);
        }
        assert_eq!(to_key(&mut relay), u2f_sign());
    }

    #[test]
    fn a_u2f_question_that_is_not_touched_in_time_is_refused() {
        let (mut relay, id) = u2f_shown();
        for ms in (1000..30_000).step_by(1000) {
            send(&mut relay, &u2f_sign(), after(ms));
            to_key(&mut relay);
            relay.from_usb(&presence(), T0);
            assert_eq!(relay.poll(after(ms)), None);
        }
        assert_eq!(relay.poll(T0 + APPROVAL_TIMEOUT), None);
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.shown(id, T0 + APPROVAL_TIMEOUT), None);
        send(&mut relay, &u2f_sign(), T0 + APPROVAL_TIMEOUT);
        assert!(to_key(&mut relay).is_empty());
        assert_eq!(outcomes(&mut relay), [Outcome::TimedOut]);
    }

    #[test]
    fn nothing_is_asked_for_a_moment_after_a_denial_or_timeout() {
        let request = message(CID, Command::CBOR, &assertion(0, None));
        for timed_out in [false, true] {
            let mut relay = open();
            send(&mut relay, &request, T0);
            let ended = if timed_out {
                relay.poll(T0 + APPROVAL_TIMEOUT);
                T0 + APPROVAL_TIMEOUT
            } else {
                let id = relay.asking().unwrap().id;
                relay.deny(id, T0);
                T0
            };
            let soon = ended + DENIAL_PAUSE - Duration::from_millis(1);
            for again in [&request, &message(CID, Command::CBOR, &[7])] {
                assert_eq!(
                    send(&mut relay, again, soon),
                    [answer(CID, Status::OPERATION_DENIED)]
                );
                assert_eq!(relay.asking(), None);
            }
            assert_eq!(
                send(&mut relay, &u2f_sign(), soon),
                [message(CID, Command::MSG, &PRESENCE_NEEDED)[0]]
            );
            assert_eq!(relay.asking(), None);
            assert!(to_key(&mut relay).is_empty());
            send(&mut relay, &request, ended + DENIAL_PAUSE);
            assert!(relay.asking().is_some());
        }
    }

    #[test]
    fn a_reset_is_asked_about() {
        let mut relay = open();
        let reset = message(CID, Command::CBOR, &[7]);
        send(&mut relay, &reset, T0);
        let ask = relay.asking().unwrap();
        assert_eq!((ask.operation, ask.site), (Operation::Reset, Name::Key));
        assert!(to_key(&mut relay).is_empty());
        relay.shown(ask.id, T0);
        assert_eq!(to_key(&mut relay), reset);
    }

    #[test]
    fn commands_that_are_not_known_reach_nothing() {
        let mut relay = open();
        for code in [0x02, 0x40, 0x42, 0x43, 0x7f] {
            let command = Command::new(code);
            if command == Command::ERROR {
                continue;
            }
            assert_eq!(
                send(&mut relay, &message(CID, command, &[1, 2, 3]), T0),
                [error_packet(CID, ErrorCode::INVALID_CMD)],
                "{code:#x}"
            );
        }
        assert_eq!(
            send(&mut relay, &message(CID, Command::CBOR, &[0x50]), T0),
            [answer(CID, Status::INVALID_COMMAND)]
        );
        // `NFCCTAP_MSG` around a `makeCredential`.
        let wrapped = message(CID, Command::MSG, &[0x80, 0x10, 0, 0, 1, 1]);
        assert_eq!(
            send(&mut relay, &wrapped, T0),
            [message(CID, Command::MSG, &UNSUPPORTED)[0]]
        );
        assert!(to_key(&mut relay).is_empty());
        for command in [Command::PING, Command::WINK, Command::LOCK] {
            let passed = message(CID, command, &[1]);
            assert!(send(&mut relay, &passed, T0).is_empty());
            assert_eq!(to_key(&mut relay), passed);
            assert!(relay.from_usb(&passed[0], T0));
        }
    }

    #[test]
    fn a_denied_u2f_request_does_not_ask_again() {
        let mut relay = open();
        let request = u2f_sign();
        send(&mut relay, &request, T0);
        let id = relay.asking().unwrap().id;
        relay.deny(id, T0);
        for ms in [1000, 5000, 9000] {
            assert_eq!(send(&mut relay, &request, after(ms)).len(), 1);
            assert_eq!(relay.asking(), None);
        }
        assert!(to_key(&mut relay).is_empty());
    }

    #[test]
    fn a_u2f_question_goes_when_the_computer_stops_asking() {
        let mut relay = open();
        send(&mut relay, &u2f_sign(), T0);
        assert_eq!(relay.poll(after(2999)), None);
        assert!(relay.asking().is_some());
        assert_eq!(relay.poll(after(3000)), None);
        assert_eq!(relay.asking(), None);
    }

    fn outcomes(relay: &mut KeyRelay) -> Vec<Outcome> {
        core::iter::from_fn(|| relay.take_event())
            .map(|e| e.outcome)
            .collect()
    }

    #[test]
    fn every_ended_question_is_noted_once() {
        let (mut relay, _, id) = at_the_key();
        assert_eq!(relay.take_event(), None);
        relay.from_usb(&answer(CID, Status(0)), T0);
        relay.from_usb(&answer(CID, Status(0)), T0);
        relay.deny(id, T0);
        assert_eq!(
            relay.take_event(),
            Some(Event::new(
                Operation::SignIn,
                Name::Domain("a.io".into()),
                Outcome::Succeeded
            ))
        );
        assert_eq!(relay.take_event(), None);

        let (mut relay, _, id) = asking();
        relay.deny(id, T0);
        relay.deny(id, T0);
        assert_eq!(outcomes(&mut relay), [Outcome::Denied]);

        let (mut relay, ..) = asking();
        relay.poll(T0 + APPROVAL_TIMEOUT);
        assert_eq!(outcomes(&mut relay), [Outcome::TimedOut]);

        let (mut relay, _, id) = asking();
        relay.deny(id, T0 + APPROVAL_TIMEOUT);
        assert_eq!(outcomes(&mut relay), [Outcome::TimedOut]);
    }

    #[test]
    fn a_question_that_goes_away_is_noted_as_cancelled() {
        let cancels: [fn(&mut KeyRelay); 5] = [
            |r| {
                send(r, &message(CID, Command::CANCEL, &[]), T0);
            },
            |r| {
                r.from_link(init_request(CID, &[1; 8]), T0);
            },
            |r| {
                r.close();
            },
            |r| {
                r.hold();
            },
            |r| r.link_down(T0),
        ];
        for cancel in cancels {
            let (mut relay, ..) = asking();
            cancel(&mut relay);
            assert_eq!(outcomes(&mut relay), [Outcome::Cancelled]);
        }
    }

    #[test]
    fn switching_approval_refuses_what_is_asked() {
        let (mut relay, ..) = asking();
        assert_eq!(
            relay.set_approval(false, T0),
            [answer(CID, Status::OPERATION_DENIED)]
        );
        assert_eq!(outcomes(&mut relay), [Outcome::Refused]);
    }

    #[test]
    fn a_refusal_without_asking_is_noted_and_what_passes_is_not() {
        let (mut relay, request, id) = asking();
        relay.deny(id, T0);
        send(&mut relay, &request, after(100));
        assert_eq!(outcomes(&mut relay), [Outcome::Denied, Outcome::Refused]);
        // Silent, unreadable and unknown requests name nothing to note.
        for data in [assertion(0, Some(false)), vec![2, 0xff], vec![0x50]] {
            send(&mut relay, &message(CID, Command::CBOR, &data), after(100));
        }
        assert_eq!(relay.take_event(), None);
    }

    #[test]
    fn a_u2f_request_is_noted_once_however_often_it_is_repeated() {
        let mut relay = open();
        let request = u2f_sign();
        send(&mut relay, &request, T0);
        send(&mut relay, &request, after(500));
        let id = relay.asking().unwrap().id;
        relay.deny(id, after(600));
        send(&mut relay, &request, after(1000));
        assert_eq!(outcomes(&mut relay), [Outcome::Denied]);

        let mut relay = open();
        send(&mut relay, &request, T0);
        relay.poll(after(3000));
        assert_eq!(outcomes(&mut relay), [Outcome::Cancelled]);

        // A CTAP2 question takes its place.
        send(&mut relay, &request, after(4000));
        let other = message(CID, Command::CBOR, &assertion(0, None));
        send(&mut relay, &other, after(4000));
        assert_eq!(outcomes(&mut relay), [Outcome::Cancelled]);
    }

    #[test]
    fn untaken_notes_are_bounded() {
        let mut relay = open();
        let request = message(CID, Command::CBOR, &assertion(0, None));
        for _ in 0..50 {
            send(&mut relay, &request, T0);
            send(&mut relay, &message(CID, Command::CANCEL, &[]), T0);
        }
        assert_eq!(outcomes(&mut relay).len(), ENDED);
    }
}
