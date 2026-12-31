//! The FIDO HID interface as the computer sees it.

/// HID report descriptor: usage page `0xF1D0`, 64-byte input and output reports.
pub const REPORT_DESCRIPTOR: &[u8] = &[
    0x06, 0xD0, 0xF1, // Usage page (FIDO alliance)
    0x09, 0x01, // Usage (U2F authenticator device)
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

    #[test]
    fn descriptor_declares_the_fido_usage_page() {
        assert_eq!(REPORT_DESCRIPTOR[..3], [0x06, 0xD0, 0xF1]);
        assert_eq!(REPORT_DESCRIPTOR.len(), 34);
    }
}
