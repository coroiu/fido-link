//! USB CCID framing, as far as one built-in smart card needs it: power on,
//! exchange APDUs, power off.
//!
//! From "Specification for Integrated Circuit(s) Cards Interface Devices",
//! USB CCID revision 1.1
//! (<https://www.usb.org/sites/default/files/DWG_Smart-Card_CCID_Rev110.pdf>):
//! messages of §6.1 and §6.2, status of §6.2.6. It assumes an APDU level of
//! exchange (§3.2, `dwFeatures` 0x0002_0000 or 0x0004_0000 in Table 5.1-1) and
//! sends short APDUs only, so whoever claims the interface has to check that.
//!
//! Nothing here logs: the payloads hold codes and account names.

use alloc::vec::Vec;

use zeroize::Zeroizing;

/// The bulk endpoints of a CCID interface (class 0x0B). Both calls must give
/// up after a while.
pub trait BulkPipe {
    type Error;
    /// Sends one whole message.
    fn write(&mut self, message: &[u8]) -> Result<(), Self::Error>;
    /// Waits for bulk-IN data and copies what has come; a message may arrive in
    /// several pieces.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error>;
}

const ICC_POWER_ON: u8 = 0x62;
const ICC_POWER_OFF: u8 = 0x63;
const XFR_BLOCK: u8 = 0x6F;
const DATA_BLOCK: u8 = 0x80;
const SLOT_STATUS: u8 = 0x81;
const HEADER: usize = 10;
const SLOT: u8 = 0;
/// A short command APDU: header, `Lc`, 255 bytes and `Le`.
const MAX_COMMAND: usize = 261;
/// Longest response accepted; a short one is at most 258 bytes.
const MAX_RESPONSE: usize = 502;
/// Time extensions taken for one command before giving up. A card waiting for a
/// touch sends them until it gives up itself.
const MAX_WAITS: usize = 1000;
/// Empty reads in a row before giving up.
const MAX_EMPTY: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    Pipe(E),
    /// Not the message that was due.
    Malformed,
    /// `bmCommandStatus` 1, with `bError`.
    Failed(u8),
    NoCard,
    /// The command does not fit a short APDU.
    TooLong,
    /// Time extensions without end.
    Stuck,
}

#[derive(Debug)]
pub struct Ccid<P> {
    pipe: P,
    seq: u8,
}

impl<P: BulkPipe> Ccid<P> {
    pub fn new(pipe: P) -> Self {
        Self { pipe, seq: 0 }
    }

    pub fn pipe(&mut self) -> &mut P {
        &mut self.pipe
    }

    /// Activates the card, leaving the voltage to the reader. The answer to
    /// reset is not needed.
    pub fn power_on(&mut self) -> Result<(), Error<P::Error>> {
        self.exchange(ICC_POWER_ON, &[], DATA_BLOCK, &mut || {})
            .map(drop)
    }

    pub fn power_off(&mut self) -> Result<(), Error<P::Error>> {
        self.exchange(ICC_POWER_OFF, &[], SLOT_STATUS, &mut || {})
            .map(drop)
    }

    /// One command APDU and its response APDU. `waiting` is called for every
    /// time extension the card asks for.
    pub fn transmit(
        &mut self,
        apdu: &[u8],
        waiting: &mut dyn FnMut(),
    ) -> Result<Zeroizing<Vec<u8>>, Error<P::Error>> {
        self.exchange(XFR_BLOCK, apdu, DATA_BLOCK, waiting)
    }

    fn exchange(
        &mut self,
        kind: u8,
        data: &[u8],
        answer: u8,
        waiting: &mut dyn FnMut(),
    ) -> Result<Zeroizing<Vec<u8>>, Error<P::Error>> {
        if data.len() > MAX_COMMAND {
            return Err(Error::TooLong);
        }
        let seq = self.seq;
        self.seq = seq.wrapping_add(1);
        // The last three: bPowerSelect, or bBWI and wLevelParameter, all 0.
        let mut message = Zeroizing::new(Vec::with_capacity(HEADER + data.len()));
        message.push(kind);
        message.extend_from_slice(&(data.len() as u32).to_le_bytes());
        message.extend_from_slice(&[SLOT, seq, 0, 0, 0]);
        message.extend_from_slice(data);
        self.pipe.write(&message).map_err(Error::Pipe)?;
        for _ in 0..=MAX_WAITS {
            let response = self.message()?;
            let [got, _, _, _, _, slot, got_seq, status, error, chain] =
                <[u8; HEADER]>::try_from(&response[..HEADER]).map_err(|_| Error::Malformed)?;
            if got != answer || slot != SLOT || got_seq != seq {
                return Err(Error::Malformed);
            }
            match status >> 6 {
                0 => {}
                1 if status & 0x03 == 2 => return Err(Error::NoCard),
                1 => return Err(Error::Failed(error)),
                2 => {
                    waiting();
                    continue;
                }
                _ => return Err(Error::Malformed),
            }
            // A chained response: nothing short needs one.
            if answer == DATA_BLOCK && chain != 0 {
                return Err(Error::Malformed);
            }
            return Ok(Zeroizing::new(response[HEADER..].to_vec()));
        }
        Err(Error::Stuck)
    }

    /// One bulk-IN message, as long as its `dwLength` says.
    fn message(&mut self) -> Result<Zeroizing<Vec<u8>>, Error<P::Error>> {
        let mut buf = Zeroizing::new([0; HEADER + MAX_RESPONSE]);
        let mut filled = 0;
        let mut empty = 0;
        loop {
            if filled >= HEADER {
                let length = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]);
                let total = usize::try_from(length)
                    .ok()
                    .filter(|&n| n <= MAX_RESPONSE)
                    .ok_or(Error::Malformed)?
                    + HEADER;
                if filled == total {
                    return Ok(Zeroizing::new(buf[..total].to_vec()));
                }
                if filled > total {
                    return Err(Error::Malformed);
                }
            }
            let space = buf.get_mut(filled..).ok_or(Error::Malformed)?;
            let space_len = space.len();
            let n = self.pipe.read(space).map_err(Error::Pipe)?;
            if n > space_len {
                return Err(Error::Malformed);
            }
            empty = if n == 0 { empty + 1 } else { 0 };
            if empty >= MAX_EMPTY || space_len == 0 {
                return Err(Error::Malformed);
            }
            filled += n;
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::VecDeque;
    use alloc::vec;

    use super::*;

    /// Gives out scripted pieces, and keeps what it was sent.
    #[derive(Default)]
    struct Script {
        sent: Vec<Vec<u8>>,
        pieces: VecDeque<Vec<u8>>,
    }

    impl BulkPipe for Script {
        type Error = ();

        fn write(&mut self, message: &[u8]) -> Result<(), ()> {
            self.sent.push(message.to_vec());
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
            let piece = self.pieces.pop_front().ok_or(())?;
            buf[..piece.len()].copy_from_slice(&piece);
            Ok(piece.len())
        }
    }

    fn block(seq: u8, status: u8, data: &[u8]) -> Vec<u8> {
        let mut message = vec![DATA_BLOCK, data.len() as u8, 0, 0, 0, 0, seq, status, 0, 0];
        message.extend_from_slice(data);
        message
    }

    fn ccid(pieces: Vec<Vec<u8>>) -> Ccid<Script> {
        Ccid::new(Script {
            pieces: pieces.into(),
            ..Script::default()
        })
    }

    #[test]
    fn frames_a_command_as_the_specification_lays_it_out() {
        let mut ccid = ccid(vec![block(0, 0, &[0x90, 0])]);
        let got = ccid.transmit(&[0, 0xA1, 0, 0, 0], &mut || {}).unwrap();
        assert_eq!(*got, [0x90, 0]);
        let sent = &ccid.pipe().sent[0];
        assert_eq!(
            sent[..],
            [0x6F, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xA1, 0, 0, 0]
        );
    }

    #[test]
    fn joins_pieces_and_takes_time_extensions() {
        let whole = block(0, 0, &[1, 2, 3, 0x90, 0]);
        let (a, b) = whole.split_at(4);
        let (b, c) = b.split_at(8);
        let mut ccid = ccid(vec![
            block(0, 2 << 6, &[]),
            block(0, 2 << 6, &[]),
            a.to_vec(),
            b.to_vec(),
            c.to_vec(),
        ]);
        let mut waits = 0;
        let got = ccid.transmit(&[0], &mut || waits += 1).unwrap();
        assert_eq!((waits, &got[..]), (2, &[1, 2, 3, 0x90, 0][..]));
    }

    #[test]
    fn refuses_what_is_not_the_answer() {
        let mut long = block(0, 0, &[]);
        long[2] = 0xFF;
        let mut extra = block(0, 0, &[]);
        extra.push(0);
        let mut chained = block(0, 0, &[0x90, 0]);
        chained[9] = 1;
        for (pieces, error) in [
            (vec![block(1, 0, &[])], Error::Malformed),
            (vec![long], Error::Malformed),
            (vec![extra], Error::Malformed),
            (vec![chained], Error::Malformed),
            (vec![block(0, 0x40, &[])], Error::Failed(0)),
            (vec![block(0, 0x42, &[])], Error::NoCard),
            (vec![vec![]; MAX_EMPTY], Error::Malformed),
            (vec![], Error::Pipe(())),
        ] {
            let got = ccid(pieces).transmit(&[0], &mut || {});
            assert_eq!(got.map(drop), Err(error));
        }
        let endless = vec![block(0, 2 << 6, &[]); MAX_WAITS + 1];
        let got = ccid(endless).transmit(&[0], &mut || {});
        assert_eq!(got.map(drop), Err(Error::Stuck));
        let got = ccid(vec![]).transmit(&[0; MAX_COMMAND + 1], &mut || {});
        assert_eq!(got.map(drop), Err(Error::TooLong));
    }
}
