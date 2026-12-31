# BLE test peer (macOS)

Stands in for the key unit, to test the dongle with no key unit board.

- `pair`: pairs with the dongle over USB HID, as the key unit does. BOOT on the
  dongle must be pressed when it says so. The record goes to
  `~/.fido-link/ble-peer` (or `$BLE_PEER_PAIRING`).
- `serve`: the key unit over BLE, through the encrypted session. It is a fake
  authenticator: `INIT` and `PING` work, other commands are refused, half a
  message times out. It does **not** register or sign in anywhere.
- `check`: the computer. It talks to the dongle's FIDO HID interface and prints
  PASS or FAIL.

The terminal needs Bluetooth permission (System Settings, Privacy & Security).

```sh
cargo build
./target/debug/ble-peer check no-key     # nothing serving: INIT is refused
./target/debug/ble-peer pair --no-press  # leave BOOT alone: must be refused
./target/debug/ble-peer pair             # press BOOT when asked

./target/debug/ble-peer serve            # terminal 1
./target/debug/ble-peer check            # terminal 2: INIT, PING, errors

./target/debug/ble-peer serve --silent   # then: check silent
./target/debug/ble-peer serve --drop     # then: check drop (link lost mid-request)
./target/debug/ble-peer serve --late     # then: check late (reply after reconnect)

./target/debug/ble-peer serve --stranger  # unknown pairing: must get no answer
./target/debug/ble-peer serve --plaintext # then: check no-key (frames are ignored)
```

`serve --late` misbehaves only once: restart it before each `check late`.
`serve --plaintext` also serves a dongle built with `plaintext-link`.

Only one `serve` at a time; stop it with Ctrl-C and give the dongle a few
seconds to advertise again.

`check` asks for the fake key's version in the `INIT` reply.

```sh
cargo test
```
