# Local auth and onboarding

Local auth and onboarding gate browser access behind the private token file or an optional local password, let a user enroll accounts through OpenCode Go key entry, prepared profile import, or simulated sign-in, and let a user lock browser sessions.

## Sub-features

- `auth-gate` redirects an unauthenticated browser visit to `/login` and keeps enrollment hidden until unlocked.
- `auth-token-unlock` unlocks the browser session with `state.db.token` and lands on `/`.
- `enroll-opencode-key` adds a real private OpenCode Go profile from the `+ Add account` dialog without leaking the key.
- `enroll-simulated-login` starts, cancels, and finishes a simulated local login from `/login` and marks it unverified.
- `auth-password-flow` sets a local password in Settings, rejects a wrong password on `/login`, unlocks with the right password, and disables password protection cleanly.
- `auth-lock-session` revokes the browser session from Settings and returns the browser to `/login`.

## How to get to it (user POV)

- Open `/` or `/login` in a browser on the loopback address.
- Choose `+ Add account` or `+ Add` on `/` after unlocking, or use the `Add account` card on `/login`.
- Run `switcher add-key`, `switcher login`, or `switcher login import` in a terminal.
- Open `Settings` on `/` and choose `Lock this session` or `Lock all browser sessions`.

## Driving it with control-switcher

Preconditions:

- Switcher is running and `control-switcher doctor` exits `0` with `ok: true` and `locked: true`.
- `CTL=.agents/skills/verify-switcher/scripts/control-switcher` is set with a fresh `SWITCHER_VERIFY_RUN`.

- **Verify locked redirect.** Visit `/` before unlocking. Run `$CTL browser goto /` and `$CTL browser wait --url /login`. The browser redirects to `/login`, shows `Local access`, and keeps `Add account` hidden.
- **Unlock with management token.** Fill the private token file into the masked input and submit. Run `$CTL browser fill --role textbox --name "Management token" --from-token-file`, `$CTL browser click --role button --name "Unlock"`, and `$CTL browser wait --text "alpha@example.invalid"`. The URL becomes `/` and `#connection` reads `Local`.
- **Enroll OpenCode Go key in browser.** Open `+ Add account`, pick `OpenCode Go` and `Add key`, and submit a synthetic key. Run `$CTL browser click --role button --name "+ Add account"`, `$CTL browser select --role combobox --name "Provider" --value "opencode"`, `$CTL browser select --role combobox --name "Method" --value "key"`, `$CTL browser fill --role textbox --name "Email (optional)" --value "go-user@example.invalid"`, `$CTL browser fill --role textbox --name "OpenCode Go key or test key" --value "synthetic-go-key-only"`, `$CTL browser click --role button --name "Add key"`, and `$CTL browser wait --text "go-user@example.invalid"`. The dialog closes and `go-user@example.invalid` appears under `OpenCode Go` without an `Unverified local placeholder` badge.
- **Confirm stored account via CLI.** Read the persisted state independently. Run `$CTL cli --evidence auth/accounts-after-key.json -- accounts --provider opencode --json`. Exit code is `0`, `profile_ready` is `true`, and stdout does not contain `synthetic-go-key-only`.
- **Cancel and finish simulated login on `/login`.** Navigate to `/login`, start a Claude login, cancel it, then re-enter the fields, start, and finish it. Run `$CTL browser goto /login`, `$CTL browser wait --text "Add account"`, `$CTL browser select --role combobox --name "Provider" --value "claude"`, `$CTL browser fill --role textbox --name "Email (optional)" --value "sim-claude@example.invalid"`, `$CTL browser click --role button --name "Start login"`, `$CTL browser wait --text "Login pending"`, `$CTL browser click --role button --name "Cancel login"`, `$CTL browser wait --text "Login cancelled"`, `$CTL browser select --role combobox --name "Provider" --value "claude"`, `$CTL browser fill --role textbox --name "Email (optional)" --value "sim-claude@example.invalid"`, `$CTL browser click --role button --name "Start login"`, `$CTL browser wait --text "Login pending"`, `$CTL browser click --role button --name "Finish login"`, and `$CTL browser wait --text "Login completed"`.
- **Verify placeholder badge on dashboard.** Return to `/` and inspect the enrolled account. Run `$CTL browser goto /` and `$CTL browser wait --text "sim-claude@example.invalid"`. The Claude card shows `Unverified local placeholder` because simulated login has no prepared harness profile.
- **Capture unlocked proof.** Save snapshot, screenshot, and console log. Run `$CTL browser snapshot --aria --out auth/dashboard-enrolled.aria.txt`, `$CTL browser screenshot --out auth/dashboard-enrolled.png`, and `$CTL browser console --out auth/console.json`.
- **Lock browser session and exercise local password auth.** Open Settings, expand `Security`, set a synthetic local password, lock the session, confirm a wrong password fails, unlock with the local password, then disable the password and lock again. Run `$CTL browser click --role button --name "Settings"`, `$CTL browser wait --text "Security"`, `$CTL browser click --role summary --name "Security"`, `$CTL browser fill --role textbox --name "New password" --value "synthetic-pass-only"`, `$CTL browser click --role button --name "Set or change password"`, `$CTL browser wait --text "Password saved"`, `$CTL browser click --role button --name "Lock this session"`, `$CTL browser wait --url /login`, `$CTL browser select --role combobox --name "Unlock with" --value "password"`, `$CTL browser fill --role textbox --name "Local password" --value "wrong-password"`, `$CTL browser click --role button --name "Unlock"`, `$CTL browser wait --text "invalid"`, `$CTL browser fill --role textbox --name "Local password" --value "synthetic-pass-only"`, `$CTL browser click --role button --name "Unlock"`, `$CTL browser wait --text "alpha@example.invalid"`, `$CTL browser click --role button --name "Settings"`, `$CTL browser wait --text "Security"`, `$CTL browser click --role summary --name "Security"`, `$CTL browser fill --role textbox --name "Current password (if set)" --value "synthetic-pass-only"`, `$CTL browser click --role button --name "Disable password"`, `$CTL browser wait --text "Disable password?"`, `$CTL browser click --role button --name "Disable"`, `$CTL browser wait --text "Password disabled"`, `$CTL browser click --role button --name "Lock this session"`, and `$CTL browser wait --url /login`. The browser rejects the wrong password, unlocks with the configured password, disables password auth after confirmation, and returns to `/login`.
- **Capture locked proof.** Save the post-lock ARIA snapshot. Run `$CTL browser snapshot --aria --out auth/post-lock.aria.txt`. It shows `Local access` and `button "Unlock"`.

## Gotchas

- Browser sessions live in tab-scoped `sessionStorage`. Opening a new tab requires unlocking that tab on `/login` before accessing `/` or `/compact`.
- Never pass the raw contents of `state.db.token` in `--value`. Always use `--from-token-file` so the token stays out of command history and evidence logs.
- Simulated `Sign in` creates a `local:login:` placeholder (`profile_ready: false`) that the shim refuses with exit `126`. Only `OpenCode Go` key entry, `--profile` import, or `--harness` login creates a profile-backed account.
- Clicking `Cancel login` clears the form fields, so re-enter the email if you want a named email on the second attempt.
