# Dashboard tabs and settings

Dashboard tabs and settings let a user switch between `Accounts`, `Usage`, `Insights`, and `Load` by pointer or keyboard, inspect on-demand per-app host load, change persisted boolean settings, switch color mode from the header or preview and save themes in Settings, and manage Desktop conversation pins.

## Sub-features

- `tab-navigation` switches between `Accounts`, `Usage`, `Insights`, and `Load` using clicks and `ArrowRight`/`ArrowLeft`/`Home`/`End` keys.
- `load-per-app` renders host CPU, memory, and GPU metrics and fetches per-app process load only after opening `Per-app load`.
- `boolean-settings` toggles persisted preferences such as `Compact cards` and `Merge accounts` and matches `switcher settings --json`.
- `appearance-preview-save` previews theme and mode changes in Settings (via preset tiles, comboboxes, `Custom 1` to `Custom 8` accent picker, or `Blur addresses`), reverts on `Cancel preview`, persists on `Save appearance`, and saves immediately from the header `Color mode` buttons (`Light mode`, `System mode`, `Dark mode`).
- `desktop-pins` pins and unpins a conversation scope to an account inside `Settings`.

## How to get to it (user POV)

- Click `Accounts`, `Usage`, `Insights`, or `Load` in the dashboard tab bar on `/`, or focus a tab and press `ArrowRight`, `ArrowLeft`, `Home`, or `End`.
- Use the `Usage` toolbar (`Import local usage logs`, `Range`, `Measure`, `Group by`), the `Insights` toolbar (`Range`, `Burn rate`, `Forecast`, `Weekday values`, `Hourly values`), and the `Load` toolbar (`Layout`, `Per-app load`).
- Choose `Light mode`, `System mode`, or `Dark mode` in the dashboard header `Color mode` group for immediate mode switching.
- Choose `Settings` in the dashboard header to edit `Accounts & switching`, `Appearance`, `Agent skill`, `Desktop` (keep-awake, startup, updates), `Desktop pins` (including `Claude session sync`), `Harness management`, and `Local access`.
- In a terminal, run `switcher settings`, `switcher load`, `switcher insights`, `switcher forecast`, `switcher desktop`, `switcher skill`, `switcher awake`, `switcher autostart`, `switcher update`, `switcher setup`, `switcher hand-back`, `switcher antigravity`, and `switcher share`.

## Driving it with control-switcher

Preconditions:

- Switcher is launched with `--seed` and `control-switcher doctor` exits `0`.
- The browser session is unlocked on `/`.

- **Navigate tabs with keyboard.** Move from `Accounts` to `Usage` via `ArrowRight`, then inspect `Insights` and `Load`. Run `$CTL browser press --role tab --name "Accounts" --key ArrowRight`, `$CTL browser wait --text "Import local usage logs"`, `$CTL browser click --role tab --name "Insights"`, `$CTL browser wait --text "Forecast"`, `$CTL browser click --role tab --name "Load"`, and `$CTL browser wait --text "This computer"`. Each tab panel becomes visible and its matching tab reports `[selected]`.
- **Inspect on-demand per-app load.** Expand `Per-app load` on the `Load` tab and wait for `#programs` to populate. Run `$CTL browser click --role summary --name "Per-app load"`, `$CTL browser wait --selector "#programs > *"`, and `$CTL browser snapshot --aria --out tabs-settings/load-tab.aria.txt`. Host readings and the per-app list appear.
- **Toggle boolean setting and verify in CLI.** Open `Settings`, toggle `Compact cards`, and read back via CLI. Run `$CTL browser click --role button --name "Settings"`, `$CTL browser wait --text "Appearance"`, `$CTL browser click --role checkbox --name "Compact cards"`, `$CTL browser wait --text "Saved"`, and `$CTL cli --evidence tabs-settings/settings.json -- settings --json`. CLI output reports `"compact_accounts": true`.
- **Preview, cancel, and save appearance.** Change `Mode` to `dark`, cancel preview, choose the `Ember` preset tile, and save. Run `$CTL browser select --role combobox --name "Mode" --value "dark"`, `$CTL browser snapshot --aria --out tabs-settings/preview-dark.aria.txt`, `$CTL browser click --role button --name "Cancel preview"`, `$CTL browser click --role button --name "Ember"`, `$CTL browser click --role button --name "Save appearance"`, and `$CTL browser wait --text "Appearance saved"`. The preview snapshot reports `Theme: graphite (dark)`, and after save the theme becomes `ember`.
- **Pin and unpin a Desktop conversation.** Fill `Scope`, `Conversation ID`, and `Account ID`, submit `Pin conversation`, confirm via CLI, click `Unpin`, then read back via CLI to prove persistence. Run `$CTL browser fill --role textbox --name "Scope" --value "verify-scope"`, `$CTL browser fill --role textbox --name "Conversation ID" --value "conv-1"`, `$CTL browser fill --role combobox --name "Account ID" --value "alpha@example.invalid"`, `$CTL browser click --role button --name "Pin conversation"`, `$CTL browser wait --text "verify-scope / conv-1"`, `$CTL cli --evidence tabs-settings/desktop-pins.json -- desktop --json`, `$CTL browser click --within-text "verify-scope / conv-1" --role button --name "Unpin"`, `$CTL browser wait --no-text "verify-scope / conv-1"`, and `$CTL cli --evidence tabs-settings/desktop-after-unpin.json -- desktop --json`. The first CLI snapshot shows the pinned conversation and the post-unpin CLI readback confirms `conv-1` is gone.
- **Close settings, switch header color mode, and verify persistence across reload.** Close the dialog, click `Dark mode` in the header, reload `/`, and capture proof. Run `$CTL browser click --role button --name "Done"`, `$CTL browser click --role button --name "Dark mode"`, `$CTL browser goto /`, `$CTL browser wait --text "alpha@example.invalid"`, `$CTL browser snapshot --aria --out tabs-settings/dashboard-ember-dark.aria.txt`, `$CTL browser screenshot --out tabs-settings/dashboard-ember-dark.png`, and `$CTL browser console --out tabs-settings/console.json`. The ARIA snapshot reports `Theme: ember (dark)` and zero JavaScript or HTTP `404` errors from opening `Settings`.

## Gotchas

- Opening `Settings` calls nine status endpoints, including `GET /api/desktop-relay`, and all nine return HTTP `200`. Zero `404` network errors or JavaScript exceptions should appear in `browser console`.
- On `Load`, wait on `--selector "#programs > *"` after clicking `Per-app load`. Waiting on `--text "CPU"` resolves immediately against the host summary card before per-app data arrives. First-sample host CPU also reads `Unknown` until the next 3-second sample computes a delta.
- On `Insights`, `Archive totals` is a screen-reader-only heading. Use visible headings such as `Forecast` or `Activity` when waiting for rendered content.
- `Save appearance` is a no-op when no preview change is pending, and closing `Settings` discards unsaved preview changes. The header `Color mode` buttons (`Light mode`, `System mode`, `Dark mode`) save immediately to `localStorage` without showing an `Appearance saved` banner.
- `Account ID` in `Desktop pins` uses a `<datalist>` suggesting account IDs, so typing an account ID or label that matches what you check in `switcher desktop --json` works cleanly.
- Appearance lives in browser `localStorage`, not SQLite. Reloading the same browser tab preserves `ember`, while a different browser profile starts on `graphite`.
- When testing `Usage`, an empty run shows `No usage collected for this range yet.` until local logs exist and are imported.
