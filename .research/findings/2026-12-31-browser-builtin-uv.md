# Do browsers use built-in UV when the key advertises it?

Date: 2026-12-31. Bead: fido-link-81j.3. **UNTESTED**: source and docs reading only, nothing run against the dongle.

## Answer

| Client (USB key) | `uv:true` + `pinUvAuthToken:true` + `clientPin:true` | Confidence |
|---|---|---|
| Chrome/Chromium, macOS and Linux | UV token (subcommand 0x06), no PIN box | source read |
| Firefox, Linux (and macOS where it falls back to authenticator-rs) | UV token, no PIN box | source read |
| Chrome and Firefox, Windows | Windows decides (webauthn.dll) | unknown, closed source |
| Safari, and Firefox on macOS 13.3+ | Apple decides (AuthenticationServices) | unknown; Yubico reports a PIN prompt |

## Chromium

`PINUVDispositionFor{MakeCredential,GetAssertion}` in `fido_device_authenticator.cc` picks the path; `AuthTokenRequester::ObtainPINUVAuthToken` tries internal UV before PIN whenever `pinUvAuthToken` and configured `uv` are both present.

| userVerification | makeCredential | getAssertion |
|---|---|---|
| required | UV token | UV token |
| preferred | UV token | UV token |
| discouraged | UV token if `clientPin` set, unless `makeCredUvNotRqd` or U2F fallback applies; discoverable or `alwaysUv` is upgraded to required | none (empty allow list or `alwaysUv`: UV token) |

- `clientPin` changes only the fallback. `uvRetries` 0 or `UV_BLOCKED` with a PIN set opens the **browser's PIN box**.
- Without `clientPin`, a discouraged makeCredential without `makeCredUvNotRqd` sends `uv:true` in the request and no token subcommand (`MakeCredentialInternal`).
- The UV token request accepts only success, `UV_INVALID` (retry), `OPERATION_DENIED` (abort) and `UV_BLOCKED`. Any other status is logged as ignored (`OnGetUVToken`), so the user gets no error from it.
- It calls getUVRetries before every UV token request.

## Firefox (authenticator-rs, branch `ctap2-2021`)

`get_pin_uv_auth_param` in `src/ctap2/mod.rs`: with `uv:true` and `pinUvAuthToken:true` it uses `getPinUvAuthTokenUsingUvWithPermissions`, else PIN.

- required and preferred behave the same: UV.
- discouraged: getAssertion skips; makeCredential skips only with `makeCredUvNotRqd` and a non-resident key. `alwaysUv` overrides both.
- `UV_BLOCKED` falls back to PIN. `UV_INVALID` is retried. Unlisted statuses end the request.
- `uv:true` in the request without a token is used only when `pinUvAuthToken` is not advertised.

Which backend runs (`dom/webauthn/WebAuthnService.{h,cpp}`): Windows uses `WinWebAuthnService`; macOS 13.3+ uses `MacOSWebAuthnService` when available; authenticator-rs is the rest, plus some macOS PRF (< 26.4) and AppID (< 14.5) requests.

## Safari / Apple

- `WebAuthenticatorCoordinatorProxy.mm` passes requests to `ASAuthorizationSecurityKey*` unless the AS preference is off. The CTAP behaviour below that is not public.
- Apple's API docs expose only `userVerificationPreference`; nothing found on built-in UV vs PIN for security keys.
- WebKit's own `CtapAuthenticator` (legacy path, not what Safari normally runs) never asks for a UV token: it sends `uv:true` in the request for required/preferred, and the legacy PIN token otherwise.
- Yubico (undated): "Browsers such as Firefox and Safari have limited CTAP 2.1 implementation. These browsers typically prompt to enter the PIN even when the YubiKey is not in `biometrics blocked` state."

## Windows / Microsoft

- The WebAuthn API takes `dwUserVerificationRequirement`; the docs found say nothing about how built-in UV vs PIN is chosen.
- KB5065789 and later: `preferred` can make Windows require setting a PIN; `discouraged` does not. This is about keys without a PIN, not about built-in UV.
- Yubico says the Bio works on Windows 11; that is not evidence for our getInfo.

## Compared with the PIN-on-key decision

The core idea holds for Chromium and authenticator-rs. Gaps in `.planning/decisions/2026-12-31-pin-on-key.md`:

1. **getKeyAgreement cannot be both.** The computer calls it before knowing what the bridge will see next, and uses the result for the UV token, but also for PIN fallback, PIN change and the `hmac-secret`/PRF extension, which the YubiKey must decrypt. If the bridge answers with its own key, "other requests pass through unchanged" is false for those: it must re-encrypt them (and redo `saltAuth`/`pinUvAuthParam`), or hide the feature.
   Correction (2026-12-31): this cannot work for `hmac-secret` output, which sits in the signed authenticator data. See `.planning/decisions/2026-12-31-pin-on-key-amendment.md`.
2. **`uv:true` without a token subcommand** must be handled: get a token from the YubiKey with the PIN, add `pinUvAuthParam`, drop `uv`. Sources: WebKit legacy path, Chromium case above.
3. **The PIN box can still appear.** Keeping `clientPin:true` allows fallback to it. Never answer `UV_BLOCKED` or `uvRetries` 0 for recoverable cases; or omit `clientPin` in PIN mode (not `false`, which means "no PIN set"), which removes the fallback. Omitting is untested.
4. **Status mapping.** Wrong PIN on the key: `UV_INVALID`. Deny/cancel: `OPERATION_DENIED`. Do not forward YubiKey PIN errors (`PIN_INVALID`, `PIN_BLOCKED`) as the UV token reply.
5. The bridge must answer getUVRetries and subcommand 0x06, and keep keepalives going while the user types.
6. Safari and Windows may show their own PIN box anyway. That PIN exchange then has to work in PIN mode (see 1).

## Dongle test (to turn this into evidence)

Software authenticator (fido-link-931.20) with `uv`, `pinUvAuthToken` and `clientPin`; log every CTAP command and option. Run required/preferred/discouraged, register and sign in, in Chrome, Safari and Firefox on macOS (Windows if available). Repeat with `clientPin` omitted, and once returning `UV_BLOCKED`. Include a PRF request.

## Sources

Read 2026-12-31: Chromium `2e1ddd3d`, authenticator-rs `57545a63`, Firefox `249bbe33`, WebKit `d17c0e5a` (heads that day).

- Chromium `device/fido/`: `fido_device_authenticator.cc`, `auth_token_requester.cc`, `make_credential_request_handler.cc`, `get_assertion_request_handler.cc`, `device_response_converter.cc`: https://chromium.googlesource.com/chromium/src/+/refs/heads/main/device/fido/
- authenticator-rs `src/ctap2/mod.rs`, `commands/make_credentials.rs`, `commands/get_assertion.rs`, `transport/mod.rs`: https://github.com/mozilla/authenticator-rs/tree/ctap2-2021
- Firefox `dom/webauthn/`: https://github.com/mozilla-firefox/firefox/tree/main/dom/webauthn
- WebKit `UIProcess/WebAuthentication/{Cocoa/WebAuthenticatorCoordinatorProxy.mm,fido/CtapAuthenticator.cpp}`, `WebCore/Modules/webauthn/fido/DeviceRequestConverter.cpp`: https://github.com/WebKit/WebKit
- https://developer.apple.com/documentation/authenticationservices/asauthorizationsecuritykeypublickeycredentialassertionrequest
- https://learn.microsoft.com/en-us/windows/win32/api/webauthn/ns-webauthn-webauthn_authenticator_make_credential_options
- https://support.microsoft.com/help/5073129
- https://docs.yubico.com/hardware/yubikey/yk-tech-manual/yk5-bio-specifics.html
