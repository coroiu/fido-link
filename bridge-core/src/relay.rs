//! Passing raw CTAPHID reports between the computer and the authenticator.
//!
//! Neither board reassembles or answers anything that the authenticator can
//! answer. What it cannot, because it is out of reach, is answered with
//! `CTAPHID_ERROR` here, so that the computer does not wait for a timeout.

use crate::ctaphid::{
    error_packet, Command, ErrorCode, Packet, Report, CONT_DATA_LEN, INIT_DATA_LEN,
};

/// Channels with a request in flight that are remembered.
const CHANNELS: usize = 4;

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
    /// Response bytes still to come, once the response has started.
    left: Option<usize>,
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

    /// Adds `request` as the newest, forgetting the oldest if there is no room.
    fn put(&mut self, request: Request) {
        if self.requests.iter().all(Option::is_some) {
            self.requests.rotate_left(1);
            self.requests[CHANNELS - 1] = None;
        }
        if let Some(slot) = self.requests.iter_mut().find(|r| r.is_none()) {
            *slot = Some(request);
        }
    }

    /// A report on its way to the authenticator.
    pub fn request(&mut self, report: &Report) {
        let Packet::Init { cid, command, .. } = Packet::parse(report) else {
            return;
        };
        if command == Command::CANCEL || command == Command::ERROR {
            return;
        }
        self.take(cid);
        self.put(Request { cid, left: None });
    }

    /// A report on its way back.
    pub fn response(&mut self, report: &Report) {
        let packet = Packet::parse(report);
        let Some(mut request) = self.take(packet.cid()) else {
            return;
        };
        match packet {
            Packet::Init { command, len, .. } if command != Command::KEEPALIVE => {
                request.left = Some(usize::from(len).saturating_sub(INIT_DATA_LEN));
            }
            Packet::Continuation { .. } => {
                request.left = request.left.map(|n| n.saturating_sub(CONT_DATA_LEN));
            }
            Packet::Init { .. } => {}
        }
        if request.left != Some(0) {
            self.put(request);
        }
    }

    /// Forgets every request and returns an error report for each.
    pub fn abort(&mut self) -> impl Iterator<Item = Report> {
        core::mem::take(&mut self.requests)
            .into_iter()
            .flatten()
            .map(|r| error_packet(r.cid, ErrorCode::OTHER))
    }
}

/// What the dongle does with a report from the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FromHost {
    /// Send it to the key unit.
    Forward,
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
        self.outstanding.request(report);
        FromHost::Forward
    }

    /// A report from the key unit, on its way to the computer.
    pub fn from_key(&mut self, report: &Report) {
        self.outstanding.response(report);
    }
}
