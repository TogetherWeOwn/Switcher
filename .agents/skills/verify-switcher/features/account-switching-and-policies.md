# Account switching and policies

Account switching and policies let a user pick the active account for a provider, configure reserve percentage limits, subscription end dates, and automatic reset overrides, deactivate, reactivate, or remove accounts, and hide, show, or reorder providers from both the dashboard and the CLI.

## Sub-features

- `switch-browser` activates another profile-backed account from its dashboard card and updates the active pill and button.
- `policy-edit` saves a reserve percentage, subscription end date, and weekly or Fable auto-reset overrides through the `Account settings` modal.
- `inactive-handoff` marks the active account inactive, moves selection off it, and restores eligibility on reactivation.
- `account-remove` removes a local account from `More actions` or `switcher remove --yes` with confirmation and failover.
- `provider-order-visibility` hides, shows, and reorders providers in the `Providers` dialog without dropping active selections.
- `switch-cli-parity` reads and mutates the same selection and policies through `switcher` CLI commands.

## How to get to it (user POV)

- On `/` under the `Accounts` tab, choose `Activate`, `Reserve & end date`, `Make inactive`, `Reactivate`, or `More actions` (`Reauthenticate`, `Use banked reset`, `Refresh usage`, `Remove`) on an account card.
- On `/`, choose `Providers` to hide, show, or reorder providers.
- On `/compact`, choose `Activate`, `Make inactive`, or `Reactivate`.
- On `/phone`, choose `Activate`, `Reserve & end date`, `Make inactive`, `Reactivate`, `Refresh usage`, or `Use banked reset`.
- In a terminal, run `switcher accounts`, `switcher use`, `switcher limit`, `switcher ends`, `switcher inactive`, `switcher auto-reset`, `switcher fable-reset`, `switcher remove --yes`, and `switcher providers`.

## Driving it with control-switcher

Preconditions:

- Switcher is launched with `--seed` (`alpha@example.invalid` active, `beta@example.invalid` standby) and `control-switcher doctor` exits `0`.
- The browser session is unlocked on `/`.

- **Switch active account in browser.** Activate `beta@example.invalid` from its card. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Activate"`, `$CTL browser wait --text "Account selected"`, and `$CTL browser wait --within-text "beta@example.invalid" --role button --name "Active"`. The `beta@example.invalid` card shows `In Codex`, `Active` (disabled), and `Hand-picked`, while `alpha@example.invalid` shows an enabled `Activate` button.
- **Verify selection in CLI.** Read state independently. Run `$CTL cli --evidence switching/after-browser-use.json -- accounts --provider codex --json`. Exit code is `0`; `beta@example.invalid` has `"active": true` and `"hand_picked": true`.
- **Edit reserve, end date, and reset overrides in browser.** Open `Reserve & end date` on `beta@example.invalid`, choose custom `37%`, end date `2028-12-31`, `Auto-use reset` `On`, and `Auto-use Fable reset`, then save. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Reserve & end date"`, `$CTL browser wait --text "Account settings"`, `$CTL browser select --role combobox --name "Reserve" --value "custom"`, `$CTL browser fill --role spinbutton --name "Custom %" --value "37"`, `$CTL browser fill --role date --name "End date" --value "2028-12-31"`, `$CTL browser select --role combobox --name "Auto-use reset" --value "true"`, `$CTL browser click --role checkbox --name "Auto-use Fable reset"`, `$CTL browser click --role button --name "Save changes"`, and `$CTL browser wait --text "37% reserve"`. The card displays `37% reserve` and `Ends 2028-12-31`.
- **Confirm persisted policy after reload and via CLI.** Reload `/` and check CLI output. Run `$CTL browser goto /`, `$CTL browser wait --text "Ends 2028-12-31"`, and `$CTL cli --evidence switching/policy-readback.json -- limit beta@example.invalid --json`. Both views report reserve `37`, end date `2028-12-31`, `auto_use_override: true`, and `auto_use_fable: true`.
- **Deactivate active account and verify handoff.** Mark `beta@example.invalid` inactive. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Make inactive"`, `$CTL browser wait --within-text "beta@example.invalid" --role button --name "Reactivate"`, and `$CTL browser wait --within-text "alpha@example.invalid" --role button --name "Active"`. Selection moves to `alpha@example.invalid` (`In Codex`, `Active` disabled, without `Hand-picked`), and `beta@example.invalid` shows `Inactive` with `Activate` disabled.
- **Reactivate and confirm CLI policy edits.** Reactivate `beta@example.invalid`, clear its reserve, end date, and reset overrides via CLI, then read back persisted state via `switcher limit` and a browser reload. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Reactivate"`, `$CTL browser wait --within-text "beta@example.invalid" --role button --name "Make inactive"`, `$CTL cli --evidence switching/clear-limit.json -- limit beta@example.invalid off --json`, `$CTL cli --evidence switching/clear-ends.json -- ends beta@example.invalid off --json`, `$CTL cli --evidence switching/clear-fable.json -- fable-reset beta@example.invalid off --json`, `$CTL cli --evidence switching/clear-reset.json -- auto-reset beta@example.invalid global --json`, `$CTL cli --evidence switching/after-clear-readback.json -- limit beta@example.invalid --json`, `$CTL browser goto /`, and `$CTL browser wait --no-text "37% reserve"`. Both the CLI readback and reloaded dashboard report reserve `0`, an empty end date, `auto_use_override: null`, and `auto_use_fable: false`.
- **Reorder, hide, and show a provider without losing selection.** Open `Providers`, move `Codex` up, verify the order in CLI, hide `Codex`, confirm selection remains intact, show `Codex`, restore its order, and close the dialog. Run `$CTL browser click --role button --name "Providers"`, `$CTL browser wait --text "Hiding keeps the selection"`, `$CTL browser click --role button --name "Move Codex up"`, `$CTL browser wait --text "Saved"`, `$CTL cli --evidence switching/providers-reordered.json -- providers --json`, `$CTL browser click --within-text "Codex" --role button --name "Hide"`, `$CTL browser wait --within-text "Codex" --role button --name "Show"`, `$CTL cli --evidence switching/hidden-codex-status.json -- status --json`, `$CTL browser click --within-text "Codex" --role button --name "Show"`, `$CTL browser wait --within-text "Codex" --role button --name "Hide"`, `$CTL browser click --role button --name "Move Codex down"`, `$CTL browser wait --text "Saved"`, and `$CTL browser click --role button --name "Done"`. While hidden, `status --json` still reports `alpha@example.invalid` as `"active": true`, and `providers --json` reflects the updated `sort_order`.
- **Remove a disposable account from `More actions`.** When verifying removal (for example on an extra enrolled account), expand `More actions`, click `Remove`, confirm in `#confirm`, and verify via `switcher accounts --json`. Run `$CTL browser click --within-text "<account>" --role summary --name "More actions"`, `$CTL browser click --within-text "<account>" --role button --name "Remove"`, `$CTL browser wait --text "Remove account?"`, `$CTL browser click --within "#confirm" --role button --name "Remove"`, and `$CTL browser wait --text "Account removed"`.
- **Capture proof.** Save snapshot, screenshot, and console log. Run `$CTL browser goto /`, `$CTL browser wait --text "alpha@example.invalid"`, `$CTL browser snapshot --aria --out switching/dashboard-final.aria.txt`, `$CTL browser screenshot --out switching/dashboard-final.png`, and `$CTL browser console --out switching/console.json`.

## Gotchas

- `End date` rejects dates in the past or more than ten years ahead with HTTP `400`. Use a future date within ten years of the system clock (for example `2028-12-31`).
- `switcher limit ACCOUNT 0` exits `2` (`1..=95`). Pass `off` in the CLI to clear a reserve limit.
- `switcher fable-reset ACCOUNT off` sets `auto_use_override` to `false` rather than `null`. Follow it with `switcher auto-reset ACCOUNT global` when restoring the default global override.
- Scope the wait after clicking `Reactivate` with `--within-text "<email>" --role button --name "Make inactive"`. An unscoped `--text "Make inactive"` matches the active sibling card immediately.
- Wait for the `Hide` or `Show` button state change inside the `Providers` dialog before clicking `Done`. Dialog close buttons ignore clicks while a mutation request is in flight.
- Clicking `Activate` while a card is already active fails because the button is disabled (`button "Active" [disabled]`). Check which account is currently active first.
- Account lookup in the CLI fails with exit `1` and an ambiguity error if a substring matches two accounts (or the same email exists under two providers). Use the full email, `provider:email`, or full ID.
- Hiding a provider removes its group from `/` and `/compact`, while `switcher status --json` and `/phone` still list its accounts with `"active": true`.
