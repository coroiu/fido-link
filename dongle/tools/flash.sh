#!/usr/bin/env bash
# Build the development firmware and flash it without touching the board (macOS).
#
#   tools/flash.sh                 the running firmware hands USB to the flasher
#   tools/flash.sh /dev/cu.xxx     flash a board already on serial/JTAG or in
#                                  download mode (first flash)
#   tools/flash.sh --features plaintext-link [/dev/cu.xxx]
#                                  with the unencrypted BLE link (see README.md)
set -euo pipefail
cd "$(dirname "$0")/.."

gcc_bin=$(echo "$HOME"/.rustup/toolchains/esp-1.100/xtensa-esp-elf/*/xtensa-esp-elf/bin)
export PATH="$gcc_bin:$PATH"
features=dev
if [[ ${1:-} == --features ]]; then
    features=dev,${2:?feature name}
    shift 2
fi
cargo build --release --features "$features"

ports() { ls /dev/cu.usbmodem* 2>/dev/null | sort || true; }

port=${1:-}
if [[ -z $port ]]; then
    console=$(ports | grep -m1 '/dev/cu\.usbmodemFL01' || true)
    if [[ -z $console ]]; then
        echo "No dongle console found. Pass the serial/JTAG port, see README.md." >&2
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
