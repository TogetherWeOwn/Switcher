---
name: verify-switcher
description: Verify Switcher end to end across its web UI (/login, /, /compact, /phone), management CLI, and transparent shim symlinks in an isolated offline instance. Use after changing Switcher code, UI assets, CLI commands, or launch routing, or when proving user-visible behavior with screenshots, ARIA snapshots, and transcripts.
---

# Verify Switcher

Drive the real `switcher` binary and headless Chromium against a disposable loopback instance. Keep every run isolated from `~/.local/state/switcher/state.db` and off the public network so verification obeys the provider rules in `AGENTS.md`.

Switcher exposes three user surfaces from one binary.

- The web UI serves `/` (dashboard), `/login` (local access unlock and enrollment), `/compact` (quick-switch panel), and `/phone` (restricted mobile app).
- The management CLI (`switcher`) inspects and updates accounts, policies, settings, providers, phone sessions, and service lifecycle over loopback HTTP with `--json` output and exit codes `0`, `1`, `2`, and `3`.
- The transparent shim executes when invoked through a symlink named `codex`, `claude`, `agy`, `antigravity`, `grok`, `opencode`, `gemini`, or `copilot` pointing either to `switcher` or to the installed static `switcher-shim` binary (`$HOME/.local/lib/switcher/bin/<name>` after `switcher install --files-only`). It reads the SQLite-stamped `<db>.launch` cache or `SWITCHER_STATE_DB` directly even when the service is stopped, applies the committed profile environment, and replaces the process with the target binary.

All verification runs use synthetic accounts (`@example.invalid`), private `0o700` local profile directories, and local probe scripts. Never pass real provider credentials or contact live vendor endpoints.

## Launch

Start an isolated Switcher service and headless Chromium session with `control-switcher launch`. Pass `--seed` when the journey needs baseline profile-backed Codex accounts (`alpha@example.invalid` active and `beta@example.invalid` standby).

```bash
export SWITCHER_VERIFY_RUN="verify-$(date +%s)"
.agents/skills/verify-switcher/scripts/control-switcher launch --seed
```

The command performs these steps.

1. Builds `target/debug/switcher` with `cargo build --locked -p switcher-cli` before launch so edits never run against a stale binary. Pass `--no-build` to reuse the existing binary or `--bin <path>` to verify a release build.
2. Atomically reserves a private disposable run directory at `/tmp/switcher-verify-$SWITCHER_VERIFY_RUN` (`0700`, rejecting symlinks and foreign-owned directories) and a separate private evidence directory at `/tmp/switcher-verify-evidence-$SWITCHER_VERIFY_RUN` (`0700`). Pass `--evidence-dir <dir>` to choose another non-overlapping evidence destination.
3. Starts `switcher serve --addr 127.0.0.1:0 --json` with isolated `HOME`, `XDG_*_HOME`, `SWITCHER_STATE_DB`, and `SWITCHER_PROFILE_ROOT`.
4. Waits for the `{"event":"listening","addr":"127.0.0.1:<port>"}` log line, the `0600` token file `<db>.token`, a `200` response from `GET /api/auth/status`, and exit code `0` from `switcher status --json`.
5. When `--seed` is set, creates private `0o700` profile directories for `alpha@example.invalid` and `beta@example.invalid`, imports both through `POST /api/login/import`, and selects `alpha@example.invalid` through `switcher use`.
6. Starts headless Chromium with a disposable `--user-data-dir`, `--remote-debugging-port=0`, `--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost`, and `--proxy-server=http://127.0.0.1:1 --proxy-bypass-list=127.0.0.1;localhost;[::1]` so both external hostnames and literal public IPs fail locally. Pass `--no-browser` for CLI-only or shim-only runs.

Ready means all four startup checks pass and `control-switcher launch` prints the JSON run manifest containing `addr`, `dbPath`, `evidenceDir`, `servicePid`, and `chromePid`. Two runs with different `SWITCHER_VERIFY_RUN` values can run side by side without sharing ports, databases, or browser profiles. Reusing an active or concurrently launching run ID fails instead of double-driving the same instance. Both Switcher and Chromium listen on loopback (`127.0.0.1`) for local single-user synthetic verification; do not run verification with real credentials on a shared untrusted host.

## Doctor

Run `doctor` before driving any feature and whenever a step behaves unexpectedly. It is read-only.

```bash
.agents/skills/verify-switcher/scripts/control-switcher doctor
```

`doctor` exits `0` only when every check passes.

- `service_alive` confirms the recorded `servicePid` is still the `switcher` process.
- `binary_matches` confirms the binary SHA-256 on disk matches the running instance. Rebuild and relaunch if you edited Rust or web assets.
- `http_ready` confirms `GET /api/auth/status` returns JSON with a boolean `locked` field.
- `cli_auth_ok` confirms `switcher status --json` authenticates with the run's token file and returns accounts and providers.
- `browser_alive` and `cdp_ready` confirm the recorded Chromium process is alive and exposing a page target on loopback CDP.
- `evidence_dir_writable` confirms proof files can be written to `evidenceDir`.

## Drive

Read [`features/README.md`](./features/README.md) first, then follow the matching feature file in [`features/`](./features/).

Drive the real web UI through `control-switcher browser` using ARIA roles and accessible names.

```bash
CTL=".agents/skills/verify-switcher/scripts/control-switcher"

# Unlock the browser session through /login without putting the token in shell args.
$CTL browser goto /login
$CTL browser wait --text "Unlock"
$CTL browser fill --role textbox --name "Management token" --from-token-file
$CTL browser click --role button --name "Unlock"
$CTL browser wait --text "alpha@example.invalid"

# Scope repeated card controls by visible account text.
$CTL browser click --within-text "beta@example.invalid" --role button --name "Activate"
$CTL browser wait --text "Account selected"
```

Drive the management CLI through `control-switcher cli -- <args>`.

```bash
$CTL cli --evidence cli/status.json -- status --json
$CTL cli --evidence cli/limit.json -- limit alpha@example.invalid 30 --json
```

Drive the transparent shim through `control-switcher shim <harness> -- <args>`. Pass `--installed` after running `control-switcher cli -- install --files-only --json` to invoke the installed static `switcher-shim` symlink under the run's isolated `HOME`.

```bash
$CTL shim codex --evidence shim/codex-alpha.json -- --version
$CTL shim claude --env ANTHROPIC_API_KEY=sk-synthetic-strip-check --evidence shim/claude-strip.json -- --print
$CTL shim --installed codex --evidence shim/codex-installed.json -- --version
```

To verify stopped-service shim reads, stop and restart only the service while preserving the database.

```bash
$CTL stop-service
$CTL shim codex --evidence shim/stopped-codex.json -- --version
$CTL start-service
```

## Evidence

Save every proof artifact inside the run's `evidenceDir` (`/tmp/switcher-verify-evidence-$SWITCHER_VERIFY_RUN` by default) using `--out <relpath>` on browser commands and `--evidence <relpath>` on `cli` and `shim` commands.

Every proof must meet these standards.

- Exercise the real user path. Do not write SQLite directly or invoke test-only shortcuts to fake user actions.
- Capture both the action and the resulting state. For mutations, verify the change from a second read-only view such as `switcher status --json`, `/compact`, or a full page reload.
- For browser journeys, save an ARIA snapshot (`browser snapshot --aria --out ...`), a PNG screenshot (`browser screenshot --out ...`), and accumulated console output (`browser console --out ...`).
- For CLI and shim journeys, save the transcript JSON (`--evidence ...`) containing the redacted command, stdout, stderr, exit code, and any timeout or signal error.
- Never write the contents of `state.db.token` or any real credential into evidence files. `control-switcher` writes evidence files with mode `0600`, redacts `--key`/`--token`/`--password` flags and the run's management token across CLI, shim, snapshot, and console outputs, and `--from-token-file` avoids passing the token on the command line.
- Confirm offline boundaries. Chromium blocks both external hostnames and literal public IPs via `--host-resolver-rules` and a dead loopback `--proxy-server` with loopback bypass, and `shim` runs against a local offline probe script (`local-probe`) unless you pass an explicit local `--target`.

## Cleanup

Tear down every run when finished, including after failed runs, so ports and Chromium profiles are never stranded.

```bash
.agents/skills/verify-switcher/scripts/control-switcher cleanup
```

`cleanup` stops only the tracked `servicePid` (first via `switcher quit --yes`, then by verified PID, cmdline, and `/proc/<pid>/stat` start time if needed) and the tracked `chromePid` (verifying PID, cmdline, and start time), verifies `runDir` is a current-user-owned non-symlink directory, and deletes `/tmp/switcher-verify-$SWITCHER_VERIFY_RUN`. It never kills processes by name and never deletes `evidenceDir`. After `cleanup`, verify that the printed `evidenceFiles` list contains your saved screenshots, ARIA snapshots, and transcripts on disk.

## Helpers

| Helper | Path | Purpose |
| --- | --- | --- |
| `control-switcher` | `.agents/skills/verify-switcher/scripts/control-switcher` | Zero-dependency Node.js (22+) CLI that launches, checks, drives (CDP browser, CLI, and shim), and cleans up isolated Switcher runs. |

Invoke it directly with `SWITCHER_VERIFY_RUN` set or pass `--run <id>` before or after the subcommand.

```bash
.agents/skills/verify-switcher/scripts/control-switcher <launch|doctor|cli|shim|stop-service|start-service|browser|cleanup> [options]
```

Subcommands for `browser` are `goto <path>`, `viewport <w> <h>`, `click`, `fill`, `select`, `press`, `wait`, `snapshot --aria`, `screenshot`, `console`, `new-tab <path>`, and `close-tab`. Set `SWITCHER_VERIFY_CHROME` to override automatic Chromium discovery (`PATH`, then `$HOME/.cache/ms-playwright`).
