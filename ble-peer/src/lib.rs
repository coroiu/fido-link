//! The fake key unit's behaviour, apart from the radio.

use bridge_core::ctaphid::{Command, Packet, Report, Responder};

/// The version the fake key answers `INIT` with, so that its replies cannot be
/// taken for those of a dongle answering on its own.
pub const FAKE_VERSION: [u8; 3] = [0xfa, 0x4e, 0x01];

/// How the fake key behaves, to reach the dongle's error paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fault {
    #[default]
    None,
    /// Takes requests and never answers.
    Silent,
    /// Disconnects at the first request that is not `INIT`.
    Drop,
    /// Disconnects once at such a request, and answers it after reconnecting.
    Late,
}

/// What to do with a message from the dongle.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Reports to send back, in order. May be empty.
    Send(Vec<Report>),
    Disconnect,
}

pub struct FakeKey {
    responder: Responder,
    fault: Fault,
    /// Replies held back by [`Fault::Late`].
    late: Vec<Report>,
    dropped_once: bool,
}

impl FakeKey {
    pub fn new(fault: Fault) -> Self {
        Self {
            responder: Responder::with_version(FAKE_VERSION),
            fault,
            late: Vec::new(),
            dropped_once: false,
        }
    }

    pub fn on_report(&mut self, report: &Report, now_ms: u64) -> Action {
        let request = matches!(Packet::parse(report), Packet::Init { command, .. }
            if command != Command::INIT);
        match self.fault {
            Fault::Silent => Action::Send(Vec::new()),
            Fault::Drop if request => Action::Disconnect,
            Fault::Late if request && !self.dropped_once => {
                self.dropped_once = true;
                self.late = self.responder.handle(report, now_ms).collect();
                Action::Disconnect
            }
            _ => Action::Send(self.responder.handle(report, now_ms).collect()),
        }
    }

    /// Replies to send as soon as the link is back.
    pub fn take_late(&mut self) -> Vec<Report> {
        std::mem::take(&mut self.late)
    }

    /// When to call [`timeout`](Self::timeout).
    pub fn deadline(&self) -> Option<u64> {
        self.responder.deadline()
    }

    /// The rest of a message did not arrive: the report to send back.
    pub fn timeout(&mut self) -> Option<Report> {
        self.responder.timeout()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::ctaphid::{init_request, Fragmenter, BROADCAST_CID};

    fn request(command: Command, len: usize) -> Vec<Report> {
        Fragmenter::new(5, command, &vec![9; len])
            .unwrap()
            .collect()
    }

    fn sent(action: Action) -> Vec<Report> {
        match action {
            Action::Send(reports) => reports,
            Action::Disconnect => panic!("disconnected"),
        }
    }

    #[test]
    fn echoes_a_ping_that_spans_reports() {
        let mut key = FakeKey::new(Fault::None);
        let ping = request(Command::PING, 200);
        let mut echoed = Vec::new();
        for message in &ping {
            echoed.extend(sent(key.on_report(message, 0)));
        }
        assert_eq!(echoed, ping);
    }

    #[test]
    fn times_out_half_a_message() {
        let mut key = FakeKey::new(Fault::None);
        key.on_report(&request(Command::PING, 200)[0], 10);
        assert_eq!(key.deadline(), Some(510));
        assert!(key.timeout().is_some());
        assert_eq!(key.deadline(), None);
    }

    #[test]
    fn faults() {
        let init = init_request(BROADCAST_CID, &[1; 8]);
        let ping = &request(Command::PING, 1)[0];
        let mut silent = FakeKey::new(Fault::Silent);
        assert!(sent(silent.on_report(&init, 0)).is_empty());
        let mut drops = FakeKey::new(Fault::Drop);
        assert_eq!(sent(drops.on_report(&init, 0)).len(), 1);
        assert_eq!(drops.on_report(ping, 0), Action::Disconnect);
    }

    #[test]
    fn late_answers_once_after_the_link_drops() {
        let ping = &request(Command::PING, 1)[0];
        let mut key = FakeKey::new(Fault::Late);
        assert_eq!(key.on_report(ping, 0), Action::Disconnect);
        assert_eq!(key.take_late(), std::slice::from_ref(ping));
        assert!(key.take_late().is_empty());
        assert_eq!(sent(key.on_report(ping, 0)).len(), 1);
    }
}
