#!/usr/bin/env python3
"""Check library hook boundaries and Windows API re-exports."""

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
        for target in re.findall(r'(?m)^pub(?:\([^)]*\))? use (crate::[\w:]+)::\*;', text):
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
        if re.search(r"(?m)^pub(?:\([^)]*\))? use ", content) and (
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


# Guard direct frame edits. Rust resolves layouts at compile time and checks
# the stack pointer when the handler returns.
_NON_CODE = re.compile(r'//[^\n]*|/\*.*?\*/|(?:b?r)(?P<hash>#+)".*?"(?P=hash)|"(?:\\.|[^"\\])*"', re.S)
_RAW_FRAME = re.compile(
    r'\b(?:cleanup_args|stack_(?:pop|push)(?:32|64)|set_eax|set_integer_return|set_u64_return|set_f64_return)\s*\('
    r'|\.regs_mut\s*\(\s*\)\s*\.\s*(?:rax|eax)\s*=(?!=)'
    r'|\bemu\.regs_aarch64_mut\s*\(\s*\)\s*\.x\s*\[\s*0\s*\]\s*=(?!=)'
    r'|\.regs_mut\s*\(\s*\)\s*\.\s*(?:rsp|esp)\s*[+-]='
    r'|\.set_(?:e|r)?sp\s*\(\s*[\w.()]*\b(?:sp|get_esp|get_rsp)\s*\(\s*\)\s*(?:[+-]|\.wrapping_add\b)'
)
_EXPLICIT_FRAME = re.compile(
    r'\bHandler::windows\s*\(\s*[^,]+,\s*\d'
    r'|\b(?P<layout>Layout::)?(?:stdcall|thiscall)\s*\(\s*\d'
)
_RETURN_STORE = re.compile(r'\.\s*(?:set_return(?:_u64|_f64)?|set_u64_return)\s*\(')
_FUNCTION = re.compile(r'\bfn\s+(\w+)\s*\(')


def handler_issues(path, text):
    """Flag raw frame edits in library code. Trap entry has its own ABI."""
    code = _NON_CODE.sub(lambda m: "\n" * m[0].count("\n"), text)
    for match in _RAW_FRAME.finditer(code):
        yield code.count("\n", 0, match.start()) + 1, "return ApiExit and let the adapter release the frame"
    for match in re.finditer(r'\b(?:Handler|Hook)::(?:cdecl|stdcall|thiscall|windows|unix)\s*\([^;{}]*\|\s*\w+\s*,\s*\w+\s*\|\s*{', code):
        yield code.count("\n", 0, match.start()) + 1, "register a named handler and return ApiResult from its body"
    if path.parts[0] == "windows":
        for match in _EXPLICIT_FRAME.finditer(code):
            if match["layout"] and path.parts[:2] == ("windows", "signatures"):
                continue
            yield code.count("\n", 0, match.start()) + 1, "derive the x86 layout from the export signature"
        for match in re.finditer(r'\bhandled\s*\(\s*\(\s*\)\s*\)\s*=>', code):
            yield code.count("\n", 0, match.start()) + 1, "declare modeled and unsupported exports in windows_exports!"
    if path.parts[0] in {"linux", "macos", "unix", "unix.rs"}:
        for match in re.finditer(r'\bapi_handlers!\s*[\[({]', code):
            yield code.count("\n", 0, match.start()) + 1, "register library hooks with unix_exports!"
    # Simulation owns a validated frame. Resuming a suspended thread or parent
    # updates its saved result after the original library call has completed.
    for match in _RETURN_STORE.finditer(code):
        functions = list(_FUNCTION.finditer(code, 0, match.start()))
        if functions:
            function = functions[-1]
            if (path.as_posix(), function[1]) in {
                ("windows/policy.rs", "apply_unsupported"),
                ("unix.rs", "unsupported"),
                ("windows/common/wait/pending.rs", "wake_address"),
                ("windows/common/wait/pending.rs", "poll"),
                ("windows/common/wait/pending.rs", "resume_dialog"),
                ("macos/libsystem.rs", "end_process"),
            }:
                continue
        yield code.count("\n", 0, match.start()) + 1, "return a value through ApiExit"


def check_api_modules(root):
    issues = []
    api = root / "crates/libmwemu/src/api"
    for path in sorted(api.rglob("*.rs")):
        relative = path.relative_to(api)
        if relative.parts[0] == "abi" or relative.as_posix() in {"mod.rs", "dispatch.rs"}:
            continue
        text = path.read_text(encoding="utf-8")
        problems = list(handler_issues(relative, text))
        if relative.parts[0] == "windows":
            problems.extend(module_style_issues(text, aggregating_modules(path, text)))
        for line, message in problems:
            issues.append({"path": path.relative_to(root).as_posix(), "line": line, "message": message})
    return issues
