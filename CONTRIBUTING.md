# Contributing to mwemu

Start with the behavior a caller or guest can observe. For a bug fix, add a small test that fails on the original code. Include the guest OS, architecture and execution mode when they affect the result. A sample that runs longer may still return the wrong value.

## Rust style

- Run `cargo fmt --all`. Leave a blank line after module documentation, after imports and between functions.
- Put imports at the top of their module. Import an item or the nearest module that gives its name context. Keep an import local if it belongs to a single match, platform or feature.
- Prefer named imports. A glob works for a coherent family of constants. Re-export a leaf's public items together, as in `pub use get_environment_strings::{GetEnvironmentStringsA, GetEnvironmentStringsW};`. Reserve wildcard re-exports for modules that collect a subsystem's public interface.
- Give each function one job. Return the final expression directly, including a fallible write. Extract a helper when its name explains a distinct operation. Keep it with the subsystem that owns it.
- Comment on an invariant, deliberate approximation or platform difference. Skip comments that repeat the instruction or function name.

## Constants and guest layouts

- Reuse the platform or dependency name for a flag, error, syscall number or pseudo-handle. Keep related constants together, separate unrelated groups and order numeric tables by value. Ordinary indices and counts rarely need names.
- Give each guest layout one owner. Check all readers, writers and initialization paths for both pointer widths. Use `offset_of!` only if the Rust layout matches the guest ABI, including padding. Keep layout details private unless another module needs them.
- Use `as` for a clear numeric cast, `.map(u64::from)` for a lossless iterator conversion and `TryFrom` when an out-of-range value must fail. Use a typed reader or a named operation when a chain of casts hides truncation or sign extension.
- Use explicit byte order for binary data. A writer works well for sequential fields. Named offsets help when the code accesses a field directly.

## Execution and diagnostics

- Propagate failed reads and writes. Reserve defaults such as `unwrap_or(0)` for cases where the contract defines a default. Preserve the difference between a guest error, a debugger stop and an emulator failure.
- Read guest flags through accessors such as `flags.pf()`. A raw field can still hold the previous value while an instruction has pending flags.
- Keep dispatch separate from the implementation. Share handlers where guest behavior agrees. Bind the export by name, read arguments through `call` and return `ApiResult`. See [handler ABI](docs/API.md#handler-abi) and the [API review checklist](.agents/skills/api-emulation/SKILL.md).
- Trace the requested entry name once. Use meaningful `name=value` fields, such as `access_mask={access_mask:#x}`. Decode only valid input bytes. On entry, report the address and capacity of an output buffer. Keep credentials and secrets out of diagnostics.

## Tests and checks

Group tests by subsystem. Name each test for the behavior it checks. Share setup and use named cases when several instructions or handlers follow the same contract. Keep file-writing tests isolated from concurrent runs.

Check the actual dispatch path and the result the caller observes. For a guest layout, check bytes at independently specified offsets and use different values in adjacent fields. A round trip can hide the same mistake in both directions.

Run the offline suite in debug mode first. See [TEST.md](TEST.md) for asset, host and target requirements.

```sh
cargo fmt --all -- --check
cargo test --locked
cargo clippy-all -- -D warnings
```

`cargo clippy-all` checks all workspace targets, including the feature-gated examples and `pymwemu`. Rust and Clippy flag redundant imports and unused `extern crate` declarations. When running the checks outside `prek`, set `PYO3_PYTHON` to a CPython 3.10–3.14 executable if your default interpreter falls outside that range. `prek` selects a compatible Python environment for the hooks.

### Dependencies

CI runs [cargo-deny](https://embarkstudios.github.io/cargo-deny/) with the policy in [deny.toml](deny.toml). Crates must come from crates.io under an allowed license and have no open RustSec advisory. Run `cargo deny check` after changing a dependency. A new license needs a line in `licenses.allow`. An advisory that cannot be fixed yet needs an `ignore` entry that states why.

### Pre-commit checks

Run the following commands at the repository root to install [prek](https://prek.j178.dev/), register the Git hook and check the whole checkout. After setup the hook selects checks based on staged files.

```sh
uv tool install prek
prek install
prek run --all-files
```

For Rust changes, `prek` runs the workspace module check (including rustfmt), Clippy and the production panic check. The module check also flags manual argument cleanup and direct result writes in library handlers. Changes to Python scripts run the script tests. CI runs the same checks directly.

`python scripts/check_panics.py` checks the libraries and binaries in every workspace crate. Tests can use assertions and `unwrap`. For an invariant that really must panic in production, document the reason on the narrowest applicable `#[expect]` or `#[allow]` attribute. Review fallback values separately. Clippy cannot tell whether a zero represents a valid guest result or an unreadable argument.

### Rust module checks

Run `make rust-modules` after adding, moving or removing Rust files. To use cached dependencies and save a JSON report, run `python scripts/check_rust_modules.py --offline --report modules.json`.

The check finds workspace members and targets through Cargo. It compares each member's `.rs` files with the modules rustfmt visits and the inputs rustc records for the current build. It flags unlinked files, Git ignore rules that hide sources and production files compiled only by tests, benchmarks or examples. Keep those auxiliary sources in `tests.rs`, `tests/`, `benches/` or `examples/`. Reading a file through `include_str!` or `include_bytes!` alone does not count as a module.

The report lists inactive modules separately. For example, Windows builds skip the Linux snapshot implementation. Linux CI uses `--require-all` because its configuration currently builds every module.

### Function size and complexity

Clippy rejects functions longer than 1,500 lines across the workspace. The `too_many_lines` limit in [clippy.toml](clippy.toml) excludes comments and blank lines.

Run `cargo clippy-all -- -W clippy::cognitive_complexity` to review functions that score above 25. Use the score to find control flow worth simplifying. It does not block commits or CI.
