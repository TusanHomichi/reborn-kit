# Agent guide

**reborn-kit** is an MIT-licensed shared library suite providing game-agnostic
diagnostics (`kit-diag`), pack/mod composition (`kit-pack`), and fail-closed
settings persistence (`kit-settings`) for clean-room retro game engines.

<!-- house:rules v1 begin. Copied from FieldmouseWorks/burrow house/rules.md, verbatim. Change it there, not here. -->
## House rules

Repo-specific sections add to these and win where they are more specific.

- Fix root causes, not symptoms: avoid shims, silent fallbacks, or untracked half-migrations, and delete replaced paths in the same change.
- Extend existing shared code and docs instead of duplicating them; link to a fact's single home rather than restating it.
- Prefer making mistakes impossible in code, types, tests, or checks over adding more prose rules.
- Report only checks you actually ran and their results; keep local and CI results separate. New checks should be proven to fail on the bug they target.
- Keep going on authorized work without re-asking for what was already asked.
- Never commit secrets, tokens, personal data, or anything listed under this file's `Private` section.
- Use `Closes #N` only when an issue is fully done; otherwise `Refs #N`.
- Keep code files modular (1,000 non-test lines backstop, enforced by CI's `house/file-size` check unless waived in `file-size-allow`).

### Commits

Use `area: plain sentence` (lowercase after the colon, no trailing period, no `feat:`/`fix:`). PR titles use the same format. Keep the machine's git identity so commits stay verified.
<!-- house:rules end -->

## Map

- [docs/DESIGN.md](docs/DESIGN.md): what each crate owns, the decisions, and
  what adopting games still need (the resolver matrix there is checked by a test).
- [docs/BENCHMARKS.md](docs/BENCHMARKS.md): local real-pack measurements and
  how to rerun them.
- [docs/TESTING.md](docs/TESTING.md): what each suite proves, and the
  mutation results with the reason for every survivor.
- `crates/kit-test-consumers`: three invented games on the public API; a seam
  change must keep all three passing.

## Working here

- **MIT & permissive only.** Every shipped crate in the root workspace
  (`crates/`) must stay compatible with `deny.toml` (`cargo deny check licenses sources`).
  Zero GPL, AGPL, or LGPL dependencies in shipped crates.
- **Game-agnostic library crates.** Never add game-specific rules, field names,
  trademarks, ROM offsets, or extracted asset formats to `kit-diag`,
  `kit-pack`, or `kit-settings`. Express game schemas through the kit's trait
  and data seams.
- **Separate dev-only oracle workspace.** Any future GPL emulator backends under
  `oracle/` must live in their own excluded Cargo workspace, never depended upon
  by the shipped root workspace.
- **Keep code modular.** Stay well below the 1,000 non-test lines per file
  backstop.
- **Real packs stay local.** The real-pack benchmark reads packs named by
  `KIT_BENCH_PACKS`; commit counts and timings only, never pack bytes, names
  or paths.

## Build and test

CI (`.github/workflows/ci.yml`) runs `rustfmt`, `clippy` on all targets with
`-D warnings`, workspace tests on `rust-toolchain.toml`, secrets scan, offline
`lychee` link check, and `cargo deny check licenses sources`:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check licenses sources
```

<!-- house:prs v1 begin. Copied from FieldmouseWorks/burrow house/prs.md, verbatim. Change it there, not here. -->
## Pull requests

- One task, one PR: finish the task and open one ready-for-review PR (never draft, no stacks). Rule or workflow changes land in their own PR first.
- Answer every review finding, push fixes or explain why not, resolve all threads, and merge once CI is green.
<!-- house:prs end -->

## Code Review Rules

<!-- house:review v1 begin. Copied from FieldmouseWorks/burrow house/review.md, verbatim. Change it there, not here. -->
For reviewers, the review bot included. Flag as P1:

- a change that makes a check pass without fixing the thing it checks
- tests or checks weakened, skipped or deleted to get green
- secrets, tokens or personal data in the diff or the logs it adds
- behavior changed beyond what the PR says it does
<!-- house:review end -->

Also flag as P1:

- any game-specific logic, third-party trademarks, ROM data, or pack assets committed to the repo
- any copyleft (`GPL`/`LGPL`/`AGPL`) or unknown-git dependency reachable from the root workspace

## Private

Never committed, never quoted in issues, PRs, or logs:

- Retail ROMs, extracted game packs, third-party emulator sources, or credentials.
