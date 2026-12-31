# Dongle

ESP32-S3 Mini firmware: the computer sees a FIDO HID device (usage page
`0xF1D0`, 64-byte reports), whose reports are relayed over BLE to the paired key
unit through an encrypted session (`bridge_core::tunnel`). Without a key unit
every request is answered with `CTAPHID_ERROR` (other), and so are requests left
unanswered when the link drops.

A second HID interface (usage page `0xFF4C`, 64-byte reports) carries the
companion page's settings messages to the key unit, in release builds too. With
`plaintext-link` it only answers that there is no key unit.

No eFuses are written, and none may be.

## Development and release builds

**A development build must not hold a real pairing.** Any software on the
computer can send `bootloader` to its console and then read or overwrite the
whole flash, the pairing record included, without BOOT being touched. With the
record it can stand in for the dongle or the key unit.

`tools/flash.sh` makes a development build. Before pairing with a key unit that
holds a real YubiKey:

```sh
tools/flash.sh --release
```

Then pair again: a record made under a development build may already have been
copied, and flashing the app keeps it.

A release build has no console and no command for the flasher. To reflash it,
hold BOOT, press RESET, release BOOT, and pass the port
(`tools/flash.sh [--release] /dev/cu.xxx`). Flashing a development build on top
keeps the record, so run `espflash erase-flash` first, or pair again after going
back to release.

What a release build does not protect: the record is unencrypted in flash, so
anyone holding the board can read it with BOOT + RESET. Not checked on hardware:
whether software can reset the chip into download mode during the moment at
power-up before the firmware takes the USB pins.

## Pairing

Over USB only (`bridge_core::pairing`): the key unit, or `../ble-peer pair`
standing in for it, asks, and nothing is stored unless **BOOT** is pressed after
the request. Press BOOT only when you are pairing. The record is kept
unencrypted in the first two sectors of the `nvs` partition; flashing the app
leaves it, `espflash erase-flash` removes it. A new pairing replaces the old
one and drops its connection.

To test without a key unit board, see `../ble-peer`, and for a full pass
`../.planning/dongle-test-sequence.md`.

## Plaintext link (development only)

**No pairing, no encryption:** anyone in range can be the key unit or read what
passes. Throwaway accounts only. The key unit and dongle must both be built
this way; no other build has a plaintext path.

```sh
tools/flash.sh --features plaintext-link
```

## Toolchain (once)

esp-hal 1.3.0 needs Rust 1.100. This adds a second toolchain next to `esp`:

```sh
espup install --name esp-1.100 --toolchain-version 1.100.0.0 --targets esp32s3 \
    --export-file ~/export-esp-1.100.sh
```

espup also repoints `~/.espup/esp-clang` to the new toolchain. To point it back:

```sh
ln -sfn ~/.rustup/toolchains/esp/xtensa-esp32-elf-clang/*/esp-clang/lib ~/.espup/esp-clang
```

## First flash

From this directory, the development build (add `--release` for the other). Find the board's port with `espflash list-ports` (USB ID
`303a:1001`); check that it is the dongle and not another board.

```sh
tools/flash.sh /dev/cu.usbmodem1101
```

The same by hand:

```sh
export PATH="$(echo ~/.rustup/toolchains/esp-1.100/xtensa-esp-elf/*/xtensa-esp-elf/bin):$PATH"
cargo build --release --features dev
espflash flash --chip esp32s3 --port /dev/cu.usbmodem1101 \
    target/xtensa-esp32s3-none-elf/release/dongle
```

If espflash cannot connect: hold BOOT, press RESET, release BOOT, and run it
again with the port that appears. Press RESET afterwards.

## Later flashes (development build)

```sh
tools/flash.sh
```

This sends `bootloader` to the console. The dongle restarts with USB back on the
built-in serial/JTAG controller for 120 s, and `espflash` flashes it from there.

A release build has no console: see above.

## Console (development build)

```sh
screen /dev/cu.usbmodemFL01*    # quit: Ctrl-A, K
```

Commands: `help`, `info`, `reset`, `bootloader`. Output lines start with `#`.
Up to 32 lines are held until the port is read; later ones are dropped.

A panic restarts the dongle and is logged on the next start. Three panics, each
within 10 s of starting, open the 120 s flash window instead. A hang is not
detected: use RESET.

## Check enumeration

```sh
ioreg -p IOUSB -l | grep -A12 "fido-link dongle"
hidutil list | grep -i 1209
```

## Tests

```sh
cargo +stable test --lib --features dev --target aarch64-apple-darwin
(cd ../bridge-core && cargo +stable test)
```
