# Working on Switcher

Switcher is a Linux Rust port of [00xmario/Switcher](https://github.com/00xmario/Switcher) with all graphical controls in the web UI and a transparent CLI shim for applications such as T3 Code. Treat [harness-switch](https://github.com/TogetherWeOwn/harness-switch) as a source of hypotheses only.

## Provider access rules

1. Every provider request must originate in the supported official harness. Only that harness may use tokens or other authentication to communicate with the provider, including sign-in, refresh, validation, usage, quota, resets, background work, research, scripts, tests, CI, and debugging.
2. Implement each feature without reading provider traffic whenever possible.
3. When a feature must read provider traffic, proxy and forward every request and response byte-for-byte without changing authentication or replaying requests.

Local account management (enrollment, import, selection, sync, and hand-back) is separate from provider requests and grants no permission to access or disclose private secrets. Keep secrets, private evidence, and unresolved security findings out of public commits and public jobs.

## Verification

Run `./scripts/check.sh` before opening or updating a PR. CI runs the same command (`--with-browser` on Linux x86-64).
