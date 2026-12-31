#!/bin/sh
# Build, flash and push the key unit firmware with the developer settings.
# WIFI_SSID, WIFI_PASS and optionally LOG_ADDR are read from the environment or
# from ~/.config/fido-link/dev.env (FEATURES adds cargo features); neither they nor the signing key belong in
# the repository.
set -eu

usage="usage: ./dev.sh build | flash | push HOST | status HOST | logs [PORT]"
here=$(cd "$(dirname "$0")" && pwd)
env_file=${FIDO_LINK_DEV_ENV:-$HOME/.config/fido-link/dev.env}

# From its own directory: cargo would otherwise apply this one's config and
# toolchain, which build for the board.
dev_push() {
    (cd "$here/../dev-push" && cargo run --quiet --release -- "$@")
}

# Fails rather than build an image that cannot take the next update.
build() {
    if [ -f "$env_file" ]; then
        set -a
        . "$env_file"
        set +a
    fi
    : "${WIFI_SSID:?set it in $env_file}" "${WIFI_PASS?set it in $env_file}"
    DEV_UPDATE_PUBKEY=$(dev_push pubkey)
    export WIFI_SSID WIFI_PASS DEV_UPDATE_PUBKEY
    case "${FEATURES:-}" in
        *plaintext-link*)
            cat >&2 <<'WARNING'
!!! WARNING: plaintext-link: the BLE link has NO pairing and NO encryption.
!!! Anyone in range can receive the requests meant for your YubiKey.
!!! Development only, throwaway accounts only.
WARNING
            ;;
    esac
    cd "$here"
    . "$HOME/export-esp.sh"
    cargo build --release ${FEATURES:+--features "$FEATURES"}
}

case "${1:-}" in
    build) build ;;
    flash)
        build
        cargo run --release ${FEATURES:+--features "$FEATURES"}
        ;;
    push)
        host=${2:?$usage}
        build
        image=$here/target/key-unit.bin
        espflash save-image --chip esp32s3 --flash-size 16mb \
            target/xtensa-esp32s3-espidf/release/key-unit "$image"
        dev_push push "$host" "$image"
        ;;
    status) dev_push status "${2:?$usage}" ;;
    logs) shift; dev_push logs "$@" ;;
    *)
        echo "$usage" >&2
        exit 1
        ;;
esac
