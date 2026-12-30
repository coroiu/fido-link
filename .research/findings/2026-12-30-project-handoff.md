# Wireless YubiKey bridge: project handoff

Written 2026-12-30 from a planning chat. No bridge code has been written, built or run on hardware yet.

## Goal

Use a YubiKey wirelessly. One board plugs into the computer and appears as a FIDO2 security key. The other is portable, holds the YubiKey, and relays requests to it.

```
Computer --USB-- [dongle: ESP32-S3, USB device] ))) radio ((( [key unit: ESP32-S3, USB host, battery] --USB-- YubiKey
```

The bridge forwards raw 64-byte CTAPHID reports. The browser and the YubiKey do the actual CTAP2 work, so no CTAP2 client is needed on the ESP32.

## Requirements (from Andreas)

- Bridge CTAP2/FIDO2.
- Key unit is portable, battery-powered, and woken by a button.
- Key unit is a single board that supplies 5V to the YubiKey. No separate boost or charger modules.
- A display on the key unit is fine but not required.
- The two boards pair by being plugged into each other and exchanging keys over the cable.
- Firmware in Rust.
- **Start from scratch as a new Rust project in its own repo.** Use `bitwarden-hw-key` and KeyRelay as references for pinouts, drivers and protocol details. Do not fork or extend either one. Copying small pieces, such as display or encoder code, is fine.
- **Key unit on ESP-IDF (`std`), dongle on esp-hal (`no_std`).** See "Architecture".

## Hardware

| Part | Status |
|---|---|
| Key unit: LilyGO T-Embed CC1101 | The `coroiu/bitwarden-hw-key` repo documents a physical unit in use. Assumed to be reused here. **Confirm.** |
| Dongle: ESP32-S3 board | **FILL IN: exact model bought.** Candidates were Waveshare ESP32-S3-Zero and LilyGO T-Dongle S3. |
| YubiKey | **FILL IN: model, and USB-A or USB-C.** |
| USB-A to USB-C adapter | Needed if the YubiKey or the dongle has a USB-A plug. |
| 3.3V USB-UART adapter | Needed for key unit logs while its USB port is in host mode. |

The dongle must be an **ESP32-S3**. A C3, C5 or C6 has only a fixed-function USB serial/JTAG port and cannot appear as a FIDO device.

### T-Embed CC1101 facts

Checked against LilyGO's schematic (V1.0 24-07-29), LilyGO's repo and the BQ25896 datasheet.

- ESP32-S3-WROOM-1, 16 MB flash, 8 MB octal PSRAM, 1300 mAh battery.
- The USB-C port goes to native USB: D- GPIO19, D+ GPIO20.
- BQ25896 charger at I2C 0x6B, SDA GPIO8, SCL GPIO18. Its VBUS pin is the USB-C VBUS net, and its OTG pin is pulled up to VSYS.
- To output 5V, set `OTG_CONFIG` (REG03 bit 5). It is off by default. The boost default is about 5.0V.
- **The BQ25896 I2C watchdog resets `OTG_CONFIG`.** Disable the watchdog (REG07 bits 5:4) or keep feeding it, or 5V will drop while in use.
- Boost only starts when no external supply is present on VBUS.
- Peripheral power enable: GPIO15.
- Encoder: A GPIO4, B GPIO5, push GPIO0 (also the BOOT strap). Separate user button: GPIO6.
- UART on one QWIIC connector: GPIO43 (TX) and GPIO44 (RX).
- LilyGO's repo has a photo of a multimeter reading 0.482 mA in sleep. That suggests about 3 months idle, or about 6 weeks at 10 sign-ins a day. These are estimates.

## Reference code: `coroiu/bitwarden-hw-key`

Rust workspace targeting the T-Embed CC1101: `std`, `esp-idf-svc` 0.51, `esp-idf-hal` 0.45, ESP-IDF v5.3.3, target `xtensa-esp32s3-espidf`.

- Worth borrowing from: display (`mipidsi`, ST7789), encoder input, power control, NVS storage, UI framework.
- Bluetooth: `esp32-nimble`, peripheral role, used as a BLE HID keyboard.
- Read the "gotchas" section of its `CLAUDE.md` first, especially the sdkconfig reconfigure trap, GPIO0/BOOT behaviour and partition subtypes.
- Deep sleep exists in `firmware/src/board/power.rs` but is disarmed and untested on hardware. It wakes on encoder rotation (GPIO4/5) and deliberately excludes GPIO0. For a button wake, GPIO6 is the candidate.
- I found no BQ25896 code in the firmware, so the 5V control is new work.

### Correction to an existing design note

`.planning/decisions/2026-08-17-phase2-usb-transport-jtag-first.md` (in `bitwarden-hw-key`) says USB-OTG requires burning the `USB_PHY_SEL` eFuse. **That appears to be wrong. Do not burn it.**

Espressif's ESP-IoT-Solution docs say the USB Host driver and TinyUSB switch the internal PHY to OTG in registers during initialisation. The eFuse only changes the default.
Source: https://docs.espressif.com/projects/esp-iot-solution/en/latest/usb/usb_overview/usb_phy.html

While OTG is active, USB-Serial-JTAG flashing and logs are unavailable. To reflash, enter download mode manually with BOOT + RESET.

## Architecture

| Crate | Target | Stack | Contents |
|---|---|---|---|
| `bridge-core` | Both boards and the PC | `no_std` | Framing, retries, ordering, channel IDs, pairing, session crypto. Unit-tested on the PC |
| `key-unit` | T-Embed CC1101 | ESP-IDF, `std` (`esp-idf-svc`) | USB host, FIDO host driver, 5V control, display, button, sleep |
| `dongle` | ESP32-S3 board | esp-hal + embassy, `no_std` | FIDO HID device, pairing interface, keepalives |

A `no_std` crate also compiles in a `std` project, so `bridge-core` is written once. The crate names are suggestions. The two firmware crates need different build settings (target, `build-std`, linker, runner), so they will probably need separate Cargo workspaces or per-crate `.cargo/config.toml` files.

**Why ESP-IDF on the key unit:** its USB host library is mature C code, and KeyRelay already runs a YubiKey on it. `esp-idf-sys` has bindings for `usb/usb_host.h` when the `usb` component is enabled. They are `unsafe`, so wrap them in a small safe module.

**Why esp-hal on the dongle:** it must appear as a custom USB HID device. `embassy-usb` is pure Rust and defines custom HID devices directly: usage page `0xF1D0`, 64-byte IN and OUT reports. It avoids TinyUSB and its C bindings, and the dongle is small enough not to need `std`. Versions seen: esp-hal 1.3.0, embassy-usb 0.7.0, esp-radio 1.0.0-rc.0.

**Alternative worth a quick test: ESP-IDF on the dongle too.** The `bitwarden-hw-key` notes say TinyUSB from Rust is blocked by `esp-idf-sys#377`. That issue is specifically about enabling TinyUSB's **CDC** (serial) class, and the spike in that repo was a combined CDC+HID device. The dongle needs only HID, so with CDC disabled it may build. This is untested. If it works, both boards can share one framework and use `std`. If it doesn't, a small C file wrapping TinyUSB is another way round it.

**Radio: open question.** ESP-NOW needs no connection setup, which suits a unit that sleeps, but needs its own acknowledgements, retries and ordering. BLE is what KeyRelay uses. Either works between an ESP-IDF board and an esp-hal board, since the over-the-air protocol is the same.

### FIDO host driver notes

- Pick the HID interface with usage page `0xF1D0`. A YubiKey may also expose an OTP keyboard and CCID.
- Open both the interrupt IN and interrupt OUT endpoints.

### Latency and wake-up

The key unit sleeps with 5V to the YubiKey off. A button press wakes it. While the link comes up, the dongle can send `CTAPHID_KEEPALIVE` to the computer.

## Pairing and security

1. Plug the dongle into the key unit's USB-C port, where the YubiKey normally goes. The key unit is host and powers the dongle.
2. The dongle exposes a small vendor HID interface for pairing, next to the FIDO one.
3. Each board generates its own key pair, and they swap public keys over the cable.
4. Each wireless session runs a mutually authenticated handshake with fresh keys (for example Noise KK), then AEAD with replay counters.

Rules:

- Require a physical button press on both boards to pair. The PC can also see the dongle's pairing interface, so malware could pose as a key unit.
- Never allow stored private keys to be read out.
- Generate keys only while an entropy source is active, such as the radio.
- Authenticate the link, not just encrypt it. Otherwise someone in range could inject a request and wait for a touch.
- Show the `rpId` on the display before the touch. It is sent unencrypted in CTAP2 `makeCredential` and `getAssertion` requests.
- Flash encryption, NVS encryption and secure boot are irreversible. Do them last, on spare boards first.

## Prior art: KeyRelay

https://github.com/maromocooo/keyrelay (MIT, C on ESP-IDF). It does nearly the same thing over BLE between two ESP32-S3 boards. The author tested it with a YubiKey 5 NFC on macOS only.

- `firmware/desk_unit/main/main.c`: USB host, finds the FIDO interface, IN and OUT transfers.
- `firmware/receiver/main/hid_dev.c`: FIDO HID device.
- `firmware/components/yd_link/`: link, fragmentation and crypto.
- `SECURITY.md`: threat model. The unit holding the key answers broadcast `CTAPHID_INIT` itself and rewrites channel IDs, so channels survive the key re-enumerating.
- Differences: it uses a pre-shared key flashed to both units, and its key side is USB-powered. Battery operation is only planned.

Keep the MIT copyright notice if code is ported.

## Suggested order of work

1. **Riskiest first:** on the T-Embed, enable 5V through the BQ25896, start the USB host, and enumerate the YubiKey on battery power. Log over UART.
2. Send `CTAPHID_INIT` to the YubiKey and print the reply.
3. Make the dongle enumerate as a FIDO HID device on the computer.
4. Relay reports over an unencrypted test link. Register and sign in at webauthn.io with a throwaway account.
5. Add cable pairing and the encrypted session.
6. Add the display prompt, sleep and button wake. Measure sleep current.
7. Harden: secure boot and flash encryption.

## Not verified

- Any YubiKey working on a T-Embed CC1101 in host mode. I found no example.
- The 5V output under load on this board. It is confirmed from the schematic and datasheet only.
- The radio link and USB host running together on the key unit, including RAM use.
- ESP-NOW between ESP-IDF on one board and esp-radio on the other.
