# Switcher verification map

This directory is the maintained source for verifying user-visible behavior in Switcher. Read this index before driving the app, then run the matching feature file as your recipe.

## Baseline preconditions

- Set a unique `SWITCHER_VERIFY_RUN` ID so concurrent verification runs never collide.
- Launch Switcher with `.agents/skills/verify-switcher/scripts/control-switcher launch --seed`.
- Confirm `.agents/skills/verify-switcher/scripts/control-switcher doctor` exits `0` with every check `true`.
- Keep `CTL=.agents/skills/verify-switcher/scripts/control-switcher` exported in the verification shell.
- Never drive a Switcher instance outside `/tmp/switcher-verify-$SWITCHER_VERIFY_RUN` and never touch `~/.local/state/switcher/state.db`.
- Never use real provider credentials or contact external provider hosts.

## Driving conventions

- Start each feature from a clean seeded run unless its preconditions say otherwise.
- Unlock `/login` with `--from-token-file` before driving authenticated browser pages.
- Prefer `--role` and `--name` locators. Scope repeated card actions with `--within-text "<account email>"`.
- Treat every command in a feature file as literal. Keep quoted labels and flags unchanged.
- Run browser steps through `$CTL browser`, management CLI steps through `$CTL cli -- <args>`, and shim steps through `$CTL shim <harness> -- <args>`.
- Run `$CTL cleanup` after every run, including failed runs. Never delete `/tmp/switcher-verify-evidence-$SWITCHER_VERIFY_RUN` during cleanup.

## Proof and skip reporting

- Capture both the action and the resulting state.
- Browser proof requires an ARIA snapshot (`--aria --out`), a screenshot (`--out`), and a console error check (`console --out`).
- CLI and shim proof requires a saved JSON transcript (`--evidence`) recording command, stdout, stderr, and exit code.
- State-changing proofs require a read-only second view of the persisted value (such as `$CTL cli -- status --json`, a reload, or `/compact`).
- Report any unreachable path with the attempted command and unmet precondition. Do not claim an entry point passed by driving a different path.
- Confirm every proof file still exists in `evidenceDir` after `$CTL cleanup`.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible behavior. It then uses four H2 sections in this exact order.

1. `Sub-features` lists short IDs with one line per behavior.
2. `How to get to it (user POV)` lists every user entry point.
3. `Driving it with control-switcher` starts with `Preconditions:` and uses labeled bullets pairing each user action with an exact command and observable result.
4. `Gotchas` lists known traps that can mislead or break a verification run.

Keep internal implementation details out of feature files. Name only user paths, stable accessible handles, required state, commands, and observable proof.

## Features

- [Local auth and onboarding](./local-auth-and-onboarding.md) covers `/login` and `/login?compact` lock enforcement, token unlock, OpenCode Go key enrollment, profile import, simulated sign-in, local password auth, management token rotation, and session locking.
- [Account switching and policies](./account-switching-and-policies.md) covers selecting accounts in the browser and CLI, editing reserve limits, end dates, and reset overrides, deactivating, reactivating, and removing accounts, and hiding or reordering providers.
- [Dashboard tabs and settings](./dashboard-tabs-and-settings.md) covers keyboard and pointer navigation across `Accounts`, `Usage`, `Insights`, and `Load`, on-demand per-app load, boolean settings, header color mode and appearance preview/save, and Desktop pins.
- [Phone pairing and compact panel](./phone-pairing-and-compact.md) covers `/compact` quick switching and the mobile `/phone` pairing, approval, restricted tab views, reserve edits, and revocation flow.
- [Transparent harness shim](./transparent-harness-shim.md) covers invoking Switcher through direct and installed static `switcher-shim` symlinks (`codex`, `claude`, `opencode`, `agy`, `antigravity`, `grok`, `gemini`, `copilot`), profile env injection, Claude auth-override stripping, stopped-service selection reads, and fail-loud exit `126` on unverified accounts.
