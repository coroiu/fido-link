//! Fake settings for the companion channel, so that the page and the dongle can
//! be tested without a key unit. Nothing is stored or changed anywhere else.
//!
//! The rules are those of `key-unit-logic`, without its screen, its timers
//! beyond one answer delay, and its refusals after a denial.

use bridge_core::companion::{decode_request, Answer, Inbox, Info, Reports, Request, Status};
use bridge_core::ctaphid::Report;

/// The choices the key unit's menu has.
const BRIGHTNESS: [u8; 6] = [0, 10, 30, 50, 70, 100];
const SCREEN_OFF: [u16; 4] = [15, 30, 60, 300];

/// How long after `Asking` the fake user holds or denies.
pub const ANSWER_DELAY_MS: u64 = 3_000;
/// The key unit's limit on a question.
pub const QUESTION_TIMEOUT_MS: u64 = 30_000;

/// What becomes of companion messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Confirm {
    /// A question is answered `Ok`.
    #[default]
    Allow,
    /// A question is answered `Denied`.
    Deny,
    /// A question is answered `TimedOut`.
    TimeOut,
    /// Nothing is answered, as by firmware without the channel.
    Silent,
}

struct Question {
    id: u16,
    request: Request,
    due: u64,
}

pub struct FakeSettings {
    confirm: Confirm,
    info: Info,
    inbox: Inbox,
    question: Option<Question>,
}

fn reports(answer: Answer) -> Vec<Report> {
    answered(answer.encode().reports())
}

fn answered(reports: Reports) -> Vec<Report> {
    reports.into_iter().flatten().collect()
}

impl FakeSettings {
    /// Approval and range lock off and no `WiFi`, so that each can be asked for.
    pub fn new(confirm: Confirm) -> Self {
        let mut info = Info::new("ble-peer fake");
        info.battery_percent = Some(80);
        info.rssi_dbm = Some(-50);
        info.screen_off_s = 30;
        Self {
            confirm,
            info,
            inbox: Inbox::new(),
            question: None,
        }
    }

    /// One report from the dongle: the reports to send back.
    pub fn on_report(&mut self, report: &Report, now_ms: u64) -> Vec<Report> {
        let Some(message) = self.inbox.push(report) else {
            return Vec::new();
        };
        if self.confirm == Confirm::Silent {
            println!("companion: request ignored (silent)");
            return Vec::new();
        }
        let (id, request) = match decode_request(message.as_bytes()) {
            Ok(decoded) => decoded,
            Err(refused) => {
                println!("companion: refused {:?}", refused.status);
                return reports(refused.into());
            }
        };
        let operation = request.operation();
        let status = if self.question.is_some() {
            Status::Busy
        } else {
            match request {
                Request::GetInfo => {
                    println!("companion: GetInfo");
                    return reports(Answer::info(id, self.info));
                }
                Request::SetBrightness(percent) if BRIGHTNESS.contains(&percent) => {
                    self.info.brightness = percent;
                    Status::Ok
                }
                Request::SetScreenOff(seconds) if SCREEN_OFF.contains(&seconds) => {
                    self.info.screen_off_s = seconds;
                    Status::Ok
                }
                Request::SetBrightness(_) | Request::SetScreenOff(_) => Status::BadRequest,
                Request::ApprovalOff | Request::RangeLockOff => Status::NotAllowed,
                Request::ApprovalOn if self.info.approval => Status::Ok,
                Request::RangeLockOn if self.info.range_lock => Status::Ok,
                Request::ClearWifi if !self.info.wifi_set => Status::Ok,
                Request::ApprovalOn
                | Request::RangeLockOn
                | Request::SetWifi(_)
                | Request::ClearWifi => {
                    let delay = match self.confirm {
                        Confirm::TimeOut => QUESTION_TIMEOUT_MS,
                        _ => ANSWER_DELAY_MS,
                    };
                    self.question = Some(Question {
                        id,
                        request,
                        due: now_ms.saturating_add(delay),
                    });
                    Status::Asking
                }
            }
        };
        // The operation only: a request may hold a WiFi password.
        println!("companion: operation {operation:#04x}: {status:?}");
        reports(Answer::new(id, operation, status))
    }

    /// When to call [`tick`](Self::tick).
    pub fn deadline(&self) -> Option<u64> {
        self.question.as_ref().map(|q| q.due)
    }

    /// The answer to a question that is due.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Report> {
        let Some(question) = self.question.take_if(|q| now_ms >= q.due) else {
            return Vec::new();
        };
        let status = match self.confirm {
            Confirm::Allow => {
                match question.request {
                    Request::ApprovalOn => self.info.approval = true,
                    Request::RangeLockOn => self.info.range_lock = true,
                    Request::SetWifi(_) => self.info.wifi_set = true,
                    Request::ClearWifi => self.info.wifi_set = false,
                    _ => {}
                }
                Status::Ok
            }
            Confirm::Deny => Status::Denied,
            // `Silent` never asks.
            Confirm::TimeOut | Confirm::Silent => Status::TimedOut,
        };
        let operation = question.request.operation();
        println!("companion: operation {operation:#04x}: {status:?}");
        reports(Answer::new(question.id, operation, status))
    }

    /// The question ends with the link; the settings stay.
    pub fn link_down(&mut self) {
        self.inbox.reset();
        self.question = None;
    }
}
