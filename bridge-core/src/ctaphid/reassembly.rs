//! Message reassembly and the sequencing rules of CTAP 2.2 section 11.2.5.

use super::{Command, ErrorCode, Packet, Report, BROADCAST_CID, MAX_MESSAGE_LEN, RESERVED_CID};

/// A complete message, borrowed from the reassembler's buffer.
///
/// A [`CANCEL`](Command::CANCEL) that arrives between messages is delivered like
/// any other; a device must not answer it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub cid: u32,
    pub command: Command,
    pub data: &'a [u8],
}

/// A packet that breaks the protocol. A device answers with
/// [`error_packet(cid, code)`](super::error_packet); a host gives up on the
/// request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReassemblyError {
    /// The channel of the offending packet.
    pub cid: u32,
    pub code: ErrorCode,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    cid: u32,
    command: Command,
    len: usize,
    received: usize,
    next_seq: u8,
}

/// Assembles one message at a time from reports, in `N` bytes of buffer.
///
/// `N` bounds the accepted message length; [`MAX_MESSAGE_LEN`] accepts
/// everything the framing can express.
pub struct Reassembler<const N: usize = MAX_MESSAGE_LEN> {
    buffer: [u8; N],
    pending: Option<Pending>,
}

impl<const N: usize> Reassembler<N> {
    pub const fn new() -> Self {
        const {
            assert!(N <= MAX_MESSAGE_LEN, "CTAPHID cannot carry that much");
        }
        Self {
            buffer: [0; N],
            pending: None,
        }
    }

    /// The channel of a partly received message. While this is `Some`, the
    /// caller runs the [frame timeout](super::FRAME_TIMEOUT_MS).
    pub fn pending_cid(&self) -> Option<u32> {
        self.pending.map(|p| p.cid)
    }

    /// Drops a partly received message.
    pub fn reset(&mut self) {
        self.pending = None;
    }

    /// Takes the next report. `Ok(None)` means there is nothing to act on yet:
    /// more packets are needed, or the packet is one the specification says to
    /// ignore.
    ///
    /// An error on the pending message's channel drops that message. An error
    /// for another channel leaves it in place.
    pub fn push(&mut self, report: &Report) -> Result<Option<Message<'_>>, ReassemblyError> {
        match Packet::parse(report) {
            Packet::Init {
                cid,
                command,
                len,
                data,
            } => {
                let error = |code| Err(ReassemblyError { cid, code });
                let broadcast_ok = matches!(command, Command::INIT | Command::ERROR);
                if cid == RESERVED_CID || (cid == BROADCAST_CID && !broadcast_ok) {
                    return error(ErrorCode::INVALID_CHANNEL);
                }
                if let Some(pending) = self.pending {
                    if pending.cid != cid {
                        // CANCEL is never answered (section 11.2.9.1.5).
                        if command == Command::CANCEL {
                            return Ok(None);
                        }
                        return error(ErrorCode::CHANNEL_BUSY);
                    }
                    match command {
                        // Abort and resynchronize (section 11.2.5.3).
                        Command::INIT => self.pending = None,
                        // Nothing is being processed yet, so nothing to cancel.
                        Command::CANCEL => return Ok(None),
                        _ => {
                            self.pending = None;
                            return error(ErrorCode::INVALID_SEQ);
                        }
                    }
                }
                let len = usize::from(len);
                if len > N {
                    return error(ErrorCode::INVALID_LEN);
                }
                let n = len.min(data.len());
                self.buffer[..n].copy_from_slice(&data[..n]);
                self.pending = Some(Pending {
                    cid,
                    command,
                    len,
                    received: n,
                    next_seq: 0,
                });
            }
            Packet::Continuation { cid, seq, data } => {
                // Spurious continuation packets are ignored (section 11.2.5.4).
                let Some(pending) = self.pending.as_mut().filter(|p| p.cid == cid) else {
                    return Ok(None);
                };
                if seq != pending.next_seq {
                    self.pending = None;
                    return Err(ReassemblyError {
                        cid,
                        code: ErrorCode::INVALID_SEQ,
                    });
                }
                let n = (pending.len - pending.received).min(data.len());
                self.buffer[pending.received..pending.received + n].copy_from_slice(&data[..n]);
                pending.received += n;
                // `len <= N <= MAX_MESSAGE_LEN` ends the message by seq 127.
                pending.next_seq += 1;
            }
        }
        match self.pending {
            Some(p) if p.received == p.len => {
                self.pending = None;
                Ok(Some(Message {
                    cid: p.cid,
                    command: p.command,
                    data: &self.buffer[..p.len],
                }))
            }
            _ => Ok(None),
        }
    }
}

impl<const N: usize> Default for Reassembler<N> {
    fn default() -> Self {
        Self::new()
    }
}
