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
| `--uv --uv-blocked` | as above, but built-in verification answers `UV_BLOCKED` |
| `--no-token` | `uv` without `pinUvAuthToken` and `FIDO_2_1`; verifies on `uv:true` |
| `--no-token --with-pin` | as above, and `clientPin`; every PIN is refused |
| `--prf` | also `hmac-secret`: PRF requests are logged, **no output returned** |

`--no-token` and `--no-token --with-pin` are profiles A and B of the
[PIN on key amendment](../.planning/decisions/2026-12-31-pin-on-key-amendment.md)
(section 7); `--uv` is C. Under A and B it plays the bridge in front of a key
with a PIN: it also verifies a discoverable registration that does not say
`uv:true`, and answers the `clientPIN` requests that would pass through, except
the ones for a token from built-in verification. `serve` marks a request that
says `uv:true` with `(uv:true)`.

## Settings page without a key unit

`serve` answers companion messages with made-up settings: approval and range
lock off, no WiFi, forgotten when it stops. `--companion` says what becomes of a
change that the key unit would ask about, 3 s after `Asking`:

| `--companion` | Answer |
|---|---|
| `allow` (default) | `Ok` |
| `deny` | `Denied` |
| `timeout` | `TimedOut`, after 30 s |
| `silent` | nothing, not even to `GetInfo` |

Turning approval or range lock off is always `NotAllowed`. The dongle needs
firmware with the vendor interface. Page: `npm run serve` in `../companion-web`,
then http://127.0.0.1:8000 in Chrome or Edge.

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
PIN. Under `--no-token` there is no token to ask for: `makeCredential (uv:true)`
or `getAssertion (uv:true)` means built-in verification. **Type a made-up PIN**, never a real one: it is refused either way.
Repeat with `--uv --with-pin --uv-blocked` to see whether the PIN box appears.

For a PRF request, run `serve --uv --prf`, register with a discoverable
credential, then in the browser's console on webauthn.io:

```js
await navigator.credentials.get({publicKey: {challenge: new Uint8Array(32),
  userVerification: "required",
  extensions: {prf: {eval: {first: new Uint8Array(32)}}}}})
```

`serve` should print `getAssertion with hmac-secret (PRF)`, after
`clientPIN/getKeyAgreement`. The result holds no PRF output. The same with
`--no-token --prf`.
