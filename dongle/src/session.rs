//! What one connection does with messages: the sealed tunnel, or with
//! `plaintext-link` bare frames. Without that feature there is no way to pass a
//! report that is not sealed.

use core::cell::RefCell;

use bridge_core::ctaphid::Report;
use bridge_core::tunnel::{Fault, Step};
use bridge_core::wire::MAX_PACKET_LEN;

use crate::store::Store;

#[cfg(not(feature = "plaintext-link"))]
mod sealed {
    use super::*;
    use crate::entropy::Radio;
    use bridge_core::tunnel::DongleTunnel;
    use embassy_time::Instant;

    pub struct Session(DongleTunnel);

    #[allow(clippy::new_without_default)]
    impl Session {
        pub fn new() -> Self {
            Self(DongleTunnel::new())
        }

        pub fn receive(
            &mut self,
            message: &[u8],
            store: &RefCell<Store>,
            out: &mut [u8; MAX_PACKET_LEN],
        ) -> Result<Step, Fault> {
            let now = Instant::now().as_millis();
            self.0
                .receive(message, now, &mut Radio, &mut *store.borrow_mut(), out)
        }

        pub fn seal(&mut self, report: &Report, out: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
            self.0.seal(report, out)
        }

        pub fn seal_companion(
            &mut self,
            report: &Report,
            out: &mut [u8; MAX_PACKET_LEN],
        ) -> Option<usize> {
            self.0.seal_companion(report, out)
        }

        /// Whether the other end has proved who it is.
        pub fn is_up(&self) -> bool {
            self.0.is_up()
        }
    }
}

/// **Development only:** no pairing and no encryption.
#[cfg(feature = "plaintext-link")]
mod sealed {
    use super::*;
    use bridge_core::wire::{Frame, MAX_FRAME_LEN};

    pub struct Session;

    #[allow(clippy::new_without_default)]
    impl Session {
        pub fn new() -> Self {
            Self
        }

        pub fn receive(
            &mut self,
            message: &[u8],
            _: &RefCell<Store>,
            _: &mut [u8; MAX_PACKET_LEN],
        ) -> Result<Step, Fault> {
            match Frame::decode(message) {
                Ok(Frame::Report(report)) => Ok(Step::Report(report)),
                // Off in this build: anyone in range could send it.
                Ok(Frame::Companion(_)) | Err(_) => Err(Fault::Ignored),
            }
        }

        /// Off in this build.
        pub fn seal_companion(
            &mut self,
            _: &Report,
            _: &mut [u8; MAX_PACKET_LEN],
        ) -> Option<usize> {
            None
        }

        pub fn seal(&mut self, report: &Report, out: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
            let mut frame = [0; MAX_FRAME_LEN];
            let bytes = Frame::Report(*report).encode(&mut frame);
            out.get_mut(..bytes.len())?.copy_from_slice(bytes);
            Some(bytes.len())
        }

        pub fn is_up(&self) -> bool {
            true
        }
    }
}

pub use sealed::Session;
