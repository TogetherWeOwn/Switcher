# Linux packaging

Build the `switcher` binary from `switcher-cli` and the `switcher-lifecycle` helper for the same Linux architecture. A bundle contains `switcher-linux-ARCH`, `switcher-lifecycle-linux-ARCH`, and a `.sha256` sidecar for each. Use `x86_64` or `aarch64` for `ARCH`. The sidecar starts with the lowercase SHA-256 of the corresponding artifact. Obtain the bundle and its checksums from a trusted source.

Run `./install.sh install BUNDLE_DIR` as your user. The helper uses `~/.local` for the binary and shims, `$XDG_CONFIG_HOME/systemd/user` for the unit, and `$XDG_STATE_HOME/switcher/lifecycle` for its private ownership records. The XDG defaults are `~/.config` and `~/.local/state`. Set `SWITCHER_PREFIX` to install the executable and shims under another absolute prefix. Use the same paths when invoking the helper again.

The unit runs `switcher serve`. The user manager can start it without a graphical session. Use the verified helper with `autostart enable`, `autostart disable`, or `autostart status` to manage startup on login. To start the current session independently, use `systemctl --user start switcher.service`. Use `--files-only` for staging and testing with a disposable home and no running user manager.

Use the verified helper with `recover` to roll back an interrupted local operation. It reports files preserved after external edits. Use `./install.sh uninstall BUNDLE_DIR` to remove owned files. Keep the bundle available for uninstall or recovery.

Run the helper with `hand-back --confirm` to stop local managed activity and return to native Codex setup. Supply `PROFILE_ROOT ACCOUNT_ID` after `--confirm` to allow a selected file-backed login to fill a missing native login. Use `re-enable --confirm` to bring the managed shims and previous service settings back.

Signed updates use the separate release manifest schema and a detached signature. The Rust update API accepts a verifier configured by the caller with a trusted release key. The manifest authenticates the version, platform, and binary digest. Supply the verified artifact bytes to install an update. Switcher records any keep-awake intent so its next process can restore it and acknowledge it.
