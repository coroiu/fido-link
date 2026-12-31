//! The small picture that goes with a site: a bundled icon for a few, else a
//! letter tile. It never replaces the site's name.
//!
//! A bundled icon is for one relying party ID, byte for byte. There is no
//! subdomain or suffix rule, and a name that only the site chose is never
//! looked up, so that a lookalike gets a letter tile like any other site.

use crate::approval::Name;
use crate::prompt::shown_char;
use crate::scene::{Frame, Ink};

/// The side of a tile, in grid pixels.
pub const SIZE: i32 = 12;

/// Rows of a bundled icon; see [`ink`] for the letters.
type Art = [&'static [u8; SIZE as usize]; SIZE as usize];

/// The relying party IDs with an icon of their own.
const BUNDLED: [(&str, &Art); 5] = [
    ("apple.com", &APPLE),
    ("github.com", &GITHUB),
    ("google.com", &GOOGLE),
    ("login.microsoft.com", &MICROSOFT),
    ("webauthn.io", &WEBAUTHN),
];

/// Fills of letter tiles. Not red, which warns.
const FILLS: [Ink; 6] = [
    Ink::Request,
    Ink::Reply,
    Ink::Gold,
    Ink::Ok,
    Ink::Metal,
    Ink::Skin,
];

/// Second-level labels under a country that are not anyone's name.
const PUBLIC_SECOND: [&str; 8] = ["ac", "co", "com", "edu", "gov", "ne", "net", "org"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// An index into [`BUNDLED`].
    Bundled(u8),
    Letter(char, Ink),
    /// U2F, which does not name the site.
    Unnamed,
}

impl Icon {
    /// For a relying party ID.
    pub fn of_rp_id(id: &str) -> Self {
        match (0..).zip(BUNDLED).find(|(_, (rp_id, _))| *rp_id == id) {
            Some((index, _)) => Self::Bundled(index),
            None => Self::letter(id),
        }
    }

    /// A letter tile, whatever the name is.
    pub fn letter(site: &str) -> Self {
        // FNV-1a: the same site, the same colour.
        let hash = site.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
        Self::Letter(initial(site), FILLS[hash as usize % FILLS.len()])
    }

    /// `None` for what is not about a site.
    pub fn of_name(name: &Name) -> Option<Self> {
        match name {
            Name::Domain(id) => Some(Self::of_rp_id(id)),
            Name::Hash(_) => Some(Self::Unnamed),
            Name::Key => None,
        }
    }

    /// Draws the tile with its top left corner at `x`, `y`.
    pub(crate) fn draw(self, frame: &mut Frame, x: i32, y: i32) {
        match self {
            Self::Bundled(index) => {
                let Some((_, art)) = BUNDLED.get(usize::from(index)) else {
                    return;
                };
                frame.rect(x, y, SIZE, SIZE, Ink::Bg);
                for (dy, row) in (0..).zip(art.iter()) {
                    for (dx, &pixel) in (0..).zip(row.iter()) {
                        frame.rect(x + dx, y + dy, 1, 1, ink(pixel));
                    }
                }
            }
            Self::Letter(letter, fill) => {
                // Cut corners.
                frame.rect(x + 1, y, SIZE - 2, SIZE, fill);
                frame.rect(x, y + 1, SIZE, SIZE - 2, fill);
                let mut text = [0; 4];
                frame.text_at(letter.encode_utf8(&mut text), x + 3, y + 1, Ink::Bg, 2);
            }
            Self::Unnamed => {
                frame.rect(x, y, SIZE, SIZE, Ink::Metal);
                frame.rect(x + 1, y + 1, SIZE - 2, SIZE - 2, Ink::Ground);
                frame.rect(x + 3, y + 5, SIZE - 6, 2, Ink::Metal);
            }
        }
    }
}

/// The first character of the name a site is known by: the label before the
/// ending, `M` for `login.microsoft.com`, `B` for `bbc.co.uk`.
fn initial(site: &str) -> char {
    let mut labels = site.rsplit('.').filter(|label| !label.is_empty());
    let (last, second, third) = (labels.next(), labels.next(), labels.next());
    let label = match (last, second, third) {
        (Some(country), Some(second), Some(third))
            if country.len() == 2 && PUBLIC_SECOND.contains(&second) =>
        {
            Some(third)
        }
        (_, Some(second), _) => Some(second),
        (last, _, _) => last,
    };
    label
        .and_then(|label| label.chars().next())
        .map_or('?', shown_char)
}

fn ink(pixel: u8) -> Ink {
    match pixel {
        b'W' => Ink::Text,
        b'R' => Ink::Bad,
        b'G' => Ink::Ok,
        b'B' => Ink::Request,
        b'Y' => Ink::Gold,
        _ => Ink::Bg,
    }
}

const APPLE: Art = [
    b"......WW....",
    b".....WW.....",
    b"............",
    b"..WWW..WWW..",
    b".WWWWWWWWWW.",
    b"WWWWWWWWW...",
    b"WWWWWWWW....",
    b"WWWWWWWW....",
    b"WWWWWWWWW...",
    b".WWWWWWWWWW.",
    b"..WWWWWWWW..",
    b"...WW..WW...",
];

const GITHUB: Art = [
    b"............",
    b"..W......W..",
    b"..WW....WW..",
    b"..WWWWWWWW..",
    b".WWWWWWWWWW.",
    b".WWWWWWWWWW.",
    b".WW.WWWW.WW.",
    b".WWWWWWWWWW.",
    b"..WWWWWWWW..",
    b"....WWWW....",
    b".W..WWWW....",
    b"..WWWWWW....",
];

const GOOGLE: Art = [
    b"....RRRR....",
    b"..RRRRRRRR..",
    b".RRR....RR..",
    b".YY.........",
    b"YYY.........",
    b"YY....BBBBBB",
    b"YY....BBBBBB",
    b"YYY.......BB",
    b".YY......BBB",
    b".GGG....GBB.",
    b"..GGGGGGGG..",
    b"....GGGG....",
];

const MICROSOFT: Art = [
    b"RRRRR..GGGGG",
    b"RRRRR..GGGGG",
    b"RRRRR..GGGGG",
    b"RRRRR..GGGGG",
    b"RRRRR..GGGGG",
    b"............",
    b"............",
    b"BBBBB..YYYYY",
    b"BBBBB..YYYYY",
    b"BBBBB..YYYYY",
    b"BBBBB..YYYYY",
    b"BBBBB..YYYYY",
];

const WEBAUTHN: Art = [
    b"............",
    b"............",
    b".YYYY.......",
    b"YYYYYY......",
    b"YY..YY......",
    b"YY..YYYYYYYY",
    b"YY..YYYYYYYY",
    b"YYYYYY..Y.YY",
    b".YYYY...Y.YY",
    b"............",
    b"............",
    b"............",
];

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;

    use super::*;

    fn drawn(icon: Icon) -> Frame {
        let mut frame = Frame::new();
        icon.draw(&mut frame, 0, 0);
        frame
    }

    #[test]
    fn a_bundled_icon_is_for_the_exact_id_only() {
        for (index, (id, _)) in (0..).zip(BUNDLED) {
            assert_eq!(Icon::of_rp_id(id), Icon::Bundled(index));
            for other in [
                format!("{id}.evil.example"),
                format!("{id}."),
                format!("evil-{id}"),
                format!("evil{id}"),
                format!("www.{id}"),
                format!("https://{id}"),
                format!(" {id}"),
                format!("{id}\0"),
                id.to_uppercase(),
                id.replace('o', "\u{43e}").replace('a', "\u{430}"),
                String::from(&id[1..]),
            ] {
                assert!(
                    !matches!(Icon::of_rp_id(&other), Icon::Bundled(_)),
                    "{other}"
                );
            }
            assert!(matches!(Icon::letter(id), Icon::Letter(..)));
        }
        assert!(matches!(
            Icon::of_rp_id("microsoft.com"),
            Icon::Letter('M', _)
        ));
    }

    #[test]
    fn the_letter_is_of_the_name_not_the_ending_or_the_front() {
        for (id, letter) in [
            ("example.com", 'E'),
            ("login.paypal.com", 'P'),
            ("paypal.com.evil.example", 'E'),
            ("bbc.co.uk", 'B'),
            ("co.uk", 'C'),
            ("localhost", 'L'),
            ("https://www.example.com", 'E'),
            ("\u{e9}vil.com", '?'),
            ("", '?'),
            ("...", '?'),
        ] {
            assert_eq!(initial(id), letter, "{id}");
        }
    }

    #[test]
    fn only_sites_have_an_icon_and_unnamed_ones_a_neutral_one() {
        assert_eq!(Icon::of_name(&Name::Key), None);
        for hash in [[0; 4], [0xab; 4]] {
            assert_eq!(Icon::of_name(&Name::Hash(hash)), Some(Icon::Unnamed));
        }
    }

    #[test]
    fn every_tile_keeps_to_its_square_and_they_differ() {
        let mut icons = alloc::vec![Icon::Unnamed, Icon::letter("example.com")];
        icons.extend((0..BUNDLED.len()).map(|i| Icon::Bundled(i as u8)));
        let blank = Frame::new();
        for (i, &icon) in icons.iter().enumerate() {
            let frame = drawn(icon);
            let changes: alloc::vec::Vec<_> = frame.changes(&blank).collect();
            assert!(!changes.is_empty());
            let side = SIZE as usize;
            assert!(changes.iter().all(|s| s.y < side && s.end <= side));
            for &other in &icons[i + 1..] {
                assert!(frame.changes(&drawn(other)).next().is_some());
            }
        }
    }
}
