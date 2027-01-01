# Progress

As of 2027-01-01. The beads board (`bd list`) is the live status.

## Built
- `bridge-core`: CTAPHID, CTAP2 client, cable pairing, Noise session with a rotating pairing secret, companion frame and codec; full-path property tests and fuzzing.
- `key-unit` and `key-unit-logic`: 5V via SY6970 with a PMU watchdog and 2 min idle power-off, USB host, BLE relay, touch menu, YubiKey management, approve or deny, activity log, site icons, diagnostics, auto brightness, low battery warning, range lock, forget dongle, sleep and wake logic, stuck-task restart, WiFi developer mode.
- Companion channel ([ADR](decisions/2026-12-31-companion-channel.md)): tiers and question on the key unit, vendor HID interface on the dongle, stored WiFi, settings page and flasher in `companion-web/`, fake settings in `ble-peer serve`.
- Site: https://coroiu.github.io/fido-link/ (settings and flasher), deployed from `main` by `.github/workflows/pages.yml`.
- `key-unit-logic` and `emulator` only: TOTP codes (CCID and OATH; no hardware CCID, no time source).
- `dongle`: FIDO HID device, BLE relay, pairing.
- PIN on key, `bridge-core` only (`ctap2::pin_mode`, fido-link-81j.36): the `getInfo` and request rewriting. Not wired into the key unit.
- `emulator`, `fake-yubikey`, `ble-peer` (with a software authenticator), `dev-push`.
- CI: tests every host crate, the dongle library and `companion-web`, builds both firmwares.

## Run on hardware
- Dongle with a Mac: enumerates as FIDO HID; over the plaintext link with `ble-peer`, 1000-byte PING takes about 180 ms. This was older firmware.
- Key unit: nothing.
- Pairing, the encrypted session, the vendor interface, the settings page against a device and the flasher: not run.
- webauthn.io through the bridge: not done.

## Waits on hardware
- Dongle, not available at present. When it is, follow [the test sequence](dongle-test-sequence.md):
  - Pairing test with BOOT and record survival across replug (fido-link-931.5).
  - Browser support for built-in user verification (fido-link-81j.3), before PIN on key (fido-link-81j.4).
  - ROM download window measurement, runbook stage 1, no eFuses (fido-link-931.7).
- Key unit board (none so far):
  - Bring-up from the `key-unit/README.md` checklist (fido-link-931.1), with the checks collected in bead comments; spare board and spare YubiKey before real use.
  - webauthn.io register and sign-in (fido-link-931.4).
  - Companion hardware check (fido-link-81j.32, also needs the dongle): checklist part J.
  - Sleep current (fido-link-931.6), YubiKey startup time (fido-link-81j.11).

## Waits on the owner
- Say when the dongle is available.
- [PIN on key, amendment 1](decisions/2026-12-31-pin-on-key-amendment.md) is accepted; which `getInfo` profile (A or B) waits for the browser test (81j.3). Its profiles A and B are tested with `ble-peer serve --no-token` (81j.35), not run with a browser.
- Time source for TOTP codes (fido-link-81j.8, deferred).
- Secure boot and flash encryption (fido-link-931.7): irreversible, needs approval, spare boards first.

## Open without hardware
- Device font: V looks like U (fido-link-81j.34).

## Later
- Several computers (fido-link-81j.10, deferred).
