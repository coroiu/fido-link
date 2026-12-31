//! The key unit's side of the relay: reports between the link and the
//! authenticator. No I/O; the firmware moves what this hands out. The rules are
//! in [`bridge_core::relay`].

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use bridge_core::ctaphid::Report;
use bridge_core::relay::{refusal, Outstanding};

/// Reports held for the authenticator. The longest CTAPHID message is 129.
pub const QUEUE: usize = 130;

#[derive(Default)]
pub struct KeyRelay {
    /// The authenticator's FIDO interface can take reports.
    open: bool,
    to_usb: VecDeque<Report>,
    outstanding: Outstanding,
}

impl KeyRelay {
    pub const fn new() -> Self {
        Self {
            open: false,
            to_usb: VecDeque::new(),
            outstanding: Outstanding::new(),
        }
    }

    /// A report from the dongle. Returns what to send back at once, when it
    /// cannot reach an authenticator.
    pub fn from_link(&mut self, report: Report) -> Option<Report> {
        if !self.open || self.to_usb.len() >= QUEUE {
            return refusal(&report);
        }
        self.outstanding.request(&report);
        self.to_usb.push_back(report);
        None
    }

    /// The next report for the OUT endpoint. Take one only when it is free.
    pub fn next_to_usb(&mut self) -> Option<Report> {
        self.to_usb.pop_front()
    }

    /// An IN report, on its way to the dongle.
    pub fn from_usb(&mut self, report: &Report) {
        self.outstanding.response(report);
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    /// The authenticator is gone. Returns the errors to send to the dongle.
    pub fn close(&mut self) -> Vec<Report> {
        self.open = false;
        self.to_usb.clear();
        self.outstanding.abort().collect()
    }

    /// The dongle is gone, with everything it was waiting for.
    pub fn link_down(&mut self) {
        self.to_usb.clear();
        self.outstanding = Outstanding::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::ctaphid::{error_packet, init_request, ErrorCode};

    fn request() -> Report {
        init_request(5, &[1; 8])
    }

    fn open() -> KeyRelay {
        let mut relay = KeyRelay::new();
        relay.open();
        relay
    }

    #[test]
    fn refuses_without_an_authenticator() {
        let mut relay = KeyRelay::new();
        assert_eq!(
            relay.from_link(request()),
            Some(error_packet(5, ErrorCode::OTHER))
        );
        assert_eq!(relay.next_to_usb(), None);
    }

    #[test]
    fn queues_in_order_up_to_a_bound() {
        let mut relay = open();
        for i in 0..QUEUE {
            let mut report = request();
            report[63] = i as u8;
            assert_eq!(relay.from_link(report), None);
        }
        assert!(relay.from_link(request()).is_some());
        assert_eq!(relay.next_to_usb().map(|r| r[63]), Some(0));
        assert_eq!(relay.next_to_usb().map(|r| r[63]), Some(1));
    }

    #[test]
    fn removing_the_authenticator_answers_what_is_owed() {
        let mut relay = open();
        relay.from_link(request());
        assert_eq!(relay.close(), [error_packet(5, ErrorCode::OTHER)]);
        assert_eq!(relay.next_to_usb(), None);
        assert!(relay.close().is_empty());
    }

    #[test]
    fn nothing_is_owed_after_a_reply_or_a_lost_link() {
        let mut relay = open();
        relay.from_link(request());
        relay.from_usb(&request());
        assert!(relay.close().is_empty());

        relay.open();
        relay.from_link(request());
        relay.link_down();
        assert_eq!(relay.next_to_usb(), None);
        assert!(relay.close().is_empty());
    }
}
