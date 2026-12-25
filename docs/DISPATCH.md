# Dispatch

Repo-specific settings for the GitHub issue-and-PR workflow. The loop itself
lives in the `github-orchestrator` skill; keep only this repo's facts here.

## Board

-   Owner: JorDunn
-   Project: 2
-   Repo: JorDunn/ratatoskr
-   Promotion: epic
-   Waiting: #14

<!-- Optional: once the launch sign-off issue exists, name it as a list
item here, `Launch: #<n>`. Every placeholder issue (content or a value a
merged task left as a marked placeholder) is then linked so it blocks that
issue. -->

## Branches

-   Integration: dev
-   Release: main
-   Release merge: confirm

## Gate

-   Read first: CLAUDE.md

<!-- The gate every task runs before every push. This repo does not use the
house CI files yet, so CI runs these same checks in full on every pull
request and on every push to `dev` and `main`. -->

<!-- Optional: list the ignored files the gate builds, which the worktree
sweep may delete with a finished worktree, as a list item under this
section, for example `Regenerable: static/js/app.js, dist/` (comma-separated,
relative to the repo root). Without it only caches, venvs and build
directories count as rebuildable. -->

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Labels

None

## Needs human

<!-- What only the maintainer can do or give, one bullet each, or `None`.
Start a bullet with `content:` for content or values the code only needs a
slot for (legal text, prices, a policy version): agents build those with a
marked placeholder and never park on them. Any other bullet (or one
starting `action:`) is an action or approval, such as credentials, a vendor
approval, a legal review or a real-device check, and parks a task that
cannot proceed without it. The two house categories below park in every
repo whatever this list says; they are written here so the list is
complete. -->

-   action: any change to a D-Bus name, method, property or signal, or to what
    one means (`contrib/notifications/README.md` and the "Frozen external
    contracts" section of `PLAN.md`);
-   action: a check on a real screen (nested niri does not show the toasts or
    the centre), and any edit to the maintainer's niri or user config;
-   action: recurring automation (CI workflows, cron jobs, hooks, scheduled tasks);
-   action: outward-facing actions beyond the task's own branch and PR (releases, publishing, messages, production changes).

## Procedures

### One task in flight

Board runs in this repo keep at most one task in flight, from claim to
merge: run the ready queue with `--slots 1`
(`ready_queue.py --json --slots 1`) for every queue read, and spawn one
implement agent at a time. Review and fix agents ride inside that task's
slot as usual.

## Release notes

-   release-plz runs only on `main`. Each push there that holds a commit for
    the changelog makes it open or update its `chore: release` PR (version
    bump and changelog). Merging that PR creates the `v*` tag and the GitHub
    release, and `pkgbuild-release.yml` attaches the PKGBUILD. Never bump the
    version or edit `CHANGELOG.md` by hand.
-   Jordan merges the `dev` to `main` release PR with a merge commit, and then
    the `chore: release` PR. Level `dev` with `main` once the tag exists.
-   If nothing merged reaches the changelog (docs or CI only), no
    `chore: release` PR opens and no tag is coming. Level `dev` and stop.
