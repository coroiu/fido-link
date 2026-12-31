# Progress

As of 2026-12-31. The beads board (`bd list`) is the live status.

## Built
- `bridge-core`: CTAPHID, CTAP2 client, cable pairing, Noise session with a rotating pairing secret; full-path property tests and fuzzing.
- `key-unit` and `key-unit-logic`: 5V via SY6970, USB host, BLE relay, touch menu, YubiKey management, approve or deny, activity log, diagnostics, auto brightness, low battery warning, range lock, forget dongle, sleep and wake logic, stuck-task restart, WiFi developer mode.
- `key-unit-logic` and `emulator` only: TOTP codes (CCID and OATH; no hardware CCID, no time source).
- `dongle`: FIDO HID device, BLE relay, pairing.
- `emulator`, `fake-yubikey`, `ble-peer` (with a software authenticator), `dev-push`.
- CI: tests every host crate and the dongle library, builds both firmwares.

## Run on hardware
- Dongle with a Mac: enumerates as FIDO HID; over the plaintext link with `ble-peer`, 1000-byte PING takes about 180 ms.
- Key unit: nothing.
- Pairing and the encrypted session: host tests only.
- webauthn.io through the bridge: not done.

## Waits on hardware
- Dongle (reflash first):
  - Pairing test with BOOT and record survival across replug (fido-link-931.5).
  - Browser support for built-in user verification (fido-link-81j.3), before PIN on key (fido-link-81j.4).
  - ROM download window measurement, runbook stage 1, no eFuses (fido-link-931.7).
- Key unit board (none so far):
  - Bring-up from the `key-unit/README.md` checklist (fido-link-931.1); the checks collected in its comments, on a spare board and spare YubiKey before real use.
  - webauthn.io register and sign-in (fido-link-931.4).
  - Sleep current (fido-link-931.6), YubiKey startup time (fido-link-81j.11).

## Waits on Andreas
- Say when the dongle is back.
- 5V dead-man switch (fido-link-931.24) and 2 min idle power-off (931.31): built, on branch `bd-fido-link-931.24`; hardware checks 10, 13a-13c and 26a in `key-unit/README.md`.
- Time source for TOTP codes (fido-link-81j.8, blocked).
- Secure boot and flash encryption (fido-link-931.7): irreversible, needs his approval, spare boards first.

## Later
- Dongle types the long-press output (fido-link-81j.9, after 931.4).
- Site icons, companions, several computers (fido-link-81j.16, .18, .20, .10).
