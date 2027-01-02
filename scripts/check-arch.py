#!/usr/bin/env python3

from __future__ import annotations

import argparse
import datetime
import pathlib
import re
import sys
from dataclasses import dataclass

FORBIDDEN_PROVIDER_ENDPOINTS = (
    "api.openai.com",
    "chatgpt.com/backend-api",
    "api.anthropic.com",
    "api.x.ai",
    "api.githubcopilot.com",
    "generativelanguage.googleapis.com",
    "cloudcode-pa.googleapis.com",
    "opencode.ai/api",
)

FORBIDDEN_HTTP_CRATES = {
    "reqwest",
    "ureq",
    "hyper",
    "surf",
    "isahc",
    "attohttpc",
    "curl",
    "awc",
    "reqwest-middleware",
}

BLESSED_DISALLOWED_ALLOW_FILES = {
    "crates/switcher-core/src/fs_util.rs",
    "crates/switcher-control/src/http.rs",
}

EXCEPTION_RE = re.compile(
    r"arch-allow:\s*reason=(?P<reason>[^\s].*?)\s+expires=(?P<expires>\d{4}-\d{2}-\d{2})\s+approved-by=(?P<approver>[A-Za-z0-9_@.-]+)"
)


@dataclass
class Violation:
    rule: str
    path: str
    line: int
    message: str


def split_prod_and_test_lines(text: str) -> tuple[list[tuple[int, str]], list[tuple[int, str]]]:
    prod: list[tuple[int, str]] = []
    tests: list[tuple[int, str]] = []
    pending_test_attr = False
    in_test_item = False
    brace_depth = 0
    saw_open_brace = False

    def count_braces(src: str) -> tuple[int, int]:
        stripped = src.split("//", 1)[0]
        opens = 0
        closes = 0
        in_str = False
        esc = False
        for ch in stripped:
            if in_str:
                if esc:
                    esc = False
                elif ch == "\\":
                    esc = True
                elif ch == '"':
                    in_str = False
            else:
                if ch == '"':
                    in_str = True
                elif ch == "{":
                    opens += 1
                elif ch == "}":
                    closes += 1
        return opens, closes

    for idx, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if not in_test_item and re.match(r"^#\[cfg\(test\)\]", stripped):
            pending_test_attr = True
            tests.append((idx, line))
            continue

        if pending_test_attr:
            tests.append((idx, line))
            if stripped.startswith("#[") or stripped.startswith("//") or not stripped:
                continue
            pending_test_attr = False
            opens, closes = count_braces(line)
            if opens > 0:
                in_test_item = True
                saw_open_brace = True
                brace_depth = opens - closes
                if brace_depth <= 0:
                    in_test_item = False
                    saw_open_brace = False
                    brace_depth = 0
            elif stripped.endswith(";"):
                pass
            else:
                in_test_item = True
                saw_open_brace = False
                brace_depth = 0
            continue

        if in_test_item:
            tests.append((idx, line))
            opens, closes = count_braces(line)
            if opens > 0:
                saw_open_brace = True
            brace_depth += opens - closes
            if (saw_open_brace and brace_depth <= 0) or (
                not saw_open_brace and stripped.endswith(";")
            ):
                in_test_item = False
                saw_open_brace = False
                brace_depth = 0
            continue

        prod.append((idx, line))
    return prod, tests


def has_valid_exception(lines: list[str], line_idx_1based: int, today: datetime.date) -> bool:
    for probe in (line_idx_1based - 1, line_idx_1based - 2):
        if 0 <= probe < len(lines):
            m = EXCEPTION_RE.search(lines[probe])
            if m:
                try:
                    exp = datetime.date.fromisoformat(m.group("expires"))
                except ValueError:
                    return False
                if exp >= today:
                    return True
    return False


def rust_src_files(root: pathlib.Path) -> list[pathlib.Path]:
    crates = root / "crates"
    if not crates.is_dir():
        return []
    files: list[pathlib.Path] = []
    for p in sorted(crates.rglob("*.rs")):
        rel = p.relative_to(root).as_posix()
        parts = rel.split("/")
        if len(parts) >= 3 and parts[2] == "src":
            files.append(p)
    return files


def check_r01_no_http_crates(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    manifests = sorted(root.glob("Cargo.toml")) + sorted(root.glob("crates/*/Cargo.toml"))
    for manifest in manifests:
        rel = manifest.relative_to(root).as_posix()
        lines = manifest.read_text(encoding="utf-8", errors="replace").splitlines()
        for idx, line in enumerate(lines, start=1):
            stripped = line.split("#", 1)[0].strip()
            if "=" not in stripped:
                continue
            key = stripped.split("=", 1)[0].strip().strip('"').strip("'")
            if key in FORBIDDEN_HTTP_CRATES and not has_valid_exception(lines, idx, today):
                violations.append(
                    Violation(
                        "R01-no-http-client-crates",
                        rel,
                        idx,
                        f"forbidden HTTP client crate '{key}'; provider calls must originate in the official harness (AGENTS.md)",
                    )
                )
    lockfile = root / "Cargo.lock"
    if lockfile.is_file():
        lines = lockfile.read_text(encoding="utf-8", errors="replace").splitlines()
        for idx, line in enumerate(lines, start=1):
            m = re.match(r'^name\s*=\s*"([^"]+)"', line.strip())
            if m and m.group(1) in FORBIDDEN_HTTP_CRATES:
                violations.append(
                    Violation(
                        "R01-no-http-client-crates",
                        "Cargo.lock",
                        idx,
                        f"forbidden HTTP client crate '{m.group(1)}' in Cargo.lock; provider calls must originate in the official harness (AGENTS.md)",
                    )
                )
    return violations


def check_r02_sockets(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        raw = path.read_text(encoding="utf-8", errors="replace")
        all_lines = raw.splitlines()
        prod, _ = split_prod_and_test_lines(raw)
        for idx, line in prod:
            code = line.split("//", 1)[0]
            if (
                re.search(r"\b(TcpStream|UdpSocket)\b", code)
                and rel != "crates/switcher-control/src/http.rs"
                and not has_valid_exception(all_lines, idx, today)
            ):
                violations.append(
                    Violation(
                        "R02-no-raw-sockets-outside-transport",
                        rel,
                        idx,
                        "raw socket type outside transport owner; route loopback/peer HTTP through crates/switcher-control/src/http.rs (provider requests must originate in official harnesses)",
                    )
                )
            if (
                re.search(r"\bTcpListener\b", code)
                and rel
                not in {
                    "crates/switcher-control/src/http.rs",
                    "crates/switcher-cli/src/main.rs",
                }
                and not has_valid_exception(all_lines, idx, today)
            ):
                violations.append(
                    Violation(
                        "R02-no-raw-sockets-outside-transport",
                        rel,
                        idx,
                        "TcpListener outside listener owners (switcher-cli/src/main.rs, switcher-control/src/http.rs)",
                    )
                )
    return violations


def check_r03_flock(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        if rel == "crates/switcher-core/src/fs_util.rs":
            continue
        raw = path.read_text(encoding="utf-8", errors="replace")
        all_lines = raw.splitlines()
        prod, _ = split_prod_and_test_lines(raw)
        for idx, line in prod:
            code = line.split("//", 1)[0]
            if re.search(r"\blibc::flock\b", code) and not has_valid_exception(all_lines, idx, today):
                violations.append(
                    Violation(
                        "R03-no-raw-flock",
                        rel,
                        idx,
                        "raw libc::flock call; use switcher_core::FileLock so advisory locks explicitly unlock on Drop",
                    )
                )
            if re.search(r"\b(lock|file|_lock|_writer_lock)\.(try_)?lock(_shared)?\s*\(", code):
                if not has_valid_exception(all_lines, idx, today):
                    violations.append(
                        Violation(
                            "R03-no-raw-flock",
                            rel,
                            idx,
                            "direct File::lock/try_lock call; use switcher_core::FileLock so flock unlocks explicitly on Drop",
                        )
                    )
    return violations


def check_r04_fs_write(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        if rel == "crates/switcher-core/src/fs_util.rs":
            continue
        raw = path.read_text(encoding="utf-8", errors="replace")
        all_lines = raw.splitlines()
        prod, _ = split_prod_and_test_lines(raw)
        for idx, line in prod:
            code = line.split("//", 1)[0]
            if re.search(r"\bfs::write\s*\(", code) and not has_valid_exception(all_lines, idx, today):
                violations.append(
                    Violation(
                        "R04-no-raw-fs-write",
                        rel,
                        idx,
                        "raw fs::write in production code; use switcher_core::StagedFile::write for atomic explicit-mode publication",
                    )
                )
    return violations


def check_r05_unsafe_boundary(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for required in ("crates/switcher-cli/src/main.rs", "crates/switcher-web/src/lib.rs"):
        p = root / required
        if p.is_file():
            text = p.read_text(encoding="utf-8", errors="replace")
            if "#![forbid(unsafe_code)]" not in text:
                violations.append(
                    Violation(
                        "R05-unsafe-boundary",
                        required,
                        1,
                        f"missing `#![forbid(unsafe_code)]` at crate root of {required}",
                    )
                )
    pure_core_files = {
        "crates/switcher-core/src/domain.rs",
        "crates/switcher-core/src/policy.rs",
        "crates/switcher-core/src/state/mod.rs",
        "crates/switcher-core/src/state/accounts.rs",
        "crates/switcher-core/src/state/management.rs",
    }
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        if rel == "crates/switcher-core/src/sqlite.rs":
            continue
        raw = path.read_text(encoding="utf-8", errors="replace")
        all_lines = raw.splitlines()
        prod, _ = split_prod_and_test_lines(raw)
        for idx, line in prod:
            code = line.split("//", 1)[0]
            if (
                rel in pure_core_files
                and re.search(r"\bunsafe\b", code)
                and not has_valid_exception(all_lines, idx, today)
            ):
                violations.append(
                    Violation(
                        "R05-unsafe-boundary",
                        rel,
                        idx,
                        f"`unsafe` is disallowed in pure core module {rel}; keep FFI confined to sqlite.rs/launch.rs or use SQLite/std APIs",
                    )
                )
            if re.search(r"\bunsafe\s+impl\s+(Send|Sync)\b", code) and not has_valid_exception(
                all_lines, idx, today
            ):
                violations.append(
                    Violation(
                        "R05-unsafe-boundary",
                        rel,
                        idx,
                        "broad `unsafe impl Send/Sync` outside crates/switcher-core/src/sqlite.rs; confine raw-pointer Send safety to sqlite::Connection",
                    )
                )
    return violations


def check_r06_disallowed_allow_scope(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        if rel in BLESSED_DISALLOWED_ALLOW_FILES:
            continue
        raw = path.read_text(encoding="utf-8", errors="replace")
        all_lines = raw.splitlines()
        prod, _ = split_prod_and_test_lines(raw)
        for idx, line in prod:
            if "clippy::disallowed_methods" in line and not has_valid_exception(
                all_lines, idx, today
            ):
                violations.append(
                    Violation(
                        "R06-disallowed-allow-scope",
                        rel,
                        idx,
                        "unscoped allow(clippy::disallowed_methods); use the owning API or add a dated `// arch-allow: reason=... expires=YYYY-MM-DD approved-by=...` exception",
                    )
                )
    return violations


def check_r07_bounded_subprocess(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        raw = path.read_text(encoding="utf-8", errors="replace")
        all_lines = raw.splitlines()
        prod, _ = split_prod_and_test_lines(raw)
        for idx, line in prod:
            code = line.split("//", 1)[0]
            if re.search(r"\.(output|status)\s*\(\s*\)", code) and (
                "Command::new" in code
                or "cmd." in code
                or any(
                    "Command::new" in prev
                    for _, prev in prod[max(0, idx - 12) : idx]
                )
            ):
                if not has_valid_exception(all_lines, idx, today):
                    violations.append(
                        Violation(
                            "R07-bounded-subprocess",
                            rel,
                            idx,
                            "unbounded Command::output()/status() call; use harness::Process or harness::run_bounded_status with an explicit deadline",
                        )
                    )
    return violations


def check_r08_approved_kdf(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        raw = path.read_text(encoding="utf-8", errors="replace")
        all_lines = raw.splitlines()
        prod, _ = split_prod_and_test_lines(raw)
        has_ipad = any("^ 0x36" in line.split("//", 1)[0] for _, line in prod)
        has_opad = any("^ 0x5c" in line.split("//", 1)[0] for _, line in prod)
        for idx, line in prod:
            code = line.split("//", 1)[0]
            if (
                re.search(r"pbkdf2", code, re.IGNORECASE)
                or (has_ipad and has_opad and "^ 0x36" in code)
            ) and not has_valid_exception(all_lines, idx, today):
                violations.append(
                    Violation(
                        "R08-approved-kdf",
                        rel,
                        idx,
                        "handwritten PBKDF2/HMAC password hashing is disallowed; use the approved Argon2id crate (`argon2`)",
                    )
                )
    return violations


def check_r09_web_assets(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    assets_dir = root / "crates/switcher-web/assets"
    web_lib = root / "crates/switcher-web/src/lib.rs"
    if not assets_dir.is_dir() or not web_lib.is_file():
        return violations
    lib_text = web_lib.read_text(encoding="utf-8", errors="replace")
    assets_block = re.search(r"pub const ASSETS\s*:\s*&\[AssetSpec\]\s*=\s*&\[(.*?)\];", lib_text, re.S)
    frags_block = re.search(r"pub const EMBEDDED_FRAGMENTS\s*:\s*&&?\[&str\]\s*=\s*&\[(.*?)\];", lib_text, re.S)
    registered: set[str] = set()
    if assets_block:
        registered.update(re.findall(r'asset_file\s*:\s*Some\(\s*"([^"]+)"\s*\)', assets_block.group(1)))
    if frags_block:
        registered.update(re.findall(r'"([^"]+)"', frags_block.group(1)))
    for asset in sorted(assets_dir.iterdir()):
        if not asset.is_file():
            continue
        rel = asset.relative_to(root).as_posix()
        name = asset.name
        if not assets_block or name not in registered:
            violations.append(
                Violation(
                    "R09-web-assets",
                    rel,
                    1,
                    f"asset '{name}' is not registered in crates/switcher-web/src/lib.rs ASSETS/EMBEDDED_FRAGMENTS",
                )
            )
        text = asset.read_text(encoding="utf-8", errors="replace")
        lines = text.splitlines()
        if asset.suffix in {".js", ".css", ".html"} and lines:
            max_len = max(len(l) for l in lines)
            avg_len = sum(len(l) for l in lines) / len(lines)
            if max_len > 300 or avg_len > 140:
                violations.append(
                    Violation(
                        "R09-web-assets",
                        rel,
                        1,
                        f"web asset appears minified (max_line={max_len}, avg_line={avg_len:.1f}); keep embedded assets readable multi-line source",
                    )
                )
        if asset.suffix == ".html":
            for idx, line in enumerate(lines, start=1):
                lower = line.lower()
                if "<style" in lower and not has_valid_exception(lines, idx, today):
                    violations.append(
                        Violation(
                            "R09-web-assets",
                            rel,
                            idx,
                            "inline <style> violates strict self-only CSP; put styles in assets/app.css or assets/themes.css",
                        )
                    )
                if "<script" in lower and 'src="/assets/' not in lower:
                    violations.append(
                        Violation(
                            "R09-web-assets",
                            rel,
                            idx,
                            "inline <script> violates strict self-only CSP; load JS via <script src=\"/assets/...\">",
                        )
                    )
                if re.search(r"\son[a-z]+\s*=", lower):
                    violations.append(
                        Violation(
                            "R09-web-assets",
                            rel,
                            idx,
                            "inline on*= HTML event handler violates strict self-only CSP; bind listeners in JS",
                        )
                    )
    return violations


def check_r10_ci_locked(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for rel in (".github/workflows/ci.yml", "scripts/check.sh"):
        target = root / rel
        if not target.is_file():
            continue
        lines = target.read_text(encoding="utf-8", errors="replace").splitlines()
        for idx, line in enumerate(lines, start=1):
            code = line.split("#", 1)[0]
            if re.match(r"^\s*echo\b", code):
                continue
            m = re.search(r"\bcargo\s+(check|clippy|test|build|run)\b", code)
            if m and "--locked" not in code and not has_valid_exception(lines, idx, today):
                violations.append(
                    Violation(
                        "R10-ci-locked",
                        rel,
                        idx,
                        f"`cargo {m.group(1)}` in {rel} must pass `--locked` so stale lockfiles fail instead of mutating",
                    )
                )
    return violations


def check_r11_no_ambient_test_home(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    usage = root / "crates/switcher-control/src/usage.rs"
    if not usage.is_file():
        return violations
    raw = usage.read_text(encoding="utf-8", errors="replace")
    all_lines = raw.splitlines()
    _, tests = split_prod_and_test_lines(raw)
    for idx, line in tests:
        code = line.split("//", 1)[0]
        if "import_home(" in code and not has_valid_exception(all_lines, idx, today):
            violations.append(
                Violation(
                    "R11-no-ambient-test-home",
                    "crates/switcher-control/src/usage.rs",
                    idx,
                    "usage unit test calls import_home(), which reads ambient $CODEX_HOME/$HOME; call import_file() on an explicit fixture path",
                )
            )
    return violations


def check_r12_lifecycle_read_safety(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    life = root / "crates/switcher-control/src/lifecycle.rs"
    if not life.is_file():
        return violations
    raw = life.read_text(encoding="utf-8", errors="replace")
    all_lines = raw.splitlines()
    prod, _ = split_prod_and_test_lines(raw)
    for idx, line in prod:
        code = line.split("//", 1)[0]
        if re.search(r"if\s+let\s+Some\([^)]*\)\s*=\s*v\.get\(\"layout\"\)", code):
            violations.append(
                Violation(
                    "R12-lifecycle-read-safety",
                    "crates/switcher-control/src/lifecycle.rs",
                    idx,
                    "optional layout check accepts records missing `layout`; require `v.get(\"layout\") == Some(&self.layout())` unconditionally",
                )
            )
        if re.search(r"if\s+let\s+Ok\([^)]*\)\s*=\s*fs::read\(&hb_path\)", code):
            violations.append(
                Violation(
                    "R12-lifecycle-read-safety",
                    "crates/switcher-control/src/lifecycle.rs",
                    idx,
                    "if-let-Ok swallows unreadable hand-back.json errors; use read_optional_json() so only NotFound returns None",
                )
            )
    return violations


def check_r13_exception_format(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    for path in rust_src_files(root):
        rel = path.relative_to(root).as_posix()
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        for idx, line in enumerate(lines, start=1):
            if "arch-allow:" not in line:
                continue
            m = EXCEPTION_RE.search(line)
            if not m:
                violations.append(
                    Violation(
                        "R13-exception-format",
                        rel,
                        idx,
                        "malformed arch-allow exception; required format: `// arch-allow: reason=<why> expires=YYYY-MM-DD approved-by=<handle>`",
                    )
                )
                continue
            try:
                exp = datetime.date.fromisoformat(m.group("expires"))
            except ValueError:
                violations.append(
                    Violation("R13-exception-format", rel, idx, "invalid expiry date in arch-allow")
                )
                continue
            if exp < today:
                violations.append(
                    Violation(
                        "R13-exception-format",
                        rel,
                        idx,
                        f"arch-allow exception expired on {exp.isoformat()}; fix the underlying invariant or renew with human approval",
                    )
                )
    return violations


def check_r14_no_provider_endpoints(root: pathlib.Path, today: datetime.date) -> list[Violation]:
    violations: list[Violation] = []
    targets: list[pathlib.Path] = []
    crates = root / "crates"
    if crates.is_dir():
        for ext in ("*.rs", "*.js", "*.html", "*.css"):
            targets.extend(sorted(crates.rglob(ext)))
    for sub in ("scripts", "packaging"):
        d = root / sub
        if d.is_dir():
            for p in sorted(d.rglob("*")):
                if p.is_file():
                    targets.append(p)
    excluded = {
        "scripts/check-arch.py",
        "scripts/prove-checks-against-history.py",
    }
    for path in targets:
        rel = path.relative_to(root).as_posix()
        if rel in excluded:
            continue
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        for idx, line in enumerate(lines, start=1):
            lower = line.lower()
            for endpoint in FORBIDDEN_PROVIDER_ENDPOINTS:
                if endpoint in lower and not has_valid_exception(lines, idx, today):
                    violations.append(
                        Violation(
                            "R14-no-provider-endpoints",
                            rel,
                            idx,
                            f"hardcoded provider endpoint '{endpoint}'; provider requests must originate in the official harness (AGENTS.md)",
                        )
                    )
                    break
    return violations


RULES = {
    "R01-no-http-client-crates": check_r01_no_http_crates,
    "R02-no-raw-sockets-outside-transport": check_r02_sockets,
    "R03-no-raw-flock": check_r03_flock,
    "R04-no-raw-fs-write": check_r04_fs_write,
    "R05-unsafe-boundary": check_r05_unsafe_boundary,
    "R06-disallowed-allow-scope": check_r06_disallowed_allow_scope,
    "R07-bounded-subprocess": check_r07_bounded_subprocess,
    "R08-approved-kdf": check_r08_approved_kdf,
    "R09-web-assets": check_r09_web_assets,
    "R10-ci-locked": check_r10_ci_locked,
    "R11-no-ambient-test-home": check_r11_no_ambient_test_home,
    "R12-lifecycle-read-safety": check_r12_lifecycle_read_safety,
    "R13-exception-format": check_r13_exception_format,
    "R14-no-provider-endpoints": check_r14_no_provider_endpoints,
}


def main() -> int:
    parser = argparse.ArgumentParser(description="Check Switcher architecture invariants.")
    parser.add_argument(
        "--root",
        default=str(pathlib.Path(__file__).resolve().parent.parent),
        help="Repository root directory to inspect.",
    )
    parser.add_argument(
        "--rule",
        action="append",
        help="Run only the named rule(s); default runs all rules.",
    )
    args = parser.parse_args()
    root = pathlib.Path(args.root).resolve()
    today = datetime.date.today()
    selected = args.rule if args.rule else list(RULES.keys())
    unknown = [r for r in selected if r not in RULES]
    if unknown:
        print(f"check-arch: unknown rule(s): {', '.join(unknown)}", file=sys.stderr)
        return 2

    violations: list[Violation] = []
    for name in selected:
        violations.extend(RULES[name](root, today))

    if violations:
        for v in violations:
            print(f"[{v.rule}] {v.path}:{v.line}: {v.message}", file=sys.stderr)
        print(f"check-arch: {len(violations)} violation(s) found", file=sys.stderr)
        return 1

    print(f"check-arch: {len(selected)} rules passed on {root}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
