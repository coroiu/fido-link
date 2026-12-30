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
- ESP-NOW between ESP-IDF and esp-radio.

## Open
- Radio: ESP-NOW or BLE.
- YubiKey model and connector.
