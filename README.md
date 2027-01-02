# Switcher

Switcher is a Linux Rust port of [00xmario/Switcher](https://github.com/00xmario/Switcher) with a web UI for graphical controls, a management CLI, and transparent harness shims (`codex`, `claude`, `agy`, `grok`, `opencode`, `gemini`, `copilot`). Only the supported official harnesses authenticate to providers and originate provider requests.

## Build and run

Building on x86-64 or ARM64 Linux requires a C11 compiler and Linux development headers for the embedded shim. Cargo uses `cc` by default. Set `CC` to the target compiler when cross-compiling.

Build and start the local loopback service:

```sh
cargo build --locked -p switcher-cli
target/debug/switcher serve
```

Point a client's harness binary path at an installed shim such as `~/.local/lib/switcher/bin/codex` and select accounts through the web UI or `switcher use`. Run `switcher help` for management commands and `./scripts/check.sh` for architecture checks, lints, and tests.

## Provider access boundary

Every provider request originates in the official harness. Implement features without reading provider traffic whenever possible. When traffic observation is required, forward requests and responses byte-for-byte. See [AGENTS.md](AGENTS.md).

## Attribution

This is an independent project targeting [00xmario/Switcher](https://github.com/00xmario/Switcher) with design hypotheses from [TogetherWeOwn/harness-switch](https://github.com/TogetherWeOwn/harness-switch). Neither project's code, artwork, nor binaries are included here.
