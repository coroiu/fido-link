# 5V dead-man switch: feed the PMU watchdog while 5V is on

Status: Accepted (Andreas, 2026-12-31). Proposed by Ada (fido-link-931.23); USB heartbeats built in fido-link-931.27, the PMU watchdog in fido-link-931.24. Nothing here has run on hardware.

## Context
5V on the port must not outlive the firmware's control of it: the PMU's bus pin is USB-C VBUS, with no switch between them. Today the SY6970 watchdog is disabled, which leaves three gaps:

1. ESP32 stopped or in download mode: 5V stays on indefinitely.
2. I2C bus jammed (touch runs with 5V on during an approval): the switch-off cannot reach the PMU. The firmware retries and warns, but 5V stays on.
3. USB daemon or client task hung: the control loop never hears that the device is gone. The ESP task watchdog only watches the main task.

### Register facts
Sources: SY6970 datasheet Rev 0.1 (in LilyGO's repo, `datasheet/`), BQ25896 datasheet (TI), LilyGO schematic `T-Display-Pro.pdf`.

| Fact | Source |
|---|---|
| REG07[5:4]: 00 off, 01 40 s (power-on default), 10 80 s, 11 160 s | SY6970 |
| REG03 bit 6 `WD_RST`: write 1 to feed, returns to 0 | SY6970 |
| REG03 bit 5 `OTG_CONFIG`, default 0 | SY6970 |
| On expiry "the device gets back to the default mode" | SY6970 |
| **Which registers expiry resets: not stated for the SY6970** | - |
| Expiry resets all registers except IINLIM, VINDPM, VINDPM_OS and the BATFET bits; `OTG_CONFIG` is marked reset by watchdog | BQ25896 only |
| Timer tolerance: only the 160 s setting is specified, 100 s minimum, no maximum | both |
| Boost needs `OTG_CONFIG` and the OTG pin high. The pin is pulled up to SYS, not on a GPIO: I2C is the only control | SY6970, schematic |
| `/QON` is not connected, so there is no hardware reset of the PMU | schematic |
| After a reset the charge current is 2048 mA, not our 256 mA. The ILIM resistor (680R) caps the input near 0.53 A | SY6970, schematic |

So "expiry switches 5V off" is a strong inference (default mode, default 0, the BQ25896 table), not a documented SY6970 guarantee.

If the 40 s setting has the same tolerance as 160 s, it can expire after 25 s (inference).

## Decision
Feed it, but **only while 5V is on**. Three layers, each watching the one before:

| Layer | Watches | Limit | Action |
|---|---|---|---|
| Control loop | heartbeats of the USB daemon and client tasks | 15 s | 5V off, then restart |
| ESP task watchdog (exists) | control loop | 10 s | reset; boot switches 5V off |
| SY6970 watchdog | all of the above, and the I2C bus | 40 s nominal | PMU clears `OTG_CONFIG` itself |

Rules:

1. **Arm before 5V.** Set REG07[5:4]=01 and read it back. No match: refuse 5V. The write that sets `OTG_CONFIG` also sets `WD_RST`.
2. **Disarm only after 5V is confirmed off.** Never write REG07 while `OTG_CONFIG` may be set. `init` does the opposite today (watchdog off first), which would remove the protection on a bus that then fails. New order: 5V and charging off, confirm, disarm, set limits, charging on.
3. **Feed from one place:** the control loop's 1 s health check, after `check_boost` passes, with 5V meant to be on, both USB heartbeats fresh and no restart due. Not from a timer or a separate task, which would keep feeding while the loop is dead.
4. **Stop feeding once a switch-off has been attempted.** If it cannot be confirmed, the PMU finishes the job.
5. **Feeding never switches 5V on.** If the register reads `OTG_CONFIG` clear, it is an error, not a write.
6. **A failed `check_boost` means the PMU may have reset itself:** treat its limits as lost, keep charging off, run `init` again.

Heartbeats: each USB task stores the uptime on every pass, as `dev_net` does. The daemon waits 1 s instead of `BLOCK`, and beats only when the call returned `ESP_OK` or `ESP_ERR_TIMEOUT`. 15 s is above the 10 s the control loop itself may stall: the client legitimately blocks on the event queue meanwhile.

## Rationale
- It is the only layer that works with the ESP32 stopped or the bus jammed. Both need the PMU to act alone.
- Off with 5V off, the timer cannot reset the 256 mA charge limit while a cable is in, e.g. during flashing. It also needs no wake-ups once the board sleeps.
- The control loop already restarts for a stuck network task, with 5V confirmed off first. The USB tasks reuse that path, so the decision runs in `key-unit-logic` and the emulator.

## Alternatives
- **Keep it disabled, document it.** No work, but gaps 1 and 2 stay, and the README's care with cables is the only protection.
- **Feed always.** Simpler, but every flashing session over 40 s with a cable in returns the charger to 2048 mA (about 0.5 A in practice, above 1C for the listed 470 mAh).
- **USB tasks on the ESP task watchdog.** Less code, but it resets by panic, without switching 5V off first, and cannot be tested on the host.
- **Restart only the USB tasks.** The host library cannot be trusted after a hang; a restart is the honest recovery.

## Consequences
- 5V can stay on for up to about 40 s after the ESP32 stops (no specified maximum), so **the rule stays: connect a computer only at `5V off` or a measured 0 V.**
- After an expiry with the ESP32 still stopped, a cable charges at the PMU's defaults until the firmware runs again.
- One more read and write per second on the bus while 5V is on.
- **Not covered:** a USB library that keeps running but misses a removal. The heartbeats stay fresh and 5V stays on. The PMU cannot help: it does not measure boost current. The 2-minute idle limit on 5V (fido-link-931.31) only narrows this: every report from the computer restarts its time, so it switches 5V off only once the computer has been quiet too.

## Implementation plan (Ruby)
One bead; steps 1-3 are host-tested, step 4 is build-only.

1. **`key-unit-logic/src/sy6970.rs`**
   - `arm` (private, from `enable_5v`), `feed()`, disarm inside `disable_5v` after the read-back, new `init` order, new error `WatchdogNotSet`.
   - Mask `WD_RST` out of every REG03 write except the feed and the boost start.
   - If disarming fails after 5V is confirmed off: `maybe_on` false, `configured` false, so the existing 1 s retry runs `init`.
2. **`key-unit-logic/src/app.rs`**
   - `Platform::usb_beat() -> Option<Duration>`: the older of the two beats, `None` until the host has started.
   - After `handle_usb`: stale means `last_error` and `reboot = Some("USB stuck: restarting")`. `restart` already switches 5V off and waits for confirmation.
   - Feed in the health check. A failed feed is handled like a failed `check_boost`.
3. **`emulator/src/sim.rs`**: the fake PMU gets the 40 s timer on the virtual clock (expiry restores power-on values) and a "USB stuck" switch, like `net_stuck`.
4. **`key-unit/src/usb_host.rs`, `main.rs`**: beats, the daemon's 1 s wait, `usb_beat`.
5. **Docs with the code:** README safety text, known gaps and checklist (step 6 says "watchdog really disabled"). `CLAUDE.md` and `rust-supervisor.md` both say to disable the watchdog: change those too.

Host tests, with a fake PMU that has a clock:

- 5V refused if the watchdog setting does not read back.
- The fake sees `OTG_CONFIG` set only while armed, and REG07 cleared only while `OTG_CONFIG` is clear. Assert it inside the fake, so that every test checks it.
- Fed each second: on after 10 minutes. Not fed: off after 40 s.
- Bus dies with 5V on: the fake switches off by itself, and `maybe_on` stays true until the bus is back and `init` has run.
- A failed switch-off is never followed by a feed.
- Feeding after an expiry returns an error and leaves 5V off.
- After an expiry charging stays off until the limits are set again.
- Emulator: USB stuck gives 5V off, then a restart; with 5V stuck on, no restart and no feed. A control loop stalled for 9 s does not count as USB stuck.

## Only hardware can confirm
Nothing in the port but a meter, unless noted.

1. **Expiry clears the boost.** 5V on, then hold BOOT and press RESET (download mode, nothing feeds). VBUS must fall to 0 V. Note the time; expect 25 to 40 s. **If it stays on, this layer does not work:** keep the README rule and reopen this ADR.
2. **Feeding holds it.** 5V on with a YubiKey for 10 minutes without a drop.
3. **A jammed bus.** 5V on, short SDA to ground (open-drain bus with 4.7k pull-ups; a series resistor would not pull it low enough): VBUS falls without the ESP32's help, and the screen says `5V MAY BE ON` until the short is removed.
4. **Registers after an expiry.** The firmware logs REG03, REG04, REG07 and REG0C (`PMU registers:`) before it sets the PMU up again, once the bus answers: confirms the reset list and the fault bit.
5. **Heartbeats** stay fresh through plugging, unplugging and a long sign-in, with no false restart.

A real hang of a USB task cannot be provoked on demand: test it with a debug build that parks each task in turn.
