//! The CTAP2 requests the fake computer sends.

use std::convert::Infallible;

use minicbor::encode::Error;
use minicbor::Encoder;

/// The computer's channel.
pub const CHANNEL: u32 = 0x0100_0000;

type Encoded = Result<Vec<u8>, Error<Infallible>>;

/// `authenticatorMakeCredential`, with only what the key unit reads and a hash.
pub fn registration(site: &str) -> Encoded {
    let mut e = Encoder::new(vec![0x01]);
    e.map(2)?.u8(1)?.bytes(&[7; 32])?;
    e.u8(2)?.map(1)?.str("id")?.str(site)?;
    Ok(e.into_writer())
}

/// `authenticatorGetAssertion`; `presence` false is a silent pre-flight.
pub fn assertion(site: &str, presence: bool) -> Encoded {
    let mut e = Encoder::new(vec![0x02]);
    e.map(3)?.u8(1)?.str(site)?.u8(2)?.bytes(&[7; 32])?;
    e.u8(5)?.map(1)?.str("up")?.bool(presence)?;
    Ok(e.into_writer())
}
