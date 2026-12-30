# Brief for the Fable subagent: design proposals

Fill every {{...}} before sending. Do not send TODOs.

## Goal
Produce one private review page proposing how {{PRODUCT_WORD}} should look,
for these surfaces: {{SURFACES}}. Follow the structure of the template page
at {{TEMPLATE_PATH}} (`template.html`) and of the reference artifact
{{REFERENCE_SLUG}} (read it with the artifacts read tool, in small chunks;
skip base64 blobs). Read today's mock/screenshots first: {{TODAY}}.

## Context
- Audience and density per surface: {{AUDIENCE_AND_DENSITY}}
- Constraints: {{CONSTRAINTS}} (WCAG AA minimum, no new build tooling)
- Owner taste examples: {{TASTE}}
- Forbidden names (never appear anywhere in the page): {{FORBIDDEN_NAMES}}
- Use obviously fake data (example.invalid, "Sample Co"). No real people or companies.

## Produce
1. Diagnosis of today, with evidence from the mock itself.
2. Principles (4-6), each testable.
3. Three genuinely distinct directions, drawn as real HTML/CSS with mock data
   on the key screens, scoped skins per direction (see template `.fr` frames,
   390 px phone and 1280 px desktop, zoomed to fit).
4. A recommendation, with why the others lose.
5. The language for the recommended direction: type, colour, spacing, motion
   as tokens, each text/background pair AA-checked (give the ratios), light and dark.
6. Today vs proposed side by side for EVERY screen, same data, labelled
   "Today" and "New". Dense views (tables, timelines, lists) at realistic
   volume.
7. Small-face variant if a device screen is in scope.
8. Cost and order of building it.
9. An honest section "What is not real / not verified": say plainly that
   nothing was rendered or tested in a browser by you if that is so, which
   numbers are invented, which contrasts were computed vs eyeballed.
10. Decisions the owner must make, each with your recommendation.

## Rules
- Density is decided per surface. For operator dashboards keep today's
  information design (columns, grouping, row height, timeline layout) unless
  you can give a measured readability reason. An airy editorial style on a
  dense screen is a failure; say if a direction trades readability.
- One external font stylesheet is allowed in the mock; note that production
  self-hosts it.
- Publish PRIVATE with the artifacts tools (`publish_version`; read the guide
  first). Do not share. Write no files in the repo.
- Before publishing, scan your HTML: every `figure[data-r]` has a renderer,
  no empty frames, no forbidden names.

## Report (max 12 lines)
Artifact link, the recommendation in 2 lines, the decisions, and what you
could not verify (blank frames, unrendered, invented data).
