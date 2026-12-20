"""Check production Rust targets with Clippy, including macro expansions."""

import argparse
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
LINTS = (
    "unwrap_used", "expect_used", "panic", "todo", "unimplemented", "unreachable",
)


def local_assertion(message, root):
    """Count the defining source of an assertion, including local macro bodies."""
    if (message.get("code") or {}).get("code") != "clippy::disallowed_macros":
        return False
    # debug_assert! expands to assert! in core. Dependency macros such as
    # construct_uint! also contain assertions outside this workspace.
    # Resolve both sides. A root reached through a symlink, such as /var on macOS, would not match.
    crates = (root / "crates").resolve()
    return any(
        span["is_primary"] and (root / span["file_name"]).resolve().is_relative_to(crates)
        for span in message["spans"]
    )


def check(command, root):
    assertions = 0
    finished = False
    cargo = subprocess.run(
        command, cwd=root, capture_output=True, text=True, encoding="utf-8"
    )
    if cargo.stderr:
        print(cargo.stderr, file=sys.stderr, end="")
    for line in cargo.stdout.splitlines(keepends=True):
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            print(line, file=sys.stderr, end="")
            continue
        if event["reason"] == "build-finished":
            finished = event["success"]
        if event["reason"] != "compiler-message":
            continue
        message = event["message"]
        if local_assertion(message, root):
            assertions += 1
        elif message["level"] != "error":
            continue
        print(message["rendered"], file=sys.stderr, end="")
    if assertions:
        print(f"Found {assertions} production assertion(s) without a documented invariant.",
              file=sys.stderr)
    return cargo.returncode or int(not finished or bool(assertions))


def command(target=None):
    cmd = ["cargo", "clippy", "--locked", "--workspace", "--lib", "--bins",
           "--message-format=json"]
    if target:
        cmd.extend(["--target", target])
    cmd.append("--")
    cmd.extend(f"-Dclippy::{lint}" for lint in LINTS)
    cmd.append("-Wclippy::disallowed_macros")
    return cmd


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target")
    args = parser.parse_args()
    return check(command(args.target), ROOT)


if __name__ == "__main__":
    sys.exit(main())
