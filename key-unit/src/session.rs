//! What one connection does with messages: the sealed tunnel, or with
//! `plaintext-link` bare frames. Without that feature there is no way to pass a
//! report that is not sealed.

use bridge_core::wire::MAX_PACKET_LEN;
use key_unit_logic::fido::Report;

#[cfg(not(feature = "plaintext-link"))]
mod sealed {
    use super::*;
    use crate::entropy::Random;
    use crate::pairing_store::Stored;
    use bridge_core::link::PairingStore;
    use bridge_core::tunnel::{Fault, KeyTunnel, Step};
    use log::warn;

    pub struct Session(KeyTunnel<Stored>);

    #[allow(clippy::new_without_default)]
    impl Session {
        pub fn new() -> Self {
            Self(KeyTunnel::new(Stored))
        }

        /// Whether there is anything to connect for: a pairing is stored.
        pub fn wanted() -> bool {
            Stored.load().is_ok()
        }

        pub fn is_up(&self) -> bool {
            self.0.is_up()
        }

        /// The length of a hello to send. `None` without a pairing.
        pub fn hello(&mut self, out: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
            // The radio is up, or there would be no connection.
            let mut entropy = Random { wifi: false };
            self.0
                .hello(&mut entropy, out)
                .map_err(|e| warn!("no handshake: {e:?}"))
                .ok()
        }

        pub fn receive(
            &mut self,
            message: &[u8],
            out: &mut [u8; MAX_PACKET_LEN],
        ) -> Result<Step, Fault> {
            self.0.receive(message, out)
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
    }
}

/// **Development only:** no pairing and no encryption.
#[cfg(feature = "plaintext-link")]
mod sealed {
    use super::*;
    use bridge_core::tunnel::{Fault, Step};
    use bridge_core::wire::{Frame, MAX_FRAME_LEN};

    pub struct Session;

    #[allow(clippy::new_without_default)]
    impl Session {
        pub fn new() -> Self {
            Self
        }

        pub fn wanted() -> bool {
            true
        }

        pub fn is_up(&self) -> bool {
            true
        }

        pub fn hello(&mut self, _: &mut [u8; MAX_PACKET_LEN]) -> Option<usize> {
            None
        }

        pub fn receive(
            &mut self,
            message: &[u8],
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
    }
}

pub use sealed::Session;
