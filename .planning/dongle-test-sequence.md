# Test sequence for when the dongle is available

One pass over everything that needs the dongle and a Mac, with no key unit
board. Written against `main` at `c079511`. **Checked against the READMEs and the
sources, not run.** Record results on the beads named at each part.

Details: [`dongle/README.md`](../dongle/README.md),
[`ble-peer/README.md`](../ble-peer/README.md).

## Rules

- No eFuse is written anywhere in this sequence.
- The pairings made here are throwaway. Throwaway accounts only; never type a
  real PIN or a real WiFi password.
- Keep any key unit off: the dongle takes one link. Unplug other security keys
  and other ESP32 boards.
- The terminal needs Bluetooth permission (System Settings, Privacy & Security).
- Only one `ble-peer serve` at a time. Stop it with Ctrl-C and give the dongle a
  few seconds to advertise again.

Needs the `esp-1.100` toolchain, `espflash`, Node, and `esptool` (part G only).

## A. Development flash

The board's firmware is unknown, so flash it from download mode: hold BOOT, press
RESET, release BOOT. Find the port with `espflash list-ports` (USB ID
`303a:1001`) and check that it is the dongle.

```sh
cd dongle
espflash erase-flash --port /dev/cu.usbmodem1101
tools/flash.sh /dev/cu.usbmodem1101
```

The erase is for a board that had other firmware, and removes any pairing. Press
RESET afterwards, then:

```sh
ioreg -p IOUSB -l | grep -A12 "fido-link dongle"
hidutil list | grep -i 1209
```

Expect two HID interfaces (usage pages `0xF1D0` and `0xFF4C`) and the console at
`/dev/cu.usbmodemFL01*`.

## B. Pairing and the link (fido-link-931.5)

```sh
cd ble-peer
cargo build
P=./target/debug/ble-peer

$P check no-key        # nothing serving: INIT is refused
$P pair --no-press     # leave BOOT alone: must be refused after 30 s
$P pair                # press and release BOOT when asked
```

Then, with `serve` in terminal 1 and `check` in terminal 2:

| Terminal 1 | Terminal 2 | Expect |
|---|---|---|
| `$P serve` | `$P check` | `link up, encrypted`; every line `PASS`. Note the PING time |
| `$P serve --silent` | `$P check silent` | INIT goes unanswered |
| `$P serve --drop` | `$P check drop` | a lost link is reported |
| `$P serve --late` | `$P check late` | no late reply. Restart `serve` before each run |
| `$P serve --stranger` | none | `PASS` in terminal 1, which then exits |
| `$P serve --plaintext` | `$P check no-key` | `PASS`: plaintext frames are ignored |

(`P` has to be set in both terminals.)

## C. Replug and repeat

Unplug the dongle, plug it in again, and **without pairing again** run
`$P serve` and `$P check`. A pass shows that the record survives a power cut.
Then run the `--drop` and `--late` rows once more.

## D. Companion page against `ble-peer serve`

The page is served from the checkout with `npm run serve` in `companion-web/`,
then http://127.0.0.1:8000 in Chrome or Edge. Or use
https://coroiu.github.io/fido-link/. Click `Connect` and pick the dongle.

With no `serve` running, the page says it cannot reach the key unit.

Then run `$P serve` (`--companion allow`):

- Firmware `ble-peer fake`, battery 80 %, signal -50 dBm, approval and range lock
  off, WiFi not set.
- Change brightness and screen timeout: `Saved.`
- Turn approval on, turn range lock on, save a made-up WiFi network, clear it:
  each asks to hold on the key unit, then `Saved.` about 3 s later.
- `$P check` in another terminal while the page is open: all `PASS`, and the page
  keeps refreshing.

The fake forgets its settings when `serve` stops. Restart it for each row and
ask for one change:

| `serve` | Page says |
|---|---|
| `$P serve --companion deny` | Denied on the key unit |
| `$P serve --companion timeout` | after 30 s: Not confirmed in time |
| `$P serve --companion silent` | No answer. Update the key unit (also for reading the settings) |

The fake has no screen and no 30 s pause after a denial: those need the key unit
(`key-unit/README.md`, part J).

## E. Browser runs (fido-link-81j.3)

`pair` must have been run (part B). For each run: `$P check` once in a second
terminal, then https://webauthn.io with "security key", a made-up user name and
User Verification set to **Required**. Register, then Authenticate. Do it in
Chrome, Safari and Firefox. Runs 5 to 7 are profiles A and B of section 7 of the
[PIN on key amendment](decisions/2026-12-31-pin-on-key-amendment.md) (Proposed);
runs 1 and 4 are profile C; runs 2 and 3 add `clientPin`.

| Run | `serve` | Record |
|---|---|---|
| 1 | `$P serve --uv` | built-in verification, PIN box or failure |
| 2 | `$P serve --uv --with-pin` | the same. Type a made-up PIN if asked: it is refused |
| 3 | `$P serve --uv --with-pin --uv-blocked` | whether the PIN box appears |
| 4 | `$P serve --uv --prf` | see below |
| 5 | `$P serve --no-token` (A) | built-in verification, PIN box or failure |
| 6 | `$P serve --no-token --with-pin` (B) | the same. Type a made-up PIN if asked: it is refused |
| 7 | `$P serve --no-token --prf`, and with `--with-pin` | as run 4 |

Repeat runs 5 and 6 with User Verification **Preferred** and **Discouraged**.
The section 7 table decides the branch from these results. If a browser rejects
the `getInfo` of A or B outright, record it: `ble-peer` has no switch for
repeating with `FIDO_2_1` left in.

In `serve`'s output,
`clientPIN/getPinUvAuthTokenUsingUvWithPermissions` means built-in verification
was used; `clientPIN/getPINRetries` or a PIN box means the browser chose the PIN.
In runs 5 to 7 there is no token: `makeCredential (uv:true)` or
`getAssertion (uv:true)` means built-in verification.

Runs 4 and 7: register with a discoverable credential, then in the browser's console on
webauthn.io:

```js
await navigator.credentials.get({publicKey: {challenge: new Uint8Array(32),
  userVerification: "required",
  extensions: {prf: {eval: {first: new Uint8Array(32)}}}}})
```

`serve` should print `clientPIN/getKeyAgreement`, then
`getAssertion with hmac-secret (PRF)`. The result holds no PRF output.

## F. FIDO beside the second interface

Covered on macOS by parts B, D and E. Also repeat `$P check` and one webauthn.io
sign-in on Windows if a machine is at hand (fido-link-81j.32).

## G. ROM download window, stage 1 (fido-link-931.7)

Runbook stage 1 of the
[finding](../.research/findings/2026-12-31-rom-download-window.md). **No
eFuses.** Its command syntax is unverified.

The runbook says to use a spare, marked ESP32-S3 Mini, never the dongle in use.
This part ends in a full erase. Run it on the dongle only if the owner agrees and
the dongle holds nothing but the throwaway pairing from part B.

1. On a board running the development build: `cd dongle && tools/flash.sh --release`.
   On any other board, enter download mode and add the port. Press RESET if the
   FIDO device does not appear.
2. `ble-peer pair` (BOOT), so there is a record to find.
3. Run a host loop that waits for the `303a:1001` port and at once runs the
   command below. The repository has no such script; write it for the session.
   The `0x9000` offset is espflash's default and unverified: read it from the
   flash output's partition table.

   ```sh
   esptool --chip esp32s3 --port PORT --before usb-reset read-flash 0x9000 0x2000 dump.bin
   ```

4. Plug in at least 20 times, and separately press RESET at least 20 times.
5. Any dump holding the record confirms the hole. No hit does not disprove it.
6. Delete `dump.bin`, then `espflash erase-flash --port PORT` with the board in
   download mode.

## H. Release flash and pair again

With the board in download mode (BOOT + RESET, or as left by part G):

```sh
cd dongle
tools/flash.sh --release /dev/cu.usbmodem1101
```

A board still running the development build can instead take
`tools/flash.sh --release` with no port. Press RESET if the FIDO device does not
appear. Then, **pairing again** because a record made under a development build
may have been read:

```sh
cd ../ble-peer
./target/debug/ble-peer pair     # press BOOT when asked
./target/debug/ble-peer serve    # terminal 1
./target/debug/ble-peer check    # terminal 2
```

Expect every line `PASS` and no console port. Open the companion page once: the
vendor interface is in release builds too.

This pairing is with the test tool. Pair the key unit over it when its board
arrives (`key-unit/README.md`, part D).
