//! One `CTAPHID_CBOR` transaction.

use crate::ctaphid::{
    init_request, Command, Event, Exchange, ExchangeError, Fragmenter, InitResponse,
    KeepaliveStatus, Report, INIT_NONCE_LEN, TRANSACTION_TIMEOUT_MS,
};

/// Reports read for one transaction before giving up. A device waiting for a
/// touch sends a keepalive every 100 ms, so this is far beyond any user action
/// timeout, and it bounds a device that never answers.
pub const MAX_REPORTS: u32 = 2000;
/// Reports read while waiting for the `INIT` reply that resynchronizes a
/// channel. A longest left-over response is 129.
const MAX_RESYNC_REPORTS: u32 = 256;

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

    /// The next IN report, or `None` if none came within `timeout_ms`.
    fn receive(&mut self, timeout_ms: u32) -> Result<Option<Report>, Self::Error>;

    /// The device is busy, for example waiting for a touch. Return `true` to
    /// cancel the request.
    fn keepalive(&mut self, _status: KeepaliveStatus) -> bool {
        false
    }
}

/// Why a transaction failed. Except for [`RequestTooLong`](Self::RequestTooLong)
/// and [`NotSynchronized`](Self::NotSynchronized), the request may have reached
/// the authenticator and its **outcome is unknown**: it may have been carried
/// out. Never send it again automatically; this matters most for a reset or a
/// PIN attempt. A `CTAPHID_CANCEL` has been tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidError<E> {
    Pipe(E),
    Exchange(ExchangeError),
    /// No answer in time. Outcome unknown, never resend automatically.
    Timeout,
    RequestTooLong,
    /// The channel could not be resynchronized after an earlier failure. This
    /// request was not sent.
    NotSynchronized,
}

/// [`Transport`] over an allocated CTAPHID channel. `N` is the longest
/// response accepted; 2048 is plenty for management.
///
/// After a failed transaction the next one first sends `CTAPHID_INIT` on the
/// channel (section 11.2.5.3 of CTAP 2.2) and discards everything up to its
/// reply, so that a late answer is never taken for another request's.
pub struct HidTransport<P, const N: usize> {
    pipe: P,
    cid: u32,
    exchange: Exchange<N>,
    /// Set by a failed transaction until an `INIT` reply has been seen.
    stale: bool,
    /// Tells one `INIT` reply from an earlier one. It need not be random: the
    /// channel is ours alone.
    nonce: u64,
}

impl<P: ReportPipe, const N: usize> HidTransport<P, N> {
    /// `cid` is the channel from [`InitResponse`].
    pub fn new(pipe: P, cid: u32) -> Self {
        Self {
            pipe,
            cid,
            exchange: Exchange::new(cid, Command::CBOR),
            stale: false,
            nonce: 0,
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

    /// Sends `INIT` and reads until its reply.
    fn resynchronize(&mut self) -> Result<(), HidError<P::Error>> {
        self.nonce = self.nonce.wrapping_add(1);
        let nonce: [u8; INIT_NONCE_LEN] = self.nonce.to_be_bytes();
        self.pipe
            .send(&init_request(self.cid, &nonce))
            .map_err(HidError::Pipe)?;
        self.exchange.restart(self.cid, Command::INIT);
        for _ in 0..MAX_RESYNC_REPORTS {
            let received = self.pipe.receive(TRANSACTION_TIMEOUT_MS);
            let Some(report) = received.map_err(HidError::Pipe)? else {
                break;
            };
            // Errors, keepalives and other responses are left over from the
            // failed transaction.
            if let Ok(Event::Response(data)) = self.exchange.on_report(&report) {
                if InitResponse::parse(data).is_some_and(|reply| reply.nonce == nonce) {
                    self.stale = false;
                    return Ok(());
                }
            }
        }
        Err(HidError::NotSynchronized)
    }

    /// The transaction itself. The caller cleans up after an error.
    fn run<O>(
        &mut self,
        request: &[u8],
        read: impl FnOnce(&[u8]) -> O,
    ) -> Result<O, HidError<P::Error>> {
        self.exchange.restart(self.cid, Command::CBOR);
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
        Err(HidError::Timeout)
    }
}

impl<P: ReportPipe, const N: usize> Transport for HidTransport<P, N> {
    type Error = HidError<P::Error>;

    fn transact<O>(
        &mut self,
        request: &[u8],
        read: impl FnOnce(&[u8]) -> O,
    ) -> Result<O, Self::Error> {
        if self.stale {
            self.resynchronize()?;
        }
        let result = self.run(request, read);
        if matches!(&result, Err(error) if !matches!(error, HidError::RequestTooLong)) {
            // Best effort: a request left waiting could be completed by a
            // later touch. The first error is the one to report.
            let _ = self.send(Command::CANCEL, &[]);
            self.stale = true;
        }
        result
    }
}
