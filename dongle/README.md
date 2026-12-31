# Dongle

ESP32-S3 Mini firmware: the computer sees a FIDO HID device (usage page
`0xF1D0`, 64-byte reports). On its own it answers `CTAPHID_INIT` and `PING` and
refuses other commands. With `plaintext-link` it relays raw reports to the key
unit instead.

No eFuses are written, and none may be.

## BLE test link (development only)

**No pairing, no encryption:** anyone in range can be the key unit or read what
passes. Throwaway accounts only. Without the feature there is no radio code.

```sh
tools/flash.sh --features plaintext-link                        # running dev build
tools/flash.sh --features plaintext-link /dev/cu.usbmodem1101   # serial/JTAG port
```

The dongle advertises as `fido-link dongle`. While no key unit is connected it
answers every request with `CTAPHID_ERROR` (other), and it does the same for
requests left unanswered when the link drops. To test it without a key unit
board, see `../ble-peer`.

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

From this directory. Find the board's port with `espflash list-ports` (USB ID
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

A release build (no `--features dev`) has no console: reflash with BOOT + RESET.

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
