---
name: design-proposals
description: Produce a private design-proposal review page (three visual directions, a recommendation, a design language, today-vs-proposed for every screen) by briefing a Fable subagent. Use when the user says "design proposals", "polish the UI", "make this look professional", "visual directions", "visual refresh", or asks how a mock or dashboard should look.
---

# design-proposals

Turns "this looks like a bring-up build" into a reviewable page: three real
HTML/CSS directions, one recommendation, a design language, and today beside
proposed for every screen. The design work is done by a **Fable subagent**;
you gather inputs, brief it, check the result, and carry the owner's decision
into beads. Files: `template.html` (page skeleton the agent follows),
`brief-template.md` (the prompt to fill in and hand over).

## 1. Gather inputs first (do not brief on guesses)

Ask the owner once, bundled, with defaults you propose:

- **Surfaces**: every screen or page family in scope (e.g. public setup flow,
  operator dashboard, device screen).
- **Audience** per surface: who, how often, on what device.
- **Density per surface**: airy (visited once, public) vs dense (operator,
  lives in it all day). Decide per surface, never globally.
- **Today**: the current mock or screenshots (paths or artifact slugs). No
  "today" means no proposal; capture it first.
- **Constraints**: accessibility target (AA), browsers, no new build tooling,
  fonts, brand words, what must not change.
- **Taste**: 1-3 examples the owner likes (a reference artifact, a site). The
  reference review page is the artifact slug the owner names (ask for it).
- **Product word**: the name users see (for example "Recorder").

## 2. Always spawn a Fable subagent

`Agent(model: "fable", subagent_type: "general-purpose", run_in_background: true)`
with `brief-template.md` filled in. Do not design it yourself, and do not
hand the brief over with TODO markers left in. The brief tells the agent to
read the reference artifact and today's mock, produce three distinct
directions on the key screens, recommend one, define the language with
AA-checked tokens (light and dark), show today vs proposed for every screen,
write an honest "what is not real / not verified" section, list decisions
with recommendations, publish **private**, write no repo files, and report in
at most 12 lines. Do not wait on it; carry on with other beads.

## 3. Lesson: density is not a style choice

An editorial, airy style that suits a once-visited public page can wreck a
dense operator dashboard (a device timeline became harder to read than
today's). So:

- Choose density per surface, in the brief.
- Keep the information design of dashboards from today (columns, grouping,
  row height, timeline layout) unless the agent gives a measured readability
  reason (contrast ratio, row count per screen, scan path).
- Timeline, table and list views are always shown side by side with today's,
  at real data volume, never a sparse hand-picked sample.
- Before any build bead is cut, ask the owner for feedback on the dense
  screens specifically. Visual polish on those is a later, separate bead.

## 4. When the agent returns

1. Open and skim the artifact (`read_artifact`, small chunks). The agent
   usually cannot render, so check for **blank mockup frames**: every
   `figure[data-r]` needs a renderer, no empty `.fr`, no console-breaking
   script. Fix with `edit_version` or send it back with `SendMessage`.
2. Give the owner, in 5 lines: the link, the recommendation, the decisions
   they must make (each with your pick).
3. When the owner picks, record it as an ADR in `.planning/decisions/` (scribe
   path) and update `INDEX.md`. Do not record before they pick.
4. Then create build beads: tokens/shell first, then one bead per surface;
   dense surfaces last and gated on owner feedback (section 3).

## 5. Naming rule

Never use the project codeword in user-facing artifacts. Use the product word
the owner chose (never the internal codeword). The brief carries a `Forbidden names:` line; grep the result for it
before handing it over.

## 6. Privacy and fonts

- Artifacts are **private** only. Never share, never publish to the web.
- No personal details about people or companies; use obviously fake data
  (`example.invalid`, "Sample Co").
- Mock may load one external font stylesheet. Note in the page that production
  self-hosts the fonts (no third-party requests from a privacy-sensitive app).
- Mark mock data visibly; never present invented numbers as measurements.
