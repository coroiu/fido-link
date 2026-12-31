//! TOTP codes from the YubiKey's OATH applet, over [`crate::ccid`].
//!
//! Instructions, tags and status words are from Yubico's "YKOATH Protocol
//! Specification" (<https://developers.yubico.com/OATH/YKOATH_Protocol.html>).
//! That page leaves out what the data means; for this, Yubico's own client is
//! followed (`yubikit/oath.py` in yubikey-manager 5.5.1): the challenge is the
//! time step of RFC 6238 §4.2 as 8 big-endian bytes, a truncated response is the
//! 31-bit value of RFC 4226 §5.3 after one byte of digit count, and a credential
//! name is `[period/][issuer:]account`.
//!
//! The applet has no clock: the time comes from a [`WallClock`].
//!
//! Nothing here logs, and no `Debug` output holds a name or a code.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::time::Duration;

use bridge_core::link::Entropy;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use zeroize::Zeroizing;

use crate::ccid::{self, BulkPipe, Ccid};
use crate::yubikey::{Failure, Job, Outcome, PinEntry};

/// The one thing that is asked about time.
pub trait WallClock {
    /// Seconds since 1970-01-01 UTC, or `None` while the time is not known. A
    /// clock that has not been set must say `None`, not count from zero: a wrong
    /// time gives codes that look right and are not accepted.
    fn unix_time(&mut self) -> Option<u64>;
}

/// Most accounts listed.
pub const MAX_ACCOUNTS: usize = 128;
/// Longest response, all its parts together.
const MAX_RESPONSE: usize = 16 * 1024;
const DEFAULT_PERIOD: u32 = 30;
const AID: [u8; 7] = [0xA0, 0x00, 0x00, 0x05, 0x27, 0x21, 0x01];

const INS_SELECT: u8 = 0xA4;
const INS_LIST: u8 = 0xA1;
const INS_CALCULATE: u8 = 0xA2;
const INS_VALIDATE: u8 = 0xA3;
const INS_CALCULATE_ALL: u8 = 0xA4;
const INS_SEND_REMAINING: u8 = 0xA5;
/// P2 of the calculations.
const TRUNCATED: u8 = 0x01;

const TAG_NAME: u8 = 0x71;
const TAG_NAME_LIST: u8 = 0x72;
const TAG_CHALLENGE: u8 = 0x74;
const TAG_RESPONSE: u8 = 0x75;
const TAG_TRUNCATED: u8 = 0x76;
const TAG_HOTP: u8 = 0x77;
const TAG_ALGORITHM: u8 = 0x7B;
const TAG_TOUCH: u8 = 0x7C;

const TYPE_MASK: u8 = 0xF0;
const TYPE_HOTP: u8 = 0x10;
const ALGORITHM_SHA1: u8 = 0x01;

const SW_OK: u16 = 0x9000;
const SW_MORE: u8 = 0x61;
const SW_NOT_FOUND: u16 = 0x6A82;
const SW_AUTH_REQUIRED: u16 = 0x6982;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    Ccid(ccid::Error<E>),
    /// A status word other than success.
    Status(u16),
    Malformed,
    /// There is no OATH applet.
    NoApplet,
    PasswordNeeded,
    WrongPassword,
    /// The applet asks for a password scheme other than HMAC-SHA1.
    Unsupported,
    Entropy,
}

impl<E> From<ccid::Error<E>> for Error<E> {
    fn from(e: ccid::Error<E>) -> Self {
        Self::Ccid(e)
    }
}

/// A credential on the YubiKey.
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    /// The name as the applet knows it.
    id: Vec<u8>,
    hotp: bool,
    /// A calculation waits for a touch.
    pub touch: bool,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Account(..)")
    }
}

impl Account {
    fn new(id: &[u8], hotp: bool, touch: bool) -> Self {
        Self {
            id: id.to_vec(),
            hotp,
            touch,
        }
    }

    pub fn id(&self) -> &[u8] {
        &self.id
    }

    pub fn hotp(&self) -> bool {
        self.hotp
    }

    /// The period in seconds and where the rest of the name starts.
    fn prefix(&self) -> (u32, usize) {
        let slash = self.id.iter().position(|&b| b == b'/');
        slash
            .filter(|_| !self.hotp)
            .and_then(|at| {
                let digits = core::str::from_utf8(&self.id[..at]).ok()?;
                if !digits.bytes().all(|b| b.is_ascii_digit()) || at + 1 == self.id.len() {
                    return None;
                }
                let period = digits.parse().ok().filter(|&p| p > 0)?;
                Some((period, at + 1))
            })
            .unwrap_or((DEFAULT_PERIOD, 0))
    }

    pub fn period(&self) -> u32 {
        self.prefix().0
    }

    /// The issuer, empty without one, and the account.
    pub fn labels(&self) -> (String, String) {
        let rest = &self.id[self.prefix().1..];
        let colon = rest.iter().position(|&b| b == b':');
        let (issuer, account) = match colon {
            Some(at) if at > 0 && at + 1 < rest.len() => (&rest[..at], &rest[at + 1..]),
            _ => (&rest[..0], rest),
        };
        let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
        (text(issuer), text(account))
    }
}

/// A code, wiped when dropped.
#[derive(Clone)]
pub struct Code {
    digits: Zeroizing<String>,
    /// How much longer it was valid when it was calculated, in whole seconds.
    pub valid_for: Duration,
}

impl Code {
    pub fn digits(&self) -> &str {
        &self.digits
    }
}

impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Code(..)")
    }
}

#[derive(Debug, Clone)]
pub enum Value {
    Code(Code),
    /// Not calculated until asked for on its own.
    Touch,
    /// Counter based: never calculated here, as that moves the counter.
    Hotp,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub account: Account,
    pub value: Value,
}

/// The tag, value and rest of a BER-TLV with a one-byte tag.
fn tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = data.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = match first {
        0..=0x7F => (usize::from(first), rest),
        0x81 => {
            let (&n, rest) = rest.split_first()?;
            (usize::from(n), rest)
        }
        0x82 => {
            let (n, rest) = rest.split_first_chunk::<2>()?;
            (usize::from(u16::from_be_bytes(*n)), rest)
        }
        _ => return None,
    };
    let (value, rest) = rest.split_at_checked(length)?;
    Some((tag, value, rest))
}

/// The first value with `tag`.
fn find(mut data: &[u8], tag: u8) -> Option<&[u8]> {
    while let Some((found, value, rest)) = tlv(data) {
        if found == tag {
            return Some(value);
        }
        data = rest;
    }
    None
}

/// `values` as TLVs, each shorter than 128 bytes.
fn encode<E>(values: &[(u8, &[u8])]) -> Result<Zeroizing<Vec<u8>>, Error<E>> {
    let mut out = Zeroizing::new(Vec::new());
    for (tag, value) in values {
        let length = u8::try_from(value.len()).map_err(|_| Error::Malformed)?;
        if length > 0x7F {
            return Err(Error::Malformed);
        }
        out.extend_from_slice(&[*tag, length]);
        out.extend_from_slice(value);
    }
    Ok(out)
}

/// The digits of a truncated response: a digit count and four bytes.
fn code<E>(response: &[u8], now: u64, period: u32) -> Result<Code, Error<E>> {
    let [digits @ 6..=8, a, b, c, d] = *response else {
        return Err(Error::Malformed);
    };
    let number = (u32::from_be_bytes([a, b, c, d]) & 0x7FFF_FFFF) % 10u32.pow(u32::from(digits));
    Ok(Code {
        digits: Zeroizing::new(alloc::format!("{number:0width$}", width = digits.into())),
        valid_for: Duration::from_secs(u64::from(period) - now % u64::from(period)),
    })
}

/// The selected applet.
struct Applet<'a, P> {
    card: &'a mut Ccid<P>,
}

impl<P: BulkPipe> Applet<'_, P> {
    /// One command, with the rest of a long response fetched.
    fn send(
        &mut self,
        ins: u8,
        p1: u8,
        p2: u8,
        data: &[u8],
        waiting: &mut dyn FnMut(),
    ) -> Result<Zeroizing<Vec<u8>>, Error<P::Error>> {
        let length = u8::try_from(data.len()).map_err(|_| Error::Malformed)?;
        let mut apdu = Zeroizing::new(Vec::with_capacity(5 + data.len()));
        apdu.extend_from_slice(&[0, ins, p1, p2, length]);
        apdu.extend_from_slice(data);
        let mut whole = Zeroizing::new(Vec::with_capacity(512));
        loop {
            let response = self.card.transmit(&apdu, waiting)?;
            let (body, status) = response.split_last_chunk::<2>().ok_or(Error::Malformed)?;
            if whole.len() + body.len() > MAX_RESPONSE {
                return Err(Error::Malformed);
            }
            whole.extend_from_slice(body);
            match u16::from_be_bytes(*status) {
                SW_OK => return Ok(whole),
                _ if status[0] == SW_MORE => {
                    // A card that sends nothing and promises more never ends.
                    if body.is_empty() {
                        return Err(Error::Malformed);
                    }
                    apdu.clear();
                    apdu.extend_from_slice(&[0, INS_SEND_REMAINING, 0, 0, 0]);
                }
                SW_AUTH_REQUIRED => return Err(Error::PasswordNeeded),
                other => return Err(Error::Status(other)),
            }
        }
    }

    /// Selects the applet and, if it is locked, unlocks it with `password`.
    fn open<R: Entropy>(
        &mut self,
        password: Option<&[u8]>,
        entropy: &mut R,
    ) -> Result<(), Error<P::Error>> {
        let selected = match self.send(INS_SELECT, 0x04, 0, &AID, &mut || {}) {
            Err(Error::Status(SW_NOT_FOUND)) => return Err(Error::NoApplet),
            other => other?,
        };
        // A challenge is there only while a password is set.
        let Some(challenge) = find(&selected, TAG_CHALLENGE) else {
            return Ok(());
        };
        if let Some(algorithm) = find(&selected, TAG_ALGORITHM) {
            if algorithm != [ALGORITHM_SHA1] {
                return Err(Error::Unsupported);
            }
        }
        let salt = find(&selected, TAG_NAME).ok_or(Error::Malformed)?;
        let password = password.ok_or(Error::PasswordNeeded)?;
        // "SET CODE": PBKDF2, 1000 rounds, the ID from SELECT as salt, 16 bytes.
        let mut key = Zeroizing::new([0; 16]);
        pbkdf2::pbkdf2_hmac::<Sha1>(password, salt, 1000, key.as_mut());
        let mac = |data: &[u8]| {
            let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(key.as_ref())
                .map_err(|_| Error::<P::Error>::Malformed)?;
            mac.update(data);
            Ok::<_, Error<P::Error>>(mac)
        };
        let mut ours = [0; 8];
        entropy.fill(&mut ours).map_err(|_| Error::Entropy)?;
        let response = mac(challenge)?.finalize().into_bytes();
        let data = encode(&[(TAG_RESPONSE, &response), (TAG_CHALLENGE, &ours)])?;
        let answer = match self.send(INS_VALIDATE, 0, 0, &data, &mut || {}) {
            // The page names no status word for a wrong password.
            Err(Error::Status(_) | Error::PasswordNeeded) => return Err(Error::WrongPassword),
            other => other?,
        };
        // The applet has to show that it holds the key too.
        let theirs = find(&answer, TAG_RESPONSE).ok_or(Error::Malformed)?;
        mac(&ours)?
            .verify_slice(theirs)
            .map_err(|_| Error::Malformed)
    }

    /// The credentials, without codes.
    fn list(&mut self) -> Result<Vec<Account>, Error<P::Error>> {
        let response = self.send(INS_LIST, 0, 0, &[], &mut || {})?;
        let mut rest = &response[..];
        let mut accounts = Vec::new();
        while !rest.is_empty() {
            let (tag, value, after) = tlv(rest).ok_or(Error::Malformed)?;
            let (&kind, name) = value.split_first().ok_or(Error::Malformed)?;
            if tag != TAG_NAME_LIST {
                return Err(Error::Malformed);
            }
            if accounts.len() < MAX_ACCOUNTS {
                accounts.push(Account::new(name, kind & TYPE_MASK == TYPE_HOTP, false));
            }
            rest = after;
        }
        Ok(accounts)
    }

    /// One credential's code. `touch` is called while the card waits for one.
    fn calculate<C: WallClock + ?Sized>(
        &mut self,
        account: &Account,
        clock: &mut C,
        touch: &mut dyn FnMut(),
    ) -> Result<Code, Error<P::Error>> {
        let period = account.period();
        let now = clock.unix_time().ok_or(Error::Malformed)?;
        let challenge = (now / u64::from(period)).to_be_bytes();
        let data = encode(&[(TAG_NAME, account.id()), (TAG_CHALLENGE, &challenge)])?;
        let response = self.send(INS_CALCULATE, 0, TRUNCATED, &data, touch)?;
        let value = find(&response, TAG_TRUNCATED).ok_or(Error::Malformed)?;
        code(value, now, period)
    }

    /// Every credential, with the codes that need no touch.
    fn calculate_all<C: WallClock + ?Sized>(
        &mut self,
        clock: &mut C,
    ) -> Result<Vec<Entry>, Error<P::Error>> {
        let now = clock.unix_time().ok_or(Error::Malformed)?;
        let challenge = (now / u64::from(DEFAULT_PERIOD)).to_be_bytes();
        let data = encode(&[(TAG_CHALLENGE, &challenge)])?;
        let response = self.send(INS_CALCULATE_ALL, 0, TRUNCATED, &data, &mut || {})?;
        let mut rest = &response[..];
        let mut entries = Vec::new();
        while !rest.is_empty() && entries.len() < MAX_ACCOUNTS {
            let (tag, name, after) = tlv(rest).ok_or(Error::Malformed)?;
            let (kind, value, after) = tlv(after).ok_or(Error::Malformed)?;
            if tag != TAG_NAME {
                return Err(Error::Malformed);
            }
            rest = after;
            let account = Account::new(name, kind == TAG_HOTP, kind == TAG_TOUCH);
            let value = match kind {
                TAG_HOTP => Value::Hotp,
                TAG_TOUCH => Value::Touch,
                TAG_TRUNCATED => Value::Code(code(value, now, DEFAULT_PERIOD)?),
                _ => return Err(Error::Malformed),
            };
            entries.push(Entry { account, value });
        }
        // Those with another period got the wrong challenge: once more, each.
        for entry in &mut entries {
            if matches!(entry.value, Value::Code(_)) && entry.account.period() != DEFAULT_PERIOD {
                entry.value = Value::Code(self.calculate(&entry.account, clock, &mut || {})?);
            }
        }
        Ok(entries)
    }
}

/// The names of the credentials, without calculating anything (`LIST`). The
/// codes screen does not need it: `CALCULATE ALL` names them too.
pub fn list<P: BulkPipe, R: Entropy>(
    card: &mut Ccid<P>,
    password: Option<&[u8]>,
    entropy: &mut R,
) -> Result<Vec<Account>, Error<P::Error>> {
    card.power_on()?;
    let mut applet = Applet { card: &mut *card };
    let accounts = applet.open(password, entropy).and_then(|()| applet.list());
    // The 5V goes off afterwards in any case.
    let _ = card.power_off();
    accounts
}

/// Does `job`, once, with the card. `touch` is called while the YubiKey waits
/// to be touched.
pub fn run<P, C, R>(
    job: Job,
    card: &mut Ccid<P>,
    clock: &mut C,
    entropy: &mut R,
    touch: &mut dyn FnMut(),
) -> Outcome
where
    P: BulkPipe,
    C: WallClock + ?Sized,
    R: Entropy,
{
    let (account, password) = match job {
        Job::Codes { password } => (None, password),
        Job::Code { account, password } => (Some(account), password),
        _ => return Outcome::Failed(Failure::Unsupported),
    };
    // Before anything is asked of the card.
    if clock.unix_time().is_none() {
        return Outcome::Failed(Failure::NoTime);
    }
    let mut waited = false;
    let password = password.as_deref().map(PinEntry::digits);
    let result = (|| {
        card.power_on()?;
        let mut applet = Applet { card: &mut *card };
        applet.open(password, entropy)?;
        Ok(match &account {
            None => Outcome::Codes(applet.calculate_all(clock)?),
            Some(account) => {
                let wants_touch = account.touch;
                let code = applet.calculate(account, clock, &mut || {
                    if wants_touch && !waited {
                        waited = true;
                        touch();
                    }
                })?;
                Outcome::Code(Entry {
                    account: (**account).clone(),
                    value: Value::Code(code),
                })
            }
        })
    })();
    // The 5V goes off afterwards in any case.
    let _ = card.power_off();
    result.unwrap_or_else(|error: Error<P::Error>| {
        Outcome::Failed(match error {
            Error::Ccid(ccid::Error::Pipe(_) | ccid::Error::Stuck) => {
                Failure::NoAnswer { unknown: false }
            }
            // The page does not say how a touch that never came is reported.
            // 0x6982 included: after a wait it is not about the password.
            Error::Status(_) | Error::PasswordNeeded if waited => Failure::NotTouched,
            Error::Status(status) => Failure::Card(status),
            Error::NoApplet | Error::Unsupported => Failure::Unsupported,
            Error::PasswordNeeded => Failure::PasswordNeeded,
            Error::WrongPassword => Failure::WrongPassword,
            Error::Ccid(_) | Error::Malformed | Error::Entropy => Failure::Internal,
        })
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use alloc::boxed::Box;
    use alloc::vec;

    use fake_yubikey::oath::{Card, Credential, Fault};

    use super::*;
    use crate::yubikey::tests::{pin, Count};

    pub(crate) struct Pipe(pub Card);

    impl BulkPipe for Pipe {
        type Error = ();

        fn write(&mut self, message: &[u8]) -> Result<(), ()> {
            self.0.bulk_out(message);
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8]) -> Result<usize, ()> {
            self.0.bulk_in(buf).ok_or(())
        }
    }

    struct At(Option<u64>);

    impl WallClock for At {
        fn unix_time(&mut self) -> Option<u64> {
            self.0
        }
    }

    /// The SHA-1 seed of RFC 6238 appendix B.
    const SEED: &[u8] = b"12345678901234567890";

    fn job(card: &mut Ccid<Pipe>, job: Job, now: Option<u64>) -> (Outcome, usize) {
        let mut touches = 0;
        let outcome = run(job, card, &mut At(now), &mut Count(0), &mut || touches += 1);
        (outcome, touches)
    }

    fn codes(card: &mut Ccid<Pipe>, password: Option<&str>, now: u64) -> Vec<Entry> {
        let password = password.map(pin);
        match job(card, Job::Codes { password }, Some(now)).0 {
            Outcome::Codes(entries) => entries,
            other => panic!("{other:?}"),
        }
    }

    fn digits(entry: &Entry) -> (&str, u64) {
        match &entry.value {
            Value::Code(code) => (code.digits(), code.valid_for.as_secs()),
            other => panic!("{other:?}"),
        }
    }

    fn card(credentials: Vec<Credential>) -> Ccid<Pipe> {
        Ccid::new(Pipe(Card::new(credentials)))
    }

    #[test]
    fn gives_the_codes_of_rfc_6238() {
        let mut card = card(vec![Credential::totp("RFC:test", SEED, 8)]);
        for (now, expected) in [
            (59, "94287082"),
            (1_111_111_109, "07081804"),
            (2_000_000_000, "69279037"),
        ] {
            let entries = codes(&mut card, None, now);
            assert_eq!(digits(&entries[0]), (expected, 30 - now % 30));
        }
    }

    #[test]
    fn another_period_is_calculated_with_its_own_challenge() {
        let mut card = card(vec![
            Credential::totp("60/Slow:a", SEED, 8),
            Credential::totp("Fast:a", SEED, 8),
        ]);
        // Step 1 of 60 s and step 3 of 30 s.
        let entries = codes(&mut card, None, 90);
        assert_eq!(digits(&entries[0]), ("94287082", 30));
        assert_ne!(digits(&entries[1]).0, "94287082");
        let labels = entries[0].account.labels();
        assert_eq!((labels.0.as_str(), labels.1.as_str()), ("Slow", "a"));
        assert_eq!(entries[0].account.period(), 60);
    }

    #[test]
    fn names_are_taken_apart_as_yubico_writes_them() {
        for (name, hotp, period, issuer, account) in [
            ("alice", false, 30, "", "alice"),
            ("GitHub:alice", false, 30, "GitHub", "alice"),
            ("15/GitHub:a:b", false, 15, "GitHub", "a:b"),
            ("15/x", true, 30, "", "15/x"),
            ("0/x", false, 30, "", "0/x"),
            ("a/b", false, 30, "", "a/b"),
            (":x", false, 30, "", ":x"),
        ] {
            let got = Account::new(name.as_bytes(), hotp, false);
            assert_eq!(got.period(), period, "{name}");
            assert_eq!(got.labels(), (issuer.into(), account.into()), "{name}");
        }
    }

    #[test]
    fn a_long_answer_comes_in_parts_and_a_list_has_every_name() {
        let many: Vec<Credential> = (0..40)
            .map(|i| Credential::totp(&alloc::format!("Issuer {i}:someone@example.com"), SEED, 6))
            .collect();
        let mut card = card(many);
        assert_eq!(codes(&mut card, None, 59).len(), 40);
        assert!(card.pipe().0.parts > 4);
        let listed = list(&mut card, None, &mut Count(0)).unwrap();
        assert_eq!(listed.len(), 40);
        assert_eq!(listed[39].labels().0, "Issuer 39");
    }

    #[test]
    fn a_touch_credential_is_calculated_only_on_its_own_and_touched() {
        let mut held = Credential::totp("AWS:ops", SEED, 8);
        held.touch = true;
        let mut card = card(vec![held, Credential::hotp("Bank", SEED, 6)]);
        let entries = codes(&mut card, None, 59);
        assert!(matches!(entries[0].value, Value::Touch));
        assert!(matches!(entries[1].value, Value::Hotp));
        assert!(entries[0].account.touch && entries[1].account.hotp());

        let ask = |account: &Account| Job::Code {
            account: Box::new(account.clone()),
            password: None,
        };
        for status in [[0x69, 0x85], [0x69, 0x82]] {
            card.pipe().0.missed_touch = Some(status);
            let (outcome, touches) = job(&mut card, ask(&entries[0].account), Some(59));
            assert!(
                matches!(outcome, Outcome::Failed(Failure::NotTouched)),
                "{status:?}: {outcome:?}"
            );
            assert_eq!(touches, 1);
        }
        card.pipe().0.touched = true;
        let (outcome, touches) = job(&mut card, ask(&entries[0].account), Some(59));
        let Outcome::Code(entry) = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!((digits(&entry), touches), (("94287082", 1), 1));
    }

    #[test]
    fn a_password_locks_the_applet() {
        let mut card = card(vec![Credential::totp("RFC:test", SEED, 8)]);
        card.pipe().0.set_password(Some(b"2468"));
        for (password, failure) in [
            (None, Failure::PasswordNeeded),
            (Some("1111"), Failure::WrongPassword),
        ] {
            let password = password.map(pin);
            let (outcome, _) = job(&mut card, Job::Codes { password }, Some(59));
            assert!(matches!(outcome, Outcome::Failed(f) if f == failure));
        }
        assert_eq!(digits(&codes(&mut card, Some("2468"), 59)[0]).0, "94287082");
    }

    #[test]
    fn an_applet_that_cannot_prove_the_password_is_not_trusted() {
        let mut card = card(vec![Credential::totp("RFC:test", SEED, 8)]);
        card.pipe().0.set_password(Some(b"2468"));
        card.pipe().0.forge_proof = true;
        let password = Some(pin("2468"));
        let (outcome, _) = job(&mut card, Job::Codes { password }, Some(59));
        assert!(matches!(outcome, Outcome::Failed(Failure::Internal)));
    }

    #[test]
    fn without_the_time_the_card_is_not_asked() {
        let mut card = card(vec![]);
        let (outcome, _) = job(&mut card, Job::Codes { password: None }, None);
        assert!(matches!(outcome, Outcome::Failed(Failure::NoTime)));
        assert_eq!(card.pipe().0.messages, 0);
    }

    #[test]
    fn what_goes_wrong_is_told_apart() {
        let mut none = card(vec![]);
        assert!(codes(&mut none, None, 59).is_empty());
        for (set, failure) in [
            (Fault::NoApplet, Failure::Unsupported),
            (Fault::Status, Failure::Card(0x6581)),
            (Fault::Garbled, Failure::Internal),
            (Fault::Silent, Failure::NoAnswer { unknown: false }),
        ] {
            let mut card = card(vec![Credential::totp("a", SEED, 6)]);
            card.pipe().0.fault = Some(set);
            let (outcome, _) = job(&mut card, Job::Codes { password: None }, Some(59));
            assert!(
                matches!(outcome, Outcome::Failed(f) if f == failure),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn no_name_or_code_is_printed() {
        let mut card = card(vec![Credential::totp("Secret:person", SEED, 8)]);
        let entries = codes(&mut card, None, 59);
        let job = Job::Code {
            account: Box::new(entries[0].account.clone()),
            password: Some(pin("2468")),
        };
        let text = alloc::format!("{:?} {job:?}", Outcome::Codes(entries));
        for secret in ["Secret", "person", "94287082", "2468"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}
