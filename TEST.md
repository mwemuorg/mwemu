# Testing mwemu

## Test types

Each command runs the suite that includes the test type. See [Running the suites](#running-the-suites) for fixture preparation and group filters.

| Test type | Where the input comes from | Cargo command |
| --- | --- | --- |
| Unit test with data built in Rust | The test constructs CPU state, instructions, API arguments or a synthetic image. | `cargo test` |
| Unit or parser test with a checked-in binary | `include_bytes!` embeds a fixture such as `loader32.exe` or `loader64.exe` in the `rs-header` tests. | `cargo test` |
| Self-contained guest program | ELF and Mach-O hello-world tests check output and exit status. Mach-O guests also exercise `fork`, pthreads and synchronization through the built-in libSystem handlers. | `cargo test` |
| Guest program with prepared dependencies | The checked-in Windows hello-world EXEs use DLLs from the maps directory. In strict mode, each guest must write `Hello, world!` followed by a newline and exit with code 0. | `cargo test -p libmwemu --features asset-tests` |
| Shellcode with inline bytes | The Linux x86 `int 0x80` test defines its instructions in Rust. | `cargo test` |
| Shellcode from the release archive | `sample!(...)` locates the raw binary in `test/`. The arithmetic-loop test uses this path. | `cargo test -p libmwemu --features asset-tests` |
| Guest program from the release archive | `test/` holds PE and ELF programs, packed executables and the bundled Linux kernel module. Windows SSDT tests also execute the loader in a Windows system image. | `cargo test -p libmwemu --features asset-tests` |
| Guest compiled by the test | The host Go compiler builds a checked-in source file in a temporary directory. The test emulates the resulting Linux amd64 ELF. | `cargo test -p libmwemu --features host-tests` |
| Guest with host-prepared artifacts | Windows and macOS driver tests load locally built drivers. | `cargo test -p libmwemu --features host-tests` |
| Additional Linux driver checks | These cases use the same `.ko` as the regular fixture suite and exercise the kernel memory diagnostics. | `cargo test -p libmwemu --features asset-tests,host-tests` |
| Manual corpus or host check | The `rs-header` bulk parser uses an external corpus. Other manual tests use a host executable or system libraries. | `cargo test -- --ignored` |
| Manual Winver shellcode check | The test uses a release sample and provisions its own Windows DLL cache. | `cargo test -p libmwemu --features asset-tests sc64win_winver -- --ignored` |

The loader modules group ELF, Mach-O and PE tests by guest format. Cargo features select tests by what they need to run. `asset-tests` adds tests that use prepared files. `host-tests` adds tests that use host tools or locally prepared artifacts. An attribute such as `#[cfg(feature = "host-tests")]` on a module applies to every test in it. A test gated by both features needs both. When a test requires a specific host OS or architecture, its source uses `#[cfg(target_os = ...)]` or `#[cfg(target_arch = ...)]`.

`#[ignore = "..."]` keeps a test in the compiled suite and skips it on an ordinary run. Append `-- --list` to list compiled tests or `-- --ignored --list` to list ignored tests. To run one ignored test, pass its name filter before `-- --ignored`.

Flag timings and the packed PE startup benchmark use `cargo bench`. Differential tests use their own harnesses. See [Manual checks and other test tools](#manual-checks-and-other-test-tools).

## Running the suites

Run these commands from the workspace root. When checking a change by hand, stop at the first failed check and report the command and its output.

| Goal | Command |
| --- | --- |
| Run the offline suite for the default workspace packages | `cargo test --locked` |
| Run the full release suite with prepared assets | `python scripts/sync_assets.py`, then `cargo test-assets` |
| Run the shellcode group with prepared inputs | `cargo test-assets -p libmwemu --lib tests::shellcode::` |
| Run hello-world on Linux x86, x64 and ARM64 and macOS x64 and ARM64 | `cargo test --locked -p libmwemu --lib -- hello_linux_ hello_mac_` |
| Run ELF guests | `python scripts/sync_assets.py test-fixtures`, then `cargo test-elf` |
| Run Mach-O guests, including `fork` and pthreads | `cargo test-macho` |
| Run the Windows driver lifecycle and verify GDB reads of its sections and stack | `make windows-driver`, then `cargo test-windows-driver` |
| Run Windows hello-world on x86, x64 and ARM64, including the x64 TLS check | `make sync-maps` and `make sync-maps-symsrv ARCH=arm64`, then `cargo test --locked -p libmwemu --lib --features asset-tests hello_win_` |
| Run PE guests, including x64 SSDT startup | `python scripts/sync_assets.py`, then `cargo test-pe` |

The [Cargo aliases](.cargo/config.toml) run on the selected host. For example, `cargo test-macho` works on Windows.

The `asset-tests` feature also works in debug builds. Use release for long guest runs and throughput checks. For a focused run, pass a module filter such as `tests::loaders::pe::packed::` or `tests::loaders::pe::tls_callbacks_tests::` to the fixture suite. The packed PE group checks startup and GUI behavior. The x64 SSDT group checks strict-mode entry for MessageBox, MinGW and Enigma, a return from `MessageBoxA`, Enigma execution to 50 million instructions and MessageBox loader startup in success simulation.

The x64 SSDT tests execute the Windows loader in `ntdll.dll` and intercept its system calls. The packed PE tests use Rust WinAPI handlers. On x64 Windows both groups read DLLs from the host's `System32`. They can run after `python scripts/sync_assets.py test-fixtures` with no DLLs in the checkout. The tests disable symbol downloads.

To use a different Windows image, set `MWEMU_TEST_SYSTEM32` to its x64 system directory. On other hosts these groups use `maps/windows/x86_64` by default. For build `26100.7920`, run `python scripts/sync_assets.py --dll gdi32full.dll --dll wintypes.dll` to include the two libraries loaded by name during GUI startup. The SSDT tests also need the Windows NLS data described below.

### Apple Silicon

With a native Rust toolchain on Apple Silicon, run `cargo test --locked`. The macOS CI job selects the same target explicitly with `cargo test --locked --target aarch64-apple-darwin`.

To compare a native result with an Intel build on the same Mac, use Rosetta to run the x86_64 test binary. For example, this can help isolate differences in floating-point results between hosts.

```sh
rustup target add x86_64-apple-darwin
cargo test --locked --target x86_64-apple-darwin
```

Pass the target directly to an alias, for example `cargo test-macho --target x86_64-apple-darwin`. With Make, use `CARGO_TARGET="--target x86_64-apple-darwin"`.

### Syncing assets

Run `python scripts/sync_assets.py` to prepare the full suite, including ARM64 DLLs. A standalone `maps` sync defaults to x86 and x64. On x64 Windows, `--source host` restricts DLL installation to those two architectures. The `asset-tests` feature adds tests that need prepared files to the default suite. A selected test fails if a required file is missing.

| Command | Files |
| --- | --- |
| `python scripts/sync_assets.py test-fixtures` | Restores missing or empty files listed in the release archive. It downloads the archive from GitHub on first use and reuses `test/.samples.zip` on later runs. |
| `python scripts/sync_assets.py maps` | Prepares the core x86 and x64 Windows DLLs, then follows ordinary PE imports from the available fixtures and their system libraries. Use `--dll NAME` for a DLL loaded by name at runtime. |
| `python scripts/sync_assets.py maps --arch arm64` | Prepares only `maps/windows/aarch64/` using the [ARM64 Winbindex data](https://github.com/m417z/winbindex-data-arm64) and Microsoft's symbol server. The equivalent Make command is `make sync-maps-symsrv ARCH=arm64`. |
| `python scripts/sync_assets.py --offline` | Uses local inputs and reports missing assets. Without a cached fixture archive, it reports that it cannot check archive membership. Tests can still use extracted files. |

The installer uses the Python 3.9+ standard library. Use `--test-dir PATH` or `make sync-test-fixtures TEST_DIR=PATH` to restore fixtures elsewhere. Make passes `TEST_DIR` to both the installer and the test process. For a direct Cargo run, set `MWEMU_TEST_DIR` to use the same directory. Relative paths are resolved against the workspace root. To fetch an updated release archive, remove the cached `.samples.zip` and run the installer again. It preserves existing nonempty fixtures.

On x64 Windows, `make sync-maps` copies missing DLLs from the host. On other hosts it keeps usable maps and resolves missing DLLs through Winbindex and Microsoft's symbol server. `make sync-maps-symsrv` selects that source explicitly on every host. For symbol-server DLLs, the installer checks the SHA-256 against the index entry for the selected architecture and Windows build. Use `--build BUILD.REVISION` to select a build. If the exact component revision is unavailable, the installer uses the latest indexed revision at or below it in the same build family. Windows NLS tables come from the host or a local Windows image cache.

`make tests`, `make test_linux` and `make test_windows` combine the preparation and test commands shown above. On hosts without an x64 Windows system directory, prepare the GUI dependencies described above first. `make test-ci` runs the default suite.

### Reviewing a pull request

Use `python scripts/pr.py test NUMBER` with Git and `cargo-nextest` installed. Use `python scripts/pr.py --remote upstream test NUMBER` if `origin` is a fork. Review the PR before running its build and tests. The command creates a detached worktree, fills in missing maps and fixtures from the current checkout and returns the test exit status. It enables `libmwemu/asset-tests` in release mode if the PR supports it. Pass nextest options after the number to select a package, feature set or Cargo profile.

Inspect the printed worktree before running `python scripts/pr.py cleanup NUMBER`. Cleanup asks Git to remove that detached worktree and leaves branches alone. Git refuses to remove a worktree with unsaved changes.

### Coverage

Install `cargo-tarpaulin` separately on a supported host. `cargo coverage` writes LCOV and HTML for the default library tests to `coverage/`. Add `--out Xml` for Cobertura XML.

### Host prerequisites

Use `cargo test --locked -p libmwemu --lib --features host-tests` followed by the group filter. For the Linux driver group, use `--features asset-tests,host-tests` to include its additional cases.

| Group filter | Preparation |
| --- | --- |
| `tests::loaders::elf::from_source::` | Put Go on PATH. |
| `tests::kernel::linux_uaf_tests::` | The `asset-tests` suite uses the bundled `.ko` for loading and ordinary I/O. Run `make linux-driver` to rebuild the module against the running kernel’s headers. |
| `tests::kernel::windows_driver_tests::` | Run `make windows-driver` with the MinGW-w64 compiler and headers. |
| `tests::kernel::macos_uaf_tests::` | Run `make macos-driver` with the macOS SDK. |

## Manual checks and other test tools

- The ignored Winver shellcode test provisions its own symbol cache. The Linux x86-64 tests for `/bin/ls` and the built emulator explicitly enable [host file access](docs/API.md#linux-and-macos-hooks).
- Set `RS_HEADER_CORPUS_DIR` to an external PE/ELF corpus before running `cargo test --locked -p rs-header --test bulk_parse -- --ignored`.
- Run `cargo bench -p libmwemu --bench lazy_flags` for flag timings. With prepared assets, `cargo bench-pe` measures a 20-million-instruction packed PE run. The [x86 instruction harness](crates/mwemu-x86-test/README.md) compares instruction results with a reference. Standalone fuzz targets live under `fuzz/`.
- For the optional Rosetta check on Apple Silicon, rebuild the Python bindings after changing `libmwemu` (`maturin develop --release` in `crates/pymwemu` with its virtual environment active). From the workspace root, run `scripts/rosetta-difftest/run.sh`. Both sweeps must finish. Review their mismatch reports even if the script exits with status 0. The [Rosetta guide](scripts/rosetta-difftest/README.md) lists the known differences for `cmpxchg`, `adcx`/`adox` and 16-bit `shld`/`shrd` with counts above 16.
- See the Python bindings docs for [build prerequisites](crates/pymwemu/README.md#build-from-source) and [tests](crates/pymwemu/TESTING.md).

On x86-64 Linux with glibc, run `cargo test --release --locked -p mwemu --test self_emulation -- --ignored`. Cargo builds the CLI and passes its path to the test. The emulator loads the CLI as an ELF guest with the host’s dynamic loader and libc. The test passes once the guest has executed at least 900,000 instructions, regardless of how the run ends.

On x86-64 Linux, run `cargo test --release --locked -p libmwemu --lib elf64lin_real_ls -- --ignored` to check `/bin/ls` with the host loader and libraries. On Apple Silicon, use `cargo run --release -p mwemu -- -f /bin/ls --aarch64 --args=-l` for a directory-listing trace.

For a MessageBox syscall trace, prepare the release fixture and run `cargo run --release -p mwemu -- -f test/exe64win_msgbox.bin -6 --syscall-mode --winver win11`.

## CI

Linux, macOS and Windows run the offline Rust suite and the asset installer tests (`python scripts/test_sync_assets.py`). The offline suite checks Linux heap diagnostics and runs the Mach-O guests on all three hosts.

| Runner | Additional coverage |
| --- | --- |
| Linux | Runs the archived ELF fixtures and builds the Go guest from source. |
| Windows (x64) | Runs the release asset suite. The SSDT and packed PE tests use the runner’s system DLLs. The ARM64 guest uses symbol-server DLLs. MinGW builds a driver fixture for emulated entry, I/O, routine lookup, error recovery and unload. |

Use `cargo fmt --all -- --check` to check formatting and `make fmt` to apply it. CI, `prek` and `make clippy` run `cargo clippy-all -- -D warnings` across the workspace. See [Contributing](CONTRIBUTING.md#function-size-and-complexity) for the function length limit. `make msrv` checks the minimum supported Rust version (1.95). Run `make rust-modules` to [check module coverage across the workspace](CONTRIBUTING.md#rust-module-checks).
