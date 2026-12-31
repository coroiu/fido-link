//! Bounds-checked parsing of the USB descriptors a device returns.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

const TYPE_INTERFACE: u8 = 4;
const TYPE_ENDPOINT: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub vendor_id: u16,
    pub product_id: u16,
    pub class: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interface {
    pub number: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: Vec<Endpoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed;

pub fn device(bytes: &[u8]) -> Result<Device, Malformed> {
    match bytes {
        [_, _, _, _, class, _, _, _, v0, v1, p0, p1, ..] => Ok(Device {
            vendor_id: u16::from_le_bytes([*v0, *v1]),
            product_id: u16::from_le_bytes([*p0, *p1]),
            class: *class,
        }),
        _ => Err(Malformed),
    }
}

/// Parses a whole configuration descriptor. Unknown descriptors are skipped.
pub fn interfaces(mut rest: &[u8]) -> Result<Vec<Interface>, Malformed> {
    let mut found: Vec<Interface> = Vec::new();
    while let Some(&len) = rest.first() {
        let len = usize::from(len);
        if len < 2 || len > rest.len() {
            return Err(Malformed);
        }
        let (descriptor, tail) = rest.split_at(len);
        match descriptor {
            [_, TYPE_INTERFACE, number, _, _, class, subclass, protocol, ..] => {
                found.push(Interface {
                    number: *number,
                    class: *class,
                    subclass: *subclass,
                    protocol: *protocol,
                    endpoints: Vec::new(),
                });
            }
            [_, TYPE_ENDPOINT, address, attributes, s0, s1, ..] => {
                let interface = found.last_mut().ok_or(Malformed)?;
                interface.endpoints.push(Endpoint {
                    address: *address,
                    attributes: *attributes,
                    max_packet_size: u16::from_le_bytes([*s0, *s1]),
                });
            }
            [_, TYPE_INTERFACE | TYPE_ENDPOINT, ..] => return Err(Malformed),
            _ => {}
        }
        rest = tail;
    }
    Ok(found)
}

const CLASS_HID: u8 = 3;
const ATTR_TRANSFER_TYPE: u8 = 0x03;
const ATTR_INTERRUPT: u8 = 0x03;
const DIR_IN: u8 = 0x80;
const FIDO_REPORT_LEN: u16 = 64;
/// Longest HID report descriptor read: the control transfer limit of the host.
pub const MAX_REPORT_DESCRIPTOR_LEN: usize = 256;

/// The endpoints of a HID interface that could carry CTAPHID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidPair {
    pub interface: u8,
    pub ep_in: u8,
    pub ep_out: u8,
}

/// HID interfaces with 64-byte interrupt endpoints both ways. Which of them is
/// FIDO only the report descriptor says, see [`is_fido`].
pub fn hid_pairs(interfaces: &[Interface]) -> Vec<HidPair> {
    interfaces
        .iter()
        .filter(|i| i.class == CLASS_HID)
        .filter_map(|i| {
            let find = |direction| {
                i.endpoints.iter().find(|e| {
                    e.attributes & ATTR_TRANSFER_TYPE == ATTR_INTERRUPT
                        && e.address & DIR_IN == direction
                        && e.max_packet_size == FIDO_REPORT_LEN
                })
            };
            Some(HidPair {
                interface: i.number,
                ep_in: find(DIR_IN)?.address,
                ep_out: find(0)?.address,
            })
        })
        .collect()
}

/// The setup packet of `GET_DESCRIPTOR(Report)` for an interface.
pub fn report_descriptor_request(interface: u8) -> [u8; 8] {
    let [len0, len1] = (MAX_REPORT_DESCRIPTOR_LEN as u16).to_le_bytes();
    [0x81, 6, 0, 0x22, interface, 0, len0, len1]
}

/// Whether a HID report descriptor has a top-level collection with the FIDO
/// usage: page 0xF1D0, usage 1.
pub fn is_fido(mut rest: &[u8]) -> bool {
    let (mut page, mut usage, mut depth) = (0u32, None, 0u32);
    while let Some((&prefix, tail)) = rest.split_first() {
        // A long item carries its own length.
        let len = if prefix == 0xFE {
            match tail.first() {
                Some(&len) => usize::from(len) + 2,
                None => return false,
            }
        } else {
            [0, 1, 2, 4][usize::from(prefix & 0x03)]
        };
        let Some((data, tail)) = tail.split_at_checked(len) else {
            return false;
        };
        let value = data
            .iter()
            .take(4)
            .rev()
            .fold(0u32, |v, &b| (v << 8) | u32::from(b));
        match prefix & 0xFC {
            // Usage Page, Usage, Collection, End Collection.
            0x04 => page = value,
            0x08 => usage = usage.or(Some(value)),
            0xA0 => {
                if depth == 0 && page == 0xF1D0 && usage == Some(1) {
                    return true;
                }
                depth = depth.saturating_add(1);
                usage = None;
            }
            0xC0 => {
                depth = depth.saturating_sub(1);
                usage = None;
            }
            _ => {}
        }
        rest = tail;
    }
    false
}

/// Screen lines describing an enumerated device.
pub fn lines(device: &Device, product: &str, interfaces: &[Interface]) -> Vec<String> {
    let mut lines = vec![format!(
        "{:04x}:{:04x} {product}",
        device.vendor_id, device.product_id
    )];
    for interface in interfaces {
        let endpoints: String = interface
            .endpoints
            .iter()
            .map(|e| format!(" {:02x}/{}", e.address, e.max_packet_size))
            .collect();
        lines.push(format!(
            "if{} class {:02x}/{:02x}/{:02x} ep{endpoints}",
            interface.number, interface.class, interface.subclass, interface.protocol
        ));
    }
    lines
}

/// Decodes a string descriptor, keeping printable ASCII only.
pub fn string(bytes: &[u8]) -> String {
    bytes
        .get(2..)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| match u16::from_le_bytes(*pair) {
            c @ 0x20..=0x7E => char::from(c as u8),
            _ => '?',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hand-written: a configuration with one HID interface and two endpoints.
    const CONFIG: &[u8] = &[
        9, 2, 41, 0, 1, 1, 0, 0x80, 15, // configuration
        9, 4, 0, 0, 2, 3, 0, 0, 0, // interface
        9, 0x21, 0x11, 1, 0, 1, 0x22, 34, 0, // HID
        7, 5, 0x04, 3, 64, 0, 5, // endpoint OUT
        7, 5, 0x84, 3, 64, 0, 5, // endpoint IN
    ];

    #[test]
    fn reads_interfaces_and_endpoints() {
        let found = interfaces(CONFIG).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].class, 3);
        let addresses: Vec<u8> = found[0].endpoints.iter().map(|e| e.address).collect();
        assert_eq!(addresses, [0x04, 0x84]);
        assert_eq!(found[0].endpoints[0].max_packet_size, 64);
    }

    #[test]
    fn rejects_bad_lengths() {
        for bad in [
            &[0u8, 4][..],
            &[1, 4],
            &[9, 4, 0],
            &[3, 4, 0],
            &[7, 5, 1, 3, 64, 0, 5], // endpoint before any interface
        ] {
            assert_eq!(interfaces(bad), Err(Malformed), "{bad:?}");
        }
    }

    #[test]
    fn every_truncation_returns_without_panicking() {
        for len in 0..CONFIG.len() {
            let _ = interfaces(&CONFIG[..len]);
        }
    }

    #[test]
    fn device_descriptor() {
        let bytes = [18, 1, 0, 2, 0, 0, 0, 64, 0x50, 0x10, 0x07, 0x04];
        let d = device(&bytes).unwrap();
        assert_eq!((d.vendor_id, d.product_id), (0x1050, 0x0407));
        assert_eq!(device(&bytes[..11]), Err(Malformed));
    }

    // The FIDO report descriptor of a security key, from the CTAP examples.
    const FIDO_REPORT: &[u8] = &[
        0x06, 0xD0, 0xF1, 0x09, 0x01, 0xA1, 0x01, 0x09, 0x20, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75,
        0x08, 0x95, 0x40, 0x81, 0x02, 0x09, 0x21, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95,
        0x40, 0x91, 0x02, 0xC0,
    ];

    #[test]
    fn recognises_the_fido_usage() {
        assert!(is_fido(FIDO_REPORT));
        // A keyboard: generic desktop page.
        assert!(!is_fido(&[0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0xC0]));
        // Another usage on the FIDO page.
        assert!(!is_fido(&[0x06, 0xD0, 0xF1, 0x09, 0x02, 0xA1, 0x01, 0xC0]));
        assert!(!is_fido(&[0xFE]));
        for len in 0..6 {
            assert!(!is_fido(&FIDO_REPORT[..len]), "{len}");
        }
    }

    #[test]
    fn finds_hid_interrupt_pairs() {
        let found = interfaces(CONFIG).unwrap();
        assert_eq!(
            hid_pairs(&found),
            [HidPair {
                interface: 0,
                ep_in: 0x84,
                ep_out: 0x04
            }]
        );
        let mut in_only = found;
        in_only[0].endpoints.remove(0);
        assert_eq!(hid_pairs(&in_only), []);
    }

    #[test]
    fn asks_for_the_report_descriptor_of_an_interface() {
        assert_eq!(report_descriptor_request(1), [0x81, 6, 0, 0x22, 1, 0, 0, 1]);
    }

    #[test]
    fn strings_drop_control_characters() {
        assert_eq!(string(&[8, 3, b'Y', 0, 0x1B, 0, b'k', 0]), "Y?k");
        assert_eq!(string(&[]), "");
    }
}
