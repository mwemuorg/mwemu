# MWEmu

MWEmu emulates x86, x86-64 and AArch64 instructions and models guest processes on Windows, Linux and macOS. It loads PE, ELF and Mach-O files. Windows support includes the PEB, TEB, loader state, API hooks and syscall interception. Kernel models handle Windows and Linux drivers and track allocation lifetimes. See [KERNEL.md](docs/KERNEL.md) for the modeled behavior.

## Working rules

- Preserve guest behavior and instruction coverage. A longer run alone does not establish that the guest took the right path.
- Keep the implementation simple, give each function one purpose and make the public API easy to use. Avoid unsafe code and dependencies that add unnecessary risk.
- Keep emulation offline. Use the Microsoft symbol server only for explicitly selected DLL acquisition and reuse cached files. CI must use local DLLs or prepared assets.
- Follow [CONTRIBUTING.md](CONTRIBUTING.md) for Rust style, guest layouts, logging and error handling. Propagate failures. Avoid `unwrap`, `expect` and panics in production code.
- Preserve existing tests. If an expectation is wrong, explain the discrepancy and correct the test. Start in debug mode so release optimizations cannot mask errors.
- Check [TEST.md](TEST.md) before handing off changes or pushing. Only commit or push when asked.
- Never commit to `main` directly. Put every change on a branch and open a pull request.

## Skills

Use [api-emulation](.agents/skills/api-emulation/SKILL.md) when implementing, reviewing or refactoring library APIs, runtimes, syscalls or kernel handlers. Read the shared checks and the applicable Windows or Unix reference.

## Checks

Run `make rust-modules`, `make clippy` and `cargo test --locked`. See the check commands and local `prek` setup in [CONTRIBUTING.md](CONTRIBUTING.md). Use the [Apple Silicon instructions](TEST.md#apple-silicon) when choosing the macOS target.

Run `python scripts/sync_assets.py` before the guest fixture suite. A selected test requires its fixture. The portable suite uses the Linux module from the release bundle. To rebuild `drivers/linux/tlm` against the running kernel's headers, run the following from the workspace root.

```sh
make linux-driver
cargo test --locked -p libmwemu --features asset-tests tests::kernel::linux_uaf_tests -- --nocapture
```

Compare the Windows IAT and syscall paths with the same executable and DLL set.

```sh
cargo run --release -- -f $HOME/soft/calc.exe -6 -v
cargo run --release -- -f $HOME/soft/calc.exe -6 -v --syscall-mode
```

Without `-v`, the default Windows mode shows WinAPI calls in red. Syscall mode shows system calls in yellow. A single `-v` adds messages and, in syscall mode, WinAPI calls. Use `-vv` for assembly and `-vvv` for REP iterations.

## Workspace

| Crate | Role |
| --- | --- |
| `libmwemu` | CPU, process and kernel emulation |
| `mwemu` | Command line |
| `cmwemu`, `pymwemu` | C and Python bindings |
| `mwemu-mcp` | MCP server |
| `mwemu-snapshot` | Snapshot tools |
| `mwemu-x86-test` | x86 instruction tests |
| `libmwemu/libraries/rs-header` | PE and ELF parsing |

Under `crates/libmwemu/src`, `arch` holds CPU state and `engine` dispatches instructions. `emu` owns execution, `threading` schedules threads, `maps` manages memory and `exception` handles faults. `loaders` reads images. `windows` models Windows internals. `api`, `syscall` and `kernel` implement guest interfaces. `debug` contains the console, scripts and GDB. `serialization` handles snapshots and minidumps. Shared configuration, errors and hooks live in `config.rs`, `err.rs` and `hooks.rs`. `utils` holds shared utilities and `tests` groups regressions by subsystem.
