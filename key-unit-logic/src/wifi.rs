//! The `WiFi` network as the key unit stores it, and which network developer
//! mode uses: the stored one, else the one the image was built with.
//!
//! The record holds the password: never log it.

use bridge_core::companion::{Wifi, MAX_PASSWORD_LEN, MAX_SSID_LEN};

/// Longest record: name and password, each after its length.
pub const RECORD_LEN: usize = 1 + MAX_SSID_LEN + 1 + MAX_PASSWORD_LEN;

/// The record of `wifi`, written into `out`.
pub fn encode<'a>(wifi: &Wifi, out: &'a mut [u8; RECORD_LEN]) -> &'a [u8] {
    let mut len = 0;
    for part in [wifi.ssid(), wifi.password()] {
        // `Wifi` bounds both, so they fit.
        out[len] = part.len() as u8;
        out[len + 1..][..part.len()].copy_from_slice(part.as_bytes());
        len += 1 + part.len();
    }
    &out[..len]
}

/// `None` if it is not a record of a network that [`Wifi`] allows.
pub fn decode(record: &[u8]) -> Option<Wifi> {
    let (ssid, rest) = counted(record)?;
    let (password, rest) = counted(rest)?;
    if !rest.is_empty() {
        return None;
    }
    Wifi::new(ssid, password)
}

fn counted(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&len, rest) = bytes.split_first()?;
    let len = usize::from(len);
    Some((rest.get(..len)?, &rest[len..]))
}

/// The name and password to connect with; the two always come from the same
/// place. `None` without a network.
pub fn choose<'a>(
    stored: Option<&'a Wifi>,
    built_ssid: Option<&'a str>,
    built_password: Option<&'a str>,
) -> Option<(&'a str, &'a str)> {
    match stored {
        Some(wifi) => Some((wifi.ssid(), wifi.password())),
        None => built_ssid
            .filter(|ssid| !ssid.is_empty())
            .map(|ssid| (ssid, built_password.unwrap_or(""))),
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    fn wifi(ssid: &str, password: &str) -> Wifi {
        Wifi::new(ssid.as_bytes(), password.as_bytes()).unwrap()
    }

    #[test]
    fn a_record_reads_back() {
        let longest_name = [b'n'; MAX_SSID_LEN];
        let longest_password = [b'p'; MAX_PASSWORD_LEN];
        for network in [
            wifi("home", "hunter2hunter2"),
            wifi("open", ""),
            Wifi::new(&longest_name, &longest_password).unwrap(),
        ] {
            let mut out = [0; RECORD_LEN];
            assert_eq!(decode(encode(&network, &mut out)), Some(network));
        }
    }

    #[test]
    fn a_damaged_record_is_no_network() {
        let mut out = [0; RECORD_LEN];
        let good: Vec<u8> = encode(&wifi("home", "hunter2hunter2"), &mut out).into();
        for len in 0..good.len() {
            assert_eq!(decode(&good[..len]), None, "{len}");
        }
        let mut long = good.clone();
        long.push(0);
        assert_eq!(decode(&long), None);
        assert_eq!(decode(&[0, 0]), None);
        assert_eq!(decode(&[1, b'a', 3, b'a', b'b', b'c']), None);
        assert_eq!(decode(&[0xff; RECORD_LEN]), None);
    }

    #[test]
    fn the_stored_network_comes_before_the_built_one() {
        let stored = wifi("stored", "");
        assert_eq!(
            choose(Some(&stored), Some("built"), Some("built password")),
            Some(("stored", ""))
        );
        assert_eq!(
            choose(None, Some("built"), Some("built password")),
            Some(("built", "built password"))
        );
        assert_eq!(choose(None, Some("built"), None), Some(("built", "")));
        assert_eq!(choose(None, Some(""), Some("built password")), None);
        assert_eq!(choose(None, None, Some("built password")), None);
    }
}
