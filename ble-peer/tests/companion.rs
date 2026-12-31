//! The fake settings, seen as the page sees them: requests in as reports,
//! answers decoded from reports.

use ble_peer::companion::{Confirm, FakeSettings, ANSWER_DELAY_MS, QUESTION_TIMEOUT_MS};
use bridge_core::companion::{
    decode_answer, Answer, DongleCompanion, FromPage, Inbox, Info, Request, Status, Wifi,
};
use bridge_core::ctaphid::Report;

fn read(reports: &[Report]) -> Option<Answer> {
    let mut inbox = Inbox::new();
    let mut messages = reports.iter().filter_map(|r| inbox.push(r));
    let answer = messages
        .next()
        .map(|m| decode_answer(m.as_bytes()).expect("an answer the page can read"));
    assert!(messages.next().is_none());
    answer
}

fn ask(fake: &mut FakeSettings, request: Request, now: u64) -> Option<Answer> {
    let mut answers = Vec::new();
    for report in request.encode(7).reports().into_iter().flatten() {
        answers.extend(fake.on_report(&report, now));
    }
    let answer = read(&answers)?;
    assert_eq!((answer.id, answer.operation), (7, request.operation()));
    Some(answer)
}

fn status(fake: &mut FakeSettings, request: Request) -> Status {
    ask(fake, request, 0).expect("an answer").status
}

fn info(fake: &mut FakeSettings) -> Info {
    ask(fake, Request::GetInfo, 0)
        .and_then(|a| a.info)
        .expect("info")
}

/// The longest request: two reports.
fn wifi() -> Request {
    Request::SetWifi(Wifi::new(&[b'n'; 32], &[b'p'; 63]).unwrap())
}

#[test]
fn free_settings_take_the_menus_choices() {
    let mut fake = FakeSettings::new(Confirm::Allow);
    assert_eq!(status(&mut fake, Request::SetBrightness(50)), Status::Ok);
    assert_eq!(status(&mut fake, Request::SetScreenOff(300)), Status::Ok);
    for bad in [Request::SetBrightness(11), Request::SetScreenOff(0)] {
        assert_eq!(status(&mut fake, bad), Status::BadRequest);
    }
    let info = info(&mut fake);
    assert_eq!((info.brightness, info.screen_off_s), (50, 300));
    assert_eq!(status(&mut fake, Request::SetBrightness(0)), Status::Ok);
}

#[test]
fn turning_off_is_not_allowed() {
    let mut fake = FakeSettings::new(Confirm::Allow);
    for request in [Request::ApprovalOff, Request::RangeLockOff] {
        assert_eq!(status(&mut fake, request), Status::NotAllowed);
    }
}

#[test]
fn asks_then_does_it() {
    let mut fake = FakeSettings::new(Confirm::Allow);
    assert_eq!(status(&mut fake, wifi()), Status::Asking);
    assert_eq!(status(&mut fake, Request::GetInfo), Status::Busy);
    assert_eq!(fake.deadline(), Some(ANSWER_DELAY_MS));
    assert!(fake.tick(ANSWER_DELAY_MS - 1).is_empty());
    let answer = read(&fake.tick(ANSWER_DELAY_MS)).unwrap();
    assert_eq!((answer.id, answer.status), (7, Status::Ok));
    assert!(info(&mut fake).wifi_set);
    assert_eq!(fake.deadline(), None);

    for request in [
        Request::ApprovalOn,
        Request::RangeLockOn,
        Request::ClearWifi,
    ] {
        assert_eq!(status(&mut fake, request), Status::Asking);
        assert_eq!(
            read(&fake.tick(ANSWER_DELAY_MS)).unwrap().status,
            Status::Ok
        );
        // So already: no question.
        assert_eq!(status(&mut fake, request), Status::Ok);
    }
    let info = info(&mut fake);
    assert!(info.approval && info.range_lock && !info.wifi_set);
}

#[test]
fn denies_or_times_out_and_changes_nothing() {
    for (confirm, delay, ended) in [
        (Confirm::Deny, ANSWER_DELAY_MS, Status::Denied),
        (Confirm::TimeOut, QUESTION_TIMEOUT_MS, Status::TimedOut),
    ] {
        let mut fake = FakeSettings::new(confirm);
        assert_eq!(status(&mut fake, Request::ApprovalOn), Status::Asking);
        assert!(fake.tick(delay - 1).is_empty());
        assert_eq!(read(&fake.tick(delay)).unwrap().status, ended);
        assert!(!info(&mut fake).approval);
    }
}

#[test]
fn silent_answers_nothing() {
    let mut fake = FakeSettings::new(Confirm::Silent);
    for request in [Request::GetInfo, Request::ApprovalOff, wifi()] {
        assert_eq!(ask(&mut fake, request, 0), None);
    }
    assert_eq!(fake.deadline(), None);
}

#[test]
fn a_lost_link_ends_the_question() {
    let mut fake = FakeSettings::new(Confirm::Allow);
    assert_eq!(status(&mut fake, Request::ApprovalOn), Status::Asking);
    fake.link_down();
    assert!(fake.tick(u64::MAX).is_empty());
    assert!(!info(&mut fake).approval);
}

#[test]
fn passes_through_the_dongles_rule() {
    let mut dongle = DongleCompanion::new();
    dongle.link_up();
    let mut fake = FakeSettings::new(Confirm::Allow);
    let mut to_page = Vec::new();
    for report in wifi().encode(3).reports().into_iter().flatten() {
        if let FromPage::Forward(reports) = dongle.from_page(&report, 0) {
            for report in reports.into_iter().flatten() {
                for answer in fake.on_report(&report, 0) {
                    to_page.extend(dongle.from_key(&answer, 0).into_iter().flatten().flatten());
                }
            }
        }
    }
    assert_eq!(read(&to_page).unwrap().status, Status::Asking);
    let answer = fake.tick(ANSWER_DELAY_MS);
    let through = dongle.from_key(&answer[0], ANSWER_DELAY_MS).unwrap();
    let through: Vec<Report> = through.into_iter().flatten().collect();
    assert_eq!(read(&through).unwrap().status, Status::Ok);
}
