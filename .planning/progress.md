# Progress

As of 2026-12-31. The beads board (`bd list`) is the live status.

## Built
- `bridge-core`: CTAPHID, CTAP2 client, cable pairing, Noise session with a rotating pairing secret.
- `key-unit` and `key-unit-logic`: 5V via SY6970, USB host, BLE relay, touch menu, YubiKey management, approve or deny, activity log, diagnostics, auto brightness, low battery warning, forget dongle, WiFi developer mode.
- `dongle`: FIDO HID device, BLE relay, pairing.
- `emulator`, `fake-yubikey`, `ble-peer`, `dev-push`.

## Run on hardware
- Dongle with a Mac: enumerates as FIDO HID; over the plaintext link with `ble-peer`, 1000-byte PING takes about 180 ms.
- Key unit: nothing.
- Pairing and the encrypted session: host tests only.
- webauthn.io through the bridge: not done.

## In progress
- fido-link-931.20: software authenticator in `ble-peer` for browser tests.
- fido-link-931.21 and fido-link-81j.24: bring-up checklist and instrumentation.
- fido-link-931.23: design of the 5V dead-man switch and unwatched USB tasks.
- fido-link-931.22: CI and docs.

## Next
- Dongle pairing test and record survival across replug (fido-link-931.5). Reflash the dongle first.
- Key unit bring-up on a board (fido-link-931.1), then webauthn.io (fido-link-931.4).
- Browser support for built-in user verification (fido-link-81j.3), before PIN on key (fido-link-81j.4).
- Sleep and sleep current (fido-link-931.6), then hardening (fido-link-931.7).
