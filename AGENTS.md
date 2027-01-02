# Working on Switcher

## Project requirements

Recreate [00xmario/Switcher](https://github.com/00xmario/Switcher) in Rust for Linux. Preserve its behavior and all providers, with every graphical control in the web UI. The CLI also acts as a transparent shim. An application such as T3 Code can point its harness binary path at Switcher and continue to work normally while Switcher manages switching. Treat [harness-switch](https://github.com/TogetherWeOwn/harness-switch) as a source of hypotheses.

### Provider access throughout development and operation

1. Every provider request must originate in the supported official harness. Only that harness may use tokens or other authentication to communicate with the provider. This includes sign-in, exchanges, refresh, validation, usage, quota, resets and background work. The same rules cover research, scripts, testing, CI and debugging.
2. Implement each feature without reading provider requests or responses whenever possible.
3. If a feature needs data from that traffic, Switcher may proxy it and read what it needs. Forward each request byte-for-byte as the harness originated it and each response byte-for-byte as the provider returned it. Changing authentication in transit or independently replaying a request would violate these requirements.

Account management is a separate question. Preserve upstream enrollment, import, selection, synchronization and hand-back workflows. The provider rules impose no blanket ban on local credential handling for those workflows. They give no independent permission to access or disclose anyone's secrets.

## Verification and architecture rules

Run `./scripts/check.sh` locally before opening or updating a PR. CI executes the same command (`--with-browser` on Linux x86-64).

| Rule | Single-owner API or convention | Enforced by |
| --- | --- | --- |
| No Switcher-originated provider HTTP calls or HTTP client crates | Official harness subprocesses only; loopback/peer HTTP lives exclusively in `crates/switcher-control/src/http.rs` | `clippy.toml` (`TcpStream`/`UdpSocket`), `scripts/check-arch.py` (`R01`, `R02`, `R06`) |
| Explicit `flock` unlock on `Drop` (prevents fork/exec fd retention) | `switcher_core::FileLock` (`crates/switcher-core/src/fs_util.rs`) | `clippy.toml` (`File::lock`/`try_lock`), `scripts/check-arch.py` (`R03`) |
| Atomic, explicit-mode file publication (immune to `UMask=0077`) | `switcher_core::StagedFile` (`crates/switcher-core/src/fs_util.rs`) | `clippy.toml` (`std::fs::write`), `scripts/check-arch.py` (`R04`) |
| Bounded subprocess execution with process-group cleanup | `harness::Process` / `harness::run_bounded_status` | `clippy.toml` (`Command::output`/`status`), `scripts/check-arch.py` (`R07`) |
| Minimal `unsafe` boundary | `#![forbid(unsafe_code)]` in `switcher-cli` and `switcher-web`; `unsafe impl Send` confined to `switcher-core/src/sqlite.rs` | Rust compiler, `scripts/check-arch.py` (`R05`) |
| Approved password KDF | `argon2` (`Argon2id`) in `crates/switcher-control/src/http.rs` | `scripts/check-arch.py` (`R08`), `http::tests::argon2_password_round_trip_uses_unique_salts` |
| Single provider registry and auth-override env stripping | `Provider::spec()` (`crates/switcher-core/src/domain.rs`) | Compiler exhaustiveness, `regressions::managed_launch_strips_ambient_auth_overrides_across_all_providers` |
| Single-transaction shim launch view and Antigravity opt-in | `SnapshotReader::read_launch_snapshot()` and `AntigravityMode::allows_multi_switch()` | Types, `regressions::antigravity_requires_explicit_multi_mode_before_switching` |
| Mandatory reset confirmation fields and typed journal receipts | `ResetConfirmation` and `ResetReceipt` (`crates/switcher-control/src/harness.rs`) | Types, `regressions::reset_confirmation_requires_credit_and_revisions_and_rejects_corrupt_journal` |
| Strict lifecycle layout and I/O error propagation | `read_optional_json()` and `check_layout()` (`crates/switcher-control/src/lifecycle.rs`) | `scripts/check-arch.py` (`R12`), `lifecycle::tests` |
| Strict embedded web asset manifest, CSP, and readable source | `switcher_web::ASSETS` (`crates/switcher-web/src/lib.rs`) | `scripts/check-arch.py` (`R09`), `switcher-web/tests/web.rs` |
| Locked Cargo commands in CI and isolated usage fixtures | `./scripts/check.sh` and explicit fixture paths (`import_file`) | `scripts/check-arch.py` (`R10`, `R11`) |
| Dated, approved inline exceptions | `// arch-allow: reason=<why> expires=YYYY-MM-DD approved-by=<handle>` | `scripts/check-arch.py` (`R13`) |

## Applying the plan

The [scope audit](docs/scope.md) distinguishes these requirements from upstream behavior, proposed implementations and operational safeguards. The [architecture](docs/architecture.md), [provider experiments](docs/providers.md) and [implementation plan](docs/plan.md) are proposals. If an approach fails, record the gap in the [parity matrix](docs/parity.md) and investigate alternatives that meet the requirements.

Keep secrets, private evidence and unresolved security findings out of public commits and public jobs. Follow applicable permissions, isolation, cost, review and CI rules. The [offline inventory check](docs/research.md#reproduce-the-inventory) helps verify coverage when the reference changes.
