//! The CBOR needed here, on top of `minicbor`.

use minicbor::decode::Decoder;
use minicbor::encode::write::{Cursor, Write};
use minicbor::Encoder;

/// The data is not the CBOR that was expected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Invalid;

impl From<minicbor::decode::Error> for Invalid {
    fn from(_: minicbor::decode::Error) -> Self {
        Self
    }
}

/// The message does not fit its buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Full;

impl<E> From<minicbor::encode::Error<E>> for Full {
    fn from(_: minicbor::encode::Error<E>) -> Self {
        Self
    }
}

pub(crate) type Writer<'a> = Encoder<Cursor<&'a mut [u8]>>;

/// Runs `body` on an encoder over `buffer` and returns the length written.
/// Keys must be written in canonical order (section 8).
pub(crate) fn encode(
    buffer: &mut [u8],
    body: impl FnOnce(&mut Writer<'_>) -> Result<(), Full>,
) -> Result<usize, Full> {
    let mut encoder = Encoder::new(Cursor::new(buffer));
    body(&mut encoder)?;
    Ok(encoder.writer().position())
}

/// Appends CBOR that is already encoded.
pub(crate) fn raw(encoder: &mut Writer<'_>, bytes: &[u8]) -> Result<(), Full> {
    encoder.writer_mut().write_all(bytes).map_err(|_| Full)
}

/// Walks a definite-length map with unsigned keys. `entry` returns whether it
/// read the value; unknown ones are skipped, as section 8 requires. Duplicate
/// keys below 64 are rejected.
pub(crate) fn uint_map<'b>(
    d: &mut Decoder<'b>,
    mut entry: impl FnMut(u64, &mut Decoder<'b>) -> Result<bool, Invalid>,
) -> Result<(), Invalid> {
    let len = d.map()?.ok_or(Invalid)?;
    let mut seen = 0u64;
    for _ in 0..len {
        let key = d.u64()?;
        if key < 64 {
            if seen & (1 << key) != 0 {
                return Err(Invalid);
            }
            seen |= 1 << key;
        }
        if !entry(key, d)? {
            d.skip()?;
        }
    }
    Ok(())
}

/// [`uint_map`] for text keys, without the duplicate check.
pub(crate) fn text_map<'b>(
    d: &mut Decoder<'b>,
    mut entry: impl FnMut(&str, &mut Decoder<'b>) -> Result<bool, Invalid>,
) -> Result<(), Invalid> {
    let len = d.map()?.ok_or(Invalid)?;
    for _ in 0..len {
        let key = d.str()?;
        if !entry(key, d)? {
            d.skip()?;
        }
    }
    Ok(())
}

pub(crate) fn byte_array<const N: usize>(d: &mut Decoder<'_>) -> Result<[u8; N], Invalid> {
    d.bytes()?.try_into().map_err(|_| Invalid)
}
