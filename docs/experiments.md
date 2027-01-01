# Offline design experiments

These are disposable Linux experiments. They use synthetic selections A and B and an inert local process. No official CLI, API request, private profile, upstream code, or browser is involved. Nothing here is an installer. The Rust fixture passes arguments to Python. Use only the bundled test driver in a fresh temporary directory. These instructions describe how to reproduce these particular tests. Other development methods are subject to the same [project requirements](../AGENTS.md#project-requirements).

## Process identity

**Hypothesis.** Replacing the launcher with the target preserves a caller's process contract better than waiting for a child without signal forwarding.

The reference is a direct launch. The other cases run a Rust launcher that reads a selected label once. One replaces itself with the target using `exec`. The other spawns the target and waits. Send `SIGTERM` to the PID returned to the calling application while the fixture is waiting for input. A terminated target cannot produce its marker after EOF.

| Mode | Target has caller-visible PID | Caller sees termination by signal 15 | Target writes marker after cancellation |
| --- | --- | --- | --- |
| Direct | Yes | Yes | No |
| Rust exec | Yes | Yes | No |
| Rust spawn and wait | No | Yes | Yes |

All five consecutive rounds produced these observations with Rust 1.101.0 and Python 3.12.3 on Linux. Each mode also preserved a non-UTF-8 argument, working directory, binary pipe contents, separate stderr, exit code 37, and terminal detection on stdin. The first process still reported A after a new process saw B.

The caller's exit status alone would have hidden the surviving child. This supports trying `exec` first. This test does not rule out a more complex supervisor. It does not test job control, terminal resizing, complete signal disposition, session resume, actual billing identity, or T3 Code. A selected label stands in for a process environment choice only.

### Reproduce the launch comparison

Save the following blocks as `launch.rs` and `probe.py` in the same disposable directory.

```rust
use std::{env, fs, os::unix::process::CommandExt, process::{self, Command}};

fn main() {
    let mut args = env::args_os().skip(1);
    let mode = args.next().unwrap();
    let mut cmd = Command::new("/usr/bin/python3");
    cmd.env("SLOT", fs::read_to_string("selection").unwrap()).args(args);
    if mode == "exec" {
        panic!("{}", cmd.exec());
    }
    process::exit(cmd.status().unwrap().code().unwrap_or(1));
}
```

```python
import os, pty, signal, subprocess, tempfile
from pathlib import Path

fixture = """
import os, sys
assert os.fsencode(sys.argv[1]) == b'raw' + bytes([255])
assert os.getcwd() == os.environ["EXPECTED"]
print(os.getpid(), int(os.isatty(0)), os.environ['SLOT'], flush=True)
data = sys.stdin.buffer.read()
sys.stdout.buffer.write(data + os.environ['SLOT'].encode())
sys.stderr.buffer.write(bytes([255, 0]))
sys.exit(37)
"""
payload = bytes(range(256)) * 4
launcher = Path("./launch").resolve()

def pick(slot):
    Path("pending").write_text(slot)
    os.replace("pending", "selection")

def start(mode, slot, fd=subprocess.PIPE):
    env = {"EXPECTED": os.getcwd()}
    if mode == "direct":
        command = ["/usr/bin/python3"]
        env["SLOT"] = slot
    else:
        command = [launcher, mode]
    p = subprocess.Popen(command + ["-I", "-S", "-c", fixture, b"raw\xff"],
                         stdin=fd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    pid, tty, seen = p.stdout.readline().split()
    assert int(tty) == (fd != subprocess.PIPE) and seen.decode() == slot
    return p, int(pid) == p.pid

with tempfile.TemporaryDirectory() as root:
    os.chdir(root)
    for mode in ("direct", "exec", "wait"):
        pick("A")
        first, same = start(mode, "A")
        pick("B")
        second, _ = start(mode, "B")
        for p, slot in ((second, b"B"), (first, b"A")):
            assert p.communicate(payload, timeout=5) == (payload + slot, b"\xff\0")
            assert p.returncode == 37
        master, slave = pty.openpty()
        p, _ = start(mode, "B", slave)
        os.close(slave)
        os.write(master, b"\x04")
        assert p.communicate(timeout=5) == (b"B", b"\xff\0") and p.returncode == 37
        os.close(master)
        p, _ = start(mode, "B")
        p.send_signal(signal.SIGTERM)
        p.wait(timeout=5)
        _, err = p.communicate(timeout=5)
        print(mode, "same_pid", same, "term", p.returncode, "child_stderr", err.hex() or "-")
```

Run each variant in a fixed order in each round. The printed results are behavioral observations, not timings.

```sh
set -e
rustc --edition 2021 launch.rs -o launch
for round in 1 2 3 4 5; do
    timeout 10 /usr/bin/python3 -I -S probe.py
done
```

Expected output for each round follows.

```text
direct same_pid True term -15 child_stderr -
exec same_pid True term -15 child_stderr -
wait same_pid False term -15 child_stderr ff00
```

## Selection during restart

**Hypothesis.** A read-only transaction can preserve an existing selection when a local service restarts. A launch that requires a live answer cannot.

The test compares querying the same committed record through a local Unix socket and reading it from SQLite. Both returned A, then B. A reader saw A during an uncommitted switch and after rollback. A stale write based on revision 1 changed zero rows. After clean shutdown the socket refused the connection and the reader still returned B at revision 2.

This test used a single local database and separate connections. It did not simulate power loss, schema migration, stale remote grants, file replacement, filesystem faults, or concurrent process crashes. A local selection surviving a restart gives no evidence that a remote grant is still valid.

Save as `state.py` and run `/usr/bin/python3 -I -S state.py` in the disposable directory.

```python
import os, socket, sqlite3, tempfile

def read():
    db = sqlite3.connect("file:picks?mode=ro", uri=True, timeout=0)
    try:
        return db.execute("SELECT id,rev FROM pick").fetchone()
    finally:
        db.close()

with tempfile.TemporaryDirectory() as root:
    os.chdir(root)
    writer = sqlite3.connect("picks")
    writer.execute("CREATE TABLE pick(id TEXT,rev INTEGER)")
    writer.execute("INSERT INTO pick VALUES('A',1)")
    writer.commit()
    server = socket.socket(socket.AF_UNIX)
    server.bind("control")
    server.listen(1)
    def ask():
        with socket.socket(socket.AF_UNIX) as client:
            client.connect("control")
            with server.accept()[0] as peer:
                peer.sendall(str(read()).encode())
            return client.makefile("rb").read().decode()
    assert ask() == str(("A", 1))
    writer.execute("UPDATE pick SET id='B',rev=2")
    assert read() == ("A",1)
    writer.rollback()
    assert read() == ("A",1)
    writer.execute("UPDATE pick SET id='B',rev=2 WHERE rev=1")
    writer.commit()
    assert writer.execute("UPDATE pick SET id='A',rev=3 WHERE rev=1").rowcount == 0
    writer.commit()
    assert ask() == str(("B",2))
    server.close()
    writer.close()
    try:
        ask()
        raise AssertionError("unexpected reply")
    except ConnectionRefusedError:
        print("service stopped: socket refused, snapshot", read())
    assert read() == ("B",2)
```

Expected output follows.

```text
service stopped: socket refused, snapshot ('B', 2)
```

## What still needs proof

The experiments establish process and storage properties only. A CLI might select accounts through another mechanism, relocate history when its profile changes, or depend on the exact executable path. A proposed follow-up uses a real client with an inert target in an isolated environment. Provider compatibility and relay fidelity remain unverified.
