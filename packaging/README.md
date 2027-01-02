# Linux packaging

Build the `switcher` binary from `switcher-cli` for the target Linux architecture. A bundle contains `switcher-linux-ARCH` and its `.sha256` sidecar. Use `x86_64` or `aarch64` for `ARCH`. The sidecar starts with the lowercase SHA-256 of the artifact. Obtain the bundle and its checksums from a trusted source.

Run `./install.sh install BUNDLE_DIR` as your user. Switcher uses `~/.local` for the binary and shims, `$XDG_CONFIG_HOME/systemd/user` for the unit, and `$XDG_STATE_HOME/switcher/lifecycle` for its private ownership records. The XDG defaults are `~/.config` and `~/.local/state`. Set `SWITCHER_PREFIX` to install the executable and shims under another absolute prefix. Use the same paths when uninstalling (`./install.sh uninstall BUNDLE_DIR`).

The unit runs `switcher serve`. The user manager can start it without a graphical session. Use `switcher autostart on|off` to manage startup on login, `systemctl --user start switcher.service` to start it immediately, and `--files-only` for staging with a disposable home and no running user manager.

Use `switcher hand-back on --yes` to stop local managed activity and return to native Codex setup, and `switcher hand-back off` to re-enable managed shims. Signed updates verify an Ed25519 manifest signature and artifact SHA-256 via `switcher update check` and `switcher update install --yes`.
