---
name: switcher
description: Inspect and change local Switcher account selections, reserves, and settings with the switcher CLI. Use for managing Switcher, including checking which account is selected for a harness.
---

# Local Switcher management

Run `switcher status --json` for the whole state or `switcher accounts --provider codex --json` for a filtered array. Use the exact returned ID for changes. If a name matches multiple accounts, ask which one to use. Treat null usage as unknown.

- Select with `switcher use ID --json`. Check the active and hand_picked fields afterward. Selection alone cannot verify the account in a running harness.
- Read a policy with `switcher limit ID`, `switcher ends ID` or `switcher inactive ID`. Append a value to change it. Limits take 1 through 95 or off. Dates take YYYY-MM-DD or off. Inactive takes on or off and can move the selection.
- Inspect `switcher settings --json` before using `switcher settings set compact_accounts=true --json`. Check provider visibility and order with `switcher providers --json`.
- Use `switcher login PROVIDER --json` for a synthetic local session. Add `--wait` to stream status changes. Pass the returned state to `switcher login finish STATE` or `switcher login cancel STATE`. Import an existing prepared profile with `switcher login import PROVIDER --profile DIR --native-id ID`. OpenCode Go key enrollment writes the official harness store. Use synthetic inputs only. Never request real keys or put them in command arguments.

Use `--yes` for remove, reset or quit only with explicit user authorization for that action and target. For Codex, check `switcher refresh ID --json` for an observed credit before `switcher reset ID --yes`. Only the configured official harness can consume it. A receipt still requires independent confirmation of new limits. Never retry a failed operation with added confirmation automatically.

Read JSON from stdout, one event per line. Exit 0 means success, 1 means operation failure, 2 means invalid usage and 3 means the service is unavailable. Check the configured loopback address before starting a service. Bare `switcher` starts the service.
