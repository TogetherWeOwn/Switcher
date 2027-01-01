# Working on Switcher

## Project requirements

Recreate [00xmario/Switcher](https://github.com/00xmario/Switcher) in Rust for Linux. Preserve its behavior and all providers, with every graphical control in the web UI. The CLI also acts as a transparent shim. An application such as T3 Code can point its harness binary path at Switcher and continue to work normally while Switcher manages switching. Treat [harness-switch](https://github.com/TogetherWeOwn/harness-switch) as a source of hypotheses.

### Provider access throughout development and operation

1. Every provider request must originate in the supported official harness. Only that harness may use tokens or other authentication to communicate with the provider. This includes sign-in, exchanges, refresh, validation, usage, quota, resets and background work. The same rules cover research, scripts, testing, CI and debugging.
2. Implement each feature without reading provider requests or responses whenever possible.
3. If a feature needs data from that traffic, Switcher may proxy it and read what it needs. Forward each request byte-for-byte as the harness originated it and each response byte-for-byte as the provider returned it. Changing authentication in transit or independently replaying a request would violate these requirements.

Account management is a separate question. Preserve upstream enrollment, import, selection, synchronization and hand-back workflows. The provider rules impose no blanket ban on local credential handling for those workflows. They give no independent permission to access or disclose anyone's secrets.

## Applying the plan

The [scope audit](docs/scope.md) distinguishes these requirements from upstream behavior, proposed implementations and operational safeguards. The [architecture](docs/architecture.md), [provider experiments](docs/providers.md) and [implementation plan](docs/plan.md) are proposals. If an approach fails, record the gap in the [parity matrix](docs/parity.md) and investigate alternatives that meet the requirements.

Keep secrets, private evidence and unresolved security findings out of public commits and public jobs. Follow applicable permissions, isolation, cost, review and CI rules. The [offline inventory check](docs/research.md#reproduce-the-inventory) helps verify coverage when the reference changes.
