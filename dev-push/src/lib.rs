//! The client side of the developer update protocol, and the signing key.

use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant};

use ed25519_dalek::{Signer, SigningKey};
use key_unit_logic::devupdate::{
    signed_message, Hello, Offer, Reply, HELLO_LEN, KEY_LEN, SLOT_SIZE,
};
use sha2::{Digest, Sha256};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longer than the board needs to erase a whole slot.
const IO_TIMEOUT: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_secs(2);
/// Reboot, WiFi and the board's own trial deadline.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(210);

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Key(String),
    /// The other end does not speak this protocol.
    NotABoard,
    Refused(Reply),
    BadImage(u64),
    /// The image does not hold the public key of the signing key.
    OtherKey,
    RolledBack,
    NotConfirmed,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => e.fmt(f),
            Error::Key(e) => f.write_str(e),
            Error::NotABoard => f.write_str("not a key unit, or another protocol version"),
            Error::Refused(Reply::BadSignature) => {
                f.write_str("refused: the running image was built with another key")
            }
            Error::Refused(Reply::Busy) => {
                f.write_str("refused: an image is on trial or awaiting its reboot, try again")
            }
            Error::Refused(reply) => write!(f, "refused: {reply:?}"),
            Error::BadImage(len) => write!(f, "image is {len} bytes, must be 1 to {SLOT_SIZE}"),
            Error::OtherKey => f.write_str(
                "not sent: the image was not built with this key's public key (`./dev.sh push` \
                 builds one that is)",
            ),
            Error::RolledBack => {
                f.write_str("the new image did not come up: the previous one is running")
            }
            Error::NotConfirmed => f.write_str(
                "installed, but the board did not report back: read the logs when it does",
            ),
        }
    }
}

/// Writes a new private key, readable only by the owner. Fails if the file
/// exists.
pub fn create_key(path: &Path) -> Result<SigningKey, Error> {
    let mut seed = [0; KEY_LEN];
    fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{}", hex(&seed))?;
    Ok(SigningKey::from_bytes(&seed))
}

pub fn load_key(path: &Path) -> Result<SigningKey, Error> {
    let text = fs::read_to_string(path).map_err(|e| {
        Error::Key(format!(
            "cannot read the key {}: {e} (create it with `dev-push keygen`)",
            path.display()
        ))
    })?;
    key_unit_logic::devupdate::parse_key(&text)
        .map(|seed| SigningKey::from_bytes(&seed))
        .ok_or_else(|| Error::Key(format!("{} is not a key", path.display())))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `image` was built to take updates signed with `key`. The firmware
/// holds the public key as the hex text it was built with. An image with
/// another key would be kept by the board and then refuse our updates.
pub fn carries_key(image: &[u8], key: &SigningKey) -> bool {
    let public = hex(key.verifying_key().as_bytes());
    image
        .windows(public.len())
        .any(|window| window == public.as_bytes())
}

/// Connects and reads what the board says about itself.
pub fn connect(address: impl ToSocketAddrs) -> Result<(TcpStream, Hello), Error> {
    let mut last = io::Error::from(io::ErrorKind::AddrNotAvailable);
    for address in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(IO_TIMEOUT))?;
                stream.set_write_timeout(Some(IO_TIMEOUT))?;
                let mut raw = [0; HELLO_LEN];
                stream.read_exact(&mut raw)?;
                let hello = Hello::decode(&raw).ok_or(Error::NotABoard)?;
                return Ok((stream, hello));
            }
            Err(e) => last = e,
        }
    }
    Err(last.into())
}

/// Offers and sends an image on a fresh connection.
pub fn push(
    stream: &mut TcpStream,
    hello: &Hello,
    key: &SigningKey,
    image: &[u8],
) -> Result<(), Error> {
    let len = u32::try_from(image.len())
        .ok()
        .filter(|&len| len > 0 && len <= SLOT_SIZE)
        .ok_or(Error::BadImage(image.len() as u64))?;
    let hash: [u8; 32] = Sha256::digest(image).into();
    let signature = key
        .sign(&signed_message(&hello.nonce, len, &hash))
        .to_bytes();
    let offer = Offer {
        len,
        hash,
        signature,
    };
    stream.write_all(&offer.encode())?;
    expect_ok(stream)?;
    stream.write_all(image)?;
    expect_ok(stream)
}

fn expect_ok(stream: &mut TcpStream) -> Result<(), Error> {
    let mut byte = [0];
    stream.read_exact(&mut byte)?;
    match Reply::decode(byte[0]) {
        Some(Reply::Ok) => Ok(()),
        Some(reply) => Err(Error::Refused(reply)),
        None => Err(Error::NotABoard),
    }
}

/// What a status seen after a push says about it. `None`: keep waiting.
pub fn outcome(before: &Hello, now: &Hello) -> Option<Result<(), Error>> {
    if now.boot_id == before.boot_id {
        None
    } else if now.slot == before.slot {
        Some(Err(Error::RolledBack))
    } else {
        (!now.trial).then_some(Ok(()))
    }
}

/// Polls until the board has rebooted and either kept or dropped the image.
pub fn wait_for_outcome(address: &str, before: &Hello) -> Result<(), Error> {
    let start = Instant::now();
    while start.elapsed() < CONFIRM_TIMEOUT {
        std::thread::sleep(POLL);
        // Unreachable while it reboots.
        if let Ok((_, hello)) = connect(address) {
            if let Some(result) = outcome(before, &hello) {
                return result;
            }
        }
    }
    Err(Error::NotConfirmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(slot: u8, trial: bool, boot: u8) -> Hello {
        Hello {
            slot,
            trial,
            boot_id: [boot; 4],
            nonce: [0; 32],
        }
    }

    #[test]
    fn judges_the_reboot() {
        let before = hello(0, false, 1);
        // Not rebooted yet: waiting for 5V to go off.
        assert!(outcome(&before, &hello(0, false, 1)).is_none());
        assert!(outcome(&before, &hello(1, true, 2)).is_none());
        assert!(matches!(
            outcome(&before, &hello(1, false, 2)),
            Some(Ok(()))
        ));
        assert!(matches!(
            outcome(&before, &hello(0, false, 3)),
            Some(Err(Error::RolledBack))
        ));
    }

    #[test]
    fn finds_the_public_key_in_an_image() {
        let key = SigningKey::from_bytes(&[1; KEY_LEN]);
        let public = hex(key.verifying_key().as_bytes());
        let image = [b"\xe9 before ", public.as_bytes(), b"\0 after"].concat();
        assert!(carries_key(&image, &key));
        assert!(carries_key(public.as_bytes(), &key));
        assert!(!carries_key(&image, &SigningKey::from_bytes(&[2; KEY_LEN])));
        assert!(!carries_key(&public.as_bytes()[1..], &key));
        assert!(!carries_key(b"", &key));
    }

    #[test]
    fn creates_a_private_key_once() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dev-push-test-{}", std::process::id()));
        let path = dir.join("key");
        let key = create_key(&path).unwrap();
        assert_eq!(load_key(&path).unwrap().to_bytes(), key.to_bytes());
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(create_key(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
