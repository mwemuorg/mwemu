'''Exercise the checks on temporary source files without touching the worktree.'''

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
from unittest.mock import patch

import check_panics
import check_rust_modules as modules
import pr
import sloppy
import trace_diff
from api_modules import aggregating_modules, handler_issues, module_style_issues

ROOT = Path(__file__).resolve().parents[1]


class QualityChecks(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def test_trace_comparison_filters_before_testing_length(self):
        ref = self.root / "ref.log"
        candidate = self.root / "candidate.csv"
        ref.write_text("0 | 1010 | 0f05 | syscall\n1 | 1012 | 90 | nop\n", encoding="utf-8")
        candidate.write_text('"0","2010","0f05","syscall"\n', encoding="utf-8")
        files = [str(ref), str(candidate), "-b", "1000", "-B", "2000"]
        with redirect_stderr(StringIO()), redirect_stdout(StringIO()):
            self.assertEqual(trace_diff.main(files), 1)
            self.assertEqual(trace_diff.main(files + ["--syscall-only"]), 0)
            self.assertEqual(trace_diff.main(files + ["--entry", "11"]), 2)
            ref.write_text("no trace", encoding="utf-8")
            self.assertEqual(trace_diff.main([str(ref), str(ref), "-b", "0"]), 2)

    def test_pr_options_respect_explicit_selection_and_older_revisions(self):
        packages = [{"name": "libmwemu", "features": {"asset-tests": []}}]
        self.assertEqual(pr.nextest_options([], []), [])
        self.assertEqual(pr.nextest_options([], packages), ["--release", "--features", "libmwemu/asset-tests"])
        for selection in (["-p", "libmwemu"], ["--features=host-tests"], ["--all-features"]):
            self.assertEqual(pr.nextest_options(selection, packages), selection)
        args = ["--cargo-profile=ci", "--", "--features"]
        self.assertEqual(pr.nextest_options(args, packages), ["--features", "libmwemu/asset-tests", *args])

    def test_pr_preserves_checked_in_assets_and_refuses_unrelated_cleanup(self):
        source, dest = self.root / "source", self.root / "dest"
        source.mkdir()
        dest.mkdir()
        (source / "map").write_bytes(b"old")
        (source / "extra").write_bytes(b"extra")
        (dest / "map").write_bytes(b"new")
        pr.copy_missing(source, dest)
        self.assertEqual((dest / "map").read_bytes(), b"new")
        self.assertEqual((dest / "extra").read_bytes(), b"extra")
        with patch.object(pr, "worktree", return_value=dest), patch.object(
            subprocess, "check_output", return_value=f"worktree {dest}\\0branch refs/heads/main\\0\\0"
        ), patch.object(subprocess, "run") as run:
            with self.assertRaises(ValueError):
                pr.cleanup(1)
            run.assert_not_called()

    def test_sloppy_accepts_an_individual_file(self):
        sample = self.root / "case.rs"
        sample.touch()
        self.assertEqual(list(sloppy.iter_files(sample, {".rs"})), [sample])

    def test_compiler_checks_production_after_inline_tests_and_local_macros(self):
        shutil.copyfile(ROOT / "clippy.toml", self.root / "clippy.toml")
        crate = self.root / "crates" / "sample"
        (crate / "src").mkdir(parents=True)
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/sample"]\nresolver = "2"\n'
            '[workspace.lints.clippy]\ndisallowed_macros = "allow"\n', encoding="utf-8")
        (crate / "Cargo.toml").write_text(
            '[package]\nname = "sample"\nversion = "0.1.0"\nedition = "2024"\n'
            '[lints]\nworkspace = true\n', encoding="utf-8")
        source = crate / "src" / "lib.rs"
        allowed = '''
pub fn value(n: Option<u32>) -> u32 {
    debug_assert!(n.is_some());
    n.unwrap_or_default()
}
#[cfg(test)]
mod tests {
    #[test]
    fn unit() {
        let n = "1".parse::<u32>().unwrap();
        assert_eq!(super::value(Some(n)), 1);
    }
}
'''
        source.write_text(allowed, encoding="utf-8")
        env = dict(
            os.environ,
            CARGO_NET_OFFLINE="true",
            CARGO_TARGET_DIR=str(self.root / "target"),
            CARGO_ENCODED_RUSTFLAGS="-Cdebuginfo=0",
        )
        subprocess.run(["cargo", "generate-lockfile"], cwd=self.root, env=env, check=True)
        subprocess.run(["cargo", "clippy", "--locked", "--all-targets", "--", "-Dwarnings"],
                       cwd=self.root, env=env, check=True)

        def run(body):
            source.write_text(allowed + body, encoding="utf-8")
            errors = StringIO()
            with patch.dict(os.environ, env), redirect_stderr(errors):
                status = check_panics.check(check_panics.command(), self.root)
            return status, errors.getvalue()

        status, errors = run("")
        self.assertEqual(status, 0, errors)
        status, errors = run(
            "macro_rules! require { ($n:expr) => { assert!($n > 0) } }\n"
            "pub fn bad(n: u32) { require!(n); }"
        )
        self.assertNotEqual(status, 0)
        self.assertIn("production assertion", errors)
        status, errors = run("""
pub fn bad(n: Option<u32>) -> u32 { n.unwrap() }
pub fn missing(n: Option<u32>) -> u32 { n.expect("required") }
pub fn stop() { panic!("failed") }
pub fn placeholder() { todo!() }
pub fn absent() { unimplemented!() }
pub fn impossible() { unreachable!() }
""")
        self.assertNotEqual(status, 0)
        for token in ("unwrap()", "expect(", "panic!", "todo!", "unimplemented!", "unreachable!"):
            with self.subTest(token=token):
                self.assertIn(token, errors)


class RustModules(unittest.TestCase):
    def test_workspace_distinguishes_modules_from_data_and_test_inputs(self):
        # Exercise real Cargo targets. Nothing in this workspace needs a registry or network.
        with tempfile.TemporaryDirectory(prefix="module check ") as tmp:
            root = Path(tmp).resolve()
            files = {
                "Cargo.toml": '[workspace]\nmembers = ["a", "a/b"]\nresolver = "2"\n',
                "a/Cargo.toml": '[package]\nname = "a"\nversion = "0.1.0"\nedition = "2024"\n'
                                '[features]\nsample = []\n[[example]]\nname = "demo"\n'
                                'required-features = ["sample"]\n',
                "a/build.rs": "fn main() {}\n",
                "a/src/lib.rs": '''#[cfg(test)]
mod forgotten;
#[cfg(any())]
mod inactive;
pub mod target;
#[cfg(test)]
mod tests;
pub const TEXT: &str = include_str!("text.rs");
pub const BYTES: &[u8] = include_bytes!("bytes.rs");
''',
                "a/src/target/mod.rs": "pub mod child;\n",
                "a/src/target/child.rs": "pub fn value() {}\n",
                "a/src/forgotten.rs": "#[test]\nfn only_in_tests() {}\n",
                "a/src/tests.rs": "#[test]\nfn smoke() {}\n",
                "a/src/inactive.rs": "pub fn other_platform() {}\n",
                "a/src/text.rs": "this is not Rust",
                "a/src/bytes.rs": "not Rust either",
                "a/src/unused/nested.rs": "not connected",
                "a/examples/demo.rs": "fn main() {}\n",
                "a/b/Cargo.toml": '[package]\nname = "b"\nversion = "0.1.0"\nedition = "2024"\n',
                "a/b/src/main.rs": '#[path = "real.rs"]\nmod renamed;\n\nfn main() {\n    renamed::hello();\n}\n',
                "a/b/src/real.rs": "pub fn hello() {}\n",
                "a/b/src/orphan.rs": "unlinked",
                "a/b/tests/basic.rs": "#[test]\nfn smoke() {}\n",
                "a/b/benches/sample.rs": "fn main() {}\n",
                "a/b/README.md": "not a source",
                "a/build-output/generated.rs": "not a source",
            }
            for name, contents in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(contents, encoding="utf-8")
            with patch.dict(os.environ, CARGO_NET_OFFLINE="true",
                            CARGO_TARGET_DIR=str(root / "a/build-output"),
                            CARGO_ENCODED_RUSTFLAGS="-Cdebuginfo=0"):
                subprocess.run(["cargo", "generate-lockfile"], cwd=root, check=True)
                report = modules.inspect(root)
            self.assertEqual(report["packages"], ["a", "b"])
            self.assertEqual(report["production"], 6)
            self.assertEqual(report["auxiliary"], 5)
            self.assertEqual(report["test_only"], ["a/src/forgotten.rs"])
            self.assertEqual(report["not_compiled"], ["a/src/inactive.rs"])
            self.assertEqual(report["orphans"], [
                "a/b/src/orphan.rs", "a/src/bytes.rs", "a/src/text.rs", "a/src/unused/nested.rs",
            ])

    def test_inactive_module_is_distinct_from_an_orphan(self):
        report = dict(packages=["a"], sources=1, production=0, auxiliary=0,
                      ignored_sources=[], orphans=[], test_only=[], module_style=[],
                      not_compiled=["src/linux.rs"])
        with redirect_stdout(StringIO()):
            self.assertEqual(modules.check_report(report), 0)
            self.assertEqual(modules.check_report(report, require_all=True), 1)
            for key in ("orphans", "test_only", "ignored_sources"):
                with self.subTest(key=key):
                    self.assertEqual(modules.check_report(dict(report, **{key: ["src/bad.rs"]})), 1)

    def test_invalid_or_stale_dep_info_cannot_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "sample-old.d").touch()
            artifact = {"filenames": [str(root / "libsample-new.rmeta")],
                        "target": {"kind": ["lib"]}}
            current = modules.dep_file(artifact)
            self.assertEqual(current, root / "sample-new.d")
            with self.assertRaises(FileNotFoundError):
                modules.dependencies(current, root)
            current.write_text("output: no Rust inputs\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                modules.dependencies(current, root)

    def test_windows_and_escaped_make_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            dep = root / "sample.d"
            dep.write_text("output: ignored\nsrc/mod.rs:\nsrc/group/../with\\ space.rs:\n"
                           "src\\other.rs:\n", encoding="utf-8")
            self.assertEqual(modules.dependencies(dep, root),
                             {root / "src" / name for name in ("mod.rs", "with space.rs", "other.rs")})

    @patch.dict(os.environ)
    def test_git_ignored_sources_are_checked_before_and_after_staging(self):
        # A Git hook can pass its own index and worktree to child processes.
        for key in list(os.environ):
            if key.startswith("GIT_"):
                del os.environ[key]
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            source = root / "src" / "api" / "autoplay prompt.rs"
            source.parent.mkdir(parents=True)
            source.touch()
            self.assertIsNone(modules.ignored_sources(root, [source]))
            subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
            ignore = root / ".gitignore"
            ignore.write_text("*prompt*\n", encoding="utf-8")
            self.assertEqual(modules.ignored_sources(root, [source]), [source])
            subprocess.run(
                ["git", "add", "--force", "--", source.relative_to(root).as_posix()],
                cwd=root, check=True,
            )
            self.assertEqual(modules.ignored_sources(root, [source]), [source])
            ignore.write_text("*prompt*\n!src/**/*.rs\n", encoding="utf-8")
            self.assertEqual(modules.ignored_sources(root, [source]), [])

    def test_api_handlers_delegate_frame_changes_to_the_abi(self):
        for path in map(Path, ("windows/common/files.rs", "linux/libc.rs", "macos/libsystem.rs", "unix/memory.rs")):
            for code in (
                "call.cleanup_args(emu, 2);", "emu.stack_pop32(false);",
                "emu.set_sp(emu.sp().wrapping_add(4));", "emu.regs_mut().rax = value;",
                "emu.regs_mut().set_esp(emu.regs().get_esp() + 8);",
                "emu.regs_aarch64_mut().x[0] = value;",
                "Handler::stdcall(2, |emu, call| { Ok(ApiExit::Void) }).invoke(emu);",
                "Handler::unix(|emu, call| { Ok(ApiExit::Return(0)) }).invoke(emu);",
                "call\n    .set_return(emu, 0);",
            ):
                with self.subTest(path=path, code=code):
                    self.assertTrue(list(handler_issues(path, code)))
            good = '''// call.set_return(emu, value);
                log_red!(emu, "emu.stack_pop32(false)");
                /* emu.regs_mut().rax = 0; */
                Ok(ApiExit::Return(value))'''
            self.assertFalse(list(handler_issues(path, good)))
        unix = Path("unix/memory.rs")
        self.assertTrue(list(handler_issues(unix, 'api_handlers!(|emu, name| { "A" => a(emu), })')))
        self.assertFalse(list(handler_issues(unix, 'unix_exports! {\n Libc, |name| { A => a(name), } }')))
        windows = Path("windows/user32.rs")
        self.assertTrue(list(handler_issues(windows, "handled(()) => true")))
        self.assertFalse(list(handler_issues(windows, 'windows_exports! { User32, EXPORTS, |library, api| { A => a(), } }')))
        self.assertTrue(list(handler_issues(windows, "Handler::windows(call, 2, handler)")))
        self.assertTrue(list(handler_issues(windows, "stdcall(2, handler)")))
        signatures = Path("windows/signatures/user32.rs")
        self.assertFalse(list(handler_issues(signatures, "ShowWindow => Layout::stdcall(2),")))
        self.assertTrue(list(handler_issues(windows, "Layout::stdcall(2)")))
        self.assertTrue(list(handler_issues(signatures, "Handler::stdcall(2, handler)")))
        policy = Path("windows/policy.rs")
        pending = Path("windows/common/wait/pending.rs")
        for path, adapter in [
            (policy, "apply_unsupported"),
            (Path("unix.rs"), "unsupported"),
            (pending, "wake_address"),
            (pending, "poll"),
            (pending, "resume_dialog"),
        ]:
            self.assertFalse(list(handler_issues(path, f"fn {adapter}() {{ call.set_return(emu, x); }}")))
            self.assertTrue(list(handler_issues(path, "fn regular() { call.set_return(emu, x); }")))
        self.assertTrue(list(handler_issues(windows, "fn resume_dialog() { call.set_return(emu, x); }")))

    def test_windows_module_style(self):
        good = 'mod text;\npub use text::{ApiA, ApiW};\nuse constants::*;\n'
        self.assertEqual(module_style_issues(good), [])
        self.assertEqual(module_style_issues("pub use strings_nls::*;", {"strings_nls"}), [])
        self.assertTrue(module_style_issues("pub use text::*;", {"strings_nls"}))
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "strings_nls").mkdir()
            (root / "strings_nls/mod.rs").write_text("mod text;\npub use text::{ApiA, ApiW};\n", encoding="utf-8")
            (root / "text.rs").write_text("pub fn ApiA() {}\n", encoding="utf-8")
            declarations = "mod strings_nls;\nmod text;\n"
            self.assertEqual(aggregating_modules(root / "mod.rs", declarations), {"strings_nls"})
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "src"
            shared = source / "api" / "shared"
            shared.mkdir(parents=True)
            (shared / "mod.rs").write_text("mod text;\npub use text::ApiA;\n", encoding="utf-8")
            (shared / "text.rs").write_text("pub fn ApiA() {}\n", encoding="utf-8")
            caller = source / "api" / "windows" / "mod.rs"
            public = "pub use crate::api::shared::*;"
            self.assertEqual(module_style_issues(public, aggregating_modules(caller, public)), [])
            restricted = "pub(crate) use crate::api::shared::*;"
            (shared / "mod.rs").write_text("mod text;\npub(crate) use text::ApiA;\n", encoding="utf-8")
            self.assertEqual(module_style_issues(restricted, aggregating_modules(caller, restricted)), [])
            leaf = "pub use crate::api::shared::text::*;"
            self.assertTrue(module_style_issues(leaf, aggregating_modules(caller, leaf)))
        with tempfile.TemporaryDirectory() as folder:
            source = Path(folder) / "src"
            shared = source / "api" / "windows" / "shared"
            shared.mkdir(parents=True)
            (source / "lib.rs").write_text("pub(crate) use api::windows as winapi;\n", encoding="utf-8")
            (shared / "exports.rs").write_text("pub use super::text::{ApiA, ApiW};\n", encoding="utf-8")
            (shared / "text.rs").write_text("pub use super::other::ApiW;\npub fn ApiA() {}\n", encoding="utf-8")
            caller = source / "caller.rs"
            for module, issues in [("exports", False), ("text", True), ("missing", True)]:
                statement = f"pub use crate::winapi::shared::{module}::*;"
                with self.subTest(module=module):
                    self.assertEqual(bool(module_style_issues(statement, aggregating_modules(caller, statement))), issues)
        for bad in ['pub use text::*;\n',
                    'pub use text::ApiA;\npub use text::ApiW;\n',
                    '#[path = "../text.rs"]\nmod text;\n']:
            with self.subTest(source=bad):
                self.assertTrue(module_style_issues(bad))


if __name__ == "__main__":
    unittest.main()
