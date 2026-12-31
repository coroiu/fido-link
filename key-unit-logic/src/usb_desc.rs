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

    #[test]
    fn strings_drop_control_characters() {
        assert_eq!(string(&[8, 3, b'Y', 0, 0x1B, 0, b'k', 0]), "Y?k");
        assert_eq!(string(&[]), "");
    }
}
