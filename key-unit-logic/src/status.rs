//! Layout of the status screen: portrait, like the pixel art, with each text
//! wrapped to the panel's width.

use alloc::string::String;
use alloc::vec::Vec;

/// Characters per row: a 10 pixel font on the 222 pixel wide panel.
pub const COLUMNS: usize = 21;
/// Rows of a 20 pixel font on the 480 pixel high panel.
pub const ROWS: usize = 24;

/// What the status screen says.
#[derive(Debug, Default)]
pub struct Status {
    pub title: String,
    pub boot: String,
    pub wifi: String,
    pub battery: String,
    pub power: String,
    /// One entry per line about the enumerated device.
    pub device: Vec<String>,
    /// What the authenticator answered.
    pub fido: String,
    pub detail: String,
}

impl Status {
    /// The screen row by row. The texts above the device have fixed places,
    /// so they do not move when one of them changes. The device, its FIDO
    /// reply and the detail follow and get the rows that are left.
    pub fn rows(&self) -> [String; ROWS] {
        let mut rows = Vec::with_capacity(ROWS);
        for (text, height) in [
            (&self.title, 2),
            (&self.boot, 1),
            (&self.wifi, 3),
            (&self.battery, 2),
            (&self.power, 3),
        ] {
            let end = rows.len() + height;
            rows.extend(wrap(text).into_iter().take(height));
            rows.resize(end, String::new());
        }
        rows.extend(self.device.iter().flat_map(|line| wrap(line)));
        rows.extend(wrap(&self.fido));
        rows.extend(wrap(&self.detail));
        rows.resize(ROWS, String::new());
        core::array::from_fn(|i| core::mem::take(&mut rows[i]))
    }
}

/// Breaks between words, and inside a word only if it is longer than a row.
fn wrap(text: &str) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        if !row.is_empty() {
            if row.chars().count() + 1 + word.len() <= COLUMNS {
                row.push(' ');
            } else {
                rows.push(core::mem::take(&mut row));
            }
        }
        while word.len() > COLUMNS {
            rows.push(word.drain(..COLUMNS).collect());
        }
        row.extend(word);
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn wraps_between_words() {
        assert_eq!(
            wrap("5V off: no device. Press GPIO12 to retry"),
            ["5V off: no device.", "Press GPIO12 to retry"]
        );
        assert_eq!(wrap(""), Vec::<String>::new());
    }

    #[test]
    fn splits_a_word_longer_than_a_row() {
        assert_eq!(
            wrap("id abcdefghijklmnopqrstuvwxyz"),
            ["id", "abcdefghijklmnopqrstu", "vwxyz"]
        );
    }

    #[test]
    fn a_long_text_does_not_move_the_ones_below() {
        let mut status = Status {
            title: "title ".repeat(40),
            power: "power".to_string(),
            ..Status::default()
        };
        assert_eq!(status.rows()[8], "power");
        status.title.clear();
        assert_eq!(status.rows()[8], "power");
    }

    #[test]
    fn the_detail_follows_the_device() {
        let mut status = Status {
            detail: "detail".to_string(),
            ..Status::default()
        };
        assert_eq!(status.rows()[11], "detail");
        status.device = Vec::from(["1050:0407".to_string()]);
        assert_eq!(status.rows()[12], "detail");
    }

    #[test]
    fn overflow_is_cut_off() {
        let status = Status {
            detail: "word ".repeat(1000),
            ..Status::default()
        };
        assert!(status.rows().iter().all(|row| row.len() <= COLUMNS));
    }
}
