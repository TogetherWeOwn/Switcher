# Working on Switcher

Read the [design](docs/architecture.md), the [provider evidence](docs/providers.md), and the [plan](docs/plan.md) before implementing a feature. Preserve upstream behavior except for the agreed Linux, Rust, web UI, shim, and provider access changes. An unresolved feature stays on the parity list.

## Provider access applies throughout development

- Only a supported official harness may use provider credentials or originate a provider request. This includes sign-in, refresh, health checks, model lists, quota, billing, and resets. The rule covers research, experiments, scripts, tests, CI, debugging, demos, releases, and background tasks.
- Leave provider credentials and sign-in state with the official tool. Never import, read, copy, exchange, log, or supply a token or key. Store nonsecret profile references and authorized observations only. Never accept a key through Switcher's web forms, flags, or stdin.
- Use documented local commands, machine output, or hooks first. Implement a feature without examining requests or responses whenever possible. Document the missing fact and the alternatives tried before considering observation.
- Any necessary relay must forward the exact bytes once, in order, in both directions. Preserve headers, framing, bodies, errors, and streaming. No injection, normalization, credential changes, independent retries, replay, or response substitution. Do not terminate TLS or enable a relay without proof of the required fidelity. A failure to prove fidelity leaves the feature open.
- Keep the caller's CLI protocol intact too. No extra prompts, synthetic continuations, rewritten usage, hidden refusals, or output banners. Verify new launches separately from running sessions.

## Evidence and publication

1. Inspect upstream source statically. Its programs, tests, and setup scripts can initiate requests. Do not run them against real services or user profiles.
2. Start offline with inert local executables, arbitrary bytes, disposable directories, and no credentials. Keep live evidence private. Only use an authorized official harness for a live check. Never spend a reset to demonstrate support without explicit authorization.
3. Link a behavior to its source, affected clients, acceptance cases, and actual evidence. Distinguish unsupported, unknown, stale, and tested states. A working launch alone does not establish account selection.
4. Keep account identifiers, personal paths, transcripts, payloads, private proof, and unresolved security findings out of public commits and CI. Preserve required review, checks, and release protections. Use isolated execution for untrusted code.
5. Update the management CLI, JSON contract, web and phone views, and agent skill together where applicable. Record gaps in the [parity matrix](docs/parity.md). Run the [offline inventory check](docs/research.md#reproduce-the-inventory) after changing the baseline.

These rules govern provider interaction. Reading public documentation and operating this Git repository do not authorize any provider API test.
