# API emulation

mwemu can intercept library calls, execute mapped library code, or dispatch direct syscalls and kernel routines. These routes share some frame mechanics, but retain distinct calling conventions and policies.

| Surface | Current handling |
| --- | --- |
| Windows user-mode library calls | Full or partial handlers first, then the Windows unsupported-call policy below. |
| Linux/macOS library hooks | Platform handlers and their existing unimplemented-call fallback. Checked frame and memory failures stop emulation. |
| Real mapped libraries | Execute guest instructions when selected by the execution mode. A hook may be bypassed. |
| Windows syscalls and x64 driver imports | Existing handlers first, then the same Windows policy through separate entry adapters. |
| Linux/macOS syscalls and kernel routines | Their platform dispatchers and existing policies. |

A Windows import can reach a named handler even when its DLL has no mapped image. For a mapped export, mwemu resolves the address and follows PE forwarders by name or ordinal. The selected execution mode can also run the mapped guest code. See [Kernel-mode emulation](KERNEL.md) for driver imports and module loading.

## Handler ABI

Windows imports and mapped exports use one catalog. Each declaration defines a typed export and binds its guest name to a handler. The export identifier selects a variant of the DLL's signature enum at compile time. A missing variant fails the build.

```rust
windows_exports! {
    User32, EXPORTS, {
        PeekMessageA => messages::receive(true),
        GetMessageA => messages::receive(false),
    } unsupported {
        "MessageBeep",
    }
}
```

Here `PeekMessageA` takes five arguments and `GetMessageA` takes four. Both call the same Rust function. The table selects whether to peek. The handler takes `emu`, a typed `call` and the flag, then returns `ApiResult`. Use the `unsupported` group for exports that always go to the Windows policy.

Use a typed export such as `KernelBase::LoadLibraryA.invoke(emu)` when the target is known in Rust. Guest imports and mapped exports enter through their gateways so hooks, forwarders and policy see the original call. A mapped address can reuse a binding until the module changes. Snapshots contain no host function pointers. Native services use the `NtApi` prototype with the incoming DLL or syscall ABI.

In Windows handlers, use `log_api!(emu, "handle={handle:#x}")` for details or `log_api!(emu)` for the name alone. The dispatcher supplies `library!export`, including the alias the guest called. Pass a typed operation or encoding to shared handlers. Use `|library|` when the provider selects a runtime. Keep export names for diagnostics.

Linux and macOS bind library hooks with `unix_exports!`. The loader assigns each symbol a slot in declaration order. The gateway can invoke a hook by slot without looking up its name again.

```rust
unix_exports! {
    Libc, |_name| {
        puts => put_string(true),
        fputs => put_string(false),
    }
}
```

Use typed exports such as `Gdi32::SelectObject` in tests of handler behavior. When changing a guest route, test both a named import and a mapped export. Only those paths exercise name resolution and the address cache.

Read arguments with `?` before writing guest state. For example, `call.arg_u16(emu, 0)?` reads a 16-bit value at the first ABI position. An ordinary failure such as `FALSE` with `LastError` still returns through `Ok(ApiExit::Return(0))`. Use `Return64` for a 64-bit integer, `Float` for a floating-point result and `Void` to preserve the result register. An unreadable argument stops the call before completion.

| Entry variant | Use |
| --- | --- |
| `WinApi(convention)` | Windows API hooks after the gateway consumes the return address. x86 indices count DWORD slots, x64 indices count parameter positions. |
| `WinSyscall` | The existing Windows x64 syscall interception point, with its return address still on the stack. Shared semantics receive the adapter explicitly. |
| `WinSysenter` | Existing x86 `SYSENTER` entry. EDX points to the fast-call frame, with two return addresses before the DWORD argument slots. |
| `WinInterrupt` | Existing Windows x86 `INT 0x80` compatibility route. Supports generic results, with no declared argument layout. Argument reads report `UnsupportedConvention`. |
| `UnixApi` | Linux/macOS function and kernel hooks. Integer arguments use i386 stack slots, System V AMD64 registers and stack slots, or AArch64 argument registers. |
| `LinuxSyscall` | The trap selects the syscall number, argument registers, return register and word size. `int 0x80` selects i386 even in an x86-64 process. |

Kernel dispatch consumes the x64 return slot or obtains the AArch64 link register before calling the handler. Unit-returning kernel handlers use their platform's `api_try!` to record a fault.

Use `prototypes` for known signatures and `frames` when only the calling convention and stack layout are known. The default x86 size is one DWORD per argument. Specify `words` when the counts differ. For example, `MonitorFromPoint` has two arguments and takes three DWORDs because the caller passes a `POINT` by value.

Only x86 `stdcall` and non-variadic `thiscall` release callee-owned slots. The adapter never reads discarded slots. Unix hooks, `cdecl`, native x64/ARM64 and syscalls leave stack arguments in place.

| Handler outcome | Who completes the call |
| --- | --- |
| `ApiExit::Unsupported` | The platform handles an unmodeled operation on the original frame. Return this before writing output or changing guest state. |
| `ApiExit::Void` | The adapter releases any callee-owned arguments and leaves the result register alone. A callback that returned normally can still lead to this outcome. |
| `ApiExit::ControlTransferred` | An exception handler, the scheduler or a restored parent process now controls execution. The adapter leaves the new context intact. |
| `ApiExit::Stopped` | The call has already stopped or the caller has terminated. The adapter preserves the stopped frame and publishes no result. |
| `ApiExit::resume(value, continuation)` | The adapter completes the return first, then runs the continuation. |

Tests compare the observed stack with the entry stack after the return address was consumed. They also check known x86 layouts on 64-bit guests. A mismatch fails the test and produces a diagnostic in debug builds outside the test harness.

`Thiscall` exposes the implicit object at argument index zero (ECX on x86). Explicit x86 stack slots start at index one and cleanup excludes the object. Native x64/ARM64 retain their standard layouts regardless of the source-level convention. Raw register access remains appropriate for CPU contexts and special intrinsic conventions.

## Failures and snapshots

An unreadable, overflowing, or unsupported argument layout is an emulator frame failure, distinct from a guest API error result. Windows and Unix hook failures stop `run()` with an error and prevent `step()` from advancing. They do not fabricate a return value, guest exception, `LastError`, or `errno`, or mark the process terminated. Decode arguments before side effects. The stop mechanism does not roll back arbitrary handler work already performed.

Windows retains its context in `emu.api_policy.last_outcome`. Unix stores frame diagnostics in `emu.unix_api.fault` and checked memory diagnostics in `emu.unix_api.memory_fault`. Both retain the failing library, symbol, address, entry PC/SP, and thread. Nested Unix calls retain the inner failure context. `clear_outcome()` and `clear_fault()` clear their respective diagnostics. They do not repair the frame or arrange a safe restart.

Native snapshots preserve the Windows and Unix API state represented by the current format, including timer registrations, FLS callbacks and cryptographic state. Snapshots that predate API policy restore the strict Windows default. See [native snapshot compatibility](serialization-roadmap.md#native-snapshot-compatibility).

Existing Banzai settings are preserved. Platform API state is separate from the legacy `Config` layout. Serializing `Config` alone does not retain it.

## Linux and macOS hooks

In API mode, ELF32 and ELF64 bind Linux libc imports to the same Rust handler registry. The loader assigns each modeled symbol an address in `libc.so.6.mwemu`. The mapping provides call targets only. It has no ELF headers, data symbols or executable libc code.

On macOS x86-64 and arm64, the loader binds supported libSystem functions to `libSystem.B.mwemu`. Writable data such as `___stdoutp` and `_optind` lives separately. An explicit [maps directory](ARGUMENTS.md#memory-maps) lets the loader map local dylibs and follow their dependencies and reexports. File exports take priority for functions. Built-in handlers supply missing modeled functions, and calls to system libraries still go through the API dispatcher.

The `vprintf` family reads integer and pointer arguments from a Darwin `va_list`. The `alarm` model uses guest time and the default `SIGALRM` action. It does not invoke guest signal handlers.

`UnixApi` reads i386 arguments in four-byte stack slots after the gateway pops the return address. A 64-bit integer occupies two i386 slots and returns in `EDX:EAX`. Pointers, `size_t` and `long` use one guest word. On AMD64, the first six integer arguments arrive in registers. Fixed AArch64 arguments beyond its supported registers, floating-point arguments and aggregates need separate handling. For integer variadic calls, Linux AArch64 uses the remaining argument registers before the stack. Darwin AArch64 takes these arguments from the stack. Formatted output is published only after the required arguments have been read.

Linux and macOS retain their existing unknown-library and kernel fallbacks. The Linux dispatcher calls the syscall hook before the shared handler. Unsupported calls return `-ENOSYS`. The trace uses the name from the selected syscall table when available, even for an unsupported call. A raw Linux syscall leaves libc `errno` alone. Windows `ApiMode` applies only to Windows calls.

Linux guests start without access to host paths on i386, x86-64 and AArch64. This also applies after snapshot restore. The ELF loader can read the input image. For additional ELF64 libraries, set `maps_folder` to a directory that contains them. It only searches the host for an interpreter or system libraries when host access is enabled. `--libc` alone grants no file access.

For a trusted guest, call `emu.set_linux_host_files(true)` before loading to allow read-only access. `emu.set_linux_files(image, stdin)` selects the guest filesystem and takes precedence over that setting. A missing guest path stays missing even when it exists on the host.

Linux i386, x86-64 and AArch64 share byte-oriented string and memory operations with macOS x86-64 and AArch64. Bounded operations stop reading at the requested byte count or NUL where required. Checked variants validate destination object sizes. A checked hook that encounters invalid memory or exceeds an object bound records an emulator fault. This path does not deliver a Unix signal. Case-insensitive string comparisons use the existing C-locale profile.

On Linux x86-64, `linux_real_libc` with host access enabled allows the guest to execute the real interpreter and libraries. Tests that exercise this path need matching binaries. Linux libc hook tests run without external libraries.

## Windows API policy

Windows DLL dispatch uses existing full or partial handlers first. Unsupported user-mode calls, Windows syscalls, and Windows x64 driver imports use one policy. User-mode routes include unresolved imports, CRT fallback, and TLS initialization. Explicit execution of mapped DLL code retains its existing precedence.

### Modes

The default is **`Strict`**. In the CLI, `--banzai` without `--api-mode` or `--strict-api` instead selects `SimulateSuccess` and prints one warning. This does not change the library default.

| Mode | Unsupported call |
| --- | --- |
| `Strict` | Stop before publishing a fallback result or changing output buffers. |
| `SimulateFail` | Return a declared failure when its semantics are known. Otherwise use the generic zero-result fallback. |
| `SimulateSuccess` | Return modeled success when its semantics are known. Otherwise use the same generic zero-result fallback. |

The CLI accepts `--api-mode strict`, `--api-mode simulate-fail`, or `--api-mode simulate-success`. Rust exposes `ApiMode` through `libmwemu` and selects it with `emu.set_api_mode(...)`. Python uses `emu.set_api_mode("strict")`, `"simulate-fail"`, or `"simulate-success"`.

Simulation applies only after normal dispatch reports an unsupported operation. Existing handlers keep their behavior in every mode, including modeled errors and data results such as `IsDebuggerPresent`. This policy does not yet classify every unsupported branch inside partial handlers.

### Declared models

Simulation uses the declared result contract when one exists. It leaves output buffers and guest objects alone. A handler that rejects its input keeps its own error path.

| Example result contract | `SimulateFail` | `SimulateSuccess` |
| --- | --- | --- |
| Cataloged `NTSTATUS` call | `STATUS_NOT_IMPLEMENTED` | `STATUS_SUCCESS` |
| Win32 `BOOL` | `FALSE`, sets `LastError` to `ERROR_CALL_NOT_IMPLEMENTED` | `TRUE`, preserves `LastError` |
| `HRESULT` | `E_NOTIMPL` | `S_OK` |
| Direct Win32 status | Returns `ERROR_CALL_NOT_IMPLEMENTED` | Returns zero |
| Declared `void` call | Leaves the return register alone | Leaves the return register alone |
| No result model | Returns integer zero if ABI checks pass | Same behavior |

The return contract also determines the error channel. NT and `HRESULT` models preserve `LastError`. Winsock failure models return the appropriate socket sentinel and set `WSAEOPNOTSUPP`. Some calls have a fixed outcome in both modes. For example, an unsupported message read cannot supply a message.

### Syscall and kernel entry

Windows syscall handlers retain their runtime-hook precedence. Service names come from recognizable Nt export stubs in the loaded guest ntdll. The x64 dispatcher translates those numbers to its existing handler identifiers. It uses the original static profile only when no ntdll image/index or Windows build is selected. Missing or conflicting guest identities must not select an unrelated static handler. Unresolved services remain eligible for generic simulation.

The x86 `SYSENTER` path uses the loaded x86 service index and checked EDX-based argument access. The Windows `INT 0x80` path retains generic continuation without claiming a native Windows parameter layout. These adapters do not add WoW64 or `INT 0x2e` support. Syscall simulation preserves the stack and leaves the guest stub to return and clean its arguments.

Windows driver imports retain their kernel handlers and exact Nt/Zw names. Missing handlers use the shared result models or generic simulation, without routing through user-mode DLL handlers. An NT signature supplies a status-only fallback, not kernel parameter validation or a complete service implementation. Unknown calls remain listed in `KernelEnv::unimplemented`. Policy stops propagate through `kernel_call`, DriverEntry, and IRP error results. Linux/macOS kernel fallback behavior is unchanged.

### API policy and Banzai

API mode and Banzai control different mechanisms. Without an explicit policy, `--banzai` selects `SimulateSuccess`. The CLI warns once on stderr that this mode can return success without implementing the operation. An explicit `--api-mode` takes precedence and suppresses the warning. `--strict-api` always forces strict behavior and suppresses it as well, regardless of argument order.

The selected CLI policy also overrides a restored snapshot's policy. Without a policy flag or `--banzai`, restoration keeps the saved policy.

Rust `enable_banzai()`, Python `enable_banzai_mode()`, and `Config::skip_unimplemented` do not choose an API mode. `Config::stop_on_unimplemented` always forces strict behavior.

A subsystem's signature catalog or explicit model supplies ABI information first. Where the subsystem delegates x86 cleanup lookup to generic fallback, Banzai enables CSV or runtime metadata as the last source. That metadata supplies only a cleanup size. It cannot override subsystem ABI checks or define success/failure semantics. On x64 and AArch64 the caller owns the argument area, so generic simulation needs no Banzai cleanup.

| Unsupported call | Banzai disabled | Banzai enabled |
| --- | --- | --- |
| Any API in `Strict` | Stop | Stop |
| Known model in either simulation mode | Apply its failure/success semantics and ABI | Same behavior |
| Partial handler with a registered frame and no result model in either simulation mode | Return zero and apply the registered ABI | Same behavior |
| x86 call delegated to generic cleanup in either simulation mode | Stop with `BanzaiDisabled` | Use a known cleanup size, otherwise stop with `UnknownCleanup` |
| Generic x64/AArch64 call in either simulation mode | Return zero without argument cleanup | Same behavior |
| Windows syscall in either simulation mode | Use its known result model or generic zero, without argument cleanup | Same behavior |

If an unsupported call has only a Banzai cleanup entry, both modes behave alike. `--api-mode simulate-fail --banzai` and `--api-mode simulate-success --banzai` use that cleanup, return zero, and record `SimulatedGeneric`. The modes produce different results only when an explicit result model exists. Banzai's existing instruction-skipping and memory-diagnostic effects remain separate. Selecting an API mode does not change those flags.

No signature catalog yet replaces all cleanup entries supplied by `banzai.csv` or `banzai_add`. PE export indexes identify names and addresses, not argument layouts.

`banzai.csv` contains exact API names and x86 callee cleanup sizes in DWORD slots, excluding the return address. These are not necessarily C parameter counts: a by-value 64-bit argument uses two slots. Malformed rows are skipped and later valid duplicates replace earlier entries. Windows initialization loads the file from the configured maps folder for x86 with Banzai enabled.

Fallback also loads missing defaults on demand, so enabling Banzai after initialization works. This lazy load preserves runtime `banzai_add` overrides and restored entries. Missing or negative counts stop fallback. A known count of zero performs no argument cleanup.

### Stop and diagnostic contract

`emu.api_policy.last_outcome` records the requested name, library, route, mode and entry context. For syscalls, `call.address` holds the raw service number and `call.pc` the instruction address. For driver imports, the address identifies the import stub. Each completed simulation increments `simulation_count` and records the result and `LastError` action. `SimulatedGeneric` covers both generic zero and declared `void` returns. A `void` outcome has no result value.

`UnknownCleanup` means x86 cleanup metadata is unavailable or fails subsystem ABI checks. `BanzaiDisabled` means the optional x86 metadata fallback is disabled. Neither reason describes a missing result model.

A `LastError` action of `None` means preserve, including for stopped calls. It is not the current error value. Logs identify the selected model, including `GenericZero`. Diagnostics are bounded, not an event history.

A pending API stop prevents another run from silently continuing. `clear_outcome()` clears it explicitly but does not repair the unsupported call or arrange a safe restart. For intercepted x86/x64 calls, the retained stack is the entry frame after the guest call placed its return address and before the gateway consumed it. Direct gateway calls retain the frame supplied by their caller.

TLS callbacks use the selected policy throughout loading. A callback that stops or fails to return aborts initialization instead of silently proceeding to the entry point.

`Emu::load_code` preserves caller-supplied registers and flags by default. For x86 and x64 PE files, `Emu::load_code_with_pe_options` can clear either or both before TLS callbacks run.

## Windows guest files

Each `Emu` starts without a Windows guest root. Call `emu.init_file_system(Some(root))` to attach a writable directory. Use `emu.init_file_system_with_mappings` to expose individual host files at read-only guest paths. Win32, NT and CRT file operations use the same root and mappings.

Snapshots omit host bindings. Library callers must attach them again after restoring a snapshot. The CLI calls `emu.init_guest_file_system()` after loading or restoring the session. It maps the input selected on the command line and uses `file_root` beside the emulator executable.

## Managed Windows applications

### IL-only executables

Use `libmwemu::emu::PeTarget::detect` and `PeTarget::resolve` before creating the emulator. With WinAPI interception, an AnyCPU executable defaults to x64 and accepts an explicit x86 or x64 guest. The interpreter shares the guest filesystem and instruction budget across assemblies.

Use `Emu::set_hook_on_clr_assembly` to observe additional assemblies that the interpreter loads from bytes or a file. The callback receives the assembly name, the original PE bytes and a `ClrAssemblyEvent`. Copy the bytes inside the callback if you need them later. A separate `EntryPoint` event marks the first invocation of a loaded executable's managed entry point.

### Native .NET apphosts

For a framework-dependent Windows app, place a matching .NET runtime under the guest root. For example, put the runtime's `host/fxr` and `shared` directories under `C/runtime`. After attaching the filesystem, call `emu.register_dotnet_runtime(r"C:\runtime")?` before loading the apphost. This sets `InstallLocation` for the current guest architecture. The guest selects the runtime version and loads its DLLs. Registration leaves the host system unchanged.

Enable guest threading. Set `Config::max_alloc_size` high enough for the largest runtime image. For example, the ARM64 .NET 10 runtime can exceed the default 16 MiB per allocation. A self-contained app supplies its own runtime.

## Shared partial models

The table summarizes selected models and their limits. Guest layouts still follow the active architecture.

| Area | Behavior and limits |
| --- | --- |
| Windows files and objects | Supported Win32 and native operations share guest files, process and token handles, and waitable objects. Pipes and mailslots model local synchronous I/O. |
| Windows waits | Enable guest threading for waits that depend on another thread. Alertable waits deliver queued user APCs and timer callbacks on the waiting thread. |
| Windows completion ports | NT and Win32 callers share posted notifications and one-shot wait packets. File-backed asynchronous I/O is outside this model. |
| Windows exceptions | x86 walks the SEH registration chain. x64 searches caller frames using version 1 unwind metadata and registered function tables. A language handler can use `RtlUnwindEx` to run termination handlers and resume at a target frame. |
| Windows timers | `SetTimer` and `KillTimer` manage thread and window timers on the guest clock. Message retrieval generates `WM_TIMER`. Dispatch checks live `TIMERPROC` registrations and invokes the guest callback. |
| Windows fiber-local storage | Each modeled Windows thread has a default fiber. FLS slots can register guest cleanup callbacks. Freeing a slot invokes its callback for nonzero values across threads. |
| Windows resources and paths | Resource and version queries use loaded images or guest files where supported. Version queries can read an en-US `.mui` sidecar. Known-folder queries use the guest profile. |
| Windows time and environment | Date and time conversions use a fixed UTC environment. Process variables and the two CRT environments have separate storage. Direct guest writes to environment tables do not update those models. |
| MSVCRT/UCRT | Startup uses guest arguments. Streams and descriptors use the configured file root. Each runtime tracks thread-local `errno` and random state. Snapshots exclude open host-backed streams. |
| Winsock | Successful startup calls increment a count. The final cleanup releases the modeled sockets. Local address and event queries work offline. The model refuses TCP connections and supplies no incoming packets. |
| Unix libraries | Hooks implement byte-oriented string operations and thread-local `errno`. Linux tracks signal dispositions per process and the signal mask and alternate stack per thread. Signal delivery remains unimplemented. |
| Linux descriptors | Each emulator owns its descriptor tables. Linux libc and syscalls use the same table. After `dup` or `fork`, descriptors share file offsets, pipe contents and event counters. `F_SETFL` changes the shared append and nonblocking flags. `FD_CLOEXEC` belongs to the individual descriptor. Socket and `epoll` support is partial. |
| Linux clocks | `nanosleep` and `clock_nanosleep` use guest time. Relative waits and absolute deadlines use the caller’s timespec layout, including i386 time64. |
| Linux processes | On i386, x86-64 and AArch64, `clone` and `clone3` can start a child with a private address space. The child can run a guest ELF with `execve`. The parent can collect its exit status with `wait4` or `waitid`. On all three ABIs, `CLONE_VM` uses the thread scheduler. `CLONE_FILES` shares the descriptor table. Otherwise, each child inherits a separate table pointing to the same open files. `futex` supports wait and wake operations. A timed wait can wake early. |

## Adding or moving handlers

Keep handlers in named functions and let dispatch select a handler or fallback. After a handler records a fault, return to the entry boundary so it can report the fault. Keep related A/W variants together and preserve the invoked export name in traces.

Run [`make rust-modules`](../CONTRIBUTING.md#rust-module-checks) after adding or moving handlers. It also checks Windows API declarations and re-exports. Exercise the dispatch route in a test to verify that the guest can reach the handler.
