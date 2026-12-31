//! The FIDO HID interface of an open device: finds it by its report
//! descriptor, then moves raw reports both ways. Report payloads are never
//! logged.
//!
//! Everything here runs on the USB client task. Transfer callbacks only run
//! inside `usb_host_client_handle_events` on that task, and only set a flag.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};

use esp_idf_svc::sys::{self, esp};
use key_unit_logic::fido::Report;
use key_unit_logic::usb_desc::{self, HidPair, MAX_REPORT_DESCRIPTOR_LEN};
use log::{info, warn};

use crate::usb_host::{send, Error, Event};

const SETUP_LEN: usize = 8;
const REPORT_LEN: usize = core::mem::size_of::<Report>();

/// One `usb_transfer_t` and whether the host library holds it.
struct Transfer {
    raw: *mut sys::usb_transfer_t,
    /// Set by the callback.
    done: Box<AtomicBool>,
    in_flight: bool,
}

/// # Safety
/// `transfer` must be one made by [`Transfer::new`], whose `context` is the
/// flag it owns. A transfer is never freed or dropped while in flight.
unsafe extern "C" fn on_done(transfer: *mut sys::usb_transfer_t) {
    // SAFETY: see above; the flag outlives the transfer's time in flight.
    unsafe { &*(*transfer).context.cast::<AtomicBool>() }.store(true, Ordering::Release);
}

impl Transfer {
    fn new(device: sys::usb_device_handle_t, endpoint: u8, size: usize) -> Result<Self, Error> {
        let mut raw = core::ptr::null_mut();
        // SAFETY: `raw` is a valid out pointer.
        esp!(unsafe { sys::usb_host_transfer_alloc(size, 0, &mut raw) })?;
        let done = Box::new(AtomicBool::new(false));
        // SAFETY: the allocation succeeded and nothing else refers to it yet.
        unsafe {
            (*raw).device_handle = device;
            (*raw).bEndpointAddress = endpoint;
            (*raw).callback = Some(on_done);
            (*raw).context = core::ptr::from_ref::<AtomicBool>(&done)
                .cast_mut()
                .cast::<c_void>();
        }
        Ok(Self {
            raw,
            done,
            in_flight: false,
        })
    }

    /// The data buffer, unless the library has it.
    fn buffer(&mut self) -> Option<&mut [u8]> {
        if self.in_flight {
            return None;
        }
        // SAFETY: the buffer has `data_buffer_size` bytes, lives as long as the
        // transfer, and is ours while the transfer is not in flight.
        Some(unsafe {
            core::slice::from_raw_parts_mut((*self.raw).data_buffer, (*self.raw).data_buffer_size)
        })
    }

    /// Submits `len` bytes: on the control endpoint if `client` is given.
    fn submit(
        &mut self,
        len: usize,
        client: Option<sys::usb_host_client_handle_t>,
    ) -> Result<(), Error> {
        let fits = self.buffer().is_some_and(|b| len <= b.len());
        if !fits {
            return Err(Error::Busy);
        }
        self.done.store(false, Ordering::Release);
        // SAFETY: the transfer is not in flight, `len` fits its buffer, and it
        // stays allocated until its callback has run (see `Drop`).
        esp!(unsafe {
            (*self.raw).num_bytes = len as i32;
            match client {
                Some(client) => sys::usb_host_transfer_submit_control(client, self.raw),
                None => sys::usb_host_transfer_submit(self.raw),
            }
        })?;
        self.in_flight = true;
        Ok(())
    }

    /// Status and length, once, after the callback has run.
    fn finished(&mut self) -> Option<(sys::usb_transfer_status_t, usize)> {
        if !self.in_flight || !self.done.swap(false, Ordering::Acquire) {
            return None;
        }
        self.in_flight = false;
        // SAFETY: the callback has run, so the library is done with it.
        let (status, len) = unsafe { ((*self.raw).status, (*self.raw).actual_num_bytes) };
        Some((status, usize::try_from(len).unwrap_or(0)))
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if self.in_flight {
            // The library still points at both: leaking is the only safe way.
            warn!("USB transfer leaked while in flight");
            core::mem::forget(core::mem::replace(
                &mut self.done,
                Box::new(AtomicBool::new(false)),
            ));
            return;
        }
        // SAFETY: allocated in `new`, not in flight, not used again.
        if let Err(e) = esp!(unsafe { sys::usb_host_transfer_free(self.raw) }) {
            warn!("usb_host_transfer_free: {e}");
        }
    }
}

/// A device that is gone or a transfer we cancelled: not a fault of its own.
fn is_teardown(status: sys::usb_transfer_status_t) -> bool {
    status == sys::usb_transfer_status_t_USB_TRANSFER_STATUS_NO_DEVICE
        || status == sys::usb_transfer_status_t_USB_TRANSFER_STATUS_CANCELED
}

fn completed(status: sys::usb_transfer_status_t) -> bool {
    status == sys::usb_transfer_status_t_USB_TRANSFER_STATUS_COMPLETED
}

enum Stage {
    /// Reading the report descriptor of `pair`.
    Probing { pair: HidPair, control: Transfer },
    Open {
        pair: HidPair,
        input: Transfer,
        output: Transfer,
    },
    /// Given up; transfers may still be in flight.
    Failed {
        pair: Option<HidPair>,
        transfers: Vec<Transfer>,
    },
}

/// Hands on one IN report of an authenticator: to the link, and to the control
/// loop. One that goes to the computer is only offered to the loop, which must
/// not slow the relay. The loop needs no such copy except the reply to its own
/// `INIT`, which it repeats. A menu job holds the relay, so its reports are
/// never relayed: they take the blocking send and are not dropped here.
fn report_in(events: &SyncSender<Event>, report: Report) {
    if crate::ble::from_usb(&report) {
        // The loop wants it for its own `INIT`.
        let _ = events.try_send(Event::Report(report));
    } else {
        send(events, Event::Report(report));
    }
}

pub struct Link {
    client: sys::usb_host_client_handle_t,
    device: sys::usb_device_handle_t,
    /// Interfaces still to be probed.
    candidates: std::vec::IntoIter<HidPair>,
    stage: Stage,
    claimed: Option<u8>,
    /// The device is the dongle: nothing is relayed to or from it.
    dongle: bool,
}

impl Link {
    /// Starts looking for the FIDO interface among `pairs`. `device` must stay
    /// open until [`Link::close`] has returned true.
    pub fn new(
        client: sys::usb_host_client_handle_t,
        device: sys::usb_device_handle_t,
        pairs: Vec<HidPair>,
        dongle: bool,
    ) -> Result<Self, Error> {
        let mut link = Self {
            client,
            device,
            candidates: pairs.into_iter(),
            stage: Stage::Failed {
                pair: None,
                transfers: Vec::new(),
            },
            claimed: None,
            dongle,
        };
        link.probe_next()?;
        Ok(link)
    }

    fn probe_next(&mut self) -> Result<(), Error> {
        let pair = self.candidates.next().ok_or(Error::NoFido)?;
        let len = SETUP_LEN + MAX_REPORT_DESCRIPTOR_LEN;
        let mut control = Transfer::new(self.device, 0, len)?;
        let setup = control
            .buffer()
            .and_then(|b| b.get_mut(..SETUP_LEN))
            .ok_or(Error::Malformed)?;
        setup.copy_from_slice(&usb_desc::report_descriptor_request(pair.interface));
        control.submit(len, Some(self.client))?;
        self.stage = Stage::Probing { pair, control };
        Ok(())
    }

    /// Claims the interface and starts reading from it.
    fn open(&mut self, pair: HidPair) -> Result<(), Error> {
        // SAFETY: the client and device are open for as long as the link.
        esp!(unsafe {
            sys::usb_host_interface_claim(self.client, self.device, pair.interface, 0)
        })?;
        self.claimed = Some(pair.interface);
        let mut input = Transfer::new(self.device, pair.ep_in, REPORT_LEN)?;
        let output = Transfer::new(self.device, pair.ep_out, REPORT_LEN)?;
        input.submit(REPORT_LEN, None)?;
        self.stage = Stage::Open {
            pair,
            input,
            output,
        };
        Ok(())
    }

    fn fail(&mut self, events: &SyncSender<Event>, error: Error) {
        crate::ble::closed();
        let empty = Stage::Failed {
            pair: None,
            transfers: Vec::new(),
        };
        let (pair, transfers) = match core::mem::replace(&mut self.stage, empty) {
            Stage::Probing { control, .. } => (None, vec![control]),
            Stage::Open {
                pair,
                input,
                output,
            } => (Some(pair), vec![input, output]),
            Stage::Failed { pair, transfers } => (pair, transfers),
        };
        self.stage = Stage::Failed { pair, transfers };
        send(events, Event::Failed(error));
    }

    /// Handles finished transfers and sends the next report. Call after every
    /// `usb_host_client_handle_events`.
    pub fn poll(&mut self, events: &SyncSender<Event>, out: &Receiver<Report>) {
        if let Err(e) = self.advance(events, out) {
            self.fail(events, e);
        }
    }

    fn advance(&mut self, events: &SyncSender<Event>, out: &Receiver<Report>) -> Result<(), Error> {
        match &mut self.stage {
            Stage::Probing { pair, control } => {
                let pair = *pair;
                let Some((status, len)) = control.finished() else {
                    return Ok(());
                };
                // A stalled request means this is not the interface.
                let fido = completed(status)
                    && control
                        .buffer()
                        .and_then(|b| b.get(SETUP_LEN..len))
                        .is_some_and(usb_desc::is_fido);
                if fido {
                    self.open(pair)?;
                    // Reports queued for an earlier device.
                    while out.try_recv().is_ok() {}
                    info!("FIDO interface {} open", pair.interface);
                    if self.dongle {
                        send(events, Event::DongleReady);
                    } else {
                        crate::ble::opened();
                        send(events, Event::FidoReady);
                    }
                } else if !is_teardown(status) {
                    self.probe_next()?;
                }
            }
            Stage::Open { input, output, .. } => {
                if let Some((status, len)) = input.finished() {
                    if is_teardown(status) {
                        return Ok(());
                    }
                    if !completed(status) {
                        return Err(Error::Transfer(status));
                    }
                    match input.buffer().and_then(|b| b.get(..len)) {
                        Some(bytes) => match Report::try_from(bytes) {
                            Ok(report) if self.dongle => send(events, Event::Report(report)),
                            Ok(report) => report_in(events, report),
                            Err(_) => warn!("short IN report: {len} bytes"),
                        },
                        None => return Err(Error::Malformed),
                    }
                    input.submit(REPORT_LEN, None)?;
                }
                if let Some((status, _)) = output.finished() {
                    if !completed(status) && !is_teardown(status) {
                        return Err(Error::Transfer(status));
                    }
                }
                if let Some(buffer) = output.buffer() {
                    let next = out.try_recv().ok();
                    let next =
                        next.or_else(|| (!self.dongle).then(crate::ble::next_to_usb).flatten());
                    if let Some(report) = next {
                        buffer
                            .get_mut(..REPORT_LEN)
                            .ok_or(Error::Malformed)?
                            .copy_from_slice(&report);
                        output.submit(REPORT_LEN, None)?;
                    }
                }
            }
            Stage::Failed { .. } => while out.try_recv().is_ok() {},
        }
        Ok(())
    }

    /// Makes the library give the transfers back, for a device that is being
    /// closed. After a removal it has usually done so already.
    pub fn cancel(&mut self) {
        crate::ble::closed();
        let pair = match &self.stage {
            Stage::Open { pair, .. } => Some(*pair),
            Stage::Failed { pair, .. } => *pair,
            // A control transfer cannot be cancelled: it completes by itself.
            Stage::Probing { .. } => None,
        };
        let Some(pair) = pair else { return };
        for endpoint in [pair.ep_in, pair.ep_out] {
            // SAFETY: the interface of this endpoint is claimed.
            let result = esp!(unsafe { sys::usb_host_endpoint_halt(self.device, endpoint) })
                .and_then(|()| {
                    // SAFETY: as above, and the endpoint is now halted.
                    esp!(unsafe { sys::usb_host_endpoint_flush(self.device, endpoint) })
                });
            // Expected to fail when a removal has already halted it.
            if let Err(e) = result {
                info!("endpoint {endpoint:02x} not cancelled: {e}");
            }
        }
    }

    /// Releases the interface once every transfer is back. False: call again
    /// after the next `usb_host_client_handle_events`.
    pub fn close(&mut self) -> bool {
        let mut transfers: Vec<&mut Transfer> = match &mut self.stage {
            Stage::Probing { control, .. } => vec![control],
            Stage::Open { input, output, .. } => vec![input, output],
            Stage::Failed { transfers, .. } => transfers.iter_mut().collect(),
        };
        for transfer in &mut transfers {
            transfer.finished();
        }
        if transfers.iter().any(|t| t.in_flight) {
            return false;
        }
        if let Some(interface) = self.claimed {
            // SAFETY: claimed by this client, with no transfer in flight.
            let released = esp!(unsafe {
                sys::usb_host_interface_release(self.client, self.device, interface)
            });
            if let Err(e) = released {
                warn!("usb_host_interface_release: {e}");
                return false;
            }
            self.claimed = None;
        }
        true
    }
}
