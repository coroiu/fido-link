# Key unit screen

## Context
Pixel art UI mocks for the T-Display-S3-Pro (`.planning/design/`).

## Decision
- Portrait (222x480), drawn on a 74x160 grid at 3x.
- Computer at the top, key at the bottom; the radio link is drawn as rings.
- Status text is portrait too.
- Idle shows a dot moving between the two; pairing shows a cable, and two keys circling while they are swapped (`Pairing.dc.html`).

## Rationale
Andreas picked it from the mocks. Portrait gives the signal more room.

## Alternatives
Landscape; bouncing dot; sine wave.

## Consequences
About 18 small art characters and 21 status text characters per line. Which way up the board sits is unchecked until it arrives.
