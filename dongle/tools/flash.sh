#!/usr/bin/env bash
# Build the dongle firmware and flash it (macOS).
#
#   tools/flash.sh [--release] [/dev/cu.xxx]
#   tools/flash.sh --features plaintext-link [/dev/cu.xxx]
#
# Without a port, the running development build hands USB to the flasher. With
# one, the board on it is flashed: already on serial/JTAG, or in download mode.
#
# The default is the development build. It lets software on the computer reach
# the flash, pairing record included, without BOOT: never pair it for real use.
#
#   --release    no console, so nothing on the computer can ask for the flasher.
#                The next flash then needs BOOT + RESET and a port.
#   --features   added to the development build; plaintext-link is the
#                unencrypted link (see README.md)
set -euo pipefail
cd "$(dirname "$0")/.."

gcc_bin=$(echo "$HOME"/.rustup/toolchains/esp-1.100/xtensa-esp-elf/*/xtensa-esp-elf/bin)
export PATH="$gcc_bin:$PATH"
features=dev
case ${1:-} in
--release)
    features=
    shift
    ;;
--features)
    features=dev,${2:?feature name}
    shift 2
    ;;
esac
# A mistyped or second option must not be taken for the port.
if [[ $# -gt 1 || ${1:-} == -* ]]; then
    echo "usage: tools/flash.sh [--release | --features NAME] [port]" >&2
    exit 2
fi
cargo build --release ${features:+--features "$features"}

ports() { ls /dev/cu.usbmodem* 2>/dev/null | sort || true; }

port=${1:-}
if [[ -z $port ]]; then
    console=$(ports | grep -m1 '/dev/cu\.usbmodemFL01' || true)
    if [[ -z $console ]]; then
        echo "No dongle console found. Hold BOOT, press RESET, release BOOT, and pass" >&2
        echo "the port that appears (espflash list-ports)." >&2
        exit 1
    fi
    before=$(ports)
    printf 'bootloader\n' >"$console"
    # Wait for the serial/JTAG port: the one that was not there before.
    for _ in $(seq 50); do
        sleep 0.2
        port=$(comm -13 <(echo "$before") <(ports) | grep -v usbmodemFL01 | head -1 || true)
        [[ -n $port ]] && break
    done
    if [[ -z $port ]]; then
        echo "The serial/JTAG port did not appear." >&2
        exit 1
    fi
    sleep 0.5
fi

espflash flash --non-interactive --chip esp32s3 --port "$port" \
    target/xtensa-esp32s3-none-elf/release/dongle

if [[ -z $features ]]; then
    echo "Release build flashed. If the FIDO device does not appear, press RESET."
    echo "A pairing made under a development build may have been read: pair again."
else
    echo "Development build flashed: do not give it a pairing you rely on."
fi
