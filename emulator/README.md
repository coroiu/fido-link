# Emulator

The key unit's UI on the desktop (macOS). The control loop, PMU driver, screens
and drawing are the firmware's own (`../key-unit-logic`). The PMU registers, USB
host, buttons, panel, WiFi, stored setting and OTA state are fakes, so nothing here
says anything about the hardware. The menu's CODES row is there only here: its fake smart card has four OATH accounts,
and the firmware cannot reach a real one yet. The fake YubiKey answers `CTAPHID_INIT` and, for
the YubiKey menu, is `bridge-core`'s test authenticator (`../fake-yubikey`): PIN
`1234`, passkeys for webauthn.io and github.com. The panel is shown in pixels (222x480), not in physical size.

## Window

```sh
cargo run --release              # add `-- --double` for twice the size
```

| Input | Meaning |
|---|---|
| mouse | touch |
| `1`, `2` | the side button, either end (GPIO12, GPIO16), held while the key is |
| `3` | BOOT button (GPIO0); hold 3 s to toggle developer mode |
| `U` | an update arrives over WiFi |
| `N` | network task stuck |
| `C` | cable powering the USB-C port |
| `Y` | YubiKey in the port (in at start) |
| `T` | touch the YubiKey (for a reset) |
| `M` | YubiKey stops answering requests |
| `F` | 5V boost fault |
| `I` | PMU not answering |
| `S` | 5V stuck on |
| `W` | WiFi off / down / up |
| Up, Down | battery voltage |
| Left, Right | less, more light on the sensor |
| `R` | reset (the PMU keeps its registers) |
| `G`, `H` | the computer asks for a sign-in, a registration (answer on screen) |
| `P` | save `target/screenshot-N.png` |
| Esc | quit |

The window starts paired, and its YubiKey waits for `T` before it answers a
sign-in or registration: `1`, then `G`, then `T` to allow it or a click on
`DENY`.

The title bar shows the fake states and whether 5V is on. While 5V is off, a
click opens the menu, unless the screen shows a refusal or a 5V
fault, or a restart is due. The picture is dimmed by the brightness setting and
black once the screen has timed out; a click then only wakes it. Settings last
until the emulator is closed.

## Scripts

Time is simulated: scripts run at once and give the same pictures every time.

```sh
cargo run -q -- run -e 'press side; wait 500; shot target/on.png'
cargo run -q -- run my.script    # one command per line, # comments
cargo run -q -- run - <<'END'
press power
expect 5v on
print
shot target/on.png
END
```

| Command | Effect |
|---|---|
| `wait MS` | let time pass |
| `stall MS` | let time pass with the control loop held up |
| `tap X Y` | touch and release, in panel pixels, then 0.3 s for a new screen to settle |
| `drag X1 Y1 X2 Y2 [MS]` | swipe, 200 ms unless given |
| `down X Y`, `move X Y`, `up [X Y]` | a touch step by step |
| `press side\|power\|demo\|boot [MS]` | press a button; `power` (`gpio12`, also `side`) and `demo` (`gpio16`) are the two ends of the side button, `boot` is `gpio0` |
| `update` | an update has been installed over WiFi |
| `hold B`, `release B` | keep a button down |
| `set cable\|yubikey\|yubikey-mute\|boost-fault\|adc-fault\|i2c-dead\|stuck-on\|watchdog-dead\|net-stuck\|usb-stuck\|deinit-fault on\|off` | fake states; `watchdog-dead`: the PMU watchdog clears nothing |
| `expect sleep awake\|parking\|asleep` | deep sleep: 2 min after the screen goes dark |
| `set park-hang on\|off` | the link never finishes shutting down before sleep |
| `expect adc on\|off`, `expect light active\|standby` | the PMU's ADC, the light sensor |
| `set store-fault on\|off` | settings cannot be stored |
| `set pin DIGITS\|none`, `set retries N` | the fake YubiKey's PIN |
| `set touch on` | touch the YubiKey |
| `set time SECONDS\|none` | the Unix time the key unit started at, for codes; `none`: it has no time |
| `set password DIGITS\|none` | the fake OATH applet's password |
| `expect codes WORDS` | the code list contains these; a row is `label\|account\|note` |
| `set dongle on\|off` | the dongle in the port, in place of the YubiKey |
| `set dongle-button on\|off` | the dongle's BOOT button, for pairing |
| `expect pairing SCENE\|none`, `expect paired on\|off` | the pairing screen; both boards paired |
| `set paired on` | both boards paired, without the cable; takes effect at a `reset` |
| `set key-waits off` | a relayed registration, sign-in or reset succeeds at once; by default it waits for `set touch on` |
| `set signs-first on` | the touch beats the next `CANCEL`: the fake YubiKey signs all the same |
| `expect scene idle\|searching\|relaying\|touch\|done\|none` | the scene for what is really going on |
| `expect paired key\|dongle on\|off` | one board's record |
| `companion info`, `companion brightness PERCENT` (0 automatic), `companion screen-off SECONDS` | the settings page asks through the dongle's vendor interface; free, no question |
| `companion approval on`, `companion range-lock on`, `companion wifi NAME [PASSWORD]`, `companion wifi clear` | a question on the key unit: hold `down 111 333; wait 3400; up` to confirm, `tap 111 429` to deny |
| `companion approval off`, `companion range-lock off` | refused: only the menu switches them off |
| `expect companion ok\|asking\|denied\|timeout\|interrupted\|busy\|not-allowed\|bad-request\|unsupported\|store-failed\|no-key-unit\|nothing` | the oldest answer the page got, which is then dropped |
| `expect info WORDS` | the last `info` answer taken, such as `approval=on brightness=auto` |
| `past-dongle REQUEST`, `expect key-unit STATUS` | a request past the dongle's one-at-a-time rule; the key unit's latest answer |
| `set link-lags on\|off` | the link stays up for a while after the key unit pauses it for pairing |
| `touch-lost` | the finger is gone without being lifted |
| `expect question approval\|range-lock\|wifi NAME\|wifi-clear\|none` | the question on screen |
| `expect wifi NAME [PASSWORD]\|none` | the stored network; without a password, an open one |
| `expect stored N` | times the menu settings have been written |
| `set cbor-mute on\|off` | it takes `INIT` but answers nothing else |
| `computer` | the computer sends `CTAPHID_INIT` through the dongle and the relay |
| `computer register\|signin\|preflight SITE`, `computer reset`, `computer cancel` | CTAP2 requests from the computer; `preflight` is a silent one |
| `expect computer reply\|busy\|error\|denied\|timeout\|cancelled\|nothing` | the oldest report it got back, keepalives aside, which is then dropped |
| `expect keepalives` | it got keepalives since the last such line |
| `expect prompt register SITE\|signin SITE\|reset\|none` | the approval screen; `tap 111 430` denies, `set touch on` allows |
| `expect activity signin SITE OUTCOME / ...\|none` | the activity log, newest first; outcomes `succeeded`, `failed`, `denied`, `timeout`, `refused`, `cancelled`, `unsent` |
| `expect touch on\|off` | whether the touch controller would be out of reset |
| `expect bus clean` | 5V was never switched off with the touch controller on the bus |
| `expect relayed N` | relayed reports that reached the YubiKey |
| `expect pin DIGITS\|none`, `expect passkeys N` | what is on the fake YubiKey |
| `set signal DBM\|none`, `set link-fault on\|off` | the link, for the diagnostics screen and the range lock |
| `drop-link` | the link is lost and back before the next pass |
| `expect diag WORDS` | what the diagnostics screen says, showing or not |
| `expect bar WORDS` | the status bar says, showing or not, such as `battery=62 low=off charging=on dongle=Up dev=off` |
| `expect log LINE / LINE` | the diagnostics log contains these, newest first |
| `set light COUNTS`, `set light-fault on\|off` | the light sensor (starts at 4000) |
| `expect light quiet` | the light sensor was never touched with 5V on |
| `set battery MV`, `set wifi off\|down\|up` | `off` is a build without WiFi credentials; `up` at start |
| `reset` | restart the firmware |
| `shot PATH` | write the panel as PNG |
| `print` | time, 5V, session, screen kind and status text |
| `expect 5v\|dev on\|off`, `expect text WORDS` | fail unless true |
| `expect image confirmed\|installed\|trial`, `expect boots N` | same |
| `expect menu TITLE\|closed` | the menu screen showing |
| `expect backlight PERCENT` | 0 when the screen has timed out |

The script stops at the first failing command with a non-zero exit status.
Commands other than `shot`, `print` and `expect` let some simulated time pass.
`expect text` looks at the status texts even while the pixel art covers them.
`expect scene` is `none` while the screen is dark.

## Adding to the UI

Put screens and behaviour in `key-unit-logic` so the firmware gets them too.
Buttons arrive as levels through `app::Platform`, touches as
`input::Touch::{Down, Move, Up}` through `App::touch`; on the board they come
from the `cst226se` driver, which the emulator does not run.

Asleep, the panel is black, only the side button and RESET do anything (a button
boots the firmware afresh) and the dongle refuses the computer's requests.

The YubiKey menu switches 5V on for each job and off again, so that the touchscreen
never runs while 5V is on; the side button cancels a job. The PIN pad is digits only.
