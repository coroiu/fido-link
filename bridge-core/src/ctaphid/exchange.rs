//! The host side of a transaction (CTAP 2.2 section 11.2.5.1).

use super::{
    Command, ErrorCode, KeepaliveStatus, Packet, Reassembler, ReassemblyError, Report,
    MAX_MESSAGE_LEN,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// Nothing to act on: more packets are needed, or this one was for someone
    /// else.
    Pending,
    /// The device is still working. Restart the transaction timeout.
    Keepalive(KeepaliveStatus),
    /// The response data. The transaction is over.
    Response(&'a [u8]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeError {
    /// The device answered with `CTAPHID_ERROR`.
    Device(ErrorCode),
    /// The response broke the framing rules.
    Framing(ReassemblyError),
    /// The response carried this command instead of the request's.
    UnexpectedCommand(Command),
    /// An error or keepalive without its one data byte.
    Malformed,
}

/// Waits for the response to one request. Send the request with
/// [`Fragmenter`](super::Fragmenter), then feed every IN report to
/// [`on_report`](Self::on_report).
///
/// `N` is the longest response accepted.
pub struct Exchange<const N: usize = MAX_MESSAGE_LEN> {
    cid: u32,
    command: Command,
    reassembler: Reassembler<N>,
}

impl<const N: usize> Exchange<N> {
    pub const fn new(cid: u32, command: Command) -> Self {
        Self {
            cid,
            command,
            reassembler: Reassembler::new(),
        }
    }

    /// Reuses the buffer for the next request.
    pub fn restart(&mut self, cid: u32, command: Command) {
        self.cid = cid;
        self.command = command;
        self.reassembler.reset();
    }

    /// True once the response has started and is not complete.
    pub fn receiving(&self) -> bool {
        self.reassembler.pending_cid().is_some()
    }

    /// Takes the next report from the device. Other channels are ignored.
    ///
    /// After `Ok(Response)` or an error the exchange is ready for more packets,
    /// so a caller may skip a response that is not its own (an `INIT` reply on
    /// the broadcast channel with another nonce) and keep reading.
    pub fn on_report(&mut self, report: &Report) -> Result<Event<'_>, ExchangeError> {
        let packet = Packet::parse(report);
        if packet.cid() != self.cid {
            return Ok(Event::Pending);
        }
        if let Packet::Init {
            command: command @ (Command::ERROR | Command::KEEPALIVE),
            len,
            data,
            ..
        } = packet
        {
            // Either one in the middle of a response is handled as an error by
            // the reassembler below, except that the device's own error code
            // is worth more than ours.
            if command == Command::ERROR || !self.receiving() {
                if len != 1 {
                    self.reassembler.reset();
                    return Err(ExchangeError::Malformed);
                }
                if command == Command::ERROR {
                    self.reassembler.reset();
                    return Err(ExchangeError::Device(ErrorCode(data[0])));
                }
                return Ok(Event::Keepalive(KeepaliveStatus(data[0])));
            }
        }
        match self.reassembler.push(report) {
            Err(error) => Err(ExchangeError::Framing(error)),
            Ok(None) => Ok(Event::Pending),
            Ok(Some(message)) if message.command == self.command => {
                Ok(Event::Response(message.data))
            }
            Ok(Some(message)) => Err(ExchangeError::UnexpectedCommand(message.command)),
        }
    }
}
