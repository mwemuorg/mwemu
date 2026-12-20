---
name: api-emulation
description: Implement, review, or refactor emulated library APIs, runtime calls, syscalls, and kernel API handlers. Check active dispatch, guest ABI, memory and error contracts, partial models, and regression coverage across Windows, Linux, and macOS.
---

# API emulation

Use this guidance for the API surface and architectures in the requested scope. Separate a confirmed defect, an incomplete model, a fallback policy, and code cleanup. A sample running farther is useful evidence, but does not establish API correctness.

Read the applicable reference alongside the shared checks:

- [Windows](references/windows.md): Win32, NT, CRT, A/W families, Windows error channels, and driver distinctions.
- [Linux and macOS](references/unix.md): libc/libSystem hooks, Unix function and variadic conventions, `errno`, direct syscalls, and kernel boundaries.

For instruction, loader, memory, or exception defects beneath the handler, use the repository's hardening guidance when available. Avoid expanding an API fix into an unrelated subsystem audit.

## Establish the contract and active path

- Trace each supported entry to the handler that can actually run, including named imports and mapped exports when both paths exist. Check the callers of a body before moving or deleting it. A disconnected implementation may contain behavior the active one lacks.
- For a whole-library audit, compare both trees with compiler inputs. Account for aliases, forwarders, macro-generated entries, private callees and removed bodies. Record reachability separately from the evidence for ABI and behavior.
- Identify the guest OS, architecture, privilege level, calling convention, and interception point. Distinguish a library function hook, real library execution, a syscall boundary, and a call to a kernel routine. Shared semantics may serve several entry adapters, but their frames and failure rules can differ.
- Verify names, prototypes, return types, parameter directions, widths, and version differences against platform documentation and headers. A declaration establishes layout and ABI, not full runtime behavior. Keep uncertain or implementation-defined behavior explicit.
- Distinguish a full handler, a partial model, an explicit unsupported result, and generic simulation. Preserve handler precedence and existing fallback policy unless changing it is the task. Do not present a generic return as an implementation or let a failed explicit model silently retry as success.

## Adapt the ABI at the boundary

- Bind each library export directly to its typed handler or the platform’s unsupported-call policy. Check imports, mapped exports, aliases and syscall entry separately. Use typed exports in handler tests. Keep string lookups in tests of guest imports, mapped exports and fallback behavior.
- Keep reusable frame reads and scalar storage separate from platform placement and calling conventions. Shared semantics can accept an entry adapter. Do not force function hooks, syscalls, drivers, and runtimes through one layout merely because their pointers have the same width.
- Check who consumed the return address and how the ABI passes each argument. Count slots for wide integers, by-value aggregates and hidden arguments. Distinguish the declared width, the promoted width and the slot stride. A narrow x86 stack argument may require a full DWORD read.
- Use typed readers when widths or signedness matter. `From` expresses lossless conversion. Narrowing and signed reinterpretation can deliberately require `as`. `TryFrom` adds a rejection path and is not a cosmetic replacement. Preserve required sign extension and partial-register behavior.
- Keep registration outside the handler. Accept the supplied `call`, read required arguments before changing guest state and return `ApiResult`. The adapter stores the result and releases callee-owned slots. Exercise early success, ordinary API failure, a frame fault and any transfer or fallback. A zero result can still require cleanup.
- Return `ApiExit::Unsupported` before changing guest state if the operation falls outside the model. Let the dispatcher apply the platform policy. Use `ControlTransferred` only when another path owns execution. Use `Stopped` for an existing stop or termination. A callback that returns normally still needs the outer return, including `Void`. Use `resume` for work that requires a completed return.
- Preserve nonvolatile registers and the correct result location: scalar registers, register pairs, floating-point/vector state, or a hidden output buffer. Raw register access is appropriate for context capture, unwind state, and intrinsic conventions whose registers are themselves the subject.
- Treat a failed frame read separately from a readable zero or NULL. Check address arithmetic and complete read ranges, including adjacent mappings and holes. Do not hide errors with `unwrap_or(0)`, an empty value, or invented platform status during a refactor.
- Propagate failed reads with `?` in library hooks. Use `api_try!` at unit-returning kernel and syscall boundaries. Verify that a stop retains the failing entry context without running fallback or committing a return.

## Preserve memory and environment contracts

- Classify each parameter as a value, input pointer, output pointer, in/out pointer, handle, callback, or opaque context. Do not write through an argument or create a handle because its position resembles another API's signature.
- Follow guest structure layout, packing, alignment, field widths, and size units. Native host types and layouts are not automatically guest types. Keep API-specific fixed-width integers distinct from pointers and native-sized values.
- Check arithmetic and the entire relevant memory range before publishing outputs. Distinguish optional NULL pointers from invalid non-NULL pointers. Test size queries, capacities, terminators, truncation, and canaries. Preserve outputs on failure when the contract requires it. Keep access protections and memory hooks when sharing implementations.
- Keep byte strings and counted buffers in their original units. Apply the bound before scanning or decoding so a short operation cannot read past its limit.
- Respect the actual success sentinel and error channel. Failure may use a status, a negative result, a null or invalid handle, flags, or thread-local state. Success does not universally clear an error. Verify the platform contract before changing either the result or error state.
- Check ownership across emulators, threads and runtimes. Verify that a supported follow-up call can use the returned handle or allocation. Preserve the guest's isolation from the host.
- Share closely related variants when their contracts agree, while preserving encoding, layout, and optional-parameter differences. Keep the invoked export or symbol name in logging. Common implementation code must not conceal the selected variant.

## Keep the change maintainable

- Select the operation and encoding in the table. Pass typed parameters to shared handlers. Keep the guest spelling for diagnostics. Name a shared stub for what it does. Preserve alias precedence, guards, early returns and failures when extracting a handler.
- Reuse subsystem modules and semantic helpers. Split large general-purpose dispatchers by responsibility. Keep small cohesive libraries together. Avoid catchall helper or test files grouped only by the current PR, and keep shared implementation details private.
- Use coherent platform constant groups, meaningful type names, and consistent imports. Avoid a magic value followed by a comment that merely names it, partial constant moves, redundant aliases, or comments that restate the code.
- Group explicit leaf reexports. Wildcard reexports can suit intentional aggregation modules. Check module ownership, reachable dispatch, case-sensitive paths, ignored sources, and the publishable file set after moves.
- In Windows handlers, pass only the details to `log_api!`. The dispatcher supplies the DLL and export name. Use verified parameter names, bounded guest strings and output addresses. Omit credentials. If only arity or cleanup is known, log that metadata. Check aliases, declarations and actual effects before labeling an entry a stub or removing its diagnostics.

## Validate the route and behavior

- Add regressions to existing subsystem test groups where possible. Use named cases and reusable setup without leaking state between cases. Test the contract rather than reproducing implementation arithmetic.
- Check support reports against active dispatch. Distinguish exact names, guarded models and data exports. Exercise each changed route through its gateway and assert guest-visible outputs, ownership and error state.
- Cover meaningful boundaries: stack/register arguments, slot counts, wide pointers, promoted or signed values, result widths, nonvolatile state, zero versus unreadable values, optional pointers, exact capacities, and output canaries. When variants share code, test their encodings and supported architectures.
- For controlled stops, check retained PC/SP and call context. Verify required output and error-state preservation in normal, cached, and threaded execution. If snapshots store pending faults, test restoration. Distinguish a handled guest exception from an emulator failure and a normal guest return.
- Run the repository's focused debug tests and required formatting, lint, and module checks without fetching missing runtime prerequisites implicitly. Report prerequisite skips and unsupported layouts separately from successful checks.
- Keep confirmed findings, unverified candidates, and model limits distinct. Record the active path, expected versus observed behavior, reproduction, fix, and remaining scope. End-to-end fixture recovery supplements handler tests. It does not replace them.
