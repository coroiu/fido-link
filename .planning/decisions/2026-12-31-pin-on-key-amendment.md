# PIN on key, amendment 1: verify inside the request, hand out no token

Status: Accepted (2027-01-01; proposed by Ada, 2026-12-31). Built: the `bridge-core` functions (`ctap2::pin_mode`) only. Amends [PIN on key](2026-12-31-pin-on-key.md). Beads fido-link-81j.4, fido-link-81j.3.

Browser behaviour below is read from source or the CTAP 2.1 specification, not run. The browser test (81j.3) picks the branch in section 7.

## Context

[The finding](../../.research/findings/2026-12-31-browser-builtin-uv.md) lists gaps in the accepted decision. Checking them turned up a harder one:

- The accepted design hands the computer a token, so the bridge must answer `getKeyAgreement` with its own key.
- The computer uses that same answer for `hmac-secret` (PRF). The YubiKey's `hmac-secret` output is encrypted to the shared secret **inside the authenticator data, which the YubiKey signs** (CTAP 2.1, hmac-secret extension). Re-encrypting it breaks the signature. The finding's "it must re-encrypt them" therefore works for PINs but not for `hmac-secret`.
- So a bridge that hands out tokens has to switch PRF off.

CTAP has an older form of built-in verification that avoids this: the computer puts `uv:true` in the request and asks for no token. Clients use it when `uv` is true and `pinUvAuthToken` is not offered:

| Client | `uv:true` in the request | Source |
|---|---|---|
| Chromium | yes, before any PIN box | `PINUVDispositionFor*`: `uv_configured && !CanGetUvToken()` |
| Firefox (authenticator-rs) | yes | `get_pin_uv_auth_param`, "CTAP 2.0 fallback" |
| WebKit legacy path | yes | `CtapAuthenticator.cpp`; not what Safari normally runs |
| Safari, Firefox on macOS 13.3+, Windows | unknown | closed |

## Decision

### 1. No token exchange with the computer

In PIN mode the key unit advertises `uv` without `pinUvAuthToken`. When a request needs verification it gets the PIN, gets a token from the YubiKey for that one request, adds `pinUvAuthParam` and sends the request on. The token never leaves the key unit.

This replaces "answers the PIN/token exchange itself … and hands it to the computer".

### 2. `getKeyAgreement` and the rest of `clientPIN` pass through unchanged

- The computer talks to the YubiKey's own key, so `hmac-secret`, and a PIN typed on the computer if it comes to that, stay encrypted end to end. The key unit decrypts nothing of the computer's.
- One interaction: a wrong PIN makes the YubiKey replace its agreement key (6.5.5.7.2). A PRF request held during a wrong entry then fails with the YubiKey's own error and has to be repeated. The right PIN is cached by then, so the repeat needs no PIN.

### 3. `getInfo` reply

Rewritten only if the YubiKey has `clientPin:true`, has no `uv` of its own and no forced PIN change. Otherwise, or if the reply does not parse, it passes unchanged and PIN mode is inactive for that YubiKey; the menu says so.

| Member | Change |
|---|---|
| options `uv` | add, `true` |
| options `pinUvAuthToken`, `credMgmt`, `credentialMgmtPreview`, `authnrCfg`, `setMinPINLength` | remove: they need a token the computer cannot get |
| options `clientPin` | **omit** (section 4) |
| versions | remove `FIDO_2_1`: section 9 requires `pinUvAuthToken` with it |
| `maxMsgSize` | minus 40, for the 38 bytes a request can grow by. If that falls below 1024, leave it and answer a request that no longer fits with `REQUEST_TOO_LARGE` |
| everything else, `pinUvAuthProtocols` and `extensions` included | byte for byte |

Cost of dropping `FIDO_2_1`: Chromium stops reporting that a credential is not discoverable, and its "touch to pick this key" becomes a dummy registration for `.dummy`, which the key unit would ask about. If the test shows trouble, repeat it with `FIDO_2_1` left in.

### 4. Omit `clientPin`

- The point of the mode is that the PIN is not typed on the computer. With `clientPin` there, Chromium answers a Deny by opening its PIN box.
- Absent, not `false`: `false` means "no PIN set".
- Cost while the mode is on: no PIN management from the computer (the key unit's menu has it), and a client that ignores `uv` cannot verify at all. Turning the mode off restores both.
- Section 7 keeps `clientPin` if a browser in daily use needs it.

### 5. Requests

For `makeCredential` and `getAssertion`, read from the whole message:

| Request | Key unit |
|---|---|
| has `pinUvAuthParam` (empty included) | as today; `uv` does not count beside it (6.1.2, 6.2.2) |
| `uv:true` | verify, then rewrite |
| `makeCredential`, no `uv`, and the YubiKey would refuse it: no `makeCredUvNotRqd`, or `rk:true` | verify, then rewrite; the specification allows verification that was not asked for |
| anything else | as today |

- **Rewrite**: drop `uv` (and `options` if now empty), add `pinUvAuthParam` over `clientDataHash` and the protocol, keys in canonical order. All else is copied byte for byte. Replies other than `getInfo` are never touched.
- **Token**: permission `mc` or `ga` only, bound to the request's RP ID, fetched after the user has answered, used once, wiped. A YubiKey without `pinUvAuthToken` gives a plain PIN token, which has neither limit; it stays in the key unit either way.
- **Screen**: with no cached PIN, the PIN pad shows operation and site, and typing the PIN is the approval. With a cached PIN the approval question is asked as the settings say. The YubiKey's touch is always needed.
- **While it waits**: `UPNEEDED` keepalives, 60 s, `CTAPHID_CANCEL` honoured; other requests get `CHANNEL_BUSY`.
- With approval off, requests skip reassembly today. In PIN mode they must not.
- The cache is also wiped when the mode is turned off, the range lock closes, the key unit sleeps, or a YubiKey menu job starts.

### 6. Status mapping

What the key unit itself answers to the held request:

| Case | Answer | Why |
|---|---|---|
| Wrong PIN, tries left | nothing yet: "wrong PIN, N left", ask again | the computer has no part in it |
| Wrong cached PIN | nothing: wipe, ask. Never resend the hash | each send costs a try |
| Deny | `OPERATION_DENIED` | ends it in Chromium without `clientPin` |
| The same `clientDataHash` again after a Deny | `USER_ACTION_TIMEOUT`, without asking | authenticator-rs resends at once on `OPERATION_DENIED`; this status ends it |
| 60 s without an answer | `USER_ACTION_TIMEOUT` | Chromium ignores it and keeps its dialog open |
| `CTAPHID_CANCEL` | `KEEPALIVE_CANCEL` | as today |
| Third wrong PIN in a row (`PIN_AUTH_BLOCKED`) | `OPERATION_DENIED`; screen: replug the YubiKey | |
| `PIN_BLOCKED`, `PIN_NOT_SET`, `PIN_POLICY_VIOLATION` | `OPERATION_DENIED`; screen says which | |
| Token exchange broke, no entropy | `OTHER` (0x7F) | |
| YubiKey unplugged | `CTAPHID_ERROR`, as today | |

- The key unit never originates `PUAT_REQUIRED`, `PIN_INVALID`, `PIN_AUTH_INVALID`, `PIN_BLOCKED`, `UV_INVALID` or `UV_BLOCKED`: clients answer those with a PIN box or a retry.
- What the YubiKey says to the rewritten request passes unchanged, errors included.
- If `clientPin` is kept (branch B), Deny is `USER_ACTION_TIMEOUT` instead, because `OPERATION_DENIED` opens Chromium's PIN box. Chromium's dialog then stays open until the user closes it.

### 7. Branches on the browser test

Three `getInfo` profiles to test:

| | `uv` | `clientPin` | `pinUvAuthToken` | `ble-peer serve` |
|---|---|---|---|---|
| **A** (proposed) | yes | – | – | needs a new `--no-token` |
| **B** | yes | yes | – | `--no-token --with-pin` |
| **C** (accepted ADR) | yes | – | yes | `--uv`, exists |

`--no-token` also leaves out `FIDO_2_1`. Per browser and profile, register and sign in with required, preferred and discouraged, plus one PRF request. Record: built-in UV, PIN box, or failure. The key unit cannot tell browsers apart, so one profile serves all.

"Needed" means a browser Andreas uses daily.

| Outcome | Then |
|---|---|
| 1. A verifies in every needed browser | Build A |
| 2. A fails in a needed browser, B uses built-in UV there | Build B |
| 3. A needed browser shows its PIN box under B, others use built-in UV | Build B. That browser keeps its PIN box, which works end to end (section 2); the menu text says so |
| 4. No needed browser verifies under A or B, but they do under C | Build C (below), PRF off. Ask Andreas first: it is the expensive one |
| 5. C works in one needed browser only, A or B in the rest | As 1-3. Do not build C for one browser |
| 6. Every needed browser shows a PIN box or fails under A, B and C | Do not build. Close 81j.4 with the evidence |
| 7. A browser rejects the `getInfo` of A or B outright | Repeat with `FIDO_2_1` left in, then read this table again |
| 8. Verification works but PRF fails under A or B | Build anyway; the menu says PRF does not work in PIN mode. Find out why first |
| 9. A browser loops or reopens its dialog after Deny | Same branch; change only the Deny status in section 6 |
| Windows or another browser not tested | Not a blocker: the mode is off by default. List it as untested |

**Branch C**, only if it comes to that: the key unit answers `getKeyAgreement` with its own key (new at each YubiKey power-up), `getUVRetries` with a constant above 0, and subcommand 0x06 for `mc` and `ga` with an RP ID (other permissions: `UNAUTHORIZED_PERMISSION`). It fetches the YubiKey's token **with the computer's protocol number**, as each protocol has its own token. It removes `hmac-secret` and `hmac-secret-mc` from `extensions`, omits `clientPin` and answers its other subcommands with `INVALID_SUBCOMMAND`. The 0x06 reply is only success or `OPERATION_DENIED`. `uv:true` without a token is handled as in A, so A's code is not wasted.

## Where the code goes

- `bridge-core`: a new module beside `ctap2::client`, pure functions on bytes: rewrite `getInfo`, "does this request need verification", rewrite the request with a `Token`. No I/O.
- `key-unit-logic`: the held request and its answers in `approval::Gate`; the PIN cache; the PIN screen.
- `KeyRelay` gets a state besides `held`: **lent**. The token exchange runs on the key unit's own channel while the computer's request stays owed. `hold` cannot be used: it drops what is owed and expects the YubiKey to be unpowered. Lend only when `sent` is empty.
- `key-unit`: a thread for the blocking `Client`, like `manage.rs`.
- Under A and B `Token::expose` has no user: remove it.

## Host tests

Nothing here needs a board.

**`bridge-core`**: extend `fake_authenticator` with `makeCredential`, `getAssertion`, `hmac-secret` and a new agreement key after a wrong PIN.

1. `getInfo` rewrite against replies of a CTAP 2.1 and a 2.1-preview YubiKey: exact bytes; canonical; untouched members identical. Unchanged for: no PIN set, own `uv`, forced PIN change, malformed.
2. Request rewrite: every row of section 5; protocols one and two; `options` dropped when empty; unknown members and extensions kept byte for byte; growth at most 38.
3. The fake accepts the rewritten request, sets the UV flag, and the signature verifies over the reply as passed on.
4. `hmac-secret` through the bridge decrypts with the computer's secret, and the output is the same as without PIN mode. This is the test that branch C cannot pass.
5. Token scope: `mc` or `ga` and the RP ID, checked on the fake; `getPinToken` on the preview key.
6. In `tests/fuzz.rs`: any request bytes in, never a panic; anything unreadable is refused, never passed on half rewritten.

**`key-unit-logic`** with `fake-yubikey`:

7. Every row of section 6. Also: no other status is ever originated, over random event orders.
8. A wrong cached hash is sent once; the retry counter on the fake drops by exactly one.
9. Deny, then the same `clientDataHash`: no question. Another hash after the pause: asks.
10. Cache: expiry at 5 minutes on the test clock and each wipe event. Afterwards the next request asks.
11. Lent: a second channel gets `CHANNEL_BUSY`, keepalives go on, `CANCEL` during the token exchange answers once, unplug and link loss leave nothing owed and nothing sent.
12. Approval off with PIN mode on: `uv:true` still verifies.
13. PIN mode off: existing relay and approval tests pass unmodified, and traffic is byte-identical.

**Whole path**: `full_path.rs` with PIN mode on, over the lossy radio: each request gets exactly one final answer.

**Client models**: small models of Chromium's and authenticator-rs's choice and retry rules (from the sources below) run against the key unit logic for allow, deny, timeout and wrong PIN. They must end, without a PIN box under A. They encode our reading of the sources, so they do not replace 81j.3.

**No secrets in logs**: capture `log` output during a PIN entry; no digit, coordinate, hash or token in it.

## Alternatives

- **Hand out tokens (accepted ADR, branch C)**: more interception, tokens on the computer, no PRF. Works only where clients insist on `pinUvAuthToken`.
- **Guess per `getKeyAgreement` whose key to return**: authenticator-rs takes one shared secret for verification and `hmac-secret`. Rejected.
- **`UV_BLOCKED` or `PUAT_REQUIRED` as a "type it on the computer" button**: it would help with PINs that contain letters, which the pad cannot enter. Not now.

## Consequences

- Smaller than the accepted design: no key pair and no decryption towards the computer.
- PRF keeps working. The computer never holds a token.
- Credential management and large-blob writes from the computer do not work while the mode is on.
- PINs with letters still cannot be entered (open in the roadmap). The mode is no use to someone with such a PIN.
- Unchanged: while the PIN is cached, anyone at the computer needs only a touch, plus the approval if that is on.

## Open for Andreas

1. Accept the change from "hand the token to the computer" to "verify inside the request"?
2. Which browsers do you use daily? That decides the branch. Assumed: Chrome and Safari on macOS.

## Order

1. `ble-peer --no-token` (before 81j.3; needs its own bead).
2. 81j.3 with profiles A, B and C. Record in the finding, pick the branch, accept or change this amendment.
3. `bridge-core` functions and tests 1-6.
4. Gate, cache, lent relay and screens in `key-unit-logic`, visible in the emulator; tests 7-13.
5. `key-unit` wiring; then a spare YubiKey on hardware.

## Sources

Read 2026-12-31, same revisions as the finding: Chromium `2e1ddd3d` `device/fido/{fido_device_authenticator,make_credential_request_handler,get_assertion_request_handler,device_response_converter}.cc`; authenticator-rs `57545a63` `src/ctap2/mod.rs`; WebKit `d17c0e5a` `CtapAuthenticator.cpp`; [CTAP 2.1 with errata, 2022-06-21](https://fidoalliance.org/specs/fido-v2.1-ps-20210615/fido-client-to-authenticator-protocol-v2.1-ps-errata-20220621.html).
