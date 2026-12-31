# Research findings index

One finding per file, `YYYY-MM-DD-topic.md`. Add a line here per file.

- [2026-12-30 Project handoff](2026-12-30-project-handoff.md): goal, requirements, hardware facts, references, pairing, work order
- [2026-12-30 T-Display-S3-Pro](2026-12-30-t-display-s3-pro.md): key unit hardware, replaces the handoff's T-Embed facts
- [2026-12-31 Virtual FIDO HID](2026-12-31-virtual-fido-hid.md): host app instead of dongle; feasible per OS, gated by Apple entitlement and Windows driver signing; keep the dongle
- [2026-12-31 ROM download window](2026-12-31-rom-download-window.md): assume host software can read the dongle pairing record at power-up/RESET; closing it is irreversible and costs USB flashing; spare-board runbook draft
- [2026-12-31 Browser built-in UV](2026-12-31-browser-builtin-uv.md): UNTESTED; Chromium and authenticator-rs prefer UV token over PIN box, Apple and Windows unknown; getKeyAgreement and uv:true gaps in the PIN-on-key decision
