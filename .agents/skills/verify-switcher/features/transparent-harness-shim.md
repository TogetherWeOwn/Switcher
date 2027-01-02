# Transparent harness shim

The transparent harness shim lets an external tool such as T3 Code point its CLI path at a Switcher symlink (`codex`, `claude`, `opencode`, `agy`, `grok`, `gemini`, or `copilot`) and transparently receive the selected account's profile environment without altering arguments or requiring the management service to stay running.

## Sub-features

- `shim-profile-switch` injects the selected `CODEX_HOME` profile directory and switches cleanly between `alpha@example.invalid` and `beta@example.invalid`.
- `shim-args-passthrough` forwards management-like flags (`--help`, `--json`, `--addr`, `bogus`) unchanged to the target executable.
- `shim-stopped-service` reads the committed SQLite selection directly and launches the target after `switcher quit --yes`.
- `shim-claude-strip` sets `CLAUDE_CONFIG_DIR` for a profile-backed Claude account and strips caller `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, and `CLAUDE_CODE_OAUTH_TOKEN` overrides.
- `shim-fail-loud` exits with code `126` and an error on stderr when the selected account is an unverified `local:` placeholder instead of silently falling back.

## How to get to it (user POV)

- Install or symlink a harness name (`codex`, `claude`, `opencode`, `agy`, `grok`, `gemini`, `copilot`) to the `switcher` binary.
- Configure a client (for example T3 Code) or shell `PATH` to invoke that symlink with the target's normal arguments.
- Select accounts with `switcher use` or the dashboard; the next shim process uses the newly committed profile.

## Driving it with control-switcher

Preconditions:

- Switcher is launched with `--seed` (`--no-browser` is acceptable for shim-only runs) and `control-switcher doctor` exits `0`.
- `CTL=.agents/skills/verify-switcher/scripts/control-switcher` is set.

- **Launch `codex` shim on active alpha profile.** Run the symlinked `codex` shim against the offline local probe with management-like arguments. Run `$CTL shim codex --evidence shim/codex-alpha.json -- --help --json --addr bogus`. Exit code is `0`, `args` in stdout equals `["--help","--json","--addr","bogus"]`, `env.CODEX_HOME` ends with `/profiles/codex-alpha`, and `env.SWITCHER_SHIM_TARGET` is unset.
- **Switch to beta and confirm next process changes profile.** Select `beta@example.invalid` and invoke the `codex` shim again. Run `$CTL cli --evidence shim/use-beta.json -- use beta@example.invalid --json` and `$CTL shim codex --evidence shim/codex-beta.json -- status`. Exit code is `0` and `env.CODEX_HOME` ends with `/profiles/codex-beta`.
- **Stop the service and confirm offline SQLite selection.** Stop `switcher serve`, confirm the CLI reports service unavailable (`exit 3`), and run the `codex` shim again. Run `$CTL stop-service`, run `$CTL cli --evidence shim/status-stopped.json -- status --json` (expect exit `3`), and run `$CTL shim codex --evidence shim/codex-stopped.json -- --version`. The shim exits `0` with `env.CODEX_HOME` still pointing to `/profiles/codex-beta`.
- **Restart service and verify Claude auth-override stripping.** Restart the service, create a private `0o700` Claude profile directory under the run's `profilesDir`, import and select it, then invoke the `claude` shim with synthetic `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, and `CLAUDE_CODE_OAUTH_TOKEN` overrides set. Run `$CTL start-service`, create `<runDir>/profiles/claude-a` with mode `0700`, run `$CTL cli --evidence shim/claude-import.json -- login import claude --profile /tmp/switcher-verify-$SWITCHER_VERIFY_RUN/profiles/claude-a --json`, activate that returned account ID with `$CTL cli -- use <claude-id> --json`, and run `$CTL shim claude --env ANTHROPIC_API_KEY=sk-synthetic-should-strip --env ANTHROPIC_AUTH_TOKEN=synthetic-token --env CLAUDE_CODE_OAUTH_TOKEN=synthetic-oauth-token --evidence shim/claude-strip.json -- -p hello`. Exit code is `0`, `env.CLAUDE_CONFIG_DIR` points to `.../profiles/claude-a`, and none of `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, or `CLAUDE_CODE_OAUTH_TOKEN` appear in the probe's `env`.
- **Verify fail-loud exit `126` on an unverified local placeholder.** Enroll a simulated `grok` login (no prepared profile), select it, and invoke the `grok` shim. Run `$CTL cli -- login grok --json`, finish that state with `$CTL cli -- login finish <state> --json`, select the returned `account_id` with `$CTL cli -- use <grok-id> --json`, and run `$CTL shim grok --evidence shim/grok-fail-loud.json -- --version`. The shim exits `126` and stderr reports `unverified local account`.

## Gotchas

- Imported profile directories must be absolute, canonical (no symlinks in parent segments), owned by the effective user, and mode `0700` (no group or world write bits). Group-writable directories fail both import and shim launch.
- `SWITCHER_SHIM_TARGET` is stripped before exec so the target binary never sees it.
- Selecting an account affects the next spawned shim process, not an already running server process.
- The local probe proves process launch, argument passthrough, environment injection, and fail-loud behavior offline without contacting any provider. Live vendor CLI binaries (official `codex`, `claude`, `agy`, and T3 Code) remain separate live checks.
