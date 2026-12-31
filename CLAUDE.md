# fido-link

## Project Overview

Wireless YubiKey bridge for Andreas: an ESP32-S3 dongle appears to the computer as a FIDO2 key and relays raw CTAPHID reports to a battery-powered key unit holding the YubiKey. MVP: register and sign in at webauthn.io through the bridge. Full handoff: `.research/findings/2026-12-30-project-handoff.md`.

## Tech Stack

Rust. Key unit (LilyGO T-Display-S3-Pro): ESP-IDF, `std`. Dongle (ESP32-S3 Mini): esp-hal + embassy, `no_std`. Shared `bridge-core`: `no_std`. See `.planning/decisions/2026-12-30-stack-and-architecture.md`.

## Repo layout

- `bridge-core/`: shared `no_std` protocol code (CTAPHID, CTAP2 client, pairing, encrypted link)
- `key-unit/`: key unit firmware (ESP-IDF)
- `key-unit-logic/`: the key unit's hardware-independent logic, screens and their tests
- `dongle/`: dongle firmware (esp-hal)
- `emulator/`: the key unit UI on the desktop, hardware faked
- `fake-yubikey/`: test authenticator for the emulator and `key-unit-logic` tests; never in firmware
- `ble-peer/`: macOS test tool standing in for the key unit
- `dev-push/`: pushes firmware to a key unit in WiFi developer mode and prints its logs
- `companion-web/`: the settings page and flasher (plain JavaScript, no build step), deployed to GitHub Pages

Each crate is its own Cargo workspace: run cargo from its directory.

## The Team (Roles)

Work is done by a small team of specialized agents plus one main-thread persona. Delegate to the right one; don't do their jobs yourself.

| Role | Who | Mechanism | What they own |
|------|-----|-----------|---------------|
| **Vision partner** | Vera | `vision-session` **skill** (main thread) | Long-term product direction & priorities. Talks to Andreas directly. Run via `Skill(vision-session)` — never a subagent. |
| **Task manager / gatekeeper** | Tao | `task-manager` agent (read-only) | Audits the beads board: status hygiene, dependency correctness, orphans, stale work. Reports; does not mutate the board. |
| **Architect** | Ada | `architect` agent | System design + architectural sustainability / anti-quick-fix guardian. |
| **Implementer** | Ruby | `rust-supervisor` agent | All firmware code, in a worktree. |
| **Tester** | Tess | `tester` agent | Run modes + proving changes work via builds, tests, and evidence. |
| **Discovery** | Daphne | `discovery` agent | Detects the tech stack and creates/injects supervisors. |
| Support | scout / detective / scribe / code-reviewer / merge-supervisor | agents | Search / bug investigation / docs / code review / merge conflicts. |

**Model tiers:** Opus for Ada (judgment calls expensive to get subtly wrong), Sonnet for Tess, Tao, code-reviewer, scribe, detective, merge-supervisor, Haiku only for scout. **code-reviewer must never be cheaper than Sonnet** — it is the quality gate before merge. The real cost lever is dispatching fewer, better-specified agents.

**Design flow:** Vera (what & why) → Ada (how, sustainably) → supervisor (build it) → Tess (prove it) → code-reviewer (quality gate) → **orchestrator merges to `main`** (CI green + reviewed).

**Advisory agents** (Vera, Tao, Ada) are read-only / report-only. **Supervisors** (implementers, Tess, merge) work in worktrees under the beads workflow below.

## Why Beads & Worktrees Matter

Beads provide **traceability** (what changed, why, by whom) and worktrees provide **isolation** (changes don't affect main until merged). This matters because:

- Parallel orchestrators can work without conflicts
- Failed experiments are contained and easily discarded
- Every change has an audit trail back to a bead
- Orchestrator merges to `main` once CI passes and review is clean — completed work should not sit unmerged

## Quick Fix Escape Hatch

For trivial changes (<10 lines) on a **feature branch**, you can bypass the full bead workflow:

1. `git checkout -b quick-fix-description` (must be off main)
2. Investigate the issue normally
3. Attempt the Edit — hook prompts user for approval
4. User approves → edit proceeds → commit immediately
5. User denies → create bead and dispatch supervisor

**On main/master:** Hard blocked. Must use bead + worktree workflow.
**On feature branch:** User prompted for approval with file name and change size.

**When to use:** typos, config tweaks, small bug fixes where investigation > implementation.
**When NOT to use:** anything touching multiple files, anything > ~10 lines, anything risky.

**Always commit immediately after quick-fix** to avoid orphaned uncommitted changes.

## Reporting to Andreas (terseness)

**Report tersely.** Reasoning does not need narrating: output tokens are a real
cost.

- **Default: 1-5 lines.** What happened, what it means, what you did next.
- **No teaching passages.** Do not re-explain a mechanism he has already been
  told, or walk through the causal chain when the conclusion is the point.
- **No poetry.** No "the thing hiding behind the thing", no dramatic framing, no
  restating a finding for effect. Say it once, plainly.
- **Drop the recap.** He has the previous messages. Do not summarise the session
  state unless he asks or you are closing it.
- **Bullets over prose** for multi-part status. One line per item.
- **What still earns length:** a decision he has to make (state it + your
  recommendation), a physical action only he can take, a correction to something
  he believes, or full error/test output. Never compress those.
- Numbers are fine and welcome; the prose around them is what to cut.

## Orchestrator Autonomy

**Default to acting.** The failure mode on this project has never been an orchestrator
that moved too fast — it has been one that stopped to ask about things it could
have checked, or worse, believed an agent's report instead of checking.

**Decide without asking** when: a bead's approach is already designed; an
agent's claim can be verified with a command; the choice has a conventional
right answer; the work is reversible (a branch, a worktree, a bead, a doc); or
the question is "which of these should I do first" and one clearly unblocks
more than the others. Say what you decided and why — do not present a menu.

**Ask** only when: the decision is a product-priority call that changes what
gets built; it is irreversible or outward-facing (a push, a force, a history
rewrite); it needs a physical action only Andreas can take; or two readings of
the request lead to materially different work. Bundle questions rather than
trickling them, and always attach a recommendation.

**Never ask** for permission to verify something. Run the command.

**Verify before you believe.** Agents report optimistically and are sometimes
wrong in ways that look like success:
- "Tests pass" — run them, and read the counts. A crate with 0 tests passing
  is not evidence.
- "Pushed" — `git rev-parse --abbrev-ref <branch>@{u}`. 
- "Builds" — run the build yourself.
- A counter reading zero is not a pass; it may mean the test never ran.
- Read the actual test body before trusting a test name.

## Investigation Before Delegation

**Lead with evidence, not assumptions.** Before delegating any work:

1. **Read the actual code** — Don't just grep for keywords. Open the file, understand the context.
2. **Identify the specific location** — File, function, line number where the issue lives.
3. **Understand why** — What's the root cause? Don't guess. Trace the logic.
4. **Log your findings** — `bd comments add {ID} "INVESTIGATION: ..."` so supervisors have full context.

**Anti-pattern:** "I think the bug is probably in X" → dispatching without reading X.
**Good pattern:** "Read src/foo.ts:142-180. The bug is at line 156 — null check missing."

The supervisor should execute confidently, not re-investigate.

### Hard Constraints

- Never dispatch without reading the actual source file involved
- Never create a bead with a vague description — include file:line references
- No partial investigations — if you can't identify the root cause, say so
- No guessing at fixes — if unsure, investigate more or ask the user

## Workflow

Every task goes through beads. No exceptions (unless user approves a quick fix).

### Standalone (single supervisor)

1. **Investigate deeply** — Read the relevant files (not just grep). Identify the specific line/function.
2. **Discuss** — Present findings with evidence, propose plan, highlight trade-offs
3. **Decide.** For routine calls, decide yourself and say what you decided and
   why. Ask only when the readings genuinely diverge (see *Orchestrator
   autonomy* below).
4. **Create bead** — `bd create "Task" -d "Details"`
5. **Log investigation** — `bd comments add {ID} "INVESTIGATION: root cause at file:line, fix is..."`
6. **Dispatch** — `Task(subagent_type="{tech}-supervisor", prompt="BEAD_ID: {id}\n\n{brief summary}")`

Dispatch prompts are auto-logged to the bead by a PostToolUse hook.

### Plan Mode (complex features)

Use when: new feature, multiple approaches, multi-file changes, or unclear requirements.

1. EnterPlanMode → explore with Glob/Grep/Read → design in plan file
2. AskUserQuestion for clarification → ExitPlanMode for approval
3. Create bead(s) from approved plan → dispatch supervisors

**Plan → Bead mapping:**
- Single-domain plan → standalone bead
- Cross-domain plan → epic + children with dependencies

## Beads Commands

```bash
bd create "Title" -d "Description"                    # Create task
bd create "Title" -d "..." --type epic                # Create epic
bd create "Title" -d "..." --parent {EPIC_ID}         # Child task
bd create "Title" -d "..." --parent {ID} --deps {ID}  # Child with dependency
bd list                                               # List beads
bd show ID                                            # Details
bd ready                                              # Unblocked tasks
bd update ID --status inreview                        # Mark done
bd close ID                                           # Close
bd dep relate {NEW_ID} {OLD_ID}                       # Link related beads
```

## When to Use Standalone or Epic

| Signals | Workflow |
|---------|----------|
| Single tech domain | **Standalone** |
| Multiple supervisors needed | **Epic** |
| "First X, then Y" in your thinking | **Epic** |
| DB + API + frontend change | **Epic** |

Cross-domain = Epic. No exceptions.

## Epic Workflow

1. `bd create "Feature" -d "..." --type epic` → {EPIC_ID}
2. Create children with `--parent {EPIC_ID}` and `--deps` for ordering
3. `bd ready` to find unblocked children → dispatch ALL ready in parallel
4. Repeat step 3 as children complete
5. `bd close {EPIC_ID}` when all merged

## Bug Fixes & Follow-Up

**Closed beads stay closed.** For follow-up work:

```bash
bd create "Fix: [desc]" -d "Follow-up to {OLD_ID}: [details]"
bd dep relate {NEW_ID} {OLD_ID}  # Traceability link
```

## Knowledge Base

Search before investigating unfamiliar code: `.beads/recall.sh "keyword"`

Log learnings: `bd comments add {ID} "LEARNED: [insight]"` — captured automatically to `.beads/knowledge.jsonl`

## Supervisors

Supervisors implement in worktrees under the beads workflow. Advisory agents (see The Team) do not.

- `rust-supervisor` (Ruby) — all firmware: `key-unit`, `dongle`, `bridge-core`
- tester (Tess) — test harness / the three run modes
- merge-supervisor — merge conflict resolution

## Planning & Research Conventions

This project keeps durable knowledge in version-controlled markdown, separate from the ephemeral beads board. The **scribe** maintains these; the orchestrator and agents read them for context.

- `.planning/progress.md` — current status + next steps. Update at the end of meaningful work.
- `.planning/roadmap.md` — vision, milestones, live risks and settled decisions. The authority this project executes against.
- `.planning/decisions/` — one ADR per file, `YYYY-MM-DD-short-title.md`, indexed in `INDEX.md`. Format: Context / Decision / Rationale / Alternatives / Consequences.
- `.research/findings/` — one research finding per file, `YYYY-MM-DD-topic.md`, indexed in `INDEX.md`. Keep research separate from the decisions it informs.
- Rule of thumb: **research** goes in `.research/`, **decisions** based on it go in `.planning/decisions/`, **status** in `progress.md`. Update the relevant `INDEX.md` whenever you add a file. Don't delete superseded entries — mark them Deprecated/Superseded.

## Project-Specific Operational Notes

- **This repo is public.** No personal details or secrets in files or commit messages. The beads board syncs to the private `coroiu/fido-link-private`; never push it, or old branches, to the public repo.
- **Push authority (Andreas, 2026-12-30):** without asking, push bead branches and the beads board (`bd dolt push`), and push `main` after a reviewed merge. Force pushes and history rewrites still need approval.
- **Never burn the `USB_PHY_SEL` eFuse.** USB host/TinyUSB switch the PHY in registers.
- Flash encryption, NVS encryption and secure boot are irreversible: only on Andreas's say-so, spare boards first.
- Key unit PMU SY6970 (I2C 0x6A, SDA 5, SCL 6): enable OTG for 5V. Its watchdog runs while 5V is on and only then, fed by the control loop (`.planning/decisions/2026-12-31-5v-dead-man-switch.md`). No 5V while USB input is connected. See `.research/findings/2026-12-30-t-display-s3-pro.md`.
- No UART adapter: log over WiFi, show boot errors on the display. With USB in host mode, reflash via BOOT + RESET.

<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:1105d646 -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/core-concepts/sync-concepts.md for details and anti-patterns.

## Agent Context Profiles

The managed Beads block is task-tracking guidance, not permission to override repository, user, or orchestrator instructions.

- **Conservative (default)**: Use `bd` for task tracking. Do not run git commits, git pushes, or Dolt remote sync unless explicitly asked. At handoff, report changed files, validation, and suggested next commands.
- **Minimal**: Keep tool instruction files as pointers to `bd prime`; use the same conservative git policy unless active instructions say otherwise.
- **Team-maintainer**: Only when the repository explicitly opts in, agents may close beads, run quality gates, commit, and push as part of session close. A current "do not commit" or "do not push" instruction still wins.

## Session Completion

This protocol applies when ending a Beads implementation workflow. It is subordinate to explicit user, repository, and orchestrator instructions.

1. **File issues for remaining work** - Create beads for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **Handle git/sync by active profile**:
   ```bash
   # Conservative/minimal/default: report status and proposed commands; wait for approval.
   git status

   # Team-maintainer opt-in only, unless current instructions forbid it:
   git pull --rebase
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->


## Build & Test

CI (`.github/workflows/ci.yml`) runs on every push that changes more than notes (`**.md`, `.beads/`, `.claude/`, `.planning/`, `.research/`). Nothing in it runs on a board.

Host crates (`bridge-core`, `key-unit-logic`, `emulator`, `dev-push`, `ble-peer`; Rust 1.98.0), in each:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

`dongle` (toolchain `esp-1.100`, see `dongle/README.md`):

- Library on the host: `cargo +stable clippy --lib --tests --locked --features dev --target aarch64-apple-darwin -- -D warnings`, then the same with `test --lib` instead of `clippy --lib --tests` and no `-- -D warnings`.
- Firmware: `cargo fmt --check`; `cargo clippy --release --locked -- -D warnings`, also with `--features dev` and `--features plaintext-link`; `cargo build --release --locked`, also with `--features dev`.
- `dongle/tools/flash.sh` also flashes.

`key-unit` (toolchain `esp`, `. ~/export-esp.sh`, see `key-unit/README.md`):

- `cargo fmt --check`; `cargo build --release --locked`; `cargo clippy --release --locked -- -D warnings`, also with `--features plaintext-link`.

`companion-web` (no dependencies), in it: `node --test`. `npm run serve` serves the page on http://127.0.0.1:8000.

UI without a board: `emulator/README.md`.

## Architecture Overview

Computer -> USB FIDO HID -> `dongle` -> BLE with a Noise session (`bridge_core::tunnel`) -> `key-unit` -> USB host -> YubiKey. Pairing is over USB only. `plaintext-link` features exist for development only. WiFi is for development only (logs, updates).

## Conventions & Patterns

_Add your project-specific conventions here_
