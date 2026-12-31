# Key unit (LilyGO T-Display-S3-Pro)

Milestone 1: supply 5V from the battery through the SY6970 PMU, start the USB
host, show what enumerates and send `CTAPHID_INIT` to its FIDO interface.
**Built only; nothing here has run on a board.**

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
cargo build --release          # no WiFi: developer mode cannot start
./dev.sh build                 # with WiFi and the update key
./dev.sh flash                 # USB; only when you mean to
```

Flashing writes our bootloader and `partitions.csv` (two 6 MB OTA slots) and
erases `otadata`; settings in NVS survive. Plain `espflash flash` would use a
bootloader without rollback and another partition table: do not use it.

Flashing after 5V has been used once: unplug the YubiKey, wait for `5V off`,
hold BOOT, press RESET, release BOOT, then connect the cable and flash.

## Link to the dongle

BLE with our own encrypted session on top (`bridge_core::tunnel`), no BLE
bonding. **Built only; nothing here has run on a board.** Once paired, the key
unit looks for the dongle from boot and relays raw reports once 5V is on and the
YubiKey's FIDO interface is open. Before that it answers `CTAPHID_ERROR`.

### Pairing

1. Unplug the YubiKey, press GPIO12 and plug the dongle into the port.
2. `PRESS TO PAIR`: press GPIO12.
3. `NOW PRESS DONGLE`: press the dongle's BOOT button (30 s).
4. `PAIRED`: unplug the dongle; 5V goes off.

GPIO16, or GPIO12 on the last screen, switches 5V off. After a failure GPIO12
tries again. The record is kept unencrypted in NVS; a new pairing replaces it.
The link is down while a dongle is in the port.

### Forgetting the dongle

Menu, `DEVICE`, last row `FORGET DONGLE` (there while paired; scroll down), then
hold for 3 s. The link drops at once, both NVS slots are removed and the key unit
restarts. Removing a key leaves its bytes in flash, so the next boot erases the
whole NVS partition and writes the menu settings back (WiFi calibration is
redone). If the power goes during that, the settings may be back at their
defaults. Not possible while an update is on trial.

The dongle is not told and **keeps its record** until it is paired again. It
cannot be used with this key unit until then: nothing here can answer it.
**Built and tested on the host only.**

### Plaintext link (development only)

**No pairing, no encryption:** whoever advertises the dongle's service gets the
requests meant for the YubiKey. Throwaway accounts only. No other build has a
plaintext path.

```sh
cargo build --release --features plaintext-link
FEATURES=plaintext-link ./dev.sh build         # with WiFi developer mode
```

## Approval

On by default (menu, Device, `APPROVAL`). A registration, sign-in or reset from
the computer (CTAP2 `makeCredential`, `getAssertion` and `reset`, U2F register
and authenticate) does not reach the YubiKey until it is allowed: the screen
shows which and the site, and `ALLOW` and `DENY`. **Only a tap allows.** GPIO16
denies; GPIO12 denies and switches 5V off, as it always does. No answer in 30 s
is a denial, and for 3 s after a denial nothing more is asked. A question that
follows another arms `ALLOW` after 1 s. The YubiKey's own touch is still needed
afterwards. U2F names no site, only its hash. A wrapped site name has `>` at the
end of each line that goes on.

Passed without asking: silent pre-flight requests, U2F version and check-only,
`getInfo`, `clientPIN`, `getNextAssertion`, `selection` and the PIN-protected
management commands. Refused: other CBOR commands, other U2F instructions
(CTAP2 wrapped in an APDU included) and CTAPHID vendor commands, so vendor
tools such as `ykman`'s FIDO-interface extras do not work through the bridge
while approval is on.

Requests only reach a powered YubiKey, so this changes nothing while 5V is off:
the computer gets an error, and 5V is not switched on for it.

The touch controller shares the PMU's I2C bus and is otherwise held in reset
while 5V is on; while a question is up it runs, and it is put back in reset
before 5V is switched off. **Unverified on hardware**, as is the touch driver
itself: if touch does not work, nothing can be allowed until approval is off.

## Activity log

Menu, `ACTIVITY`: the last 16 registrations, sign-ins and resets, newest first,
each with the site, how long ago and how it ended: `ALLOWED`, `DENIED`,
`TIMED OUT`, `REFUSED` (turned down unasked just after a denial or timeout;
repeats share one entry) or `CANCELLED` (the computer gave up, or the link or the
YubiKey was lost, before an answer). A long site keeps its end. U2F shows the
start of the site's hash.

`ALLOWED` only says that the request was let through to the YubiKey: **not**
that it got there, that the YubiKey was touched or that the sign-in worked. For
U2F it is the permission; the computer may never come back for it. A button
that denies counts as `DENIED`.

Recorded only while approval is on. Silent pre-flights and requests turned away
before they are read (no YubiKey or 5V off, a menu job, another question
waiting, unreadable or unknown) are not listed. Kept in RAM only, never logged:
a restart clears it, and so does `FORGET DONGLE`. **Built and run in the
emulator only.**

## WiFi developer mode

Off by default: no WiFi and no listener. Hold BOOT for 3 s to toggle it; the
setting is stored and the board restarts (switching 5V off first). While on, the
log is sent over UDP and signed firmware updates are accepted on TCP port 3232,
with nothing to approve on the board.

Once, on the dev machine:

```sh
mkdir -p ~/.config/fido-link
printf "WIFI_SSID='...'\nWIFI_PASS='...'\n" > ~/.config/fido-link/dev.env
(cd ../dev-push && cargo run --release -- keygen)   # ~/.config/fido-link/dev-update.key
```

Then flash over USB with `./dev.sh flash`, hold BOOT, and from then on:

```sh
./dev.sh logs                  # prints the sender's address with each line
./dev.sh push <address>        # build, send, wait until confirmed or rolled back
./dev.sh status <address>
```

`LOG_ADDR` (`host:port`) replaces the log broadcast to port 5555.

A pushed image is on trial. It is kept once, for 10 s, it has been on WiFi,
listening for updates, with the PMU working. If that has not happened 120 s
after boot, or the board resets first (crash, hang, button, power), the previous
image comes back. No update is accepted and the mode cannot be toggled during
the trial. A network thread silent for 120 s reboots the board.

Limits:

- The board holds only the public key, but the image holds the WiFi password:
  do not share it. It is sent unencrypted inside your WiFi, and the client does
  not check which board it talks to.
- Anyone on the network can read the logs and hold the update port for a while.
- A pushed image without WiFi or without any key is rolled back. One with
  another key would be kept and then refuse your updates, so `push` does not
  send an image that lacks your public key. An image flashed over USB without
  WiFi or your key is kept and takes no updates from you. To change the key,
  flash over USB.
- A change to the bootloader or partition table needs a USB flash.

## Behaviour

- Hold BOOT (GPIO0) for 3 s: toggle developer mode.
- While a registration or sign-in waits for approval, see Approval above.
- While 5V is off, a tap opens the menu: **Device**, **YubiKey**, diagnostics
  and activity (above).
- YubiKey: set or change the PIN (digits only on the pad), list and delete
  passkeys, info, reset. Each operation switches 5V on, does its job and
  switches it off, so a reset always follows a fresh power-up. Either button
  cancels. Delete and reset need a 3 s hold; reset also a touch on the YubiKey.
  PINs are not cached. A lost answer is reported as unknown, never resent.
- Device: screen off time (15 s to
  5 min, default 30 s), brightness (automatic by default, or 10 to 100), pairing (whether
  one is stored), battery (percent, estimated from the voltage) and developer mode
  (with a confirmation), approval. Screen off time, brightness and approval are
  kept in NVS.
- Automatic brightness follows the light sensor (LTR-553ALS-01, 0x23, on the
  PMU's bus), 20 to 100 % in steps. The sensor is only read while 5V is
  confirmed off; while 5V is on the level stays as it was. An approval prompt is
  never below 30 %. The sensor stays measuring while the screen is dark (about
  0.25 mA); put it in standby once the board sleeps.
- The screen goes dark after that time without input, **only while 5V is
  confirmed off**. A touch then only wakes it; a button also does its job.
- The touch controller (CST226SE, 0x5A, reset GPIO13) shares the PMU's I2C bus.
  It is held in reset unless 5V is confirmed off or a question is up (above).
- Button GPIO12: switch 5V on. GPIO12 or GPIO16 switches it off.
- Button GPIO16 while 5V is off: demo of the screen design (nothing shown is
  real; only the pairing screens are also driven by real events). Each press steps through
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
  VID:PID, product name and interfaces, and its `INIT` reply.
- The FIDO interface is the HID interface whose report descriptor has usage
  page 0xF1D0. `INIT` is sent up to 3 times, 3 s apart.

## Known gaps

- The YubiKey menu job runs on its own thread, not watched by the watchdog; the
  control loop gives up on it after 60 s. Its stack use is unmeasured.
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
4. Screen says `Dev mode off`, and the board is not on the network. Hold BOOT:
   it restarts and shows `Dev mode ON` with an address; `./dev.sh logs` shows
   lines. Hold BOOT again: off. Press RESET: still off. Turn it on again.
5. Connect the YubiKey (with a C-to-A adapter if needed), press the button.
   Expect `1050:xxxx`, a product name and a HID interface (class 03) with IN
   and OUT endpoints of 64 bytes, then `INIT ok:` with a channel, protocol 2
   and the YubiKey's firmware version. Note the reply.
6. Leave it for 5 minutes: 5V stays on (watchdog really disabled).
7. Unplug the YubiKey: `5V off: device removed`, 0 V. Repeat step 5 twice.
8. Press RESET while 5V is on: 5V goes off at boot.
9. Power cycle and check that step 5 also works from a cold start on battery.
10. With 5V off, press GPIO16 (note which physical button it is): the art is
    upright with the laptop at the top, not mirrored or clipped, and the colours
    match `all.png` (below). The animation is smooth and buttons still react.
    The eleventh press brings back the status screen, upright and complete.

11. Developer mode, with the YubiKey connected and 5V on: `./dev.sh push
    <address>`. 5V goes off before the restart, and the command ends with
    `confirmed`. Push again: it moves back to the other slot.
12. Rollback: build with a wrong `WIFI_PASS` (edit a copy of `dev.env`, set
    `FIDO_LINK_DEV_ENV`) and push. After about 2 minutes the command reports that
    the previous image is running.
13. Push again and press RESET during the first seconds of the new image: the
    previous one comes back.
14. Backlight: brightness changes through its five steps and the screen goes
    dark on time. A V1.0 board only switches on and off.
14a. Automatic brightness, 5V off: cover the sensor, then shine a lamp on it.
    The screen dims and brightens in steps without visible blinking, and does
    not hunt in steady light. The thresholds are uncalibrated.
15a. Approval, with 5V on and the dongle linked: sign in on a test site. The
    question shows, `ALLOW` by tap works and 5V stays on. Deny by tap, by
    GPIO16 and by waiting 30 s. Press GPIO12 during a question: 5V goes off and
    reads 0 V. Repeat with a finger on the screen.
15. Touch: a tap opens the menu where you touch (rows are hit under the finger,
    not mirrored), lifting is seen, and a dark screen wakes. Press GPIO12 while
    a finger is on the screen: 5V still comes on and goes off.
16. **Spare or empty YubiKey only.** Menu, YubiKey: `INFO` matches the key. Set
    a PIN, change it, enter a wrong one once. List passkeys, delete one. Reset
    (hold, then touch) and check that the list is empty. Measure VBUS at 0 V
    after each.

## Screens without a board

From `../key-unit-logic`, `cargo run --example render` writes each screen and an
overview (`all.png`) to `target/screens/`.
To click through the UI with faked hardware, see `../emulator`.
