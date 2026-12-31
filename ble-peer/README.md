# BLE test peer (macOS)

Stands in for the key unit, to test the dongle with no key unit board.

- `pair`: pairs with the dongle over USB HID, as the key unit does. BOOT on the
  dongle must be pressed when it says so. The record goes to
  `~/.fido-link/ble-peer` (or `$BLE_PEER_PAIRING`).
- `serve`: the key unit over BLE, through the encrypted session, with a
  **software test key** (below).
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

## The test key

**Not a security key. Throwaway accounts only.** It approves every request
without a touch or a PIN, keeps its keys in memory and forgets them when `serve`
stops. It serves `webauthn.io` only; `--rp ID` (repeatable) adds a test site.
The browser cannot tell it from the real bridge, so stop `serve` when done.

It does `getInfo`, `makeCredential`, `getAssertion`, `getNextAssertion` and
`authenticatorSelection` (ES256, packed self attestation). It prints each
subcommand name and its status, never what a request holds.

| `serve` | `getInfo` offers |
|---|---|
| (nothing) | user presence only |
| `--uv` | `uv` (built-in user verification) |
| `--uv --with-pin` | `uv` and `clientPin`; every PIN is refused |

## webauthn.io through the dongle

Turn the key unit off: the dongle takes one link. `pair` **replaces** the
dongle's pairing, so pair the key unit again afterwards. Unplug other security
keys.

```sh
cargo build
./target/debug/ble-peer pair          # press BOOT on the dongle when asked
./target/debug/ble-peer serve         # leave running
./target/debug/ble-peer check         # second terminal; then use the browser
```

On https://webauthn.io pick "security key" in the browser's dialog, then Register
and Authenticate with a made-up user name. Without `--uv`, set User Verification
to Discouraged.

Which box browsers show (fido-link-81j.3): run `serve --uv`, then
`serve --uv --with-pin`, with User Verification set to Required.
`clientPIN/getPinUvAuthTokenUsingUvWithPermissions` means the browser used
built-in verification; `clientPIN/getPINRetries` or a PIN box means it chose the
PIN. **Type a made-up PIN**, never a real one: it is refused either way.
