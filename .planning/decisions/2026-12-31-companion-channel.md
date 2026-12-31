# Companion channel: settings from a browser, through the dongle

Status: Accepted (2026-12-31; proposed by Ada). Slices 1 to 4 and 6 are built and the site is deployed; slice 5, the hardware check (81j.32), has not run. Bead fido-link-81j.18.

Andreas's decisions:

- No native companion (fido-link-81j.20, closed).
- The computer may never turn approval or range lock off.
- Build the flasher page too.
- Chrome and Edge only.
- One site for settings and flashing, hosted on GitHub Pages instead of served from `localhost`.
"Unverified" means neither read in a source nor measured.

## Context

- Asked for: a web companion over USB that helps flash everything and configures WiFi and settings; a native companion for site icons.
- Since then: icons are bundled in the firmware, TOTP codes are shelved, WiFi stays development-only.
- The computer is not trusted. Any program on it can open the dongle's USB interfaces, and any site the user grants WebHID access can too. The approval question exists because of that, so the channel must not become a way around it.
- Two jobs that share a page but no code path: settings go computer, dongle, key unit; flashing goes computer to one board in download mode.

## Decision

### 1. Interface: a second, vendor-defined HID interface on the dongle

- Usage page `0xFF4C`, usage `0x01`, 64-byte input and output reports, no report ID. After the FIDO interface, which keeps its number. In release builds too.
- The FIDO interface cannot carry it: WebHID blocks usage page `0xF1D0` ([blocklist](https://github.com/WICG/webhid/blob/main/blocklist.txt)).
- The two never mix. The vendor interface yields only companion frames, the FIDO interface only reports (and pairing, as now).
- Browsers: Chrome and Edge only. Firefox and Safari have no WebHID ([caniuse](https://caniuse.com/webhid)).
- Limits: with the development console the dongle uses 4 interfaces (embassy-usb's default maximum is 4) and 5 IN endpoints counting endpoint 0, which is all the S3 is believed to have. Nothing more fits in a development build. Both layouts allocate on the PC with the S3's figures in `esp-hal` (5 TX FIFOs, 256 words). Unverified on hardware.

### 2. Messages: CTAPHID framing, one request at a time

- Framing: the existing `Fragmenter` and `Reassembler`, on reserved channel `CONF` with vendor command `0x41`, as pairing does with `PAIR` and `0x40`. At most two reports (116 bytes).
- Content: version, 16-bit request ID chosen by the page, operation, body. The answer repeats the ID, so a late answer or another tab's is not mistaken for this one's.
- One request in flight; a second gets `Busy`.
- The dongle expires a request 5 s after forwarding it if nothing has come back, or 35 s after the key unit answers `Asking`. Nothing is sent to the page then; the next request is accepted.
- Answers: `Ok`, `Asking` (interim: look at the key unit), `Denied`, `TimedOut`, `Interrupted`, `Busy`, `NotAllowed`, `BadRequest`, `Unsupported`, `StoreFailed`. The dongle itself answers `NoKeyUnit` when the link is down or drops.
- No generic "write setting by name". Each operation is a type of its own, so a new setting is unreachable until someone decides its tier.

### 3. Radio: a new frame type in `bridge_core::wire`

- `Frame::Companion([u8; 64])`, type byte `0x82`. Same length as a report, so `MAX_FRAME_LEN`, the MTU and the write window stay as they are.
- Sealed by the same session. Not a report on a special channel: the relay, the approval gate and the idle count must never see it.
- Older firmware ignores unknown types (`tunnel::plaintext`), so mixed versions degrade to a timeout, which the page shows as "update the key unit". Keep that property.
- Reports go first: the dongle has a separate queue of 2 for companion frames, taken only when no report waits.
- Off in `plaintext-link` builds: there anyone in range could send it.

### 4. The key unit decides

All rules live in `key-unit-logic`. The dongle and the page are not trusted to enforce anything.

| Tier | What | Rule |
|---|---|---|
| Free | Versions, battery, link, current settings, whether WiFi is set. Set brightness and screen timeout | Only the choices the menu has. Stored only if changed, at most every 5 s (flash wear) |
| Confirm | Turn approval **on**, turn range lock **on**, set or clear WiFi | Question on the key unit, hold 3 s |
| Never | Turn approval or range lock **off**, developer mode, pairing, forget, 5V, PIN mode, PIN or anything on the YubiKey, update key, firmware, answering a question. Reading the activity log, site names or the WiFi network and password | `NotAllowed`; the page says where it is in the menu |

The question:

- Shows exactly what will be stored, from a copy taken when it was asked. A later request cannot change it. For WiFi: the network name, and `NO PASSWORD` if there is none. The password is never shown, logged or readable back.
- Looks different from a sign-in question, and is held instead of tapped, so that a reflex `ALLOW` cannot confirm it.
- A sign-in question always wins: the companion's ends with `Interrupted`. None is asked during a YubiKey job, pairing, an update trial or another question.
- 30 s limit. After a denial or timeout, further questions are refused for 30 s.
- Ends if the link drops.

Companion traffic is not use: it does not count for the 5V idle limit, does not light the screen (a question does) and does not delay sleep. A polling tab must not drain the battery. A sleeping key unit is `NoKeyUnit`: wake it with a button.

### 5. WiFi

- Network name and password move from build-time constants to NVS, with the build-time values as fallback. This also lets one image serve every board.
- Name 1 to 32, password empty or 8 to 63 characters, printable ASCII only: the screen must be able to show the name exactly.
- Used from the next start of developer mode, which is still switched on only at the key unit.
- A network built into the image is only the fallback. `WiFi set` in the answers means a **stored** one. `wifi_set` stores a network that takes precedence, name and password together. Clearing removes the stored one, so a built-in network applies again, and with nothing stored it is answered `Ok` without a question. The computer cannot remove a built-in network. Images from the flasher have none.
- Clearing removes the NVS entry; the bytes stay in flash until the partition is erased.
- `DEV_UPDATE_PUBKEY` stays build-time. Whoever sets it can install firmware.
- Stored unencrypted, like the pairing record, until fido-link-931.7. Forgetting the dongle erases it too, and does not write it back.

### 6. Flashing: Web Serial, separate from the channel

- A page on the same site as the settings, using Espressif's [esptool-js](https://github.com/espressif/esptool-js), for a board the user has put in download mode with BOOT + RESET. Chrome and Edge only.
- **No "restart into the flasher" command in release firmware.** It would let any program on the computer read the pairing record (see `dongle/README.md`).
- Writes the bootloader, partition table, app and (key unit) `otadata` as separate parts. **Never a merged image**: its padding covers `nvs` and would erase the pairing and settings.
- Both boards look the same on USB. Before writing, read the flash size and the partition table and refuse the wrong board. Never read `nvs`.
- Release builds only, with no dev features, and built without `WIFI_SSID`, `WIFI_PASS`, `LOG_ADDR` and `DEV_UPDATE_PUBKEY`: these are compiled in whenever they are set, in release builds too, and the served images are public.
- The page says to pair again after a development build.
- Key unit: before asking for the port, make the user confirm that the YubiKey is unplugged and the screen says `5V off`.
- It stops working for a board once fido-link-931.7 closes USB download, which is likely (`.research/findings/2026-12-31-rom-download-window.md`). Updates after that need signed updates by the firmware: part of 931.7, not of this channel.

### 7. The page

- Static files in `companion-web/`, plain JavaScript modules, no framework or build step. esptool-js is checked in at a fixed version; nothing loads from another site (`Content-Security-Policy`).
- One site, settings and flasher, hosted on GitHub Pages. Both browser APIs need a secure context, which HTTPS is.
- GitHub Pages sets no custom response headers, so the policy goes in a `<meta>` tag.
- The message format is written twice, in Rust and JavaScript. Test vectors generated by `bridge-core` are checked in and tested from both sides, so the two cannot drift apart unnoticed.

### 8. No native companion

Drop fido-link-81j.20. Every reason for it is gone or covered:

| Reason | Now |
|---|---|
| Site icons | Bundled; more are a small firmware change |
| Clock for TOTP | Shelved. If it returns, decide then: a clock set by the computer lets it ask for future codes |
| Settings, WiFi, flashing | The page |
| Replacing the dongle | A different product, see `.research/findings/2026-12-31-virtual-fido-hid.md` |

The vendor interface is open to a native program later, without firmware changes.

## Alternatives

- **Serving from `localhost` out of the repo.** Nothing public, but needs a checkout and a local server.
- **Serial port for settings.** Works in Firefox too, but takes two IN endpoints, which a development build does not have to spare.
- **The FIDO interface with another reserved channel.** Smallest firmware change, unreachable from a browser. Would force a native app.
- **WiFi or BLE from the browser straight to the key unit.** WiFi is development-only; Web Bluetooth would need a second way to authenticate.
- **Allow everything with a confirmation, switching approval off included.** Simpler to explain. But then one mistaken hold, prompted by the program it protects against, removes the protection. The menu is a few taps away.
- **`bridge-core` as WebAssembly in the page.** No second codec, but a build step and toolchain for about 100 lines.

## Consequences

- The repo and the Pages site are public, including the release firmware binaries the flasher serves.
- Whoever can push to the repo controls what the page does and what it flashes.
- WebHID and Web Serial permissions are per origin, and a `github.io` origin is shared by all of that account's project sites: any of them can use a device the user granted to this one. A custom domain would isolate it.
- A board flashed from the page has no update key, so it takes no firmware updates over WiFi.
- One more way in for untrusted input on both boards: the codec and the reassembly join the fuzz tests.
- Every new setting needs a tier in this table.
- The USB descriptor changes, so systems that cached the old one may need a replug. On Linux the vendor interface probably needs a udev rule (unverified).
- `1209:0001` is a test ID shared by others. The page also filters on the usage page; an ID of our own is needed before anyone else uses this.

## Plan

| # | Slice | Bead (fido-link-) | Needs | Hardware |
|---|---|---|---|---|
| 1 | `bridge-core`: `Frame::Companion`, message codec, the dongle's rule (one request, `NoKeyUnit`), test vectors, fuzzing. Both firmwares still build and ignore the frame. **Built** | 81j.27 | - | No |
| 2 | `key-unit-logic` and `emulator`: tiers, question, limits, not counted as use. Script steps for each tier. **Built** | 81j.28 | 1 | No |
| 3 | `companion-web`: settings page against a mock device, vectors tested in CI. **Built** | 81j.29 | 1 | No |
| 4 | Firmware wiring: vendor HID interface and queue on the dongle; frames, NVS WiFi on the key unit. **Built** | 81j.30 | 1, 2 | Build only |
| 5 | Check on hardware: FIDO still works beside the new interface on macOS and Windows, then each tier end to end | 81j.32 | 3, 4, fido-link-931.4, fido-link-931.5 | Dongle and key unit |
| 6 | Flasher page, a script that packs the images with a manifest, and the GitHub Pages deploy. **Built** | 81j.31 | 3 | Spare boards |

2 and 3 can run in parallel. 1, 2 and 4 are Ruby's. 3 and 6 are JavaScript, which no supervisor covers yet.

Slice 1 was done when:

- a companion frame survives the sealed tunnel in both directions and never comes out as a report;
- an unknown frame type is still ignored, by a test that names this ADR;
- every operation and answer has a vector, and malformed ones give `BadRequest`, never a panic;
- a link that drops with a request open gives exactly one `NoKeyUnit`, and a late answer is dropped;
- host tests pass and both firmwares build in CI.
