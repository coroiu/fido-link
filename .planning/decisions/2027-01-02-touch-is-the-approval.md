# Touching the YubiKey is the approval

Status: Accepted (Andreas, 2027-01-02). Built in fido-link-931.37; run in host tests and the emulator only.

## Context
With approval on, a registration, sign-in or reset needed `ALLOW` on the key unit and then a touch on the YubiKey. Andreas: "Allow" should be touching the YubiKey, and the screen should only show deny, to reduce the number of presses.

## Decision
- With approval on, the request goes to the YubiKey as soon as the screen shows the operation and site. The only control is `DENY` (tap or side button).
- Nothing reaches the YubiKey before the control loop has drawn the screen.
- Denying answers the computer at once, sends `CTAPHID_CANCEL`, and drops whatever the YubiKey says afterwards. The same goes for the 30 s timeout and going out of range.
- A success that arrives after a denial is not passed on and is logged as `DONE: UNSENT`, not `DENIED`.
- U2F has no cancel: denied messages are answered "user presence needed" on the key unit for as long as they are repeated.
- The approval setting keeps its meaning: off means no screen. Confirming the computer's settings changes (3 s hold) and the menu holds are unchanged.

## Rationale
The touch is needed anyway, so it carries the consent. Holding the request until it is on screen keeps the rule that the YubiKey never asks for a touch the screen does not explain.

## Alternatives
- Keep `ALLOW` then touch: two presses for every sign-in.
- Pass a late success on after `DENY`: simpler, but the computer would get what the user had just refused.

## Consequences
- **Accepted tradeoff:** the YubiKey blinks without a tap on the key unit, so a touch meant for something else can approve a request the owner did not look at. The site on the screen is the check.
- The activity log can no longer say "allowed": it says what the YubiKey answered.
- A denial cannot undo a touch that came first. A registration or reset may then have happened on the YubiKey without the computer hearing of it.
