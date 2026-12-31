//! What the menu asks of the YubiKey, and what comes of it. [`run`] does one
//! [`Job`] with the CTAP2 client, on whatever thread the platform gives it;
//! the control loop supplies the 5V session around it, so every job starts with
//! a freshly powered YubiKey.
//!
//! PINs live in [`PinEntry`], which is wiped on drop and never printed. Nothing
//! here logs.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use bridge_core::ctap2::{
    Client, CredentialId, Error, Info, Permissions, Pin, PinHash, PinRetries, Rp, Status, Token,
    Transport, MAX_PIN_LEN,
};
use bridge_core::link::Entropy;
use zeroize::Zeroize;

use crate::icons::Icon;
use crate::oath::{Account, Entry};

/// Most passkeys listed; a YubiKey 5 holds 100.
pub const MAX_PASSKEYS: usize = 128;

/// A PIN as typed on the pad.
pub struct PinEntry {
    bytes: [u8; MAX_PIN_LEN],
    len: usize,
}

impl Default for PinEntry {
    fn default() -> Self {
        Self {
            bytes: [0; MAX_PIN_LEN],
            len: 0,
        }
    }
}

impl PinEntry {
    /// Appends an ASCII digit; a full buffer or anything else is ignored.
    pub fn push(&mut self, digit: u8) {
        if digit.is_ascii_digit() {
            if let Some(slot) = self.bytes.get_mut(self.len) {
                *slot = digit;
                self.len += 1;
            }
        }
    }

    /// The digits typed.
    pub(crate) fn digits(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn pop(&mut self) {
        if let Some(len) = self.len.checked_sub(1) {
            self.bytes[len] = 0;
            self.len = len;
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn matches(&self, other: &Self) -> bool {
        self.bytes == other.bytes && self.len == other.len
    }

    fn pin(&self) -> Result<Pin<'_>, Failure> {
        // Digits only, so this is always UTF-8.
        let text = core::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default();
        Pin::new(text).map_err(|_| Failure::PinRefused)
    }
}

impl Drop for PinEntry {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}

impl fmt::Debug for PinEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PinEntry(..)")
    }
}

#[derive(Debug)]
pub enum Job {
    /// Info and PIN tries.
    Status,
    SetPin {
        new: Box<PinEntry>,
    },
    ChangePin {
        current: Box<PinEntry>,
        new: Box<PinEntry>,
    },
    List {
        pin: Box<PinEntry>,
    },
    Delete {
        pin: Box<PinEntry>,
        id: Box<CredentialId>,
    },
    /// Only within seconds of powering the YubiKey, and with a touch.
    Reset,
    /// The OATH accounts and their codes: [`crate::oath::run`], not [`run`].
    Codes {
        /// The applet's password, if one was typed.
        password: Option<Box<PinEntry>>,
    },
    /// One account's code, also one that needs a touch.
    Code {
        account: Box<Account>,
        password: Option<Box<PinEntry>>,
    },
}

impl Job {
    /// Whether an interrupted job may have changed the YubiKey.
    pub fn mutates(&self) -> bool {
        !matches!(
            self,
            Job::Status | Job::List { .. } | Job::Codes { .. } | Job::Code { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyStatus {
    pub info: Info,
    /// `None` without a PIN.
    pub retries: Option<PinRetries>,
}

impl KeyStatus {
    pub fn pin_set(&self) -> bool {
        self.info.client_pin == Some(true)
    }

    pub fn blocked(&self) -> bool {
        self.retries.is_some_and(|r| r.retries == 0)
    }

    pub fn manages_passkeys(&self) -> bool {
        self.info.cred_mgmt || self.info.cred_mgmt_preview
    }
}

#[derive(Debug, Clone)]
pub struct Passkey {
    pub site: String,
    /// By the relying party ID alone, not by the name a site gave itself.
    pub icon: Icon,
    pub user: String,
    pub id: Box<CredentialId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Tries left, if they could be read.
    WrongPin(Option<u64>),
    PinBlocked,
    /// The YubiKey's PIN rules.
    PinRefused,
    MustChangePin,
    NotSet,
    NotTouched,
    /// A reset too long after power was applied.
    TooLate,
    /// `unknown`: the change may or may not have happened. Never resent.
    NoAnswer {
        unknown: bool,
    },
    Removed {
        unknown: bool,
    },
    Cancelled {
        unknown: bool,
    },
    NoKey,
    /// Something else powers the port.
    Cabled,
    PowerFailed,
    Unsupported,
    /// Any other CTAP status.
    Refused(u8),
    /// A bad response, no entropy, or no worker.
    Internal,
    /// Codes need the time, and it is not known.
    NoTime,
    /// The OATH applet has a password.
    PasswordNeeded,
    WrongPassword,
    /// Any other status word of the OATH applet.
    Card(u16),
}

#[derive(Debug)]
pub enum Outcome {
    Status(KeyStatus),
    /// The PIN was set or changed. `None`: the new status could not be read.
    PinChanged(Option<KeyStatus>),
    Listed(Vec<Passkey>),
    /// `None`: the list could not be read again.
    Deleted(Option<Vec<Passkey>>),
    Reset(Option<KeyStatus>),
    Codes(Vec<Entry>),
    Code(Entry),
    Failed(Failure),
}

/// News from a running job.
#[derive(Debug)]
pub enum Progress {
    /// The YubiKey waits to be touched.
    Touch,
    Done(Outcome),
}

/// Where the hardware generator gets true randomness from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntropySource {
    /// A running radio.
    Radio,
    /// The SAR ADC, to be switched on: only with every radio off.
    Adc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bluetooth {
    /// Never started in this build, and not now.
    Unused,
    Enabled,
    /// Neither: the build starts it, or it is half way up or down.
    Unready,
}

/// `None`: no key may be made now.
pub fn entropy_source(wifi: bool, bluetooth: Bluetooth) -> Option<EntropySource> {
    match bluetooth {
        _ if wifi => Some(EntropySource::Radio),
        Bluetooth::Enabled => Some(EntropySource::Radio),
        Bluetooth::Unused => Some(EntropySource::Adc),
        Bluetooth::Unready => None,
    }
}

/// Does `job`, once. Nothing that changes the YubiKey is ever sent twice.
pub fn run<T: Transport, R: Entropy>(job: Job, client: &mut Client<T, R>) -> Outcome {
    // Set from the point where a lost answer leaves the result unknown.
    let mut unknown = false;
    let lists = matches!(job, Job::List { .. } | Job::Delete { .. });
    execute(job, client, &mut unknown).unwrap_or_else(|stop| {
        Outcome::Failed(match stop {
            Stop::Failed(failure) => failure,
            Stop::Client(error) => failure(client, error, unknown, lists),
        })
    })
}

enum Stop<E> {
    Failed(Failure),
    Client(Error<E>),
}

impl<E> From<Failure> for Stop<E> {
    fn from(f: Failure) -> Self {
        Self::Failed(f)
    }
}

impl<E> From<Error<E>> for Stop<E> {
    fn from(e: Error<E>) -> Self {
        Self::Client(e)
    }
}

fn execute<T: Transport, R: Entropy>(
    job: Job,
    client: &mut Client<T, R>,
    unknown: &mut bool,
) -> Result<Outcome, Stop<T::Error>> {
    Ok(match job {
        // Not CTAP2: these go over the smart card interface.
        Job::Codes { .. } | Job::Code { .. } => return Err(Failure::Unsupported.into()),
        Job::Status => Outcome::Status(status(client)?),
        Job::SetPin { new } => {
            let info = client.get_info()?;
            let new = new.pin()?;
            *unknown = true;
            client.set_pin(&info, new)?;
            Outcome::PinChanged(status(client).ok())
        }
        Job::ChangePin { current, new } => {
            let info = client.get_info()?;
            let current: PinHash = current.pin()?.hash();
            let new = new.pin()?;
            *unknown = true;
            client.change_pin(&info, &current, new)?;
            Outcome::PinChanged(status(client).ok())
        }
        Job::List { pin } => {
            let (info, token) = unlock(client, &pin)?;
            Outcome::Listed(list(client, &info, &token)?)
        }
        Job::Delete { pin, id } => {
            let (info, token) = unlock(client, &pin)?;
            *unknown = true;
            client.delete_credential(&info, &token, &id)?;
            Outcome::Deleted(list(client, &info, &token).ok())
        }
        Job::Reset => {
            // First thing after power-up: the YubiKey's window is short.
            *unknown = true;
            client.reset()?;
            Outcome::Reset(status(client).ok())
        }
    })
}

fn status<T: Transport, R: Entropy>(
    client: &mut Client<T, R>,
) -> Result<KeyStatus, Error<T::Error>> {
    let info = client.get_info()?;
    let retries = match info.client_pin {
        Some(true) => Some(client.pin_retries(&info)?),
        _ => None,
    };
    Ok(KeyStatus { info, retries })
}

fn unlock<T: Transport, R: Entropy>(
    client: &mut Client<T, R>,
    pin: &PinEntry,
) -> Result<(Info, Token), Stop<T::Error>> {
    let info = client.get_info()?;
    if info.client_pin != Some(true) {
        return Err(Failure::NotSet.into());
    }
    let hash = pin.pin()?.hash();
    let token = client.pin_token(&info, &hash, Permissions::CREDENTIAL_MANAGEMENT, None)?;
    Ok((info, token))
}

fn list<T: Transport, R: Entropy>(
    client: &mut Client<T, R>,
    info: &Info,
    token: &Token,
) -> Result<Vec<Passkey>, Error<T::Error>> {
    let mut sites: Vec<Rp> = Vec::new();
    client.enumerate_rps(info, token, |rp| {
        if sites.len() < MAX_PASSKEYS {
            sites.push(*rp);
        }
    })?;
    let mut passkeys = Vec::new();
    for rp in &sites {
        client.enumerate_credentials(info, token, &rp.id_hash, |credential| {
            if passkeys.len() < MAX_PASSKEYS {
                let site = [rp.id.as_str(), rp.name.as_str()];
                let user = [
                    credential.user_name.as_str(),
                    credential.display_name.as_str(),
                ];
                passkeys.push(Passkey {
                    site: first_named(&site),
                    icon: passkey_icon(rp.id.as_str(), rp.name.as_str()),
                    user: first_named(&user),
                    id: Box::new(credential.id),
                });
            }
        })?;
    }
    Ok(passkeys)
}

/// The name stands in for a missing ID, but never gets a bundled icon.
fn passkey_icon(rp_id: &str, name: &str) -> Icon {
    match rp_id {
        "" => Icon::letter(&first_named(&[name])),
        id => Icon::of_rp_id(id),
    }
}

fn first_named(names: &[&str]) -> String {
    let name = names.iter().find(|name| !name.is_empty());
    String::from(*name.unwrap_or(&"?"))
}

fn failure<T: Transport, R: Entropy>(
    client: &mut Client<T, R>,
    error: Error<T::Error>,
    unknown: bool,
    lists: bool,
) -> Failure {
    match error {
        Error::Transport(_) => Failure::NoAnswer { unknown },
        Error::Status(status) => match status {
            // A third wrong PIN in a row asks for a power cycle, which every
            // job does anyway.
            Status::PIN_INVALID | Status::PIN_AUTH_BLOCKED => {
                let retries = client
                    .get_info()
                    .and_then(|info| client.pin_retries(&info))
                    .ok()
                    .map(|r| r.retries);
                Failure::WrongPin(retries)
            }
            Status::PIN_BLOCKED => Failure::PinBlocked,
            Status::PIN_POLICY_VIOLATION if lists => Failure::MustChangePin,
            Status::PIN_POLICY_VIOLATION => Failure::PinRefused,
            Status::PIN_NOT_SET => Failure::NotSet,
            Status::OPERATION_DENIED
            | Status::USER_ACTION_TIMEOUT
            | Status::ACTION_TIMEOUT
            | Status::KEEPALIVE_CANCEL => Failure::NotTouched,
            Status::NOT_ALLOWED => Failure::TooLate,
            Status(code) => Failure::Refused(code),
        },
        Error::Unsupported => Failure::Unsupported,
        Error::Pin(_) => Failure::PinRefused,
        Error::Malformed | Error::EntropyUnavailable | Error::TooLong => Failure::Internal,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use bridge_core::link::EntropyUnavailable;

    use super::*;
    use fake_yubikey::{cred, Fake};

    pub(crate) struct Count(pub u8);

    impl Entropy for Count {
        fn fill(&mut self, out: &mut [u8]) -> Result<(), EntropyUnavailable> {
            self.0 = self.0.wrapping_add(1);
            out.fill(self.0);
            Ok(())
        }
    }

    pub(crate) fn pin(digits: &str) -> Box<PinEntry> {
        let mut entry = Box::<PinEntry>::default();
        digits.bytes().for_each(|d| entry.push(d));
        entry
    }

    fn client(mut fake: Fake) -> Client<Fake, Count> {
        fake.credentials = alloc::vec![
            cred("webauthn.io", "testuser", 64),
            cred("github.com", "example", 64),
        ];
        Client::new(fake, Count(0))
    }

    fn list_job(client: &mut Client<Fake, Count>, digits: &str) -> Outcome {
        run(Job::List { pin: pin(digits) }, client)
    }

    #[test]
    fn status_of_a_key_with_and_without_a_pin() {
        let Outcome::Status(status) = run(Job::Status, &mut client(Fake::new())) else {
            panic!("no status");
        };
        assert!(!status.pin_set() && status.retries.is_none() && status.manages_passkeys());
        let Outcome::Status(status) = run(Job::Status, &mut client(Fake::with_pin("1234"))) else {
            panic!("no status");
        };
        assert_eq!(status.retries.map(|r| r.retries), Some(8));
    }

    #[test]
    fn sets_and_changes_the_pin() {
        let mut client = client(Fake::new());
        let set = run(Job::SetPin { new: pin("1234") }, &mut client);
        assert!(matches!(set, Outcome::PinChanged(Some(s)) if s.pin_set()));
        let job = Job::ChangePin {
            current: pin("1234"),
            new: pin("567890"),
        };
        assert!(matches!(
            run(job, &mut client),
            Outcome::PinChanged(Some(_))
        ));
        assert!(matches!(
            list_job(&mut client, "567890"),
            Outcome::Listed(_)
        ));
    }

    #[test]
    fn counts_wrong_pins_down_to_blocked() {
        let mut client = client(Fake::with_pin("1234"));
        for left in (1..8).rev() {
            let outcome = list_job(&mut client, "0000");
            assert!(
                matches!(outcome, Outcome::Failed(Failure::WrongPin(Some(n))) if n == left),
                "{outcome:?}"
            );
            client.transport().power_cycle();
        }
        for digits in ["0000", "1234"] {
            assert!(matches!(
                list_job(&mut client, digits),
                Outcome::Failed(Failure::PinBlocked)
            ));
            client.transport().power_cycle();
        }
    }

    #[test]
    fn lists_and_deletes_passkeys() {
        let mut client = client(Fake::with_pin("1234"));
        let Outcome::Listed(found) = list_job(&mut client, "1234") else {
            panic!("no list");
        };
        assert_eq!(found[0].site, "webauthn.io");
        assert_eq!(found[1].user, "example");
        let job = Job::Delete {
            pin: pin("1234"),
            id: found[0].id.clone(),
        };
        let Outcome::Deleted(Some(rest)) = run(job, &mut client) else {
            panic!("not deleted");
        };
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].site, "github.com");
    }

    #[test]
    fn a_name_a_site_chose_gets_no_bundled_icon() {
        assert_eq!(
            passkey_icon("github.com", "x"),
            Icon::of_rp_id("github.com")
        );
        for (id, name) in [("", "github.com"), ("evil.example", "github.com")] {
            assert!(matches!(passkey_icon(id, name), Icon::Letter(..)));
        }
    }

    #[test]
    fn resets() {
        let mut client = client(Fake::with_pin("1234"));
        let outcome = run(Job::Reset, &mut client);
        assert!(matches!(outcome, Outcome::Reset(Some(s)) if !s.pin_set()));
        assert!(client.transport().credentials.is_empty());
    }

    /// Answers `answers` requests, then goes silent; counts what it was sent.
    struct Fails {
        fake: Fake,
        answers: usize,
        sent: Vec<u8>,
    }

    impl Transport for Fails {
        type Error = ();

        fn transact<O>(&mut self, request: &[u8], read: impl FnOnce(&[u8]) -> O) -> Result<O, ()> {
            self.sent.extend(request.first());
            self.answers = self.answers.checked_sub(1).ok_or(())?;
            Ok(read(&self.fake.handle(request)))
        }
    }

    #[test]
    fn a_lost_answer_is_unknown_only_for_a_change_and_nothing_is_resent() {
        for (job, answers, unknown) in [
            (Job::Status, 0, false),
            (Job::List { pin: pin("1234") }, 2, false),
            (Job::Reset, 0, true),
        ] {
            let transport = Fails {
                fake: Fake::with_pin("1234"),
                answers,
                sent: Vec::new(),
            };
            let mut client = Client::new(transport, Count(0));
            let outcome = run(job, &mut client);
            assert!(
                matches!(outcome, Outcome::Failed(Failure::NoAnswer { unknown: u }) if u == unknown),
                "{outcome:?}"
            );
            assert_eq!(client.transport().sent.len(), answers + 1);
        }
    }

    #[test]
    fn no_key_is_made_while_bluetooth_is_half_up() {
        use EntropySource::{Adc, Radio};
        assert_eq!(entropy_source(false, Bluetooth::Unused), Some(Adc));
        assert_eq!(entropy_source(false, Bluetooth::Enabled), Some(Radio));
        assert_eq!(entropy_source(false, Bluetooth::Unready), None);
        assert_eq!(entropy_source(true, Bluetooth::Unready), Some(Radio));
    }

    #[test]
    fn a_pin_is_never_printed() {
        let job = Job::SetPin { new: pin("987654") };
        let text = alloc::format!("{job:?}");
        assert!(!text.contains('9'), "{text}");
    }
}
