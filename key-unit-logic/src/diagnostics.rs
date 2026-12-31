//! What the diagnostics screen says. Everything on it is a number or one of the
//! firmware's own fixed texts: nothing that came over USB or the link, and no
//! names, keys or PINs.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::menu::Info;
use crate::scene::Ink;

/// Characters on one line of the screen.
const COLUMNS: usize = 18;

/// The link to the dongle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Down {
        /// Why the last connection ended badly, if it did.
        fault: Option<&'static str>,
    },
    Up {
        /// In dBm, if the radio could tell.
        rssi: Option<i8>,
    },
}

impl Default for Link {
    fn default() -> Self {
        Link::Down { fault: None }
    }
}

/// One line and its ink; a heading is in [`Ink::Metal`].
pub type Line = (String, Ink);

/// The screen's sections: a heading, then what there is to say.
pub fn sections(info: &Info) -> [Vec<Line>; 5] {
    let section = |heading: &str, values: Vec<Line>| {
        let mut lines = Vec::from([(heading.to_string(), Ink::Metal)]);
        lines.extend(values);
        lines
    };
    let text = |value: &str| (value.to_string(), Ink::Text);
    let link = match info.link {
        Link::Up { rssi } => {
            let mut lines = Vec::from([
                ("UP".to_string(), Ink::Ok),
                text(&rssi.map_or_else(|| "SIGNAL ?".to_string(), |dbm| format!("{dbm} DBM"))),
            ]);
            if info.out_of_range {
                lines.push(("OUT OF RANGE".to_string(), Ink::Gold));
            }
            lines
        }
        Link::Down { .. } if !info.paired => Vec::from([text("NOT PAIRED")]),
        Link::Down { fault } => {
            let mut lines = Vec::from([("DOWN".to_string(), Ink::Gold)]);
            lines.extend(fault.map(text));
            lines
        }
    };
    let battery = match (info.battery_mv, info.battery) {
        (Some(mv), Some(percent)) => {
            let ink = if info.low_battery {
                Ink::Bad
            } else {
                Ink::Text
            };
            Vec::from([(format!("{mv} MV {percent}%"), ink)])
        }
        _ => Vec::from([text("?")]),
    };
    // The menu is only open with 5V confirmed off, but this does not rely on it.
    let five_volts = if info.five_volts_off { "OFF" } else { "ON?" };
    let error = info.last_error.map_or_else(
        || Vec::from([text("NONE")]),
        |error| Vec::from([(error.to_string(), Ink::Gold)]),
    );
    // Version and revision on lines of their own.
    let version = info
        .version
        .split_whitespace()
        .map(|word| {
            let shown: String = word.chars().take(COLUMNS).collect();
            text(&shown.to_ascii_uppercase())
        })
        .collect();
    [
        section("LINK", link),
        section("BATTERY", battery),
        section("5V", Vec::from([text(five_volts)])),
        section("LAST ERROR", error),
        section("FIRMWARE", version),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(info: &Info) -> String {
        let lines: Vec<String> = sections(info)
            .into_iter()
            .flatten()
            .map(|(line, _)| line)
            .collect();
        lines.join("|")
    }

    #[test]
    fn says_what_it_is_given() {
        let info = Info {
            link: Link::Up { rssi: Some(-61) },
            paired: true,
            battery: Some(65),
            battery_mv: Some(3900),
            five_volts_off: true,
            last_error: Some("5V FAULT"),
            version: "0.1.0 abc1234",
            ..Info::default()
        };
        assert_eq!(
            says(&info),
            "LINK|UP|-61 DBM|BATTERY|3900 MV 65%|5V|OFF|LAST ERROR|5V FAULT|\
             FIRMWARE|0.1.0|ABC1234"
        );
    }

    #[test]
    fn tells_an_unpaired_key_unit_from_a_lost_link() {
        let mut info = Info::default();
        assert!(says(&info).starts_with("LINK|NOT PAIRED|BATTERY|?|5V|ON?|"));
        info.paired = true;
        info.link = Link::Down {
            fault: Some("HANDSHAKE FAILED"),
        };
        assert!(says(&info).starts_with("LINK|DOWN|HANDSHAKE FAILED|"));
    }
}
