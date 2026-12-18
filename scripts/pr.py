"""Test a pull request in a detached worktree, or remove that worktree once clean."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def worktree(number):
    # The same PR can be checked out from several local forks.
    checkout = hashlib.sha256(str(ROOT).encode()).hexdigest()[:12]
    return Path(tempfile.gettempdir()) / f"mwemu-{checkout}-pr-{number}"


def nextest_options(args, packages):
    """Preserve explicit package, feature and profile choices on old and new PRs."""
    options = args[:args.index("--")] if "--" in args else args
    selection = ("--package", "--features", "--no-default-features", "--all-features", "--exclude")
    if any(opt.startswith(("-p", "-F")) or opt.split("=")[0] in selection for opt in options):
        return args
    if not any(pkg["name"] == "libmwemu" and "asset-tests" in pkg["features"] for pkg in packages):
        return args
    profile = ("--release", "--cargo-profile", "--profile")
    release = [] if any(opt.split("=")[0] in profile for opt in options) else ["--release"]
    return [*release, "--features", "libmwemu/asset-tests", *args]


def copy_missing(source, dest):
    """Keep the PR's tracked fixtures and fill gaps from the local cache."""
    if not source.is_dir() or source.is_symlink() or dest.is_symlink():
        return
    dest.mkdir(exist_ok=True)
    for path in source.iterdir():
        target = dest / path.name
        if path.is_symlink() or target.is_symlink():
            continue
        if path.is_dir():
            copy_missing(path, target)
        elif path.is_file() and not target.exists():
            shutil.copyfile(path, target)


def run_tests(number, remote, args):
    folder = worktree(number)
    if folder.exists() or folder.is_symlink():
        raise ValueError(f"{folder} already exists. Inspect it before running cleanup.")
    subprocess.run(["git", "fetch", "--no-tags", "--", remote, f"refs/pull/{number}/head"],
                   cwd=ROOT, check=True)
    subprocess.run(["git", "worktree", "add", "--detach", str(folder), "FETCH_HEAD"],
                   cwd=ROOT, check=True)
    print(f"Worktree: {folder}\nWhen finished: python scripts/pr.py cleanup {number}", flush=True)
    for name in ("test", "maps"):
        copy_missing(ROOT / name, folder / name)

    metadata = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=folder
    )
    command = ["cargo", "nextest", "run"]
    with tempfile.TemporaryDirectory() as tmp:
        if not (folder / ".config" / "nextest.toml").exists() and not any(
            opt.split("=")[0] == "--config-file" for opt in args
        ):
            config = Path(tmp) / "nextest.toml"
            config.write_text(
                '[profile.default]\nslow-timeout = { period = "60s", terminate-after = 1 }\n',
                encoding="utf-8",
            )
            command.extend(["--config-file", str(config)])
        command.extend(nextest_options(args, json.loads(metadata)["packages"]))
        return subprocess.run(command, cwd=folder).returncode


def cleanup(number):
    folder = worktree(number)
    registered = subprocess.check_output(
        ["git", "worktree", "list", "--porcelain", "-z"], cwd=ROOT, encoding="utf-8"
    )
    for entry in registered.split("\0\0"):
        path, *fields = entry.split("\0")
        if path.startswith("worktree ") and Path(path[9:]) == folder and "detached" in fields:
            # Git rejects tracked edits and untracked files. Never force or prune other checkouts.
            return subprocess.run(["git", "worktree", "remove", str(folder)], cwd=ROOT).returncode
    raise ValueError(f"No matching detached worktree at {folder}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--remote", default="origin", help="remote with GitHub pull refs")
    parser.add_argument("action", choices=("test", "cleanup"))
    parser.add_argument("number", type=int)
    parser.add_argument("nextest", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)
    if args.number < 1:
        parser.error("PR number must be positive")
    try:
        if args.action == "cleanup":
            if args.nextest:
                parser.error("cleanup takes only the PR number")
            return cleanup(args.number)
        return run_tests(args.number, args.remote, args.nextest)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
