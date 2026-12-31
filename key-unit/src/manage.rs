//! Runs one YubiKey menu job on its own thread, so that the control loop and
//! its watchdog carry on while the CTAP2 client blocks. Reports come in through
//! the control loop and go out through a [`Port`]. Nothing here logs report
//! payloads or PINs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::Duration;

use bridge_core::ctap2::{Client, HidTransport, ReportPipe};
use bridge_core::ctaphid::KeepaliveStatus;
use key_unit_logic::fido::Report;
use key_unit_logic::yubikey::{self, Job, Progress};
use log::error;

use crate::entropy::Random;
use crate::stack::Watch;
use crate::usb_host::{self, Port};

/// P-256 and the CTAP2 buffers.
const STACK: usize = 32 * 1024;
/// Longest response read.
const RESPONSE_LEN: usize = 2048;
/// IN reports waiting for the worker: more than the longest response.
const IN_QUEUE: usize = 64;

/// The control loop's end of a job. Dropping it stops the job: nothing more is
/// sent, and its result is never read.
pub struct Worker {
    reports: SyncSender<Report>,
    progress: Receiver<Progress>,
    stop: Arc<AtomicBool>,
    /// An IN report did not fit the queue, so the job cannot be trusted.
    lost: Arc<AtomicBool>,
}

impl Worker {
    /// `wifi` says that the network task runs.
    pub fn start(port: Port, channel: u32, job: Job, wifi: bool) -> std::io::Result<Self> {
        let (reports, incoming) = mpsc::sync_channel(IN_QUEUE);
        let (tell, progress) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let lost = Arc::new(AtomicBool::new(false));
        let pipe = Pipe {
            port,
            incoming,
            tell: tell.clone(),
            stop: stop.clone(),
            lost: lost.clone(),
        };
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let transport = HidTransport::<Pipe, RESPONSE_LEN>::new(pipe, channel);
                // Boxed: a large value, built once.
                let mut client = Box::new(Client::new(transport, Random { wifi }));
                let outcome = yubikey::run(job, &mut client);
                // A thread per job: a watch per job, so that each one logs.
                Watch::new("yubikey-job", STACK).check();
                let _ = tell.send(Progress::Done(outcome));
            })?;
        Ok(Self {
            reports,
            progress,
            stop,
            lost,
        })
    }

    pub fn report(&self, report: &Report) {
        // Never blocks the control loop. A full queue fails the job; a closed
        // one means the worker has finished.
        if let Err(TrySendError::Full(_)) = self.reports.try_send(*report) {
            if !self.lost.swap(true, Ordering::Release) {
                error!("YubiKey IN report dropped: job queue full");
            }
        }
    }

    pub fn poll(&self) -> Option<Progress> {
        self.progress.try_recv().ok()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Debug)]
#[allow(dead_code)] // the fields are only read through `Debug`
enum PipeError {
    Stopped,
    /// IN reports were dropped.
    Lost,
    Usb(usb_host::Error),
}

struct Pipe {
    port: Port,
    incoming: Receiver<Report>,
    tell: Sender<Progress>,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
}

impl ReportPipe for Pipe {
    type Error = PipeError;

    fn send(&mut self, report: &Report) -> Result<(), PipeError> {
        if self.stop.load(Ordering::Acquire) {
            return Err(PipeError::Stopped);
        }
        self.port.send(report).map_err(PipeError::Usb)
    }

    fn receive(&mut self, timeout_ms: u32) -> Result<Option<Report>, PipeError> {
        let timeout = Duration::from_millis(timeout_ms.into());
        let received = self.incoming.recv_timeout(timeout);
        // A full queue never leaves this waiting, so the flag is seen.
        if self.lost.load(Ordering::Acquire) {
            return Err(PipeError::Lost);
        }
        match received {
            Ok(report) => Ok(Some(report)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            // The `Worker` was dropped.
            Err(RecvTimeoutError::Disconnected) => Err(PipeError::Stopped),
        }
    }

    fn keepalive(&mut self, status: KeepaliveStatus) -> bool {
        if status == KeepaliveStatus::UP_NEEDED {
            let _ = self.tell.send(Progress::Touch);
        }
        self.stop.load(Ordering::Acquire)
    }
}
