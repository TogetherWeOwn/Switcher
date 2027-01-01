# Source research

The first question was whether a new launcher could preserve the original product while delegating every provider operation to official tools. The source supports a launcher experiment. It also shows why implementing that experiment alone would miss much of the product.

## Baselines

| Material | Fixed revision | What it establishes |
| --- | --- | --- |
| [00xmario/Switcher v1.55.0](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/VERSION) | `a72a92166502d4dd0cd61e33989cd86aa16ddb94` | Product scope, Linux differences, UX, settings, and management contracts |
| [TogetherWeOwn/harness-switch](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/README.md) | `2744952814d4df6f79cbc36258219c797c2e5660` | Alternative launch, observation, ranking, and recovery mechanisms |
| [T3 Code](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/codexLaunchArgs.ts) | `d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4` | Selected client launch paths. Other builds and clients require separate tests. |

Both reference projects were cloned. The T3 Code evidence comes from selected source files at one commit. No reference program, provider client, upstream test, or installer ran. Only the [offline prototypes](experiments.md) ran. Public vendor documentation describes possible interfaces. It does not show that they work with the installed version, plan, account, or host.

## Research workflow and exit criteria

1. Freeze the revisions and the [provider boundary](../AGENTS.md). Compare production registrations with the manuals and test declarations.
2. Count the named interfaces before mapping them to [user workflows](parity.md). Flag assumptions that cannot survive the new provider boundary.
3. Inspect the client and each [official tool](providers.md). Try to disprove proposed mechanisms with source and offline counterexamples.
4. Compare process and state ownership designs. Publish the evidence, known conflicts, and [next experiments](plan.md) before application code.
5. Check every source pointer against the pins, reproduce the inventory and experiments, and verify the published Git revision and documents. Keep one [decision log](decisions.tsv).

Planning is complete when the inventory reproduces, every provider has an evidence path and a falsifier, and each workflow has a proposed owner and acceptance test. Product verification remains separate. Only a working equivalent earns parity.

## What the Go project does

- [Startup](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/main.go#L340-L365) wires seven providers into shared account and routing state. [The listeners](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/main.go#L581-L650) expose management, web views, forwarding, and paired access. One registered path per provider does not establish that the official tool uses it. Antigravity is the counterexample.
- The [provider interface](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/provider/provider.go#L316-L348) combines authentication, refresh, request authorization, and usage. [Forwarding](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/proxy/proxy.go#L1382-L1407) builds a new request and applies credentials. [Desktop handling](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/desktoprelay/forward.go#L351-L390) can retry a rejection. None of these transport implementations meet the new contract.
- [Selection after a quota observation](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/proxy/autoswitch.go#L110-L180) ranks candidates by available room, plan, and ending date. [Failover after a refusal](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/proxy/routing.go#L68-L126) has different priorities. They need separate decision tables. Neither entitles Switcher to resend an operation.
- [Linux already has a server, tray, and dashboard](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/docs/linux.md#L22-L47). The Linux port must move tray and macOS menu actions into the compact web panel. The separate [phone handler](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/phone/handler.go#L72-L91) limits what a paired phone can do. A responsive dashboard alone loses those restrictions.
- The management CLI is a client of the running Switcher service. [Its coverage test](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/cli/coverage_test.go#L17-L96) tracks exceptions, commands, settings, and the bundled agent skill. Preserve that contract alongside the new harness paths.
- The [T3 hub](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/mgmtapi/mgmtapi.go#L1-L12) includes a credential-bearing general API call. The path-based T3 integration works at a different layer. Quota presentation and local exhaustion reset need their own tests. The generic authenticated relay is incompatible.

## Where the references disagree

| Claim to check | Source result | Planning consequence |
| --- | --- | --- |
| Banked resets are app-only | The [CLI introduction](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/docs/cli.md#L1-L8) says so, but [the command table](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/cli/cli.go#L73-L112) registers `reset` with `--yes`. | Keep the confirmed CLI operation in scope. Test that repeating it cannot spend the next credit. |
| The Linux target already includes every Mac behavior | [The platform table](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/docs/linux.md#L24-L41) excludes Desktop session sync on Linux. | Track it as an open platform gap. Never count lack of a Linux implementation as parity. |
| T3 accepts only a binary named `agy` | [harness-switch's recipe](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/README.md#L139-L150) says so. T3 [checks both candidate and real paths](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/AntigravityInstallation.ts#L947-L990) and [allows two names](https://github.com/pingdotgg/t3code/blob/d7c5fdb3d61cf45af8ca3d2446e61d5d8a3a73a4/apps/server/src/provider/managedRelease.ts#L56-L60). | Use `agy` for the first test. Include `antigravity` and an unrelated basename as controls. |
| Seeing a quota means knowing the billed identity | The upstream [Desktop notes](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/docs/README.md#L24-L43) distinguish routing, sign-in, and billing. | Display the selected profile, reported identity, and usage source separately. |

## Which harness-switch ideas survive

| Hypothesis and source | Decision | Evidence that could change it |
| --- | --- | --- |
| [Executable dispatch and Unix exec](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/launch.rs#L360-L413) and [process replacement](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/launch.rs#L593-L618) can preserve the CLI | Prototype first. The inert target retained its PID and terminal. | A real client rejects the path, loses updates, or changes session behavior. |
| [Rank every new start](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/rank.rs#L463-L490) | Reject as the default. Keep the upstream user's selection and explicit switching rules. | A pinned Switcher workflow requires that exact ranking for that event. |
| [Associate a session with its prior profile](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/sessions.rs#L1-L20) | Test only where the official CLI exposes a stable session binding. A generic launch cannot see future chat IDs. | A supported native resume moves a session safely and preserves approvals. |
| [Ask official CLIs for facts](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/refresh.rs#L1-L15) | Evaluate documented read-only operations outside the caller's session. Avoid blocking launches and hidden prompts. | Conflicting data, side effects, or a requirement to use credentials directly disables that operation. |
| [Rewrite pooled usage](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/rewrite.rs#L1-L17), [send a continuation](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/claude.rs#L401-L420), or [drain and replace a Codex process](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/crates/harness-switch/src/codex/drain.rs#L1-L16) | Reject those implementations. They change what clients see or what they ask for. | Only an official, client-transparent handoff can satisfy the original outcome. |
| [Remote run accounting and a usage API](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/README.md#L410-L449) belong in the port | No independent product requirement. Compare only against upstream sharing and management. | A missing upstream workflow requires an equivalent capability. |

## Reproduce the inventory

Use a trusted Git executable and Python 3. The check reads pinned Git objects without building or importing upstream code. Run it at this repository's root.

```sh
git clone --no-checkout https://github.com/00xmario/Switcher.git ../switcher-reference
python3 -I -S docs/inventory.py ../switcher-reference
```

[The inventory](inventory.tsv) contains 175 source entries. The baseline has 7 provider identifiers, 38 management command registrations, 7 server or utility entry names, 7 CLI-editable boolean settings, and 4 main dashboard tabs. It also contains 87 literal method and path registrations under `internal/server` and `internal/mgmtapi`, 12 dynamically registered Desktop routes, and 13 phone allowlist entries. The allowlist overlaps other rows. These totals describe declarations, not unique features or verified endpoints.

The first three columns come from source. The last column maps each entry to [workflows](parity.md) by engineering judgment. The checker validates exact names and locations, known workflow IDs, and coverage of both sides. A human must still verify that each mapping makes sense.

The checker passed on the recorded inventory. In separate disposable copies, removing the Copilot provider, changing a line number, or assigning an unknown workflow each produced exit code 1. To repeat one negative control, run these commands from the same directory.

```sh
scratch=$(mktemp -d)
cp docs/inventory.py docs/parity.md "$scratch"
grep -v '^provider[[:space:]]copilot[[:space:]]' docs/inventory.tsv > "$scratch/inventory.tsv"
python3 -I -S "$scratch/inventory.py" ../switcher-reference
```

The patterns cover the named registries at this pin. They exclude static assets, arbitrary handler logic, dynamic callbacks, command options, and routes outside the named sets. Inspect [main entry dispatch](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/main.go#L106-L184), [web routes](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/main.go#L782-L818), [phone pairing](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/internal/phone/handler.go#L155-L185), and the [feature matrix](parity.md) as well. On a new pin, review registration styles before changing the recorded rows.

## Attribution and distribution

The [upstream MIT notice](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/LICENSE) identifies Mario Makdis. The [comparison project's MIT notice](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/LICENSE) identifies TogetherWeOwn. Keep those notices with any reused material. Check [third-party notices](https://github.com/00xmario/Switcher/blob/a72a92166502d4dd0cd61e33989cd86aa16ddb94/THIRD_PARTY_NOTICES.md) and [branding terms](https://github.com/TogetherWeOwn/harness-switch/blob/2744952814d4df6f79cbc36258219c797c2e5660/TRADEMARK.md) before reusing assets or publishing a build. These notes describe independent research. The port's distribution license, visual assets, and signing identity remain release decisions.
