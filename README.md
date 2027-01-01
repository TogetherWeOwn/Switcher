# Switcher

Switcher is a planned Rust port of [00xmario/Switcher](https://github.com/00xmario/Switcher) for Linux. It will put every graphical control in a web UI. The official provider CLIs will own sign-in, credentials, and every provider request.

**Research stage.** This repository contains the design, source inventory, and verification plan. There is no installable Switcher release here.

## What should work

Point an application's existing CLI path at a Switcher launcher, for example `~/.local/lib/switcher/bin/codex`. Keep the same arguments, terminal, and protocol. Use the dashboard or `switcher use` to choose an account. T3 Code is the first compatibility case. Other applications should need the same single path change.

A selection can affect the next process start. An already running server can serve many more chats without starting a process. The design keeps that distinction visible. Transparent changes inside a running session remain an open requirement.

All seven upstream providers remain in scope. Known gaps include [Gemini consumer sign-in](docs/providers.md#confirm-entitlement-before-testing-gemini) and [the original mechanisms for Desktop routing and automatic retries](docs/parity.md#account-management-and-switching).

## Read the plan

| Question | Document |
| --- | --- |
| What can we build first and what blocks parity? | [Implementation plan](docs/plan.md) |
| What does upstream actually do? | [Research and reproducible inventory](docs/research.md) · [Source index](docs/inventory.tsv) |
| Which behaviors must survive the port? | [Feature and acceptance matrix](docs/parity.md) |
| What can each official tool do? | [Seven-provider assessment](docs/providers.md) |
| Who owns state and how do shims work? | [Architecture and alternatives](docs/architecture.md) |
| What has run so far? | [Offline experiments](docs/experiments.md) · [Decision trail](docs/decisions.tsv) |

The [development rules](AGENTS.md) apply before the first prototype and throughout release testing. Prefer documented local output. If a feature ever needs forwarding, both directions must remain byte-identical. No relay is proposed for the first implementation.

This is an independent project. Mario Makdis's Switcher defines the feature target. [TogetherWeOwn/harness-switch](https://github.com/TogetherWeOwn/harness-switch) supplies design hypotheses. Neither project's code, artwork, nor binaries are included here.
