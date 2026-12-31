# Roadmap

## Vision
Use a YubiKey wirelessly: a dongle in the computer, a battery-powered key unit holding the YubiKey.

## Milestones
1. T-Display-S3-Pro supplies 5V and enumerates the YubiKey on battery (riskiest).
2. `CTAPHID_INIT` to the YubiKey, print the reply.
3. Dongle enumerates as a FIDO HID device.
4. Relay over an unencrypted test link; register and sign in at webauthn.io with a throwaway account.
5. Cable pairing and encrypted session.
6. Display prompt, sleep, button wake; measure sleep current.
7. Harden: secure boot and flash encryption (irreversible, spare boards first).

## Live risks (unverified)
- No known example of a YubiKey on a T-Display-S3-Pro.
- 5V under load: from schematic and datasheet only.
- Radio and USB host together on the key unit, including RAM.
- BLE between ESP-IDF and the esp-hal radio stack.

## Open
- Link encryption: Double Ratchet or Noise with a rotating pre-shared key.
- YubiKey model and connector.

## After the MVP bridge (in order)
Added 2026-12-31. Starts after milestone 4; hardening (7) still goes last.

1. Menu on the key unit touchscreen: screen timeout, brightness, PIN mode, cache time, pairing, battery.
2. YubiKey management in the menu: set or change PIN, retries left, list and delete passkeys, info, reset.
3. PIN on key mode (optional, off by default), with a 5 minute cache. See `decisions/2026-12-31-pin-on-key.md`.

## Open questions (menu and PIN)
- Do browsers and operating systems use built-in user verification instead of their own PIN box? Test before building PIN mode.
- Entering PINs that contain letters.

## Feature backlog (2026-12-31)
To do: approve or deny on the key, auto-lock out of range, activity log, TOTP codes, typing the long-press output.
Shelved: pairing several computers.
Also to do: YubiKey sleep (measure startup), auto brightness, diagnostics, forget-all menu item, low battery warning, site icons, WiFi developer mode (logs and updates, off by default), web companion.
Research: host app instead of the dongle. Pairing is always over USB.
Last: web companion (through the dongle), native companion for site icons.
Early: WiFi developer updates, so firmware can be flashed without anyone at the boards. No per-update approval.
