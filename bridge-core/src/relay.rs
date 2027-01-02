//! Passing raw CTAPHID reports between the computer and the authenticator.
//!
//! Neither board reassembles or answers anything that the authenticator can
//! answer. What it cannot, because it is out of reach, is answered with
//! `CTAPHID_ERROR` here, so that the computer does not wait for a timeout.
//!
//! A reply is passed on only on a channel that is owed one
//! ([`Outstanding`]): a late answer to a request that was given up must not be
//! taken for the answer to the next one.

use crate::ctaphid::{
    error_packet, Command, ErrorCode, Packet, Report, BROADCAST_CID, CONT_DATA_LEN, INIT_DATA_LEN,
};

/// Channels with a request in flight that are remembered.
pub const CHANNELS: usize = 8;

/// The answer to a report that cannot be passed on: an error for the start of
/// a message, nothing for the rest of it or for `CANCEL` and `ERROR`, which are
/// never answered.
pub fn refusal(report: &Report) -> Option<Report> {
    match Packet::parse(report) {
        Packet::Init { cid, command, .. }
            if command != Command::CANCEL && command != Command::ERROR =>
        {
            Some(error_packet(cid, ErrorCode::OTHER))
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Request {
    cid: u32,
    /// `CBOR` if any request still waited for on the channel is.
    command: Command,
    /// Later requests on the channel, sent while one was still unanswered.
    /// Each may be refused with `CHANNEL_BUSY`, which leaves that one waited
    /// for.
    behind: u8,
    /// Response bytes still to come, once the response has started.
    left: Option<usize>,
    /// The caller's mark, for when to stop waiting.
    until: u64,
}

/// Which channels are owed a response. Feed it every report that passes; if the
/// path breaks, [`abort`](Self::abort) says what to tell the computer.
#[derive(Default)]
pub struct Outstanding {
    /// Oldest first.
    requests: [Option<Request>; CHANNELS],
}

impl Outstanding {
    pub const fn new() -> Self {
        Self {
            requests: [None; CHANNELS],
        }
    }

    fn take(&mut self, cid: u32) -> Option<Request> {
        let at = self
            .requests
            .iter()
            .position(|r| r.is_some_and(|r| r.cid == cid))?;
        let found = self.requests[at].take();
        self.requests[at..].rotate_left(1);
        found
    }

    /// Adds `request` as the newest. With no room the oldest is given up and
    /// returned.
    fn put(&mut self, request: Request) -> Option<Request> {
        let mut evicted = None;
        if self.requests.iter().all(Option::is_some) {
            evicted = self.requests[0].take();
            self.requests.rotate_left(1);
        }
        if let Some(slot) = self.requests.iter_mut().find(|r| r.is_none()) {
            *slot = Some(request);
        }
        evicted
    }

    /// Whether a response is owed on `cid`.
    pub fn owes(&self, cid: u32) -> bool {
        self.requests.iter().flatten().any(|r| r.cid == cid)
    }

    /// A report on its way to the authenticator. If there is no room to
    /// remember one more channel, the oldest is given up: the error to send to
    /// the computer for it is returned, and its response will not be passed on.
    pub fn request(&mut self, report: &Report) -> Option<Report> {
        let Packet::Init { cid, command, .. } = Packet::parse(report) else {
            return None;
        };
        if command == Command::CANCEL || command == Command::ERROR {
            return None;
        }
        let mut request = Request {
            cid,
            command,
            behind: 0,
            left: None,
            until: 0,
        };
        // `INIT` ends what the channel was doing.
        if let Some(earlier) = self.take(cid).filter(|_| command != Command::INIT) {
            request.behind = earlier.behind.saturating_add(1);
            // The earlier response may have started.
            request.left = earlier.left;
            if earlier.command == Command::CBOR {
                request.command = Command::CBOR;
            }
        }
        self.put(request)
            .map(|old| error_packet(old.cid, ErrorCode::OTHER))
    }

    /// A report on its way back. Returns whether anything was owed it.
    pub fn response(&mut self, report: &Report) -> bool {
        let packet = Packet::parse(report);
        let Some(mut request) = self.take(packet.cid()) else {
            return false;
        };
        match packet {
            // It refuses a later request: the earlier one goes on.
            Packet::Init { command, data, .. }
                if command == Command::ERROR
                    && data.first() == Some(&ErrorCode::CHANNEL_BUSY.0)
                    && request.behind > 0 =>
            {
                request.behind -= 1;
            }
            // To an `INIT` from before what is waited for now: passed on, and
            // that is still owed its own.
            Packet::Init { command, .. }
                if command == Command::INIT && request.command != Command::INIT =>
            {
                request.behind = request.behind.saturating_sub(1);
            }
            Packet::Init { command, len, .. } if command != Command::KEEPALIVE => {
                request.left = Some(usize::from(len).saturating_sub(INIT_DATA_LEN));
            }
            Packet::Continuation { .. } => {
                request.left = request.left.map(|n| n.saturating_sub(CONT_DATA_LEN));
            }
            Packet::Init { .. } => {}
        }
        if request.left != Some(0) {
            // It was just taken out, so there is room.
            self.put(request);
        }
        true
    }

    /// Forgets every request and returns an error report for each.
    pub fn abort(&mut self) -> impl Iterator<Item = Report> {
        core::mem::take(&mut self.requests)
            .into_iter()
            .flatten()
            .map(|r| error_packet(r.cid, ErrorCode::OTHER))
    }

    /// Moves every request into `cancelled`, to be waited for until `until`.
    /// Calls `cancel` for each that `CTAPHID_CANCEL` applies to. For requests
    /// that the authenticator has seen.
    ///
    /// Broadcast requests are forgotten: their replies carry a nonce, so a
    /// stale one cannot be mistaken.
    pub fn give_up(
        &mut self,
        cancelled: &mut Outstanding,
        until: u64,
        mut cancel: impl FnMut(u32),
    ) {
        for mut request in core::mem::take(&mut self.requests).into_iter().flatten() {
            if request.cid == BROADCAST_CID {
                continue;
            }
            if request.command == Command::CBOR {
                cancel(request.cid);
            }
            request.until = until;
            cancelled.take(request.cid);
            cancelled.put(request);
        }
    }

    /// As [`give_up`](Self::give_up), for `cid` alone, whose `CANCEL` is the
    /// caller's to send. Returns whether anything was owed on it.
    pub fn give_up_one(&mut self, cid: u32, cancelled: &mut Outstanding, until: u64) -> bool {
        let Some(mut request) = self.take(cid) else {
            return false;
        };
        request.until = until;
        cancelled.take(cid);
        cancelled.put(request);
        true
    }

    /// Waits until `until` for more of `cid`'s response: it is still coming.
    pub fn extend(&mut self, cid: u32, until: u64) {
        for request in self.requests.iter_mut().flatten() {
            if request.cid == cid {
                request.until = until;
            }
        }
    }

    /// Stops waiting for the channels whose time is up.
    pub fn expire(&mut self, now: u64) {
        let mut kept = 0;
        for i in 0..CHANNELS {
            if let Some(request) = self.requests[i].take().filter(|r| r.until > now) {
                self.requests[kept] = Some(request);
                kept += 1;
            }
        }
    }
}

/// What the dongle does with a report from the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FromHost {
    /// Send it to the key unit. If a report comes with it, send that to the
    /// computer: an older request has been given up to remember this one.
    Forward(Option<Report>),
    /// There is no key unit: send this back, if anything.
    Refuse(Option<Report>),
}

/// The dongle's side of the relay.
#[derive(Default)]
pub struct DongleRelay {
    up: bool,
    outstanding: Outstanding,
}

impl DongleRelay {
    pub const fn new() -> Self {
        Self {
            up: false,
            outstanding: Outstanding::new(),
        }
    }

    pub fn is_up(&self) -> bool {
        self.up
    }

    pub fn link_up(&mut self) {
        self.up = true;
    }

    /// Returns the errors to send to the computer.
    pub fn link_down(&mut self) -> impl Iterator<Item = Report> {
        self.up = false;
        self.outstanding.abort()
    }

    pub fn from_host(&mut self, report: &Report) -> FromHost {
        if !self.up {
            return FromHost::Refuse(refusal(report));
        }
        FromHost::Forward(self.outstanding.request(report))
    }

    /// A report from the key unit: whether to pass it to the computer.
    pub fn from_key(&mut self, report: &Report) -> bool {
        let owed = self.outstanding.response(report);
        // Broadcast replies carry a nonce, and several may follow one channel
        // allocation each.
        owed || Packet::parse(report).cid() == BROADCAST_CID
    }
}
