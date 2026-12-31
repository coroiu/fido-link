//! One `CTAPHID_CBOR` transaction.

use crate::ctaphid::{
    Command, Event, Exchange, ExchangeError, Fragmenter, KeepaliveStatus, Report,
    TRANSACTION_TIMEOUT_MS,
};

/// Reports read for one transaction before giving up. A device waiting for a
/// touch sends a keepalive every 100 ms, so this is far beyond any user action
/// timeout, and it bounds a device that never answers.
pub const MAX_REPORTS: u32 = 2000;
/// Left-over reports thrown away before a request.
const MAX_STALE_REPORTS: u32 = 256;

pub trait Transport {
    type Error;

    /// Sends one CTAP2 request (command byte and CBOR) and hands the response
    /// (status byte and CBOR) to `read`.
    fn transact<O>(
        &mut self,
        request: &[u8],
        read: impl FnOnce(&[u8]) -> O,
    ) -> Result<O, Self::Error>;
}

/// The HID reports of one device, and the waiting.
pub trait ReportPipe {
    type Error;

    fn send(&mut self, report: &Report) -> Result<(), Self::Error>;

    /// The next IN report, or `None` if none came within `timeout_ms`. Zero
    /// means only what has already arrived.
    fn receive(&mut self, timeout_ms: u32) -> Result<Option<Report>, Self::Error>;

    /// The device is busy, for example waiting for a touch. Return `true` to
    /// cancel the request.
    fn keepalive(&mut self, _status: KeepaliveStatus) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidError<E> {
    Pipe(E),
    Exchange(ExchangeError),
    /// No answer in time. The request has been cancelled.
    Timeout,
    RequestTooLong,
}

/// [`Transport`] over an allocated CTAPHID channel. `N` is the longest
/// response accepted; 2048 is plenty for management.
pub struct HidTransport<P, const N: usize> {
    pipe: P,
    cid: u32,
    exchange: Exchange<N>,
}

impl<P: ReportPipe, const N: usize> HidTransport<P, N> {
    /// `cid` is the channel from [`InitResponse`](crate::ctaphid::InitResponse).
    pub fn new(pipe: P, cid: u32) -> Self {
        Self {
            pipe,
            cid,
            exchange: Exchange::new(cid, Command::CBOR),
        }
    }

    pub fn pipe(&mut self) -> &mut P {
        &mut self.pipe
    }

    fn send(&mut self, command: Command, data: &[u8]) -> Result<(), HidError<P::Error>> {
        let packets =
            Fragmenter::new(self.cid, command, data).map_err(|_| HidError::RequestTooLong)?;
        for report in packets {
            self.pipe.send(&report).map_err(HidError::Pipe)?;
        }
        Ok(())
    }
}

impl<P: ReportPipe, const N: usize> Transport for HidTransport<P, N> {
    type Error = HidError<P::Error>;

    fn transact<O>(
        &mut self,
        request: &[u8],
        read: impl FnOnce(&[u8]) -> O,
    ) -> Result<O, Self::Error> {
        self.exchange.restart(self.cid, Command::CBOR);
        // A cancelled or timed out request may still be answered, and that
        // answer must not pass for this one's.
        for _ in 0..MAX_STALE_REPORTS {
            if self.pipe.receive(0).map_err(HidError::Pipe)?.is_none() {
                break;
            }
        }
        self.send(Command::CBOR, request)?;
        let mut cancelled = false;
        for _ in 0..MAX_REPORTS {
            let received = self.pipe.receive(TRANSACTION_TIMEOUT_MS);
            let Some(report) = received.map_err(HidError::Pipe)? else {
                break;
            };
            match self
                .exchange
                .on_report(&report)
                .map_err(HidError::Exchange)?
            {
                Event::Pending => {}
                Event::Keepalive(status) => {
                    if !cancelled && self.pipe.keepalive(status) {
                        // The answer is still to come (section 11.2.9.1.5).
                        self.send(Command::CANCEL, &[])?;
                        cancelled = true;
                    }
                }
                Event::Response(data) => return Ok(read(data)),
            }
        }
        self.send(Command::CANCEL, &[])?;
        Err(HidError::Timeout)
    }
}
