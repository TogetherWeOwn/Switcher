# Account switching and policies

Account switching and policies let a user pick the active account for a provider, configure reserve percentage limits and subscription end dates, deactivate and reactivate accounts, and hide, show, or reorder providers from both the dashboard and the CLI.

## Sub-features

- `switch-browser` activates another profile-backed account from its dashboard card and updates the active badge.
- `policy-edit` saves a reserve percentage and subscription end date through the `Account settings` modal.
- `inactive-handoff` marks the active account inactive, moves selection off it, and restores eligibility on reactivation.
- `provider-order-visibility` hides, shows, and reorders providers in the `Providers` dialog without dropping active selections.
- `switch-cli-parity` reads and mutates the same selection and policies through `switcher` CLI commands.

## How to get to it (user POV)

- On `/` under the `Accounts` tab, choose `Activate`, `Reserve & end date`, `Make inactive`, or `Reactivate` on an account card.
- On `/`, choose `Providers` to hide, show, or reorder providers.
- On `/compact`, choose `Activate` or `Make inactive`.
- In a terminal, run `switcher use`, `switcher limit`, `switcher ends`, `switcher inactive`, and `switcher providers`.

## Driving it with control-switcher

Preconditions:

- Switcher is launched with `--seed` (`alpha@example.invalid` active, `beta@example.invalid` standby) and `control-switcher doctor` exits `0`.
- The browser session is unlocked on `/`.

- **Switch active account in browser.** Activate `beta@example.invalid` from its card. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Activate"` and `$CTL browser wait --text "Account selected"`. The `beta@example.invalid` card shows `Active` (disabled) and `Hand-picked`, while `alpha@example.invalid` shows an enabled `Activate` button.
- **Verify selection in CLI.** Read state independently. Run `$CTL cli --evidence switching/after-browser-use.json -- accounts --provider codex --json`. Exit code is `0`; `beta@example.invalid` has `"active": true` and `"hand_picked": true`.
- **Edit reserve and end date in browser.** Open `Reserve & end date` on `beta@example.invalid`, choose custom `37%` and end date `2028-12-31`, and save. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Reserve & end date"`, `$CTL browser wait --text "Account settings"`, `$CTL browser select --role combobox --name "Reserve" --value "custom"`, `$CTL browser fill --role spinbutton --name "Custom %" --value "37"`, `$CTL browser fill --role date --name "End date" --value "2028-12-31"`, `$CTL browser click --role button --name "Save changes"`, and `$CTL browser wait --text "37% reserve"`. The card displays `37% reserve` and `Ends 2028-12-31`.
- **Confirm persisted policy after reload and via CLI.** Reload `/` and check CLI output. Run `$CTL browser goto /`, `$CTL browser wait --text "37% reserve"`, and `$CTL cli --evidence switching/policy-readback.json -- limit beta@example.invalid --json`. Both views report reserve `37` and end date `2028-12-31`.
- **Deactivate active account and verify handoff.** Mark `beta@example.invalid` inactive. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Make inactive"` and `$CTL browser wait --text "Reactivate"`. Selection moves to `alpha@example.invalid`, and `beta@example.invalid` shows `Inactive` with `Activate` disabled.
- **Reactivate and confirm CLI policy edits.** Reactivate `beta@example.invalid`, clear its reserve and end date via CLI, then read back persisted state independently via `switcher status --json` and a browser reload. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Reactivate"`, `$CTL browser wait --text "Make inactive"`, `$CTL cli --evidence switching/clear-limit.json -- limit beta@example.invalid off --json`, `$CTL cli --evidence switching/clear-ends.json -- ends beta@example.invalid off --json`, `$CTL cli --evidence switching/after-clear-readback.json -- limit beta@example.invalid --json`, `$CTL browser goto /`, and `$CTL browser wait --no-text "37% reserve"`. Both the read-only CLI readback and reloaded dashboard report reserve `0` and an empty end date.
- **Hide and show a provider without losing selection.** Open `Providers`, hide `Codex`, confirm CLI selection remains intact, then show `Codex` again. Run `$CTL browser click --role button --name "Providers"`, `$CTL browser wait --text "Hiding keeps the selection"`, `$CTL browser click --within-text "Codex" --role button --name "Hide"`, `$CTL browser wait --within-text "Codex" --role button --name "Show"`, `$CTL cli --evidence switching/hidden-codex-status.json -- status --json`, `$CTL browser click --within-text "Codex" --role button --name "Show"`, and `$CTL browser click --role button --name "Done"`. While hidden, `status --json` still reports `alpha@example.invalid` as `"active": true`.
- **Capture proof.** Save snapshot, screenshot, and console log. Run `$CTL browser goto /`, `$CTL browser wait --text "alpha@example.invalid"`, `$CTL browser snapshot --aria --out switching/dashboard-final.aria.txt`, `$CTL browser screenshot --out switching/dashboard-final.png`, and `$CTL browser console --out switching/console.json`.

## Gotchas

- `End date` rejects dates in the past or more than ten years ahead with HTTP `400`. Use a future date within ten years of the system clock (for example `2028-12-31`).
- Clicking `Activate` while a card is already active fails because the button is disabled (`button "Active" [disabled]`). Check which account is currently active first.
- Account lookup in the CLI fails with exit `1` and an ambiguity error if a substring matches two accounts. Use the full email (`alpha@example.invalid`) or full ID.
- Hiding a provider removes its group from the dashboard UI, but `switcher status --json` still lists its accounts with `"active": true`.
