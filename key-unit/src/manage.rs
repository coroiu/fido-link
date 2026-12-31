//! Runs one YubiKey menu job on its own thread, so that the control loop and
//! its watchdog carry on while the CTAP2 client blocks. Reports come in through
//! the control loop and go out through a [`Port`]. Nothing here logs report
//! payloads or PINs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::time::Duration;

use bridge_core::ctap2::{Client, HidTransport, ReportPipe};
use bridge_core::ctaphid::KeepaliveStatus;
use bridge_core::link::{Entropy, EntropyUnavailable};
use esp_idf_svc::sys;
use key_unit_logic::fido::Report;
use key_unit_logic::yubikey::{self, Bluetooth, EntropySource, Job, Progress};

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
}

impl Worker {
    /// `wifi` says that the network task runs.
    pub fn start(port: Port, channel: u32, job: Job, wifi: bool) -> std::io::Result<Self> {
        let (reports, incoming) = mpsc::sync_channel(IN_QUEUE);
        let (tell, progress) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let pipe = Pipe {
            port,
            incoming,
            tell: tell.clone(),
            stop: stop.clone(),
        };
        std::thread::Builder::new()
            .stack_size(STACK)
            .spawn(move || {
                let transport = HidTransport::<Pipe, RESPONSE_LEN>::new(pipe, channel);
                // Boxed: a large value, built once.
                let mut client = Box::new(Client::new(transport, Random { wifi }));
                let outcome = yubikey::run(job, &mut client);
                let _ = tell.send(Progress::Done(outcome));
            })?;
        Ok(Self {
            reports,
            progress,
            stop,
        })
    }

    pub fn report(&self, report: &Report) {
        // A full queue means the worker has stopped reading; it will time out.
        let _ = self.reports.try_send(*report);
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
    Usb(usb_host::Error),
}

struct Pipe {
    port: Port,
    incoming: Receiver<Report>,
    tell: Sender<Progress>,
    stop: Arc<AtomicBool>,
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
        match self.incoming.recv_timeout(timeout) {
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

/// The hardware generator, for the PIN protocol's ephemeral keys. It is only
/// truly random with a radio running or with the SAR ADC source switched on,
/// and the latter must not be done under a running radio.
struct Random {
    wifi: bool,
}

/// A build with `plaintext-link` starts Bluetooth at boot, so anything short of
/// enabled is not a state to make keys in.
fn bluetooth() -> Bluetooth {
    #[cfg(esp_idf_bt_enabled)]
    {
        // SAFETY: no preconditions; reads the controller's state.
        let status = unsafe { sys::esp_bt_controller_get_status() };
        if status == sys::esp_bt_controller_status_t_ESP_BT_CONTROLLER_STATUS_ENABLED {
            return Bluetooth::Enabled;
        }
        if status != sys::esp_bt_controller_status_t_ESP_BT_CONTROLLER_STATUS_IDLE
            || cfg!(feature = "plaintext-link")
        {
            return Bluetooth::Unready;
        }
    }
    Bluetooth::Unused
}

impl Entropy for Random {
    fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
        let source = yubikey::entropy_source(self.wifi, bluetooth()).ok_or(EntropyUnavailable)?;
        let enable = source == EntropySource::Adc;
        if enable {
            // SAFETY: no radio is running and nothing here uses the ADC or
            // I2S. Disabled again below, before anything else can start them
            // (radios are only started at boot).
            unsafe { sys::bootloader_random_enable() };
        }
        // SAFETY: fills exactly the given buffer.
        unsafe { sys::esp_fill_random(out.as_mut_ptr().cast(), out.len()) };
        if enable {
            // SAFETY: pairs with the enable above.
            unsafe { sys::bootloader_random_disable() };
        }
        Ok(())
    }
}
