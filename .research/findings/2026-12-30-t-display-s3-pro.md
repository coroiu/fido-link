# Key unit hardware: LilyGO T-Display-S3-Pro

Replaces the T-Embed CC1101 facts in the project handoff. Checked 2026-12-30. Nothing run on hardware.

Sources: https://github.com/Xinyuan-LilyGO/T-Display-S3-Pro (README, examples/USB_HID_Example, examples/CameraShield, schematic/T-Display-Pro.pdf dated 10/11/2023).

## Hardware
- ESP32-S3R8, 16 MB flash, 8 MB OPI PSRAM. Listed battery: 470 mAh, ACHL 1.2 mm connector.
- PMU SY6970, I2C 0x6A, SDA GPIO5, SCL GPIO6 (bus shared with touch and light sensor).
- Schematic: PMU bus pin = USB-C VBUS, no switch or diode. D-/D+ = GPIO19/20 via 22R. CC1 and CC2 have 5.1K to ground (device-side resistors).
- Light sensor LTR-553ALS-01, I2C 0x23, interrupt GPIO21 (LilyGO `examples/LTR553ALS_Sensor`; registers from Lite-On DS86-2014-0007, shipped as `datasheet/C492375.PDF.pdf`). Added 2026-12-31.
- Buttons: GPIO0 (BOOT), GPIO12, GPIO16. 12 and 16 are candidates for deep-sleep wake.
- Display ST7796U 480x222: CS 39, RST 47, DC 9, backlight 48, MISO 8, MOSI 17, SCK 18. Touch CST226SE, reset GPIO13.
- UART on a QWIIC connector: GPIO43/44.

## 5V output
- Enable with XPowersLib `enableOTG()`. LilyGO's USB_HID_Example runs a USB-A mouse through a C-to-A adapter.
- Only works with no USB input. LilyGO says: switch off, unplug USB, switch on (needs a battery).
- README rating: 0.5 to 1 A.
- Inference: because of the CC resistors the port is not a compliant USB-C source, but VBUS is driven regardless of CC.

## Not verified
- A YubiKey on this board.
- SY6970 watchdog behaviour (assumed BQ25896-like: disable it). Superseded: the watchdog now runs while 5V is on, see [the decision](../../.planning/decisions/2026-12-31-5v-dead-man-switch.md).
- Sleep current.
- Board revision (V1.0 and V1.1 differ in backlight control).
