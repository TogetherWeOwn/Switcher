# Phone pairing and compact panel

Phone pairing and the compact panel provide lightweight switching views. `/compact` mirrors active accounts and quick actions in a narrow window, and `/phone` pairs a mobile browser through host approval while restricting the UI to accounts, usage, limits, and load without admin controls.

## Sub-features

- `compact-quick-switch` renders visible accounts on `/compact`, switches the active account, and reflects the change on `/` and the CLI.
- `phone-request-approve` enables phone access, requests a pending device from `/phone`, and approves it from the host.
- `phone-restricted-tabs` unlocks `/phone` in a `390x800` mobile viewport with zero horizontal overflow and navigates `Accounts`, `Usage`, `Limits`, and `Load`.
- `phone-policy-edit` updates an account's reserve limit from `/phone` and persists it to the host state.
- `phone-revoke` revokes the device from the host and forces `/phone` back to `Unpaired`.

## How to get to it (user POV)

- Choose `Compact ↗` in the dashboard header or visit `/compact`.
- Open `Settings` on `/` under `Phone sessions` (or run `switcher phone on`) and visit `/phone` on a mobile-sized viewport.
- Approve or revoke phone devices from `Settings` on `/` or with `switcher phone approve <id>` and `switcher phone revoke <id> --yes`.

## Driving it with control-switcher

Preconditions:

- Switcher is launched with `--seed` and `control-switcher doctor` exits `0`.
- The browser session is unlocked on `/`.

- **Switch accounts from `/compact`.** Navigate to `/compact`, activate `beta@example.invalid`, and capture proof. Run `$CTL browser goto /compact`, `$CTL browser wait --text "Quick switch"`, `$CTL browser click --within-text "beta@example.invalid" --role button --name "Activate"`, `$CTL browser wait --text "Account selected"`, `$CTL browser snapshot --aria --out phone-compact/compact.aria.txt`, `$CTL browser screenshot --out phone-compact/compact.png`, and `$CTL cli --evidence phone-compact/compact-status.json -- accounts --provider codex --json`. CLI output confirms `beta@example.invalid` is `"active": true`.
- **Enable phone access and request pairing at mobile width.** Enable phone access on the host, resize to `390x800`, open `/phone`, and click `Request access`. Run `$CTL cli --evidence phone-compact/phone-on.json -- phone on --json`, `$CTL browser viewport 390 800`, `$CTL browser goto /phone`, `$CTL browser wait --text "Phone access"`, `$CTL browser click --role button --name "Request access"`, and `$CTL browser wait --text "Check approval"`. The status reads `Pending` and shows a device ID with `HorizontalOverflow: false`.
- **Approve the pending device from host CLI.** List pending phone devices, approve the pending ID, then click `Check approval` in `/phone`. Run `$CTL cli --evidence phone-compact/phone-pending.json -- phone --json`, then approve the reported pending `id` with `$CTL cli --evidence phone-compact/phone-approve.json -- phone approve <device-id> --json`, then run `$CTL browser click --role button --name "Check approval"` and `$CTL browser wait --text "beta@example.invalid"`. The `#connection` status reads `Connected` and the four phone tabs (`Accounts`, `Usage`, `Limits`, `Load`) appear.
- **Edit reserve on phone and walk restricted tabs.** Update `beta@example.invalid` reserve to `25%`, inspect `Usage`, `Limits`, and `Load`, and confirm zero admin controls exist. Run `$CTL browser click --within-text "beta@example.invalid" --role button --name "Reserve & end date"`, `$CTL browser wait --text "Reserve (%)"`, `$CTL browser fill --role spinbutton --name "Reserve (%)" --value "25"`, `$CTL browser click --role button --name "Save"`, `$CTL browser wait --text "25% reserve"`, `$CTL cli --evidence phone-compact/phone-reserve.json -- limit beta@example.invalid --json`, `$CTL browser snapshot --aria --out phone-compact/phone-accounts.aria.txt`, `$CTL browser screenshot --out phone-compact/phone-accounts.png`, `$CTL browser click --role tab --name "Usage"`, `$CTL browser wait --text "Last 30 days"`, `$CTL browser click --role tab --name "Limits"`, `$CTL browser wait --text "Limits"`, `$CTL browser click --role tab --name "Load"`, `$CTL browser wait --text "CPU"`, and `$CTL browser console --out phone-compact/phone-console.json`. CLI output confirms `reserve_limit: 25`, `HorizontalOverflow` stays `false`, and `Settings`, `Quit Switcher`, and `Add account` do not exist on `/phone`.
- **Revoke phone device and verify lockout.** Revoke the device from the host and refresh `/phone`. Run `$CTL cli --evidence phone-compact/phone-revoke.json -- phone revoke <device-id> --yes --json`, `$CTL browser click --role button --name "Refresh"`, and `$CTL browser wait --text "Phone access"`. The phone UI drops back to `Unpaired`, clears its device token, and hides account cards.
- **Capture post-revocation proof.** Save snapshot and restore desktop viewport. Run `$CTL browser snapshot --aria --out phone-compact/phone-revoked.aria.txt` and `$CTL browser viewport 1280 900`.

## Gotchas

- `Request access` on `/phone` uses the browser tab's unlocked `switcher.session` bearer to call `POST /api/phone/access`. If `/phone` is opened in a brand-new tab without unlocking `/login` first, `Request access` returns HTTP `401` and you must either unlock that tab or paste a device token generated by `switcher phone request --json`.
- `/phone` requires phone access to be enabled (`switcher phone on` or `Allow phone sessions` in Settings). Requesting access while disabled returns an error banner.
- Reset the viewport back to `1280 900` if you continue running desktop dashboard checks in the same browser tab.
- Physical phone testing over HTTPS tailnet ingress is outside local loopback verification. This recipe verifies the HTTP `/phone` app and allowlist on loopback.
