# Switcher

Switcher is a Rust port in development of [00xmario/Switcher](https://github.com/00xmario/Switcher) for Linux. It will put every graphical control in a web UI. Switcher manages accounts and switching. Only the supported official harnesses use authentication to communicate with providers and originate provider requests.

**Offline integration stage.** Build with `cargo build --locked -p switcher-cli` and run `target/debug/switcher serve`. See [local access and profile setup](docs/plan.md#loopback-authentication-and-profiles) and the [P19 verification record](docs/parity.md#implementation--verification-status). Release acceptance remains open.

## What should work

Point an application's existing CLI path at a Switcher launcher, for example `~/.local/lib/switcher/bin/codex`. Keep the same arguments, terminal, and protocol. Use the dashboard or `switcher use` to choose an account. T3 Code is one compatibility case. Any application that works with the official harness should work after the same path change.

A selection can affect the next process start. An already running server can serve many more chats without starting a process. The design keeps that distinction visible. Transparent changes inside a running session remain an open requirement.

All seven upstream providers remain in scope. Known gaps include [Gemini consumer sign-in](docs/providers.md#confirm-entitlement-before-testing-gemini) and [the original mechanisms for Desktop routing and automatic retries](docs/parity.md#account-management-and-switching).

## Read the plan

| Question | Document |
| --- | --- |
| Which requirements are fixed and which choices are open? | [Project requirements](AGENTS.md) · [Scope audit](docs/scope.md) |
| What can we build first and what blocks parity? | [Implementation plan](docs/plan.md) |
| What does upstream actually do? | [Research and reproducible inventory](docs/research.md) · [Source index](docs/inventory.tsv) |
| Which behaviors must survive the port? | [Feature and acceptance matrix](docs/parity.md) |
| What can each official tool do? | [Seven-provider assessment](docs/providers.md) |
| Who owns state and how do shims work? | [Architecture and alternatives](docs/architecture.md) |
| What has run so far? | [Offline experiments](docs/experiments.md) · [Decision trail](docs/decisions.tsv) |

The [provider rules](AGENTS.md#provider-access-throughout-development-and-operation) apply during development and in the product. Implement each feature without reading provider traffic whenever possible. When needed, Switcher may read data through a proxy that forwards requests and responses byte-for-byte.

This is an independent project. Mario Makdis's Switcher defines the feature target. [TogetherWeOwn/harness-switch](https://github.com/TogetherWeOwn/harness-switch) supplies design hypotheses. Neither project's code, artwork, nor binaries are included here.
