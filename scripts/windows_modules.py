#!/usr/bin/env python3
"""Project-specific declaration and re-export rules for Windows API modules."""

from functools import lru_cache
import re


@lru_cache(maxsize=None)
def crate_module_aliases(source):
    root = source / "lib.rs"
    if not root.is_file():
        return {}
    pattern = r"(?m)^(?:pub(?:\([^)]*\))?\s+)?use\s+(?:crate::)?([\w:]+)\s+as\s+(\w+)\s*;"
    return {alias: target.split("::") for target, alias in
            re.findall(pattern, root.read_text(encoding="utf-8"))}


def aggregating_modules(path, text):
    directory = path.parent if path.name == "mod.rs" else path.with_suffix("")
    declarations = r'(?m)^(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;'
    candidates = {name: directory / name for name in re.findall(declarations, text)}
    source = next((parent for parent in path.parents if parent.name == "src"), None)
    if source is not None:
        for target in re.findall(r'(?m)^pub use (crate::[\w:]+)::\*;', text):
            first, *rest = target.split("::")[1:]
            parts = crate_module_aliases(source).get(first, [first])
            candidates[target] = source.joinpath(*parts, *rest)
    aggregators = set()
    for name, stem in candidates.items():
        child = stem.with_suffix(".rs")
        if not child.is_file():
            child = stem / "mod.rs"
        if not child.is_file():
            continue
        content = child.read_text(encoding="utf-8")
        # A facade can re-export handlers from sibling modules without declaring children.
        public_definition = r"(?m)^pub\s+(?!(?:use|mod)\b)\w+"
        if re.search(r"(?m)^pub use ", content) and (
            re.search(declarations, content) or not re.search(public_definition, content)
        ):
            aggregators.add(name)
    return aggregators


def module_style_issues(text, aggregators=()):
    """Check module declarations, not ordinary wildcard imports of constants."""
    issues = []
    for match in re.finditer(r'(?m)^\s*#\[path\s*=', text):
        issues.append((text.count("\n", 0, match.start()) + 1,
                       "place the source beside its owning module instead of using #[path]"))
    groups = {}
    for match in re.finditer(r'(?m)^[ \t]*(pub(?:\([^)]*\))?)\s+use\s+([^;]+);', text):
        visibility, tree = match.groups()
        line = text.count("\n", 0, match.start()) + 1
        if "*" in tree:
            target = re.fullmatch(r'\s*([\w:]+)\s*::\s*\*\s*', tree)
            if not target or target[1] not in aggregators:
                issues.append((line, "list handler names explicitly; wildcard re-exports require a subsystem module"))
        prefix = tree.split("{", 1)[0].rsplit("::", 1)[0].strip()
        if "::" not in tree or tree.lstrip().startswith("{"):
            continue
        key = (visibility, re.sub(r'\s+', '', prefix))
        if key in groups:
            issues.append((line, f"combine re-exports from {prefix} with line {groups[key]}"))
        groups[key] = line
    return issues


def check_exports(root):
    issues = []
    for path in sorted((root / "crates/libmwemu/src/api/windows").rglob("*.rs")):
        text = path.read_text(encoding="utf-8")
        for line, message in module_style_issues(text, aggregating_modules(path, text)):
            issues.append({"path": path.relative_to(root).as_posix(), "line": line, "message": message})
    return issues
