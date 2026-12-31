use bridge_core::approval::{ctap2, u2f, Class, Operation, Site};
use minicbor::Encoder;

type Writer = Encoder<Vec<u8>>;

fn request(command: u8, body: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut encoder = Encoder::new(Vec::new());
    body(&mut encoder);
    let mut data = vec![command];
    data.extend(encoder.into_writer());
    data
}

fn assertion(options: &[(&str, bool)], pin_auth: Option<&[u8]>) -> Vec<u8> {
    request(0x02, |e| {
        let entries = 2 + u64::from(!options.is_empty()) + u64::from(pin_auth.is_some());
        e.map(entries).unwrap();
        e.u8(1).unwrap().str("webauthn.io").unwrap();
        e.u8(2).unwrap().bytes(&[7; 32]).unwrap();
        if !options.is_empty() {
            e.u8(5).unwrap().map(options.len() as u64).unwrap();
            for (name, value) in options {
                e.str(name).unwrap().bool(*value).unwrap();
            }
        }
        if let Some(auth) = pin_auth {
            e.u8(6).unwrap().bytes(auth).unwrap();
        }
    })
}

fn registration(pin_auth: Option<&[u8]>) -> Vec<u8> {
    request(0x01, |e| {
        e.map(2 + u64::from(pin_auth.is_some())).unwrap();
        e.u8(1).unwrap().bytes(&[7; 32]).unwrap();
        e.u8(2).unwrap().map(2).unwrap();
        e.str("id").unwrap().str("github.com").unwrap();
        e.str("name").unwrap().str("GitHub").unwrap();
        if let Some(auth) = pin_auth {
            e.u8(8).unwrap().bytes(auth).unwrap();
        }
    })
}

#[test]
fn registrations_and_sign_ins_ask_with_their_site() {
    assert_eq!(
        ctap2(&registration(Some(&[1; 16]))),
        Class::Ask(Operation::Register, Site::RpId("github.com"))
    );
    for data in [
        assertion(&[], None),
        assertion(&[("up", true)], Some(&[1; 16])),
        assertion(&[("uv", true)], None),
    ] {
        assert_eq!(
            ctap2(&data),
            Class::Ask(Operation::SignIn, Site::RpId("webauthn.io"))
        );
    }
}

#[test]
fn silent_and_selection_requests_pass() {
    assert_eq!(ctap2(&assertion(&[("up", false)], None)), Class::Forward);
    assert_eq!(ctap2(&assertion(&[], Some(&[]))), Class::Forward);
    assert_eq!(ctap2(&registration(Some(&[]))), Class::Forward);
}

#[test]
fn only_the_listed_commands_pass() {
    let passed = [0x04, 0x06, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x40, 0x41];
    for command in 0..=u8::MAX {
        let data = [command];
        let class = ctap2(&data);
        match command {
            0x01 | 0x02 => assert_eq!(class, Class::Invalid),
            0x07 => assert_eq!(class, Class::Ask(Operation::Reset, Site::Key)),
            _ if passed.contains(&command) => assert_eq!(class, Class::Forward),
            _ => assert_eq!(class, Class::Unsupported, "{command:#x}"),
        }
    }
    assert_eq!(ctap2(&[]), Class::Invalid);
}

#[test]
fn what_cannot_be_read_is_not_passed_on() {
    let whole = assertion(&[], None);
    for data in [
        vec![0x01],
        vec![0x02, 0xff],
        whole[..whole.len() - 1].to_vec(),
        // No site.
        request(0x02, |e| {
            e.map(0).unwrap();
        }),
        // Two sites.
        request(0x02, |e| {
            e.map(2).unwrap();
            e.u8(1).unwrap().str("a.example").unwrap();
            e.u8(1).unwrap().str("b.example").unwrap();
        }),
        // `up` twice.
        assertion(&[("up", false), ("up", true)], None),
    ] {
        assert_eq!(ctap2(&data), Class::Invalid, "{data:02x?}");
    }
}

fn apdu(instruction: u8, p1: u8, extended: bool) -> Vec<u8> {
    let mut data = vec![0, instruction, p1, 0];
    if extended {
        data.extend([0, 0, 64]);
    } else {
        data.push(64);
    }
    data.extend([1; 32]);
    data.extend([2; 32]);
    data
}

#[test]
fn u2f_register_and_authenticate_ask() {
    for extended in [true, false] {
        assert_eq!(
            u2f(&apdu(1, 0, extended)),
            Class::Ask(Operation::Register, Site::AppIdHash(&[2; 32]))
        );
        // Also the one that signs without user presence.
        for p1 in [3, 8] {
            assert_eq!(
                u2f(&apdu(2, p1, extended)),
                Class::Ask(Operation::SignIn, Site::AppIdHash(&[2; 32]))
            );
        }
        assert_eq!(u2f(&apdu(2, 7, extended)), Class::Forward);
    }
    // Version.
    assert_eq!(u2f(&[0, 3, 0, 0, 0, 0, 0]), Class::Forward);
}

#[test]
fn apdus_that_are_not_u2f_are_refused() {
    for instruction in (0..=u8::MAX).filter(|i| !(1..=3).contains(i)) {
        assert_eq!(u2f(&[0, instruction, 0, 0]), Class::Unsupported);
    }
    // `NFCCTAP_MSG` and any other class.
    assert_eq!(u2f(&[0x80, 0x10, 0, 0, 1, 1]), Class::Unsupported);
    assert_eq!(u2f(&[0x80, 3, 0, 0]), Class::Unsupported);
    assert_eq!(u2f(&[0, 1]), Class::Invalid);
}

#[test]
fn u2f_requests_that_cannot_be_read_are_not_passed_on() {
    assert_eq!(u2f(&[0, 1, 0, 0]), Class::Invalid);
    assert_eq!(u2f(&apdu(2, 3, true)[..40]), Class::Invalid);
}
