//! The vendor HID interface as the computer sees it: the companion channel
//! (`bridge_core::companion`). WebHID does not open the FIDO interface.

/// HID report descriptor: usage page `0xFF4C`, usage 1, 64-byte input and output
/// reports, no report ID.
pub const REPORT_DESCRIPTOR: &[u8] = &[
    0x06, 0x4C, 0xFF, // Usage page (vendor defined)
    0x09, 0x01, // Usage
    0xA1, 0x01, // Collection (application)
    0x09, 0x20, //   Usage (input report data)
    0x15, 0x00, //   Logical minimum (0)
    0x26, 0xFF, 0x00, //   Logical maximum (255)
    0x75, 0x08, //   Report size (8)
    0x95, 0x40, //   Report count (64)
    0x81, 0x02, //   Input (data, variable, absolute)
    0x09, 0x21, //   Usage (output report data)
    0x15, 0x00, //   Logical minimum (0)
    0x26, 0xFF, 0x00, //   Logical maximum (255)
    0x75, 0x08, //   Report size (8)
    0x95, 0x40, //   Report count (64)
    0x91, 0x02, //   Output (data, variable, absolute)
    0xC0, // End collection
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The usage page and usage are what `companion-web/js/hid.js` filters on.
    /// The reports are the FIDO interface's.
    #[test]
    fn descriptor_differs_from_the_fido_one_only_in_its_usage_page() {
        assert_eq!(REPORT_DESCRIPTOR[..5], [0x06, 0x4C, 0xFF, 0x09, 0x01]);
        assert_eq!(REPORT_DESCRIPTOR[3..], crate::fido::REPORT_DESCRIPTOR[3..]);
    }
}
