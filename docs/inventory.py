import difflib
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

PIN = "a72a92166502d4dd0cd61e33989cd86aa16ddb94"
HERE = Path(__file__).resolve().parent


def git(*args):
    return subprocess.check_output(["git", "-C", sys.argv[1], *args], text=True)


def inventory():
    def source(path):
        return git("cat-file", "blob", f"{PIN}:{path}")

    def matches(kind, path, pattern, block=None):
        data = source(path)
        start, end = 0, len(data)
        if block:
            start = data.index(block[0])
            end = data.index(block[1], start)
        for match in re.compile(pattern, re.M).finditer(data, start, end):
            line = data.count("\n", 0, match.start(1)) + 1
            yield kind, match.group(1), f"{path}:{line}"

    yield from matches("command", "internal/cli/cli.go", r'\{name: "([^"]+)"')
    yield from matches("entry", "main.go", r'args\[0\] == "([^"]+)"')
    yield from matches("setting", "internal/cli/system.go", r'"(\w+)"',
                       ("var settingKeys =", "}"))
    yield from matches("tab", "web/index.html", r'id="tab-([a-z]+)"')
    yield from matches("phone", "internal/phone/handler.go", r'"([A-Z]+ /api/[^"]+)"',
                       ("var apiRoutes =", "\n}"))
    yield from matches("desktop", "internal/server/desktop_relay.go",
                       r'"([A-Z]+ /api/desktop-relay[^"]*)"',
                       ("func (a *API) registerDesktopRelayRoutes", "mux.HandleFunc"))
    paths = git("ls-tree", "-r", "--name-only", PIN, "internal").splitlines()
    for path in paths:
        if not path.endswith(".go") or path.endswith("_test.go"):
            continue
        if path.startswith("internal/provider/"):
            yield from matches("provider", path, r'func .* ID\(\) string\s*\{ return "(\w+)"')
        if path.startswith(("internal/server/", "internal/mgmtapi/")):
            yield from matches("route", path, r'\bHandle(?:Func)?\("([A-Z]+ /[^"]+)"')


def main():
    if len(sys.argv) != 2:
        sys.exit("Usage: python3 docs/inventory.py PATH_TO_UPSTREAM_SWITCHER")
    rows = sorted(inventory())
    result = ["kind\tname\tsource"] + ["\t".join(row) for row in rows]
    header, *entries = (HERE / "inventory.tsv").read_text().splitlines()
    if header != "kind\tname\tsource\tworkflows":
        sys.exit("Unexpected inventory columns")
    expected = [header.rsplit("\t", 1)[0]]
    matrix = (HERE / "parity.md").read_text()
    workflows = set(re.findall(r"^\| (F\d+) \|", matrix, re.M))
    assigned = set()
    for line, entry in enumerate(entries, 2):
        prefix, _, groups = entry.rpartition("\t")
        refs = set(groups.split())
        if not refs or not refs <= workflows:
            sys.exit(f"inventory.tsv:{line}: missing or unknown workflow")
        assigned.update(refs)
        expected.append(prefix)
    if result != expected:
        print("\n".join(difflib.unified_diff(expected, result, "inventory.tsv", PIN, lineterm="")))
        sys.exit(1)
    if len({(kind, name) for kind, name, _ in rows}) != len(rows):
        sys.exit("Duplicate inventory keys")
    if workflows != assigned:
        sys.exit(f"Unmapped workflows: {sorted(workflows - assigned)}")
    print(PIN, dict(Counter(row[0] for row in rows)))


if __name__ == "__main__":
    main()
