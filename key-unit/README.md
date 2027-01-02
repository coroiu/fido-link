# Key unit (LilyGO T-Display-S3-Pro)

Supply 5V from the battery through the SY6970 PMU, start the USB
host, show what enumerates and send `CTAPHID_INIT` to its FIDO interface.
**Built only; nothing here has run on a board.**

The control loop, screens, other hardware-independent logic and their tests are
in `../key-unit-logic`; `../emulator` runs them on the PC.

## Safety

The PMU drives USB-C VBUS directly. **Only connect a computer or charger when
the screen says `5V OFF` (on the home screen or in the status text), or you
have measured no voltage on VBUS.** A dark screen is not a reading: touch it
first. A board
that looks off is not proof. The firmware checks
the port before switching 5V on, but it cannot detect a cable plugged in while
5V is already on.

Three things switch a forgotten or uncontrolled 5V off:

- A hang of the main task reboots the board (ESP task watchdog, 10 s), and boot
  switches 5V off. If the USB host's daemon or client task makes no progress for
  15 s, the control loop switches 5V off and restarts.
- The PMU's watchdog runs while 5V is on and the control loop feeds it every
  second. If the ESP32 stops (download mode included) or the I2C bus jams, it is
  expected to switch 5V off by itself after about 40 s (no specified maximum).
  **The datasheet does not say that expiry clears the boost: unverified until
  checks 13a to 13c pass.** So the rule above stays as it is.
- 2 minutes without use (below).

See the [decision record](../.planning/decisions/2026-12-31-5v-dead-man-switch.md).

## Side button

GPIO12 and GPIO16 are the two ends of one rocker, too close to be pressed apart,
so they are one button, **the side button**: either end or both, one press is
one action (both must be let go for 80 ms before the next counts). With 5V off
it switches 5V on, also from sleep; otherwise it switches 5V off, denying what
is asked or cancelling a menu job on the way (a job's is just a cancel). With a
dongle in the port it confirms or retries the pairing.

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

1. Unplug the YubiKey, press the side button and plug the dongle into the port.
2. `PRESS TO PAIR`: press the side button.
3. `NOW PRESS DONGLE`: press the dongle's BOOT button (30 s).
4. `PAIRED`: unplug the dongle; 5V goes off.

While the keys are being swapped, and on `PAIRED`, the side button switches 5V
off. On `PRESS TO PAIR` it confirms and after a failure it tries again, so there
unplug the dongle to cancel, or wait: a screen left unanswered for 60 s switches
5V off. The record is kept unencrypted in NVS; a new pairing replaces it.
The link is down while a dongle is in the port.

### Forgetting the dongle

Menu, `DEVICE`, last row `FORGET DONGLE` (there while paired; scroll down), then
hold for 3 s. The link drops at once, both NVS slots are removed and the key unit
restarts. Removing a key leaves its bytes in flash, so the next boot erases the
whole NVS partition and writes the menu settings back (WiFi calibration is
redone). If the power goes during that, the settings may be back at their
defaults. Not possible while an update is on trial.

A power cut during that erase, or an erase that fails, can leave the old key
bytes readable in flash: do not count on forgetting to remove them.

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
and authenticate) goes to the YubiKey at once, and the screen shows which and
the site, with `DENY`. **Touching the YubiKey allows**; there is no button on
the key unit for that. Nothing reaches the YubiKey before the screen shows it,
so it does not blink for a request that cannot be shown.

**Accepted tradeoff:** the YubiKey blinks without a tap on the key unit, so a
touch meant for something else can approve a request you did not look at. The
site on the screen is the check: read it before you touch.

- `DENY` or the side button denies. The computer gets a denial
  (`OPERATION_DENIED`; U2F has none and is told "touch me" until it gives up),
  the YubiKey is sent `CTAPHID_CANCEL`, and whatever it says afterwards is
  dropped. The side button also switches 5V off, which stops the YubiKey
  whether or not the `CANCEL` got there.
- A touch that beats `DENY` cannot be undone. If the YubiKey's reply had already
  arrived, the question is gone and it was passed on. If it arrives after the
  tap, it is not passed on, and `ACTIVITY` says `DONE: UNSENT`: the YubiKey did
  it (a passkey made by a registration, or a reset, is there) but the computer
  did not hear of it.
- No touch in 30 s is a denial. For 3 s after a denial nothing more is asked. A
  denied U2F request stays denied while the computer repeats it.
- One question at a time: other requests are told the YubiKey is busy.
- A request on a channel that still waits for a reply is told busy too: the
  YubiKey's next reply there must be the one to the request on screen.
- With 5V on, the screen is never dark, and a question keeps 5V on.

U2F names no site, only its hash. A wrapped site name has `>` at the end of each
line that goes on.

Not shown: silent pre-flight requests, U2F version and check-only, `getInfo`,
`clientPIN`, `getNextAssertion`, `selection` and the PIN-protected management
commands. Refused: other CBOR commands, other U2F instructions (CTAP2 wrapped in
an APDU included) and CTAPHID vendor commands, so vendor tools such as `ykman`'s
FIDO-interface extras do not work through the bridge while approval is on. With
approval off there is no screen and no `DENY`.

Requests only reach a powered YubiKey, so this changes nothing while 5V is off:
the computer gets an error, and 5V is not switched on for it.

The touch controller shares the PMU's I2C bus and is otherwise held in reset
while 5V is on; while a question is up it runs, and it is put back in reset
before 5V is switched off. If touch does not work, the side button still denies.

## Activity log

Menu, `ACTIVITY`: the last 16 registrations, sign-ins and resets, newest first,
each with the site, how long ago and how it ended:

| Label | Meaning |
|---|---|
| `SUCCEEDED` | the YubiKey answered with success, so it was touched |
| `FAILED` | the YubiKey answered with an error; whether it was touched is not known |
| `DENIED` | denied on the key unit |
| `TIMED OUT` | nobody touched or denied in time |
| `REFUSED` | turned down unasked just after a denial or timeout (repeats share one entry), or out of range |
| `CANCELLED` | the computer gave up, or the link or the YubiKey was lost, before an answer |
| `DONE: UNSENT` | taken back here, but the YubiKey had already done it; the computer got no answer |

`SUCCEEDED` does not say that the sign-in worked at the site. An entry for a
denied request appears once the YubiKey has answered the `CANCEL`, or after 3 s.
If 5V is switched off or the YubiKey removed before that, it says what the key
unit did (`DENIED`), not what the YubiKey may have done. A long site keeps its
end. U2F shows the start of the site's hash.

Recorded only while approval is on. Silent pre-flights and requests turned away
before they are read (no YubiKey or 5V off, a menu job, another question
waiting, unreadable or unknown) are not listed. Kept in RAM only, never logged:
a restart clears it, and so does `FORGET DONGLE`.

## WiFi developer mode

The network set on the companion page is stored in NVS and used instead of the
built-in `WIFI_SSID` and `WIFI_PASS`; clearing it there brings those back.
Forgetting the dongle erases the stored one. A `plaintext-link` build takes
nothing from the page.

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

Why an image on trial failed is kept in NVS (a WiFi error code, what was up and
the free memory), and the next image that has this prints it: `an earlier image
on trial failed`. The image rolled back to does not have to. Nothing is kept for
a hang before NVS is read or one that only the reset after 180 s ends.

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

## Range lock

Off by default (menu, Device, `RANGE LOCK`): **the thresholds are
uncalibrated**, see part H of the checklist. When on, the computer's requests are
refused while the dongle is out of range, judged from the signal of the link:

- In range at -72 dBm or stronger; out after 3 s of readings below -80 dBm.
  Between the two nothing changes.
- It fails closed. A lost link is out of range at once, and after a link comes
  up only a reading of -72 dBm or stronger lets requests through. A link that
  gives no reading is treated as weak.
- A new request gets `CTAPHID_ERROR` (`ERR_OTHER`). A question on screen goes
  away: a CTAP2 request is answered `OPERATION_DENIED` and `ACTIVITY` says
  `REFUSED`. That includes a request the YubiKey is waiting to be touched for:
  it is sent `CTAPHID_CANCEL`.
- Anything else already passed to the YubiKey is not interrupted: its reply goes
  to the computer, and the computer can still cancel it.
- The YubiKey menu on the key unit is not affected.

Diagnostics says `OUT OF RANGE` under `LINK`, and `LOG` records the changes. A
signal is easy to strengthen with a better antenna or a relay: this guards
against leaving the key unit behind, not against an attacker's radio.

## Sleep

**Built and run in the emulator only.** 2 minutes after the screen goes dark the
board goes into deep sleep, but only with 5V confirmed off and the PMU set up, no
USB input, no YubiKey menu job, pairing, power warning, question or pending
restart, developer mode off, no update on trial and the side button let go. A
warning (`REFUSED`, `5V failed`, `5V FAULT`) keeps the screen lit and so the
board awake until 5V is switched on again or the board is reset.

- The link to the dongle is shut down first, so the dongle sees it go at once; a
  button or a touch during that keeps the board awake. A link that has not shut
  down after 60 s is slept through.
- The side button wakes and switches 5V on, after the usual check of the port. Touch and BOOT do not wake. Waking is a fresh boot.
- Asleep, the computer's requests get an error from the dongle.
- The activity log and the diagnostics log are in RAM: each sleep clears them.

## Behaviour

- Hold BOOT (GPIO0) for 3 s: toggle developer mode.
- While a registration or sign-in waits for a touch, see Approval above.
- Pixel art shows what is going on, unless an approval, companion question,
  menu, pairing or the demo has the screen.
- **Home screen**, at rest with 5V confirmed off and a dongle paired: `5V OFF`,
  with `SIDE BUTTON FOR 5V ON` below. The dot travels between the two while the
  dongle is linked; `NO HOST` and rings while it is not, or is out of range with
  the range lock on. The screen goes dark and the board sleeps as usual, and a
  tap opens the menu.
- With 5V on, once the YubiKey has answered `INIT`. None of these says `5V OFF`:
  - `LOOKING FOR HOST`: the dongle is not linked, or out of range.
  - `READY CONNECTED`: linked, nothing in flight.
  - Request/reply rings: reports passed in the last second.
  - `TOUCH YOUR KEY`: the YubiKey says it waits for a touch.
  - `SIGNED IN`, `REGISTERED` or `KEY RESET`: 2.5 s after the YubiKey answered
    a touched request with success. Not after an error.
  They name no site.
- The status text shows instead: while not paired (it says how to pair), while
  5V is on until the YubiKey has answered, when nothing was found in the port,
  with a low battery or a failed battery reading, with a warning (`5V MAY BE
  ON`, `REFUSED`, `5V FAULT`) or an error (developer mode that could not start
  too), during an update on trial and before a restart.
- The developer mode address is on the status text while it shows, and in the
  menu, Device, on the `DEV MODE` row.
- While 5V is off, a tap opens the menu: **Device**, **YubiKey**, diagnostics
  and activity (above).
- Diagnostics, `LOG`: the last 7 things that happened or went wrong, newest
  first, each with how long ago. Only the firmware's own fixed texts, kept in
  RAM only.
- YubiKey: set or change the PIN (digits only on the pad), list and delete
  passkeys, info, reset. Each operation switches 5V on, does its job and
  switches it off, so a reset always follows a fresh power-up. The side button
  cancels. Delete and reset need a 3 s hold; reset also a touch on the YubiKey.
  PINs are not cached. A lost answer is reported as unknown, never resent.
- Device: screen off time (15 s to
  5 min, default 30 s), brightness (automatic by default, or 10 to 100), pairing (whether
  one is stored), battery (percent, estimated from the voltage) and developer mode
  (with a confirmation), approval and range lock. Screen off time, brightness,
  approval and range lock are kept in NVS.
- Automatic brightness follows the light sensor (LTR-553ALS-01, 0x23, on the
  PMU's bus), 20 to 100 % in steps. The sensor is only read while 5V is
  confirmed off; while 5V is on the level stays as it was. An approval prompt is
  never below 30 %. The sensor stays measuring while the screen is dark (about
  0.25 mA) and goes to standby when the board sleeps.
- The screen goes dark after that time without input, **only while 5V is
  confirmed off**. A touch then only wakes it; a button also does its job.
- The touch controller (CST226SE, 0x5A, reset GPIO13) shares the PMU's I2C bus.
  It is held in reset unless 5V is confirmed off or a question is up (above).
- The side button: see [Side button](#side-button).
- Demo of the screen design (nothing shown is real): menu, Device, `DEMO`. Each
  tap steps through searching, idle, request/reply, touch, done, then pairing
  (confirm, dongle, swapping keys, paired, failed) and back to the status screen.
  The side button leaves the demo and switches 5V on, also on the screens that
  say to press. The demo only runs while the PMU is set up and 5V is confirmed
  off, so `5V MAY BE ON` always replaces it.
- 5V goes off when the device is removed, or if nothing enumerates in 30 s.
- 5V also goes off after 2 minutes idle: `5V off: idle 2 min. Press side button`, and
  `IDLE 2 MIN` in the diagnostics log. Until then the computer gets errors, as
  with any 5V off. The screen goes dark and the board sleeps as usual after that.
  Idle means that for 2 minutes no report or keepalive passed between the
  computer and the YubiKey in either direction (switching 5V on starts the
  time), with no request being read or waiting for a touch, no YubiKey menu job
  and no dongle in the port. A request the YubiKey stops answering is idle too.
  **Typing a PIN in the browser for over 2 minutes fails**: nothing is sent
  meanwhile, so 5V goes off under it. Press the side button and start over.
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
  control loop gives up on it after 60 s. Its stack use is unmeasured (32 KB;
  see the checklist).
- The 8 MB PSRAM takes what ESP-IDF's WiFi, lwIP and NimBLE host can put there,
  to relieve internal memory (lowest free without it, 5V off: about 28 KB). With
  it: **not measured.** The log says what is left of both (`heap at ...`,
  repeated once WiFi is up, and in each `alive` line). The job thread is still
  made at boot, after WiFi has started and before Bluetooth.
- Keys, PINs and tokens stay internal: `malloc` never returns PSRAM and the
  build fails if that setting changes (`src/psram.rs`).
- Without working PSRAM the board boots, but the link to the dongle is off and
  an image on trial is not kept. The memory test at boot is off (it aborts on
  failure), so faulty PSRAM that answers is not detected.
- Deep sleep current with PSRAM set up is not measured.
- A USB host that keeps running but misses a removal is not noticed: the tasks
  still report. The idle limit switches 5V off only once the computer has also
  been quiet for 2 minutes: each request it goes on sending restarts the time,
  and until then the port is live with nothing in it.
- If shutting Bluetooth down for sleep fails, the board sleeps all the same. Kept
  awake instead, it restarts (5V off first, after any YubiKey menu job or
  pairing) to get the link back.

## Bring-up checklist

Nothing here has run on a board. Do the parts in order and note what you see at
each step. **A real YubiKey goes in only after part A has passed**, and until
part E has passed only a spare or empty one. Accounts are throwaway ones.

Battery connected, meter on VBUS. Once USB is in host mode the log only comes
over WiFi: from step 6 on keep `./dev.sh logs` running and save it. To reflash:
unplug the YubiKey, wait for `5V off`, then BOOT + RESET.

What to read in the log:

- `5V on, took N ms`, `device after N ms`, `CTAPHID_INIT finished N ms after 5V
  on`. A menu job gives the YubiKey 10 s from `5V on` to answer `INIT`; the task
  watchdog gives switching on 10 s.
- `stack NAME: N of M bytes unused`, each time a task reaches a new low. Treat
  less than a quarter of `M` unused as too little and file a bead.

### A. 5V and I2C safety, no YubiKey

1. Flash over USB with `./dev.sh flash`, so that WiFi is built in (set up once
   as in [WiFi developer mode](#wifi-developer-mode)). Screen is lit, portrait,
   text is upright, not mirrored, not clipped, white on black. Battery voltage is
   plausible.
2. With USB still connected, press the side button ("the button" below):
   it must show `REFUSED`. VBUS stays at the computer's voltage.
3. Unplug USB (board stays on by battery), nothing in the port. Press the
   button: `5V on`, about 5 V on VBUS. After 30 s: `5V off`, 0 V.
4. Switch 5V on and press RESET: 5V goes off at boot, 0 V.
5. Switch 5V on and press one end of the button, then again with the other end,
   then with both: 0 V each time, and one press never switches 5V back on.
6. Developer mode: the screen says `Dev mode off` and the board is not on the
   network. Hold BOOT: it restarts and shows `Dev mode ON` with an address, and
   `./dev.sh logs` shows lines. Hold BOOT again: off. Press RESET: still off.
   Turn it on again.
7. Touch, 5V off: a tap opens the menu where you touch (rows are hit under the
   finger, not mirrored), lifting is seen, and drags scroll. Leave the menu open
   untouched for a minute: nothing is tapped by itself and the battery line
   keeps updating (polling while idle does not jam the bus).
8. Touch controller reset: with a finger held on the screen press the button.
   5V comes on, and pressing again takes it to 0 V. With a scope or analyser,
   check that GPIO13 low frees SDA and SCL while the finger is down. **If 5V
   ever stays on, stop here.**

### B. Spare YubiKey: host, power

Use a C-to-A adapter if needed.

9. Plug it in, press the button. Expect `1050:xxxx`, a product name and a HID
   interface (class 03) with IN and OUT endpoints of 64 bytes, then `INIT ok:`
   with a channel, protocol 2 and the firmware version. Note the reply line and
   both times.
10. Sign-in not needed yet: leave it alone. 5V stays on past 40 s (the PMU
    watchdog is being fed), and at 2 minutes the screen says `5V off: idle 2
    min`, 0 V. Press the button: 5V comes back and step 9 repeats.
11. Unplug the YubiKey: `5V off: device removed`, 0 V. Repeat step 9 twice.
12. Power cycle: step 9 also works from a cold start on battery.
13. Press RESET while 5V is on: 0 V.

The PMU watchdog, with only a meter on the port (no computer):

13a. **Expiry clears the boost.** 5V on, then hold BOOT and press RESET
     (download mode, nothing feeds). VBUS must fall to 0 V; note the time,
     expect 25 to 40 s. **If it stays on, this layer does not work:** press
     RESET, keep the rule under [Safety](#safety) and reopen the decision record.
13b. **A jammed bus.** 5V on, then short SDA to ground (a plain wire: a series
     resistor would not pull it low). VBUS falls within about 40 s without the
     ESP32's help, and the screen says `5V MAY BE ON` until the short is removed.
13c. With `./dev.sh logs` running (developer mode on), remove the short. The
     screen says `5V off`, and the log has a `PMU registers: 03=.. 04=.. 07=..
     0C=..` line, read before the PMU is set up again. Note it. If the expiry
     reset the PMU, bit 5 of 03 is clear, 04 is the 2048 mA default (`20`), bits
     5:4 of 07 are `01` and, going by the BQ25896, bit 7 of 0C is set.

### C. Screen, settings, updates

14. 5V off, menu, Device, `DEMO`: the art is upright
    with the laptop at the top, not mirrored or clipped, colours match `all.png`
    (below), the animation is smooth and buttons still react. The eleventh tap
    brings back the status screen, complete.
15. Backlight: brightness changes through its five steps and the screen goes
    dark on time. A V1.0 board only switches on and off; note the board version.
    A tap on the dark screen only wakes it.
16. Automatic brightness, 5V off: cover the sensor, then shine a lamp on it. The
    screen dims and brightens in steps without visible blinking and does not
    hunt in steady light. Check the sensor right after boot and in direct sun,
    and note the light counts from the `backlight` log lines: the thresholds are
    uncalibrated.
17. NVS settings: change screen off time, brightness and approval, press RESET:
    all three are kept.
18. Developer mode update, YubiKey connected and 5V on: `./dev.sh push
    <address>`. 5V goes off before the restart and the command ends with
    `confirmed`. Push again: it moves back to the other slot.
19. Rollback: build with a wrong `WIFI_PASS` (edit a copy of `dev.env`, set
    `FIDO_LINK_DEV_ENV`) and push. After about 2 minutes the command reports
    that the previous image is running.
20. Push again and press RESET during the first seconds of the new image: the
    previous one comes back.

### D. Pairing and the link

Flash the dongle first (`../dongle/README.md`; a release build before pairing a
key unit that will hold a real YubiKey).

21. Pair, as in [Pairing](#pairing): `PAIRED`, then unplug the dongle and 5V
    goes off. Try once without pressing the dongle's button: it fails after 30 s
    and the side button tries again.
22. Plug the dongle into the computer. Diagnostics shows `LINK` `UP` and a
    signal, and `LOG` has `LINK UP`.
23. Approval off (menu, Device), 5V on with the spare YubiKey: register and sign
    in at webauthn.io, touching the YubiKey. Note how long each takes. This is
    the first run through the sealed link.
24. 5V off: a sign-in gets an error and 5V stays off.
25. Link drops: during a sign-in, and again while idle, power the dongle off (or
    carry the key unit out of range) and back. The computer gets an error or
    times out, nothing hangs, the link comes back by itself, `LOG` has `LINK
    DOWN`, and the next sign-in works without pressing RESET. Also restart the
    key unit, then only the dongle.
26. Unplug the YubiKey during a sign-in: an error at the computer, 0 V.

### E. Approval, activity log, U2F

26a. Idle, linked: sign in every minute for 5 minutes: 5V stays on. Then stop:
     off 2 minutes after the last sign-in. Leave a YubiKey touch unanswered and
     check that the request ends before 5V goes off. With the dongle in the
     port, 5V stays on until the pairing screen gives up, not the idle time.
27. Approval on (the default), 5V on, linked: sign in. The screen shows the site
    with `TOUCH YOUR KEY` and `DENY` only, **and is up no later than the YubiKey
    starts to blink**. Touch the YubiKey: signed in, the screen goes back, 5V
    stays on.
28. Deny by tap: the computer is refused at once and the YubiKey stops blinking.
    Touch it afterwards: nothing happens. Sign in again 5 s later and it works.
    Repeat with the side button (5V goes off and reads 0 V), and by waiting 30 s.
    Then touch and tap `DENY` as close together as you can, a few times: the
    computer is either signed in (`SUCCEEDED`) or refused (`DENIED` or `DONE:
    UNSENT`), never refused while `SUCCEEDED`.
29. Press the side button during a question: 5V goes off and reads 0 V. Repeat
    with a finger on the screen.
30. A site that only speaks U2F: register and sign in. The screen shows the hash,
    and touching works as above. Again, tap `DENY`: the YubiKey stops blinking
    within a few seconds and the screen does not come back while the browser goes
    on asking.
31. Menu, `ACTIVITY`: the requests above are listed newest first with the right
    site and outcome. Press RESET: the list is empty.

### F. YubiKey menu

**Spare or empty YubiKey only.** Menu, YubiKey.

32. `INFO` matches the key. Note `stack yubikey-job`.
33. Set a PIN, change it, enter a wrong one once, list passkeys, delete one,
    noting `stack yubikey-job` (32 KB) after each. Measure VBUS at 0 V after
    each. **No PIN change or reset on a real key until these marks leave
    headroom.**
34. Reset (hold, then touch) and check that the list is empty.

### G. Diagnostics, battery, forgetting

35. Menu, Diagnostics: link, battery, `5V` `OFF`, last error and version are
    right. `LOG` lists what you did, newest first, with plausible ages.
36. Low battery (below 3600 mV for 3 s, clear again at 3700 mV), when the cell
    runs down by itself: the screen lights once, `LOW BATTERY` shows on the
    status screen and the menu, and may go dark again.
37. Forget the dongle (menu, Device, hold 3 s): the board restarts, diagnostics
    says `NOT PAIRED`, the dongle no longer connects, the activity log is empty
    and screen off time, brightness and approval are as before (NVS erase and
    settings restore; WiFi still comes up). A power cut during the erase can
    leave the old key bytes in flash, so this is not proof they are gone.
38. Pair again and sign in once.

### H. Range lock calibration

39. With the lock still off, dongle in the computer you use: note the signal in
    Diagnostics (5V off; it updates once a second) with the key unit on the desk, in a pocket or bag while sitting
    there, with your body between the two, across the room, at the door and in
    the next room. Note how much it wanders in one place.
40. Pick `ENTER_DBM` weaker than everything seen while working and `LEAVE_DBM`
    weaker still, above what is seen where it should be locked
    (`../key-unit-logic/src/range.rs`; currently -72 and -80).
41. Switch `RANGE LOCK` on, 5V on: sign in from the desk. Walk away: within a few
    seconds a question on screen goes away and a sign-in gets an error. Come back: the next sign-in works without
    touching anything. Note any refusal at the desk. Press RESET: the lock is
    still on.

### Stacks

After all of the above, note the last `stack` line for `main`, `ble`,
`ble-setup`, `dev-net`, `usb-client`, `usb-daemon` and `yubikey-job`. The
`dev-net` mark only counts after an update has been pushed. NimBLE's own host
task is not logged.

### I. Sleep

After parts A and D. Battery connected, meter on VBUS, developer mode off (so
there is no log; watch the screen and the dongle). A dark screen looks the same
awake and asleep: a tap wakes it only while awake.

42. Also once from 5V on and idle: it goes off, the screen darkens and the board
    sleeps. Unplug USB, 5V off, leave it alone for screen-off time plus 2 minutes and a
    bit: a tap does nothing. The dongle shows the link lost.
43. Measure the battery current asleep (board version noted), and before sleeping
    with the screen dark. 5V stays at 0 V throughout, also while waking.
44. The side button wakes and 5V comes on; try each end, sleeping in between.
    Hold it for a few seconds through the wake: 5V stays on. A short press
    wakes it too. BOOT does nothing.
45. Asleep, try a sign-in: an error at once. Wake with the side button and try again; note
    whether the browser picks the key up by itself or needs a retry. Note the
    time from the press to `LINK UP` and to the YubiKey answering.
46. Asleep, the screen and backlight stay dark (V1.0 and V1.1 differ) and touch
    stays in reset (GPIO13 low). After waking both work.
47. Asleep, plug in USB: it charges; press the side button: `REFUSED`, VBUS at the
    computer's voltage. Awake with USB in: it never sleeps.
48. Sleep and wake ten times, some with the dongle off: no hang while the link
    shuts down (no restart by the watchdog, and it does not take 60 s), and the
    link and touch come back each time. Press the side button just as it goes to sleep.
49. Brightness automatic after waking: the light sensor works again.
50. Plug and unplug, a long sign-in, a YubiKey menu job, an update: never
    `USB stuck: restarting`. A real hang cannot be provoked: use a debug build
    that parks each USB task in turn (5V goes off, then a restart, after 15 s).

### J. Companion page

After parts D and E (the dongle flashed and paired, the spare YubiKey, approval
working). Developer mode off except where said. Use a made-up WiFi password, or
that of a network set up for this test. The page is
https://coroiu.github.io/fido-link/, or `npm run serve` in `../companion-web`
and http://127.0.0.1:8000, in Chrome or Edge. Record the results on
fido-link-81j.32.

**FIDO beside the second interface**

51. With the release dongle, register and sign in at webauthn.io with the page
    closed, then again with the page open and connected. Both work, on macOS and
    on Windows. (`ble-peer check` expects the fake key and does not apply.)
52. Repeat once with the development dongle build (4 interfaces, its limit):
    the FIDO device, the page and the console all appear and work. Flash the
    release build and pair again afterwards.

**Free tier**

53. `Connect`: firmware, battery and signal are shown, and brightness, screen
    timeout, approval, range lock and WiFi match the menu.
54. Change brightness and screen timeout on the page: the menu shows the new
    values. Wait 5 s or more, press RESET: both are kept.
55. Leave the page open and polling: the screen still goes dark, 5V still goes
    off after 2 minutes idle and the board still sleeps. Asleep, the page says it
    cannot reach the key unit.

**Confirm tier**

56. Turn approval off in the menu, then `Turn on` on the page: the key unit asks
    `COMPUTER ASKS CHANGE?`. A tap does nothing; a 3 s hold confirms and the page
    says `Saved.` Repeat with range lock. Try once with 5V on and once with it
    off: touch works both times and 5V is left as it was.
57. Approval off in the menu again. Ask and tap `DENY`; wait 30 s, ask again and
    give no answer for 30 s. Each time the page says so and nothing changes, and
    for 30 s afterwards no new question is asked.
58. With a question up, sign in at webauthn.io: the sign-in question replaces it
    and the page says `Interrupted`. With a question up, unplug the dongle: the
    question goes away and nothing changes.

**Never tier**

59. The page offers no way to turn approval or range lock off, to switch
    developer mode or to forget the dongle; the menu does. That crafted requests
    are refused is covered by host tests only.

**WiFi**

60. Save a network with a password: the question shows the exact name and `WITH
    PASSWORD`, never the password. After the hold the page says `Set`. Turn
    developer mode on: the board joins that network, not the built-in one
    (`./dev.sh logs` from a machine on it).
61. Developer mode off. Save an open network (empty password): the question says
    `NO PASSWORD`, and developer mode joins it.
62. `Clear`: the question says `FORGET THE WIFI NETWORK`. After the hold the page
    says `Not set`, and developer mode uses the built-in network again. With an
    image from the flasher, which has none, it shows `Dev mode failed: no WiFi
    network set`.
63. Save a network, then forget the dongle (menu, Device) and pair again: the
    page says `Not set`, and developer mode no longer joins the saved network.

## Screens without a board

From `../key-unit-logic`, `cargo run --example render` writes each screen and an
overview (`all.png`) to `target/screens/`.
To click through the UI with faked hardware, see `../emulator`.
