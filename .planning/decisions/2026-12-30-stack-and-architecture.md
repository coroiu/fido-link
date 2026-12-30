# Stack and architecture

## Context
Wireless YubiKey bridge: a USB dongle and a battery-powered key unit, both ESP32-S3.
Details: `.research/findings/2026-12-30-project-handoff.md`.

## Decision
- New Rust project in its own repo. `bitwarden-hw-key` and KeyRelay are references only.
- `bridge-core` (`no_std`, shared, tested on the PC), `key-unit` (ESP-IDF, `std`), `dongle` (esp-hal + embassy, `no_std`).
- Forward raw 64-byte CTAPHID reports. No CTAP2 client on the ESP32.

## Rationale
- ESP-IDF's USB host library is mature.
- `embassy-usb` defines custom HID devices directly, without TinyUSB.

## Alternatives
- ESP-IDF on the dongle too (TinyUSB, HID only). Untested.

## Consequences
- The two firmware crates likely need separate build configs or workspaces.
- Open: radio choice (ESP-NOW or BLE).

## Update 2026-12-30: boards and logging
- Key unit: LilyGO T-Display-S3-Pro (not T-Embed CC1101).
- Dongle: ESP32-S3 Mini.
- No USB-UART adapter: logs over WiFi, boot errors on the display.
