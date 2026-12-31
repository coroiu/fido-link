# Virtual FIDO HID authenticator in a desktop app (replacing the dongle)

Bead: fido-link-81j.19. Date: 2026-12-31. Desk research only, nothing was built or run.
"Verified" below means read in a primary source; project READMEs are self-reported.

## Verdict

Possible on all three OSes. The app presents a HID device with usage page 0xF1D0 and relays 64-byte CTAPHID reports to the key unit over BLE. Cost differs a lot per OS.

| OS | Mechanism | Gate | Browsers see it |
|----|-----------|------|-----------------|
| Linux | `/dev/uhid` | udev rule or root; no signing | Likely; libfido2 reported working |
| macOS | `IOHIDUserDevice` / CoreHID | Restricted entitlement, Apple grants per team | Chrome reported working; Safari unverified |
| Windows | Driver (UMDF2 or KMDF+VHF), or usbip-win2 | Microsoft-signed driver | Unverified |

## macOS

- `IOHIDUserDevice` needs `com.apple.developer.hid.virtual.device`, granted by Apple per team on request. Sign with Developer ID and embed a provisioning profile; ad-hoc signing is killed by AMFI ([swpasskey](https://github.com/madeye/swpasskey), [fidolizer](https://github.com/19h/fidolizer)).
- CoreHID's [HIDVirtualDevice](https://developer.apple.com/documentation/corehid/hidvirtualdevice) is the newer Apple API for the same thing.
- DriverKit is not needed. Its separate [virtual HID entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.developer.driverkit.family.hid.virtual.device) is harder to get ([Karabiner](https://github.com/pqrs-org/Karabiner-DriverKit-VirtualHIDDevice) is the known example of that route).
- Chrome 153 register and sign-in passed with a signed app in a macOS 26.6 VM ([swpasskey PR 3](https://github.com/madeye/swpasskey/pull/3), self-reported).
- The device reports transport `Virtual`, so libfido2 does not list it (affects tools built on it) ([swpasskey](https://github.com/madeye/swpasskey)).
- Safari (AuthenticationServices): unverified. [se-fido](https://github.com/pathscale/se-fido) calls it the biggest unknown.
- Not verified: that the entitlement needs a paid developer membership (assumed, as Developer ID does), how long approval takes, or that a hobby project gets it.
- No-entitlement fallback: a Chrome extension using `webAuthenticationProxy` ([fidolizer](https://github.com/19h/fidolizer)). Chrome only, no HID device.

## Linux

- [`/dev/uhid`](https://docs.kernel.org/hid/uhid.html): write `UHID_CREATE2` with the FIDO report descriptor, then exchange reports.
- systemd's [`fido_id`](https://raw.githubusercontent.com/systemd/systemd/main/src/udev/fido_id/fido_id_desc.c) tags a hidraw device as a security token from usage 0xF1D0/0x01, so the usual desktop-user access should apply to the virtual one.
- The app itself needs access to `/dev/uhid`. A udev rule that grants it also lets that user fake keyboards, so prefer a small privileged helper.
- Snap/Flatpak browser access: unverified.

## Windows

- Non-admin apps cannot talk to FIDO HID devices directly since 1903; browsers go through [WebAuthn APIs](https://learn.microsoft.com/en-us/windows/security/identity-protection/hello-for-business/webauthn-apis). So the virtual device must be one the system accepts as HID. That a virtual one is accepted is claimed by projects, not verified.
- Driver options:
  - UMDF2 HID minidriver, sample [vhidmini2](https://github.com/microsoft/Windows-driver-samples/tree/main/hid/vhidmini2). Unfinished example for FIDO: [PortRipple PR 15](https://github.com/medking82/PortRipple/pull/15).
  - KMDF + [Virtual HID Framework](https://learn.microsoft.com/en-us/windows-hardware/drivers/hid/virtual-hid-framework--vhf-) (kernel mode only). Example: [VirtKey](https://github.com/sevcator/virtkey).
  - No own driver: [usbip-win2](https://github.com/vadimgrn/usbip-win2) (BSD-2, ships Microsoft-signed drivers) plus a local USB/IP server emulating the key. Used by [virtual-fido](https://github.com/bulwarkid/virtual-fido) (MIT) and [a fork with a GUI](https://github.com/A-Korotin/virtual-fido).
- Signing an own driver needs a Hardware Developer Program account and an EV certificate. [Attestation signing](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation) is positioned for testing and is not published to Windows Update. Test-signing mode works for personal development. Whether an individual can enrol: unverified.

## Alternative that avoids HID

OS passkey-provider APIs: [Windows plugin passkey managers](https://learn.microsoft.com/en-us/windows/apps/develop/security/third-party) (Windows 11 24H2 per Microsoft) and the macOS AuthenticationServices credential provider extension. They work at WebAuthn level, so the app would have to act as the CTAP2 client to the YubiKey instead of relaying reports, and sites would see a passkey provider rather than a security key. Linux has no equivalent found. Not investigated further.

## Open source

| Project | OS | Note |
|---------|----|------|
| [swpasskey](https://github.com/madeye/swpasskey) | Linux, macOS | C++23, MIT; best macOS reference |
| [fidolizer](https://github.com/19h/fidolizer) | macOS (+ Chrome extension) | documents the entitlement limits |
| [se-fido](https://github.com/pathscale/se-fido) | macOS | Rust; HID step unfinished |
| [virtual-fido-rs](https://github.com/rustafariandev/virtual-fido-rs) | Linux | Rust, uhid |
| [fidorium](https://github.com/edg-l/fidorium) | Linux | Rust, uhid |
| [cable-uhid-bridge](https://github.com/joakim-tjernlund/cable-uhid-bridge) | Linux | uhid relay to a remote authenticator |
| [virtual-fido](https://github.com/bulwarkid/virtual-fido) | Windows, Linux | Go, USB/IP |
| [SoftU2F](https://github.com/github/SoftU2F) | macOS | deprecated, U2F only |

All are software authenticators or phone bridges; none found that relays CTAPHID over BLE to a physical key.

## Recommendation

- Keep the dongle as the product. It needs no driver, entitlement or install on any OS.
- Treat the host app as a later, optional client. Keep the relay at CTAPHID-report level so `bridge-core` and the link encryption are reused unchanged.
- Order if built: Linux (cheap proof), then macOS, then Windows via usbip-win2.
- Only early action worth taking: request the Apple entitlement if macOS matters, since approval is outside our control.
- Before committing: test Safari on macOS and the WebAuthn dialog on Windows with a stub device.
