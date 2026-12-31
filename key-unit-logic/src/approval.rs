//! Holds a registration or sign-in from the computer until the user has decided
//! on it, part of [`KeyRelay`](crate::relay::KeyRelay). No I/O and no clock.
//! Which requests ask is [`bridge_core::approval`]'s; payloads and sites are
//! never logged. How each request ended is handed to the control loop for the
//! [activity log](crate::activity).
//!
//! `CTAPHID_CBOR`, `CTAPHID_MSG` and `CTAPHID_PING` messages are reassembled
//! here first, so the authenticator sees nothing of one until all of it has been
//! read. Any other continuation packet is dropped: it could belong to a request
//! whose start was passed on while approval was off.
//!
//! Only `PING`, `MSG`, `CBOR`, `LOCK`, `WINK`, `INIT` and `CANCEL` reach the
//! authenticator; vendor and other commands are refused. After a denial or a
//! timeout nothing is asked for a moment, and what would ask is refused, so
//! that the computer cannot keep a question on screen.
//!
//! - **CTAP2**: the request waits, with `UPNEEDED` keepalives to the computer.
//!   Deny answers `OPERATION_DENIED`, silence `USER_ACTION_TIMEOUT`, and
//!   `CTAPHID_CANCEL` `KEEPALIVE_CANCEL`. Other requests meanwhile are answered
//!   `CHANNEL_BUSY`.
//! - **U2F**: nothing can wait; the computer asks again and again. It is told
//!   "conditions not satisfied" (user presence needed) until the user allows,
//!   and then that very message, on its channel, passes one at a time until the
//!   authenticator has answered it.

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
/// How long an allowed U2F request may take to be touched.
const U2F_GRANT: Duration = Duration::from_secs(30);
/// A denied U2F request does not ask again while it is repeated within this.
const U2F_REFUSED: Duration = Duration::from_secs(5);
/// Nothing is asked for this long after a denial or a timeout.
pub const DENIAL_PAUSE: Duration = Duration::from_secs(3);
/// U2F status words.
const PRESENCE_NEEDED: [u8; 2] = [0x69, 0x85];
const WRONG_LENGTH: [u8; 2] = [0x67, 0x00];
const UNSUPPORTED: [u8; 2] = [0x6d, 0x00];
/// Ended requests held for the control loop, which takes them every pass.
const ENDED: usize = 8;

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
    /// As [`Reply`](Self::Reply), and the request that was waiting is over.
    Answer(Option<Report>),
    /// A whole message for the authenticator.
    Release(Vec<Report>),
    /// Now waiting for the user. The first report of the request.
    Hold(Report),
}

enum Waiting {
    Ctap2 {
        cid: u32,
        reports: Vec<Report>,
        deadline: Duration,
        keepalive: Duration,
    },
    U2f {
        request: U2fRequest,
        deadline: Duration,
        /// When the computer last asked.
        asked: Duration,
    },
}

/// One U2F message on one channel: what a permission is for.
#[derive(Clone, PartialEq, Eq)]
struct U2fRequest {
    cid: u32,
    message: Vec<u8>,
}

struct U2fDecision {
    request: U2fRequest,
    allowed: bool,
    until: Duration,
    /// Passed on and not yet answered.
    in_flight: bool,
}

impl U2fDecision {
    fn refused(request: U2fRequest, now: Duration) -> Self {
        Self {
            request,
            allowed: false,
            until: now + U2F_REFUSED,
            in_flight: false,
        }
    }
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
    u2f: Option<U2fDecision>,
    ids: u32,
    /// Nothing is asked before this.
    quiet_until: Duration,
    /// How requests ended, not yet taken.
    ended: VecDeque<Event>,
}

/// Notes how a request ended, pushing out the oldest note if nobody took it.
fn note(ended: &mut VecDeque<Event>, operation: Operation, site: Name, outcome: Outcome) {
    if ended.len() >= ENDED {
        ended.pop_front();
    }
    ended.push_back(Event::new(operation, site, outcome));
}

/// A message of one report.
fn single(cid: u32, command: Command, data: &[u8]) -> Option<Report> {
    Fragmenter::new(cid, command, data).ok()?.next()
}

fn status(cid: u32, status: Status) -> Option<Report> {
    single(cid, Command::CBOR, &[status.0])
}

impl Gate {
    pub(crate) const fn new() -> Self {
        Self {
            partial: Reassembler::new(),
            last_packet: Duration::ZERO,
            waiting: None,
            u2f: None,
            ids: 0,
            quiet_until: Duration::ZERO,
            ended: VecDeque::new(),
        }
    }

    /// As [`refuse_all`](Self::refuse_all), with nobody left to tell.
    pub(crate) fn clear(&mut self) {
        self.partial.reset();
        self.end(Outcome::Cancelled);
        self.u2f = None;
    }

    /// Gives up everything that has not been passed on, noting `outcome` for a
    /// question that goes. Returns the error for a partly read request, and the
    /// answer to a waiting CTAP2 one.
    pub(crate) fn refuse_all(&mut self, outcome: Outcome) -> (Option<Report>, Option<Report>) {
        let partial = self
            .partial
            .pending_cid()
            .map(|cid| error_packet(cid, ErrorCode::OTHER));
        self.partial.reset();
        let held = self
            .held_channel()
            .and_then(|cid| status(cid, Status::OPERATION_DENIED));
        self.end(outcome);
        self.u2f = None;
        (partial, held)
    }

    /// Drops the question, if there is one, noting how it ended.
    fn end(&mut self, outcome: Outcome) {
        if let Some((ask, _)) = self.waiting.take() {
            note(&mut self.ended, ask.operation, ask.site, outcome);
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

    /// The channel of the CTAP2 request that waits.
    fn held_channel(&self) -> Option<u32> {
        match self.waiting {
            Some((_, Waiting::Ctap2 { cid, .. })) => Some(cid),
            _ => None,
        }
    }

    /// A report on its way to the authenticator.
    pub(crate) fn take(&mut self, report: &Report, now: Duration) -> Gated {
        match Packet::parse(report) {
            Packet::Init { cid, command, .. } => self.start(report, cid, command, now),
            Packet::Continuation { cid, .. } if self.partial.pending_cid() == Some(cid) => {
                self.collect(report, now)
            }
            Packet::Continuation { .. } => Gated::Reply(None),
        }
    }

    fn start(&mut self, report: &Report, cid: u32, command: Command, now: Duration) -> Gated {
        if command == Command::INIT {
            // Resynchronises its channel: what was there is over.
            if self.partial.pending_cid() == Some(cid) {
                self.partial.reset();
            }
            if self.held_channel() == Some(cid) {
                self.end(Outcome::Cancelled);
            }
            return Gated::Pass;
        }
        if command == Command::CANCEL {
            if self.held_channel() == Some(cid) {
                self.end(Outcome::Cancelled);
                return Gated::Answer(status(cid, Status::KEEPALIVE_CANCEL));
            }
            // A partial request is not being processed: nothing to cancel.
            return Gated::Pass;
        }
        if command == Command::ERROR {
            // Not the computer's to send, and never answered.
            return Gated::Reply(None);
        }
        if self.held_channel().is_some() {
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
                if let Some(decision) = self
                    .u2f
                    .as_mut()
                    .filter(|d| d.request.cid == cid && d.request.message == message.data)
                    .filter(|d| now < d.until)
                {
                    if !decision.allowed {
                        decision.until = now + U2F_REFUSED;
                    } else if !decision.in_flight {
                        decision.in_flight = true;
                        return Gated::Release(reports());
                    }
                } else {
                    match &mut self.waiting {
                        Some((_, Waiting::U2f { request, asked, .. }))
                            if request.cid == cid && request.message == message.data =>
                        {
                            *asked = now;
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
                            };
                            let site = site.into();
                            ask(&mut self.ids, &mut self.waiting, operation, site, waiting);
                        }
                    }
                }
                Gated::Reply(single(cid, command, &PRESENCE_NEEDED))
            }
            Class::Ask(operation, site) if now < self.quiet_until => {
                note(&mut self.ended, operation, site.into(), Outcome::Refused);
                Gated::Reply(status(cid, Status::OPERATION_DENIED))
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
                self.end(Outcome::Cancelled);
                ask(&mut self.ids, &mut self.waiting, operation, site, waiting);
                Gated::Hold(first)
            }
        }
    }

    pub(crate) fn decide(&mut self, id: u32, allow: bool, now: Duration) -> Gated {
        let Some((ask, waiting)) = self.waiting.take_if(|(ask, _)| ask.id == id) else {
            return Gated::Reply(None);
        };
        let (gated, outcome) = match waiting {
            // Too late, whatever the screen still showed.
            Waiting::Ctap2 { cid, deadline, .. } if now >= deadline => {
                self.quiet_until = now + DENIAL_PAUSE;
                let reply = status(cid, Status::USER_ACTION_TIMEOUT);
                (Gated::Answer(reply), Outcome::TimedOut)
            }
            Waiting::Ctap2 { reports, .. } if allow => (Gated::Release(reports), Outcome::Allowed),
            Waiting::Ctap2 { cid, .. } => {
                self.quiet_until = now + DENIAL_PAUSE;
                let reply = status(cid, Status::OPERATION_DENIED);
                (Gated::Answer(reply), Outcome::Denied)
            }
            Waiting::U2f {
                request, deadline, ..
            } => {
                let outcome = if !allow {
                    Outcome::Denied
                } else if now < deadline {
                    Outcome::Allowed
                } else {
                    Outcome::TimedOut
                };
                self.u2f = Some(if outcome == Outcome::Allowed {
                    U2fDecision {
                        request,
                        allowed: true,
                        until: now + U2F_GRANT,
                        in_flight: false,
                    }
                } else {
                    self.quiet_until = now + DENIAL_PAUSE;
                    U2fDecision::refused(request, now)
                });
                (Gated::Reply(None), outcome)
            }
        };
        note(&mut self.ended, ask.operation, ask.site, outcome);
        gated
    }

    /// The report that is due to the computer, if any.
    pub(crate) fn poll(&mut self, now: Duration) -> Option<Report> {
        if let Some(cid) = self.partial.pending_cid() {
            if now.saturating_sub(self.last_packet) >= FRAGMENT_TIMEOUT {
                self.partial.reset();
                return Some(error_packet(cid, ErrorCode::MSG_TIMEOUT));
            }
        }
        match &mut self.waiting {
            Some((
                _,
                Waiting::Ctap2 {
                    cid,
                    deadline,
                    keepalive,
                    ..
                },
            )) => {
                if now >= *deadline {
                    let cid = *cid;
                    self.end(Outcome::TimedOut);
                    self.quiet_until = now + DENIAL_PAUSE;
                    status(cid, Status::USER_ACTION_TIMEOUT)
                } else if now >= *keepalive {
                    *keepalive = now + KEEPALIVE_PERIOD;
                    Some(keepalive_packet(*cid, KeepaliveStatus::UP_NEEDED))
                } else {
                    None
                }
            }
            Some((
                _,
                Waiting::U2f {
                    request,
                    deadline,
                    asked,
                },
            )) => {
                if now >= *deadline {
                    // As a denial: the computer goes on asking.
                    self.u2f = Some(U2fDecision::refused(request.clone(), now));
                    self.quiet_until = now + DENIAL_PAUSE;
                    self.end(Outcome::TimedOut);
                } else if now.saturating_sub(*asked) >= U2F_ABANDONED {
                    self.end(Outcome::Cancelled);
                }
                None
            }
            None => None,
        }
    }

    /// A report from the authenticator: an answer to an allowed U2F request,
    /// other than "touch me", uses the permission up.
    pub(crate) fn answered(&mut self, report: &Report) {
        let Some(decision) = self.u2f.as_mut().filter(|d| d.allowed) else {
            return;
        };
        if let Packet::Init {
            cid,
            command,
            len,
            data,
        } = Packet::parse(report)
        {
            if cid != decision.request.cid {
                return;
            }
            if command == Command::MSG && !(len == 2 && data.starts_with(&PRESENCE_NEEDED)) {
                self.u2f = None;
            } else if command == Command::MSG || command == Command::ERROR {
                decision.in_flight = false;
            }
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
    fn nothing_reaches_the_key_until_it_is_allowed() {
        let (mut relay, request, id) = asking();
        assert!(to_key(&mut relay).is_empty());
        assert_eq!(relay.decide(id, true, after(1000)), None);
        assert_eq!(to_key(&mut relay), request);
        assert_eq!(relay.asking(), None);
        assert!(relay.from_usb(&answer(CID, Status(1)), T0));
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
            relay.decide(id, false, T0),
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
        assert_eq!(relay.decide(id, true, T0 + APPROVAL_TIMEOUT), None);
        assert!(to_key(&mut relay).is_empty());
        assert!(relay.close().is_empty());

        // Allowed too late, before the timeout was noticed.
        let (mut relay, _, id) = asking();
        assert_eq!(
            relay.decide(id, true, T0 + APPROVAL_TIMEOUT),
            Some(answer(CID, Status::USER_ACTION_TIMEOUT))
        );
        assert!(to_key(&mut relay).is_empty());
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
        assert_eq!(relay.decide(id, true, T0), None);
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
        assert_eq!(relay.decide(id, true, T0), None);
        assert_eq!(to_key(&mut relay), [init]);
    }

    #[test]
    fn an_answer_to_an_earlier_question_does_nothing() {
        let (mut relay, request, old) = asking();
        send(&mut relay, &message(CID, Command::CANCEL, &[]), T0);
        send(&mut relay, &request, T0);
        assert_eq!(relay.decide(old, true, T0), None);
        assert!(to_key(&mut relay).is_empty());
        assert!(relay.asking().is_some_and(|a| a.id != old));
    }

    #[test]
    fn a_lost_key_or_link_drops_the_question() {
        let (mut relay, _, id) = asking();
        assert_eq!(relay.close(), [error_packet(CID, ErrorCode::OTHER)]);
        assert_eq!(relay.asking(), None);
        assert_eq!(relay.decide(id, true, T0), None);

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
        relay.set_approval(false);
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

    #[test]
    fn u2f_is_put_off_until_allowed_and_allowed_once() {
        let mut relay = open();
        let request = u2f_sign();
        let wait = message(CID, Command::MSG, &PRESENCE_NEEDED)[0];
        assert_eq!(send(&mut relay, &request, T0), [wait]);
        let ask = relay.asking().unwrap();
        assert_eq!(ask.site, Name::Hash([0xab; 4]));
        // Asking again is the same question.
        assert_eq!(send(&mut relay, &request, after(500)), [wait]);
        assert_eq!(relay.asking().map(|a| a.id), Some(ask.id));
        assert!(to_key(&mut relay).is_empty());

        assert_eq!(relay.decide(ask.id, true, after(1000)), None);
        assert!(send(&mut relay, &request, after(1100)).is_empty());
        assert_eq!(to_key(&mut relay), request);
        // Not touched yet: still allowed.
        assert!(relay.from_usb(&wait, T0));
        assert!(send(&mut relay, &request, after(1200)).is_empty());
        assert_eq!(to_key(&mut relay), request);
        let signature = message(CID, Command::MSG, &[1; 80]);
        assert!(relay.from_usb(&signature[0], T0));
        assert!(relay.from_usb(&signature[1], T0));
        assert_eq!(send(&mut relay, &request, after(1300)), [wait]);
        assert!(relay.asking().is_some());
    }

    fn u2f_message(cid: u32, challenge: u8, p1: u8) -> Vec<Report> {
        let mut apdu = vec![0, 2, p1, 0, 0, 0, 65];
        apdu.extend([challenge; 32]);
        apdu.extend([0xab; 32]);
        apdu.push(0);
        message(cid, Command::MSG, &apdu)
    }

    fn allowed_u2f() -> KeyRelay {
        let mut relay = open();
        send(&mut relay, &u2f_sign(), T0);
        let id = relay.asking().unwrap().id;
        relay.decide(id, true, T0);
        relay
    }

    #[test]
    fn a_u2f_permission_is_for_that_message_on_that_channel_one_at_a_time() {
        for other in [
            u2f_message(CID, 2, 3),
            u2f_message(CID, 1, 8),
            u2f_message(6, 1, 3),
        ] {
            let mut relay = allowed_u2f();
            send(&mut relay, &other, T0);
            assert!(to_key(&mut relay).is_empty());
        }
        let mut relay = allowed_u2f();
        for _ in 0..4 {
            send(&mut relay, &u2f_sign(), T0);
        }
        assert_eq!(to_key(&mut relay), u2f_sign());
    }

    #[test]
    fn a_u2f_allow_after_the_deadline_is_a_denial() {
        let mut relay = open();
        send(&mut relay, &u2f_sign(), T0);
        let id = relay.asking().unwrap().id;
        let late = T0 + APPROVAL_TIMEOUT;
        relay.decide(id, true, late);
        send(&mut relay, &u2f_sign(), late);
        assert!(to_key(&mut relay).is_empty());
        assert_eq!(relay.asking(), None);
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
                relay.decide(id, false, T0);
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
        relay.decide(ask.id, true, T0);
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
        }
    }

    #[test]
    fn a_denied_u2f_request_does_not_ask_again() {
        let mut relay = open();
        let request = u2f_sign();
        send(&mut relay, &request, T0);
        let id = relay.asking().unwrap().id;
        relay.decide(id, false, T0);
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
        let (mut relay, _, id) = asking();
        assert_eq!(relay.take_event(), None);
        relay.decide(id, true, T0);
        relay.decide(id, false, T0);
        assert_eq!(
            relay.take_event(),
            Some(Event::new(
                Operation::SignIn,
                Name::Domain("a.io".into()),
                Outcome::Allowed
            ))
        );
        assert_eq!(relay.take_event(), None);

        let (mut relay, _, id) = asking();
        relay.decide(id, false, T0);
        assert_eq!(outcomes(&mut relay), [Outcome::Denied]);

        let (mut relay, ..) = asking();
        relay.poll(T0 + APPROVAL_TIMEOUT);
        assert_eq!(outcomes(&mut relay), [Outcome::TimedOut]);

        let (mut relay, _, id) = asking();
        relay.decide(id, true, T0 + APPROVAL_TIMEOUT);
        assert_eq!(outcomes(&mut relay), [Outcome::TimedOut]);
    }

    #[test]
    fn a_question_that_goes_away_is_noted_as_cancelled() {
        let cancels: [fn(&mut KeyRelay); 6] = [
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
            |r| {
                r.set_approval(false);
            },
        ];
        for cancel in cancels {
            let (mut relay, ..) = asking();
            cancel(&mut relay);
            assert_eq!(outcomes(&mut relay), [Outcome::Cancelled]);
        }
    }

    #[test]
    fn a_refusal_without_asking_is_noted_and_what_passes_is_not() {
        let (mut relay, request, id) = asking();
        relay.decide(id, false, T0);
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
        relay.decide(id, false, after(600));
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
