#!/usr/bin/env python3

from __future__ import annotations

import pathlib
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass

REPO = pathlib.Path(__file__).resolve().parent.parent
CHECKER = REPO / "scripts/check-arch.py"


@dataclass(frozen=True)
class HistoryReplay:
    rule: str
    sha: str
    expected: str
    description: str


REAL_HISTORY_REPLAYS: list[HistoryReplay] = [
    HistoryReplay(
        "R02-no-raw-sockets-outside-transport",
        "719f5e5",
        "crates/switcher-web/src/server.rs:",
        "PR #10: standalone web server opened TcpListener outside transport owner",
    ),
    HistoryReplay(
        "R03-no-raw-flock",
        "c441434",
        "crates/switcher-state/src/lib.rs:",
        "PR #21: StateStore used raw File::try_lock without explicit Drop unlock (fixed in 2857cf6)",
    ),
    HistoryReplay(
        "R03-no-raw-flock",
        "8832758",
        "crates/switcher-control/src/adapters.rs:",
        "main before refactor: adapters/codex/skill/lifecycle called raw File::lock() without explicit Drop unlock",
    ),
    HistoryReplay(
        "R05-unsafe-boundary",
        "8832758",
        "crates/switcher-control/src/lib.rs:",
        "main before refactor: blanket `unsafe impl Send for Service` and missing `#![forbid(unsafe_code)]` on cli/web",
    ),
    HistoryReplay(
        "R07-bounded-subprocess",
        "acb4fca",
        "crates/switcher-harness-claude/src/observe.rs:",
        "PR #16: Claude and Antigravity probes called unbounded Command::output() (fixed in dd55ca5)",
    ),
    HistoryReplay(
        "R07-bounded-subprocess",
        "8832758",
        "crates/switcher-control/src/lifecycle.rs:107:",
        "main before refactor: lifecycle.rs called unbounded Command::new(\"systemctl\").status()",
    ),
    HistoryReplay(
        "R08-approved-kdf",
        "8e16d3c",
        "crates/switcher-control/src/http.rs:151:",
        "PR #19: production handwritten PBKDF2-SHA256 triggered CodeQL alerts (fixed with Argon2id in 0f20442)",
    ),
    HistoryReplay(
        "R09-web-assets",
        "99116b1",
        "crates/switcher-web/assets/app.css:1: web asset appears minified",
        "PR #27 pass 3: minified themes.css/app.css/app.js/index.html to chase LOC target (restored in c78ab13)",
    ),
    HistoryReplay(
        "R10-ci-locked",
        "71b3431",
        ".github/workflows/ci.yml:19:",
        "PR #3: CI ran unlocked `cargo clippy` before `cargo test --locked` (fixed in f486d4e)",
    ),
    HistoryReplay(
        "R11-no-ambient-test-home",
        "0ce7d03",
        "crates/switcher-control/src/usage.rs:1213:",
        "PR #27 pass 1: usage unit test called import_home(), reading ambient $CODEX_HOME (fixed in 354a310)",
    ),
    HistoryReplay(
        "R12-lifecycle-read-safety",
        "c78ab13",
        "crates/switcher-control/src/lifecycle.rs:167:",
        "PR #27 pass 4: `if let Some(layout)` accepted lifecycle records missing layout (fixed in 195b505)",
    ),
    HistoryReplay(
        "R12-lifecycle-read-safety",
        "195b505",
        "crates/switcher-control/src/lifecycle.rs:352:",
        "PR #27 pass 5: `if let Ok(bytes) = fs::read(&hb_path)` swallowed unreadable hand-back errors (fixed in 6839b28)",
    ),
]


def extract_commit(sha: str, dest: pathlib.Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    archive = subprocess.run(
        ["git", "-C", str(REPO), "archive", sha],
        check=True,
        capture_output=True,
    )
    subprocess.run(
        ["tar", "-x", "-C", str(dest)],
        input=archive.stdout,
        check=True,
    )


def run_rule(rule: str, root: pathlib.Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(CHECKER), "--rule", rule, "--root", str(root)],
        text=True,
        capture_output=True,
    )


def prove_mutation(
    tmp: pathlib.Path, rule: str, expected: str, desc: str, mutate
) -> bool:
    case_dir = tmp / f"mut-{rule}-{abs(hash(desc)) % 100000}"
    shutil.copytree(REPO / "crates", case_dir / "crates")
    shutil.copytree(REPO / "scripts", case_dir / "scripts")
    shutil.copytree(REPO / ".github", case_dir / ".github")
    shutil.copy2(REPO / "Cargo.toml", case_dir / "Cargo.toml")
    shutil.copy2(REPO / "Cargo.lock", case_dir / "Cargo.lock")
    mutate(case_dir)
    broken = run_rule(rule, case_dir)
    fixed = run_rule(rule, REPO)
    matched = expected in broken.stderr
    ok = broken.returncode == 1 and matched and fixed.returncode == 0
    diag = next(
        (l for l in broken.stderr.splitlines() if expected in l),
        (broken.stderr.strip().splitlines() or [""])[0],
    )
    status = "PROVED" if ok else "FAILED"
    print(f"[{status}] {rule} (mutation: {desc})")
    print(f"         broken exit={broken.returncode} expected_match={matched}: {diag}")
    print(f"         HEAD   exit={fixed.returncode}")
    return ok


def main() -> int:
    all_ok = True
    with tempfile.TemporaryDirectory(prefix="switcher-prove-history-") as td:
        tmp = pathlib.Path(td)
        print("=== Replaying checks against real historical broken commits ===")
        for idx, replay in enumerate(REAL_HISTORY_REPLAYS, start=1):
            snap = tmp / f"hist-{idx}-{replay.sha}"
            extract_commit(replay.sha, snap)
            broken = run_rule(replay.rule, snap)
            fixed = run_rule(replay.rule, REPO)
            matched = replay.expected in broken.stderr
            ok = broken.returncode == 1 and matched and fixed.returncode == 0
            all_ok &= ok
            diag = next(
                (l for l in broken.stderr.splitlines() if replay.expected in l),
                (broken.stderr.strip().splitlines() or [""])[0],
            )
            status = "PROVED" if ok else "FAILED"
            print(f"[{status}] {replay.rule} @ {replay.sha} ({replay.description})")
            print(f"         broken exit={broken.returncode} expected_match={matched}: {diag}")
            print(f"         HEAD   exit={fixed.returncode}")

        print("\n=== Proving guardrail and scope-tracking rules with negative fixtures ===")
        all_ok &= prove_mutation(
            tmp,
            "R01-no-http-client-crates",
            "crates/switcher-control/Cargo.toml:",
            "adding reqwest to switcher-control/Cargo.toml",
            lambda d: (d / "crates/switcher-control/Cargo.toml").write_text(
                (d / "crates/switcher-control/Cargo.toml").read_text()
                + '\nreqwest = "0.12"\n'
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R04-no-raw-fs-write",
            "crates/switcher-control/src/adapters.rs:1:",
            "adding raw fs::write in production adapters.rs",
            lambda d: (d / "crates/switcher-control/src/adapters.rs").write_text(
                'fn bad() { let _ = std::fs::write("/tmp/x", b"y"); }\n'
                + (d / "crates/switcher-control/src/adapters.rs").read_text()
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R05-unsafe-boundary",
            "crates/switcher-control/src/lib.rs:",
            "reintroducing `unsafe impl Send for Service` after `#[cfg(test)]` fn in lib.rs",
            lambda d: (d / "crates/switcher-control/src/lib.rs").write_text(
                (d / "crates/switcher-control/src/lib.rs").read_text()
                + "\nunsafe impl Send for Service {}\n"
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R05-unsafe-boundary",
            "crates/switcher-core/src/policy.rs:1:",
            "introducing unsafe block in pure domain policy.rs",
            lambda d: (d / "crates/switcher-core/src/policy.rs").write_text(
                "fn bad_ffi() { unsafe {} }\n"
                + (d / "crates/switcher-core/src/policy.rs").read_text()
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R06-disallowed-allow-scope",
            "crates/switcher-control/src/adapters.rs:1:",
            "adding unscoped #[allow(clippy::disallowed_methods)] in adapters.rs",
            lambda d: (d / "crates/switcher-control/src/adapters.rs").write_text(
                "#[allow(clippy::disallowed_methods)]\nfn bypass() {}\n"
                + (d / "crates/switcher-control/src/adapters.rs").read_text()
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R09-web-assets",
            "crates/switcher-web/assets/enrollment.html:1: asset 'enrollment.html' is not registered",
            "removing enrollment.html from EMBEDDED_FRAGMENTS while keeping include_str!",
            lambda d: (d / "crates/switcher-web/src/lib.rs").write_text(
                (d / "crates/switcher-web/src/lib.rs")
                .read_text()
                .replace('&["enrollment.html"]', "&[]")
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R10-ci-locked",
            "scripts/check.sh:",
            "removing --locked from cargo test in scripts/check.sh",
            lambda d: (d / "scripts/check.sh").write_text(
                (d / "scripts/check.sh")
                .read_text()
                .replace("cargo test --workspace --locked", "cargo test --workspace")
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R13-exception-format",
            "crates/switcher-control/src/adapters.rs:1:",
            "adding expired arch-allow exception in adapters.rs",
            lambda d: (d / "crates/switcher-control/src/adapters.rs").write_text(
                "// arch-allow: reason=temp expires=2020-01-01 approved-by=ops\n"
                + (d / "crates/switcher-control/src/adapters.rs").read_text()
            ),
        )
        all_ok &= prove_mutation(
            tmp,
            "R14-no-provider-endpoints",
            "crates/switcher-control/tests/api.rs:1:",
            "hardcoding api.openai.com in switcher-control test",
            lambda d: (d / "crates/switcher-control/tests/api.rs").write_text(
                'const BAD_URL: &str = "https://api.openai.com/v1/responses";\n'
                + (d / "crates/switcher-control/tests/api.rs").read_text()
            ),
        )

        print("\n=== Proving clippy.toml disallowed-methods fails on pre-refactor main (8832758) ===")
        clippy_snap = tmp / "hist-clippy-8832758"
        extract_commit("8832758", clippy_snap)
        shutil.copy2(REPO / "clippy.toml", clippy_snap / "clippy.toml")
        broken_clippy = subprocess.run(
            [
                "cargo",
                "clippy",
                "--workspace",
                "--lib",
                "--bins",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
            cwd=clippy_snap,
            text=True,
            capture_output=True,
        )
        fixed_clippy = subprocess.run(
            [
                "cargo",
                "clippy",
                "--workspace",
                "--lib",
                "--bins",
                "--locked",
                "--",
                "-D",
                "warnings",
            ],
            cwd=REPO,
            text=True,
            capture_output=True,
        )
        clippy_ok = (
            broken_clippy.returncode == 101
            and "clippy::disallowed-methods" in broken_clippy.stderr
            and "std::fs::File::try_lock" in broken_clippy.stderr
            and fixed_clippy.returncode == 0
        )
        all_ok &= clippy_ok
        first_err = next(
            (l for l in broken_clippy.stderr.splitlines() if "disallowed method" in l),
            broken_clippy.stderr.splitlines()[0] if broken_clippy.stderr.splitlines() else "",
        )
        status = "PROVED" if clippy_ok else "FAILED"
        print(f"[{status}] clippy.toml disallowed-methods @ 8832758 (pre-refactor main)")
        print(f"         broken exit={broken_clippy.returncode}: {first_err}")
        print(f"         HEAD   exit={fixed_clippy.returncode}")

    if not all_ok:
        print("\nONE OR MORE CHECK PROOFS FAILED", file=sys.stderr)
        return 1
    print(
        "\nALL 14 ARCH RULES + CLIPPY DISALLOWED-METHODS PROVED: every check failed with exit 1/101 and expected diagnostic on its broken fixture and passed on HEAD."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
