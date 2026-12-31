# Dongle ROM download window

Beads fido-link-931.29, fido-link-931.7. Desk research only: no board touched, no
eFuse or flash command run. "Unverified" means not stated by a source below and
not measured.

## Answer

**Assume yes: host software can read the pairing record after a power-up or
RESET, without BOOT.** Every mechanism is documented or in the source; whether
the computer is fast enough to hit the window is **unverified**.

- At reset the USB Serial/JTAG controller is on the internal PHY by default [1].
- Its CDC-ACM port turns a DTR/RTS sequence into a reset into download mode, in
  hardware. No strapping pin, BOOT or firmware help is needed [1] (§33.3.2,
  tables 33.3-2 and 33.4-3). esptool calls this `--before usb-reset` [3].
- Download mode then stays until the next reset, so one hit is enough, and
  `esptool read-flash` reads any address [4].
- The record is plaintext in the `nvs` partition (`dongle/src/store.rs`,
  `dongle/README.md`).
- The same controller is also a JTAG adapter [1], [5]. Host software could halt
  the CPU in the window and read through JTAG instead of download mode
  (unverified in practice). Closing download mode alone is not enough.

### The window

It runs from reset through the ROM and second-stage bootloader until
`esp_hal::init`, which disconnects the controller from its pads (esp-hal 1.3.0,
`system/mod.rs` `disable_peripherals`; also noted in `dongle/src/dev.rs`).
Duration, and whether macOS enumerates the port and opens it in time:
**unverified**, measure it (stage 1 below).

- Firmware cannot close it: the ROM and bootloader run first. The S3 TRM
  register list shows no bit that disables the USB reset [1] (§33.5).
- Power-up, replug and RESET open it. Host software that can switch a hub port's
  power could cause one itself (unverified).
- A software reset probably does not: the OTG PHY selection is in the RTC domain
  and survives it (`dongle/src/dev.rs`; unverified for the release build).
- While the release firmware runs, USB is on OTG and the controller is off the
  pins: no download path from the computer.

## What closes it

Every eFuse is one-time: a burned bit cannot be cleared [1] (§5.2), [6].

| eFuse | Effect | Closes the window? |
|---|---|---|
| `DIS_USB_SERIAL_JTAG` | Disables the whole controller [1] | Yes: port, USB reset and USB JTAG (effect on the last two inferred) |
| `DIS_USB_SERIAL_JTAG_DOWNLOAD_MODE` | No download through the controller [1], [2] | Download only; JTAG needs `DIS_USB_JTAG` too |
| `DIS_USB_JTAG` | Takes JTAG off the USB controller [1] (table 8.5-1) | JTAG only. JTAG moves to the pins unless `DIS_PAD_JTAG` (`HARD_DIS_JTAG`) is also burned |
| `ENABLE_SECURITY_DOWNLOAD` | Download mode keeps write and erase; esptool lists no read [1], [4] | **No, not alone**: an attacker writes firmware that sends the record out. Needs secure boot |
| `DIS_DOWNLOAD_MODE` | No download mode at all, USB or UART [1], [7] | Download yes, JTAG no |
| `DIS_FORCE_DOWNLOAD` | Disables the software force-download register [1] (§8.2) | Do not rely on it: not stated to cover the USB reset |

Notes:

- TRM §8.2 says secure download mode allows reading, then says reading is not
  allowed. esptool [4] lists only `write-flash`, `erase-region` and
  `get-security-info`. Verify on the spare.
- After `ENABLE_SECURITY_DOWNLOAD`, espefuse can burn nothing more [6]: it goes
  last.
- Secure boot, flash encryption, JTAG and download-mode eFuses are burned
  together by ESP-IDF's workflows [6].

### The catch: USB reflashing

The download eFuses above that stop the controller also stop what
BOOT + RESET uses today. ROM USB-OTG download is the other USB path, but:

- By default the internal PHY belongs to Serial/JTAG, and DFU over OTG cannot
  use it [8]. The eFuse that moves it, `USB_PHY_SEL`, is one we never burn.
- Chips made before date code 2219 have OTG download disabled from the factory
  [2], [9].
- Secure boot, flash encryption or secure download mode disable the ROM's OTG
  stack or DFU [8].

So **plan on losing USB flashing over the board's socket**. What is left is UART0
(GPIO43 TX, GPIO44 RX) with a USB-UART adapter, which this project does not have,
or updates done by the firmware itself. Whether the ROM offers OTG download on
the internal PHY once Serial/JTAG is disabled is **unverified**.

## Flash encryption and the record

- It does not cover `nvs`: that partition cannot be marked encrypted [10].
- `store.rs` uses plain `read`/`write`. It would need its own partition flagged
  `encrypted` and `Flash::read_encrypted`/`write_encrypted`, which esp-hal 1.3.0
  has (untried).
- Secure boot and flash encryption are set up through the ESP-IDF second-stage
  bootloader [6], [10]. Whether that works with this esp-hal app and the current
  `espflash` image is **unverified**.

## Runbook draft (spare board only)

Not for running as is: command syntax is unverified (esptool v5 style).

Rules: a spare ESP32-S3 Mini, physically marked; never the dongle in use, never
the key unit. A throwaway pairing only. Andreas approves each burn. Read the
confirmation prompt; no `--do-not-confirm`. Never `USB_PHY_SEL`. Unplug every
other ESP32 and check the port before each command.

**Stage 0, read only.** Note the chip's date code and revision.

```sh
espefuse --chip esp32s3 --port PORT summary
```

Expect all eFuses in the table above to be 0.

**Stage 1, measure the window (no eFuses).**

1. `tools/flash.sh --release PORT`, then pair with `../ble-peer`.
2. Start a host loop that waits for the `303a:1001` port and at once runs the
   command below. Get the `nvs` offset from the partition table (0x9000 in
   espflash's default, unverified).

```sh
esptool --chip esp32s3 --port PORT --before usb-reset read-flash 0x9000 0x2000 dump.bin
```

3. Plug in, and separately press RESET, at least 20 times each.
4. Any dump holding the record confirms the hole. No hit does not disprove it: a
   purpose-built tool may be faster than esptool.
5. Delete `dump.bin`, and `espflash erase-flash`.

**Stage 2, prepare the way back.** Get a USB-UART adapter. Flash the spare once
through GPIO43/44 with BOOT + RESET. **Do not burn anything until this works.**

**Stage 3, close the window (irreversible).** Smallest step: one bit, no keys,
firmware unchanged.

```sh
espefuse --chip esp32s3 --port PORT burn-efuse DIS_USB_SERIAL_JTAG 1
```

Then check:

- Release firmware still enumerates as a FIDO key and relays.
- Stage 1 loop: no `303a:1001` port ever appears.
- BOOT + RESET: record what appears on USB, and whether anything can flash it.
- Reflash over UART works.

Lost for good on that board: USB console, `bootloader` handover in the
development build (`dev.rs` `flash_window`), USB JTAG.

This stops software on the computer only. Someone holding the board can still
read the record over UART with BOOT.

**Stage 4, full hardening (fido-link-931.7, not drafted).** Secure boot v2, flash
encryption in release mode, pad JTAG off, then secure or disabled download mode,
in the ESP-IDF order [6]. First: the encrypted record partition, the bootloader
question above and an update path. Burn over UART if stage 3 came first.

## Recommendation

Run stage 1 on a spare before pairing a real YubiKey: it costs nothing
irreversible. Whether or not it hits, treat the window as open until
`DIS_USB_SERIAL_JTAG` is burned on the real dongle, and decide that together with
the UART adapter.

## Sources

1. [ESP32-S3 Technical Reference Manual v1.8](https://www.espressif.com/sites/default/files/documentation/esp32-s3_technical_reference_manual_en.pdf): ch. 5 eFuse, ch. 7 reset sources, ch. 8 boot control, ch. 33 USB Serial/JTAG
2. [Advisory AR2022-004, download over USB](https://www.espressif.com/sites/default/files/advisory_downloads/AR2022-004%20Security%20Advisory%20for%20USB_OTG%20%26%20USB_Serial_JTAG%20Download%20Functions%20of%20ESP32-S3%20Series%20Products%20EN.pdf)
3. [esptool advanced options](https://docs.espressif.com/projects/esptool/en/latest/esp32s3/esptool/advanced-options.html)
4. [esptool basic commands](https://docs.espressif.com/projects/esptool/en/latest/esp32s3/esptool/basic-commands.html)
5. [ESP-IDF USB Serial/JTAG console](https://docs.espressif.com/projects/esp-idf/en/stable/esp32s3/api-guides/usb-serial-jtag-console.html)
6. [ESP-IDF security enablement workflows](https://docs.espressif.com/projects/esp-idf/en/stable/esp32s3/security/security-features-enablement-workflows.html)
7. [ESP-IDF security overview](https://docs.espressif.com/projects/esp-idf/en/stable/esp32s3/security/security.html)
8. [ESP-IDF DFU](https://docs.espressif.com/projects/esp-idf/en/stable/esp32s3/api-guides/dfu.html)
9. [Errata USBOTG-4289](https://docs.espressif.com/projects/esp-chip-errata/en/latest/esp32s3/03-errata-description/esp32s3/usb-otg-download-func-bug.html)
10. [ESP-IDF flash encryption](https://docs.espressif.com/projects/esp-idf/en/stable/esp32s3/security/flash-encryption.html)
