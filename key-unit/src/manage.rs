//! Runs YubiKey menu jobs on a thread of their own, so that the control loop
//! and its watchdog carry on while the CTAP2 client blocks. Reports come in
//! through the control loop and go out through a [`Port`]. Nothing here logs
//! report payloads or PINs.
//!
//! The thread and its stack are made once, at boot, after WiFi has started and
//! before Bluetooth: after that, internal memory has no block of that size left.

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
use crate::stack::{self, Watch};
use crate::usb_host::{self, Port};

/// P-256 and the CTAP2 buffers.
const STACK: usize = 32 * 1024;
static STACK_WATCH: Watch = Watch::new("yubikey-job", STACK);
/// Longest response read.
const RESPONSE_LEN: usize = 2048;
/// IN reports waiting for the worker: more than the longest response.
const IN_QUEUE: usize = 64;

/// A job on its way to the thread.
struct Order {
    pipe: Pipe,
    channel: u32,
    job: Job,
    /// The network task runs.
    wifi: bool,
}

/// The thread that runs the jobs, one after another.
pub struct Runner {
    orders: Sender<Order>,
}

impl Runner {
    /// Takes the stack. Call before Bluetooth starts: see the main function.
    pub fn spawn() -> std::io::Result<Self> {
        let (orders, incoming) = mpsc::channel::<Order>();
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                for order in incoming {
                    run(order);
                }
            })?;
        Ok(Self { orders })
    }

    /// Hands `job` over without blocking. A dropped job that has yet to end
    /// goes first: it sends nothing more, so that is soon.
    pub fn start(&self, port: Port, channel: u32, job: Job, wifi: bool) -> Option<Worker> {
        stack::log_heap("YubiKey job");
        let (reports, incoming) = mpsc::sync_channel(IN_QUEUE);
        let (tell, progress) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let lost = Arc::new(AtomicBool::new(false));
        let pipe = Pipe {
            port,
            incoming,
            tell,
            stop: stop.clone(),
            lost: lost.clone(),
        };
        let order = Order {
            pipe,
            channel,
            job,
            wifi,
        };
        self.orders.send(order).ok()?;
        Some(Worker {
            reports,
            progress,
            stop,
            lost,
        })
    }
}

fn run(order: Order) {
    let Order {
        pipe,
        channel,
        job,
        wifi,
    } = order;
    // Dropped before its turn came.
    if pipe.stop.load(Ordering::Acquire) {
        return;
    }
    let tell = pipe.tell.clone();
    let transport = HidTransport::<Pipe, RESPONSE_LEN>::new(pipe, channel);
    // Boxed: a large value, built once.
    let mut client = Box::new(Client::new(transport, Random { wifi }));
    let outcome = yubikey::run(job, &mut client);
    STACK_WATCH.check();
    let _ = tell.send(Progress::Done(outcome));
}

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
