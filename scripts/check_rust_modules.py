#!/usr/bin/env python3
"""Compare Rust sources on disk with rustfmt's module tree and rustc's inputs."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

from api_modules import check_api_modules

ROOT = Path(__file__).resolve().parents[1]


def workspace(root):
    command = ["cargo", "metadata", "--locked", "--format-version=1", "--no-deps"]
    metadata = json.loads(subprocess.check_output(command, cwd=root, encoding="utf-8"))
    members = [p for p in metadata["packages"] if p["id"] in metadata["workspace_members"]]
    if not members:
        raise ValueError("Cargo reported no workspace members")
    return members, Path(metadata["target_directory"]).resolve()


def sources_on_disk(members, target_dir):
    """Scan member directories, including ignored files and nested workspace members."""
    roots = {Path(p["manifest_path"]).parent for p in members}
    sources = set()

    def fail(error):
        raise error

    for package in roots:
        for folder, dirs, names in os.walk(package, onerror=fail):
            directory = Path(folder)
            dirs[:] = [name for name in dirs
                       if name not in {".git", ".env", ".venv"}
                       and directory / name not in roots
                       and directory / name != target_dir]
            sources.update(directory / name for name in names if name.endswith(".rs"))
    return sources


def ignored_sources(root, sources):
    """Check ignore rules even for files already in the Git index."""
    if not (root / ".git").exists():
        return None
    names = [path.relative_to(root).as_posix() for path in sources]
    if not names:
        return []
    result = subprocess.run(
        ["git", "check-ignore", "--no-index", "-z", "--stdin"],
        cwd=root, input="\0".join(names).encode("utf-8") + b"\0",
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    if result.returncode not in (0, 1):
        raise ValueError(result.stderr.decode("utf-8", errors="replace").strip())
    return [root / name.decode("utf-8") for name in result.stdout.split(b"\0") if name]


def module_tree(root, members):
    # rustfmt follows mod and #[path] even for inactive cfgs. Unlike dep-info,
    # this does not count a file read solely through include_str!/include_bytes!.
    result = subprocess.run(["cargo", "fmt", "--all", "--", "--check", "--verbose"],
                            cwd=root, stdout=subprocess.PIPE, encoding="utf-8")
    if result.returncode:
        for line in result.stdout.splitlines():
            if not line.startswith(("Formatting ", "Spent ")):
                print(line, file=sys.stderr)
        raise ValueError("cargo fmt failed")
    modules = set()
    for line in result.stdout.splitlines():
        if line.startswith("Formatting "):
            path = line.removeprefix("Formatting ").removeprefix("\\\\?\\")
            modules.add((root / path).resolve())
    # The verbose output is for humans. Fail closed if its format changes.
    roots = {Path(t["src_path"]) for p in members for t in p["targets"]}
    if missing := roots - modules:
        raise ValueError(f"rustfmt did not report Cargo target {min(missing)}")
    return modules


def dep_file(artifact):
    """Use only the current Cargo artifact, never glob stale .d files."""
    path = Path(artifact["filenames"][0])
    if artifact["target"]["kind"] == ["custom-build"]:
        # Cargo gives build scripts a stable executable name in a hashed directory.
        name = artifact["target"]["name"].replace("-", "_")
        directory, separator, suffix = path.parent.name.rpartition("-")
        if separator:
            return path.with_name(f"{name}-{suffix}.d")
        # Newer Cargo layouts use <package>/<hash>/out and leave the hash out of the name.
        return path.with_name(f"{name}.d")
    if path.suffix not in (".rmeta", ".rlib"):
        raise ValueError(f"unexpected cargo check artifact: {path}")
    return path.with_name(path.stem.removeprefix("lib") + ".d")


def dependencies(dep_info, root):
    """rustc emits one phony Make target per input, including #[path] modules."""
    result = set()
    for line in dep_info.read_text(encoding="utf-8").splitlines():
        if line.endswith(".rs:"):
            path = line[:-1].replace(r"\ ", " ").replace(r"\#", "#")
            path = path.replace(r"\:", ":").replace("$$", "$").replace("\\", "/")
            result.add((root / path).resolve())
    if not result:
        raise ValueError(f"no Rust source dependencies in {dep_info}")
    return result


def compiler_inputs(root, members, target):
    # --all-targets still skips targets whose required features are missing.
    features = {f"{p['name']}/{f}" for p in members for t in p["targets"]
                for f in t.get("required-features", [])}
    features.update(f"{p['name']}/{f}" for p in members for f in ("asset-tests", "host-tests")
                    if f in p["features"])
    command = ["cargo", "check", "--locked", "--workspace", "--all-targets",
               "--message-format=json"]
    if features:
        command.extend(["--features", ",".join(sorted(features))])
    if target:
        command.extend(["--target", target])
    result = subprocess.run(command, cwd=root, stdout=subprocess.PIPE, encoding="utf-8")
    packages = {p["id"] for p in members}
    expected = {(p["id"], Path(t["src_path"])) for p in members for t in p["targets"]}
    production, auxiliary = set(), set()
    for line in result.stdout.splitlines():
        message = json.loads(line)
        if message["reason"] == "compiler-message":
            print(message["message"].get("rendered", ""), end="", file=sys.stderr)
        if message["reason"] != "compiler-artifact" or message["package_id"] not in packages:
            continue
        entry = message["target"]
        source = Path(entry["src_path"])
        dep = dep_file(message)
        files = dependencies(dep, root)
        if source not in files:
            raise ValueError(f"{dep} does not contain its crate root {source}")
        expected.discard((message["package_id"], source))
        if message["profile"]["test"] or entry["kind"][0] in ("test", "example", "bench"):
            auxiliary.update(files)
        else:
            production.update(files)
    if result.returncode:
        raise ValueError("cargo check failed")
    if expected:
        raise ValueError(f"cargo check did not build {min(expected)[1]}")
    return production, auxiliary - production


def auxiliary_source(path):
    return path.name == "tests.rs" or any(
        name in ("tests", "benches", "examples") for name in path.parts[:-1]
    )


def inspect(root, target=None):
    members, target_dir = workspace(root)
    sources = sources_on_disk(members, target_dir)
    ignored = ignored_sources(root, sources)
    modules = module_tree(root, members)
    production, auxiliary = compiler_inputs(root, members, target)

    def names(paths):
        return sorted(path.relative_to(root).as_posix() for path in paths)

    linked = sources & modules
    return {
        "packages": sorted(p["name"] for p in members),
        "sources": len(sources),
        "production": len(linked & production),
        "auxiliary": len(linked & auxiliary),
        "ignored_sources": None if ignored is None else names(ignored),
        "orphans": names(sources - modules),
        "test_only": names(p for p in linked & auxiliary if not auxiliary_source(p.relative_to(root))),
        "not_compiled": names(linked - production - auxiliary),
        "module_style": check_api_modules(root),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target")
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--report", type=Path)
    parser.add_argument("--require-all", action="store_true",
                        help="fail if any linked source is inactive on this target")
    args = parser.parse_args()
    if args.offline:
        os.environ["CARGO_NET_OFFLINE"] = "true"
    try:
        report = inspect(ROOT, args.target)
        if args.report:
            args.report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2

    return check_report(report, args.require_all)


def check_report(report, require_all=False):
    if report["ignored_sources"] is None:
        print("SKIP: Git ignore rules are unavailable outside a checkout")
    for group in ("ignored_sources", "orphans", "test_only", "not_compiled"):
        for path in report[group] or []:
            print(f"{group}: {path}")
    for issue in report["module_style"]:
        print(f"MODULE: {issue['path']}:{issue['line']}: {issue['message']}")
    print(f"{len(report['packages'])} crates, {report['sources']} Rust files: "
          f"{report['production']} production and build, "
          f"{report['auxiliary']} test, bench or example only, "
          f"{len(report['not_compiled'])} inactive, {len(report['orphans'])} unlinked")
    failed = any(report[key] for key in ("orphans", "test_only", "ignored_sources", "module_style"))
    return int(failed or (require_all and bool(report["not_compiled"])))


if __name__ == "__main__":
    sys.exit(main())
