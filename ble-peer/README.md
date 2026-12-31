# BLE test peer (macOS)

Tests the dongle's BLE relay with no key unit board.

- `serve`: plays the key unit over BLE. It is a fake authenticator: `INIT` and
  `PING` work, other commands are refused, half a message times out. It does
  **not** register or sign in anywhere.
- `check`: plays the computer. It talks to the dongle's FIDO HID interface and
  prints PASS or FAIL.

The dongle must run the `plaintext-link` build (`../dongle/README.md`). The
terminal needs Bluetooth permission (System Settings, Privacy & Security).

```sh
cargo build
./target/debug/ble-peer check no-key     # nothing serving: INIT is refused

./target/debug/ble-peer serve            # terminal 1
./target/debug/ble-peer check            # terminal 2: INIT, PING, errors

./target/debug/ble-peer serve --silent   # then: check silent
./target/debug/ble-peer serve --drop     # then: check drop (link lost mid-request)
./target/debug/ble-peer serve --late     # then: check late (reply after reconnect)
```

`serve --late` misbehaves only once: restart it before each `check late`.

Only one `serve` at a time; stop it with Ctrl-C and give the dongle a few
seconds to advertise again.

`check` asks for the fake key's version in the `INIT` reply, so it fails against
a dongle that answers on its own.

```sh
cargo test
```
