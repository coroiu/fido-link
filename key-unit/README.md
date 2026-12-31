# Key unit (LilyGO T-Display-S3-Pro)

Milestone 1: supply 5V from the battery through the SY6970 PMU, start the USB
host and show what enumerates. **Built only; nothing here has run on a board.**

The control loop, screens, other hardware-independent logic and their tests are
in `../key-unit-logic`; `../emulator` runs them on the PC.

## Safety

The PMU drives USB-C VBUS directly. **Only connect a computer or charger when
the screen says `5V off`, or you have measured no voltage on VBUS.** A board
that looks off is not proof. The firmware checks
the port before switching 5V on, but it cannot detect a cable plugged in while
5V is already on. The PMU watchdog is disabled, so 5V stays on through an
ESP32 reset into download mode. A hang of the main task reboots the board (ESP
task watchdog, 10 s), and boot switches 5V off.

## Build and flash

Needs the `esp` Rust toolchain, `ldproxy`, `espflash` and ESP-IDF v5.5.5 in
`~/.espressif`. Run from this directory:

```sh
. ~/export-esp.sh
WIFI_SSID='...' WIFI_PASS='...' cargo build --release
cargo run --release            # flashes; only when you mean to
```

Without `WIFI_SSID` the build works and WiFi logging is off. The credentials
end up in the binary: do not commit them or share the image. `LOG_ADDR`
(`host:port`) replaces the default broadcast to port 5555. Listen on the PC
with `nc -ul 5555`.

Flashing after 5V has been used once: unplug the YubiKey, wait for `5V off`,
hold BOOT, press RESET, release BOOT, then connect the cable and flash.

## Behaviour

- Button GPIO12: switch 5V on. GPIO12 or GPIO16 switches it off.
- Button GPIO16 while 5V is off: demo of the screen design (there is no radio
  or pairing yet, so nothing shown is real). Each press steps through
  searching, idle, request/reply, touch, done, then pairing (confirm, dongle,
  swapping keys, paired, failed) and back to the status screen. GPIO12 leaves
  the demo and switches 5V on, also on the screens that say to press. The demo
  only runs while the PMU is set up and 5V is confirmed off, so `5V MAY BE ON`
  always replaces it.
- 5V goes off when the device is removed, or if nothing enumerates in 30 s.
- `5V MAY BE ON` means the PMU has not confirmed the output off; it retries
  every second.
- Charge current is 256 mA, precharge and termination 64 mA. The cell's limits
  are unverified.
- The status screen and the pixel art are both portrait.
- The screen shows boot state, reset reason, battery, 5V state and the device's
  VID:PID, product name and interfaces.

## Known gaps

- The task watchdog only watches the main task. A hang of the USB client or
  daemon task does not reboot, so removing the device may then go unnoticed and
  5V stays on. Press a button to switch it off.

## Bring-up checklist

Battery connected. Note what you see at each step.

1. Flash over USB. Screen is lit, portrait, text is upright, not mirrored, not clipped,
   white on black. Battery voltage is plausible.
2. With USB still connected, press the 5V button (GPIO12; "the button" below): it must show `REFUSED`.
   Measure that VBUS stays at the computer's voltage.
3. Unplug USB (board stays on by battery), nothing in the port. Press the
   button: `5V on`. Measure about 5 V on VBUS. After 30 s: `5V off`, 0 V.
4. With WiFi built in: screen says `WiFi up`, and `nc -ul 5555` shows lines.
5. Connect the YubiKey (with a C-to-A adapter if needed), press the button.
   Expect `1050:xxxx`, a product name and a HID interface (class 03) with IN
   and OUT endpoints of 64 bytes.
6. Leave it for 5 minutes: 5V stays on (watchdog really disabled).
7. Unplug the YubiKey: `5V off: device removed`, 0 V. Repeat step 5 twice.
8. Press RESET while 5V is on: 5V goes off at boot.
9. Power cycle and check that step 5 also works from a cold start on battery.
10. With 5V off, press GPIO16 (note which physical button it is): the art is
    upright with the laptop at the top, not mirrored or clipped, and the colours
    match `all.png` (below). The animation is smooth and buttons still react.
    The eleventh press brings back the status screen, upright and complete.

## Screens without a board

From `../key-unit-logic`, `cargo run --example render` writes each screen and an
overview (`all.png`) to `target/screens/`.
To click through the UI with faked hardware, see `../emulator`.
