# Dashboard tabs and settings

Dashboard tabs and settings let a user switch between `Accounts`, `Usage`, `Insights`, and `Load` by pointer or keyboard, inspect on-demand per-app host load, change persisted boolean settings, preview or save themes, and manage Desktop conversation pins.

## Sub-features

- `tab-navigation` switches between `Accounts`, `Usage`, `Insights`, and `Load` using clicks and `ArrowRight`/`ArrowLeft` keys.
- `load-per-app` renders host CPU and memory metrics and fetches per-app process load only after opening `Per-app load`.
- `boolean-settings` toggles persisted preferences such as `Compact cards` and `Merge accounts` and matches `switcher settings --json`.
- `appearance-preview-save` previews theme and mode changes, reverts on `Cancel preview`, and persists on `Save appearance`.
- `desktop-pins` pins and unpins a conversation scope to an account inside `Settings`.

## How to get to it (user POV)

- Click `Accounts`, `Usage`, `Insights`, or `Load` in the dashboard tab bar on `/`, or focus a tab and press `ArrowRight`, `ArrowLeft`, `Home`, or `End`.
- On the `Load` tab, click `Per-app load` to expand process readings.
- Choose `Settings` in the dashboard header to edit preferences, appearance, power, Desktop pins, and access controls.
- In a terminal, run `switcher settings`, `switcher load`, `switcher insights`, `switcher forecast`, and `switcher desktop`.

## Driving it with control-switcher

Preconditions:

- Switcher is launched with `--seed` and `control-switcher doctor` exits `0`.
- The browser session is unlocked on `/`.

- **Navigate tabs with keyboard.** Move from `Accounts` to `Usage` via `ArrowRight`, then inspect `Insights` and `Load`. Run `$CTL browser press --role tab --name "Accounts" --key ArrowRight`, `$CTL browser wait --text "Import local usage logs"`, `$CTL browser click --role tab --name "Insights"`, `$CTL browser wait --text "Archive totals"`, `$CTL browser click --role tab --name "Load"`, and `$CTL browser wait --text "This computer"`. Each tab panel becomes visible and its matching tab reports `[selected]`.
- **Inspect on-demand per-app load.** Expand `Per-app load` on the `Load` tab. Run `$CTL browser click --role summary --name "Per-app load"`, `$CTL browser wait --text "CPU"`, and `$CTL browser snapshot --aria --out tabs-settings/load-tab.aria.txt`. Host CPU/Memory readings and the per-app list appear.
- **Toggle boolean setting and verify in CLI.** Open `Settings`, toggle `Compact cards`, and read back via CLI. Run `$CTL browser click --role button --name "Settings"`, `$CTL browser wait --text "Appearance"`, `$CTL browser click --role checkbox --name "Compact cards"`, `$CTL browser wait --text "Saved"`, and `$CTL cli --evidence tabs-settings/settings.json -- settings --json`. CLI output reports `"compact_accounts": true`.
- **Preview, cancel, and save appearance.** Change `Mode` to `dark`, cancel preview, then select `Ember` and save. Run `$CTL browser select --role combobox --name "Mode" --value "dark"`, `$CTL browser snapshot --aria --out tabs-settings/preview-dark.aria.txt`, `$CTL browser click --role button --name "Cancel preview"`, `$CTL browser select --role combobox --name "Theme" --value "ember"`, `$CTL browser click --role button --name "Save appearance"`, and `$CTL browser wait --text "Appearance saved"`. The preview snapshot reports `Theme: graphite (dark)`, and after reload the saved theme remains `ember`.
- **Pin and unpin a Desktop conversation.** Fill `Scope`, `Conversation ID`, and `Account ID`, submit `Pin conversation`, confirm via CLI, click `Unpin`, then read back via CLI to prove persistence. Run `$CTL browser fill --role textbox --name "Scope" --value "verify-scope"`, `$CTL browser fill --role textbox --name "Conversation ID" --value "conv-1"`, `$CTL browser fill --role combobox --name "Account ID" --value "alpha@example.invalid"`, `$CTL browser click --role button --name "Pin conversation"`, `$CTL browser wait --text "verify-scope / conv-1"`, `$CTL cli --evidence tabs-settings/desktop-pins.json -- desktop --json`, `$CTL browser click --within-text "verify-scope / conv-1" --role button --name "Unpin"`, `$CTL browser wait --no-text "verify-scope / conv-1"`, and `$CTL cli --evidence tabs-settings/desktop-after-unpin.json -- desktop --json`. The first CLI snapshot shows the pinned conversation and the post-unpin CLI readback confirms `conv-1` is gone.
- **Close settings and verify persistence across reload.** Close the dialog, reload `/`, and capture proof. Run `$CTL browser click --role button --name "Done"`, `$CTL browser goto /`, `$CTL browser wait --text "alpha@example.invalid"`, `$CTL browser snapshot --aria --out tabs-settings/dashboard-ember.aria.txt`, `$CTL browser screenshot --out tabs-settings/dashboard-ember.png`, and `$CTL browser console --out tabs-settings/console.json`. The ARIA snapshot reports `Theme: ember (system)` and zero JavaScript exceptions.

## Gotchas

- Opening `Settings` probes `/api/desktop-relay/status` and `/api/desktop-relay/pins` before falling back to `/api/desktop-relay`. Those two HTTP `404` responses appear in `browser console` under `source: "network"` and are expected on the current service. Zero `source: "exception"` or `source: "console"` errors must occur.
- `Account ID` in `Desktop pins` uses a `<datalist>` suggesting account IDs, so typing an account ID or label that matches what you check in `switcher desktop --json` works cleanly.
- Appearance lives in browser `localStorage`, not SQLite. Reloading the same browser tab preserves `ember`, while a different browser profile starts on `graphite`.
- When testing `Usage`, an empty run shows `No usage collected for this range yet.` until local harness logs exist and are imported.
