//! The dongle's rule: one request at a time, and `NoKeyUnit` when the key unit
//! is out of reach. It enforces nothing else.

use core::fmt;

use super::message::header;
use super::{Answer, Inbox, Reports, Status};
use crate::ctaphid::Report;

/// How long a request is waited for. The key unit answers at once, if only with
/// `Asking`; one whose firmware does not know companion frames never does, and
/// its request must not keep every later one `Busy`.
pub const ANSWER_TIMEOUT_MS: u64 = 5_000;
/// As above once the answer was `Asking`: longer than the question's 30 s.
pub const ASKING_TIMEOUT_MS: u64 = 35_000;

#[derive(Clone, Copy)]
struct Open {
    id: u16,
    operation: u8,
    until: u64,
}

/// What to do with a report from the page.
// No allocator to box the reports with.
#[allow(clippy::large_enum_variant)]
#[derive(PartialEq, Eq)]
pub enum FromPage {
    Nothing,
    /// Send these to the key unit, as companion frames.
    Forward(Reports),
    /// Send these back to the page.
    Answer(Reports),
}

/// The reports may carry a `WiFi` password, so their bytes are left out.
impl fmt::Debug for FromPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Nothing => "Nothing",
            Self::Forward(_) => "Forward(..)",
            Self::Answer(_) => "Answer(..)",
        })
    }
}

#[derive(Default)]
pub struct DongleCompanion {
    up: bool,
    open: Option<Open>,
    page: Inbox,
    key: Inbox,
}

impl DongleCompanion {
    pub const fn new() -> Self {
        Self {
            up: false,
            open: None,
            page: Inbox::new(),
            key: Inbox::new(),
        }
    }

    pub fn link_up(&mut self) {
        self.up = true;
    }

    /// Returns the answer to send to the page, if a request was open.
    pub fn link_down(&mut self, now_ms: u64) -> Option<Reports> {
        self.up = false;
        self.key.reset();
        self.expire(now_ms);
        let open = self.open.take()?;
        Some(answer(open.id, open.operation, Status::NoKeyUnit))
    }

    fn expire(&mut self, now_ms: u64) {
        self.open = self.open.filter(|open| now_ms < open.until);
    }

    /// An OUT report of the vendor interface.
    pub fn from_page(&mut self, report: &Report, now_ms: u64) -> FromPage {
        let Some(message) = self.page.push(report) else {
            return FromPage::Nothing;
        };
        let Some((_, id, operation, _)) = header(message.as_bytes()) else {
            return FromPage::Answer(answer(0, 0, Status::BadRequest));
        };
        if !self.up {
            return FromPage::Answer(answer(id, operation, Status::NoKeyUnit));
        }
        self.expire(now_ms);
        if self.open.is_some() {
            return FromPage::Answer(answer(id, operation, Status::Busy));
        }
        self.open = Some(Open {
            id,
            operation,
            until: now_ms.saturating_add(ANSWER_TIMEOUT_MS),
        });
        FromPage::Forward(message.reports())
    }

    /// A companion frame from the key unit: what to send to the page. An answer
    /// that nothing waits for is dropped.
    pub fn from_key(&mut self, report: &Report, now_ms: u64) -> Option<Reports> {
        if !self.up {
            return None;
        }
        let message = self.key.push(report)?;
        // Only as far as the status: the body is between the key unit and the
        // page.
        let (_, id, _, rest) = header(message.as_bytes())?;
        let status = *rest.first()?;
        self.expire(now_ms);
        let open = self.open.as_mut().filter(|open| open.id == id)?;
        if status == Status::Asking as u8 {
            open.until = now_ms.saturating_add(ASKING_TIMEOUT_MS);
        } else {
            self.open = None;
        }
        Some(message.reports())
    }
}

fn answer(id: u16, operation: u8, status: Status) -> Reports {
    Answer::new(id, operation, status).encode().reports()
}
