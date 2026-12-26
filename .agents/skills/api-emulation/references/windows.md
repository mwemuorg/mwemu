# Windows API checks

Apply these checks alongside the shared [API emulation guidance](../SKILL.md).

## Names, declarations, and dispatch

- Verify prototypes against Microsoft Learn and SDK/WDK declarations. PHNT is an additional reference for undocumented NT declarations. Check exact export spelling and case. Encoding-neutral SDK macros are not necessarily exported symbols, and one DLL or Windows version does not establish another's exports.
- Check ordinary and irregular encoded pairs, such as `getnameinfo` / `GetNameInfoW`, and applicable Nt/Zw aliases. A user-mode Nt/Zw mapping does not establish equivalent kernel-mode behavior. Preserve handler precedence and distinguish mapped DLL execution from Rust interception.
- Compare static import diagnostics with dynamic lookup for the same name. On Windows a missing driver import can reach fallback even when dynamic lookup returns `NULL`.
- When checking local DLL exports, presence can establish a name. Absence on one host does not prove absence on every supported target. Confirm aliases and signatures before adding a variant.
- Add ordinary Windows exports to the shared DLL dispatcher. Check earlier routes and forwarders before adding a handler. Keep width-dependent data layouts in the shared model unless the execution mechanism itself differs.
- Use `call_winapi` for typed exports. Use `with_winapi_args` when the test needs to inspect caller cleanup, a stop or a control transfer.
- Use `call_winapi_import` for named imports and `call_winapi_export` for mapped exports. Check the return value, output buffers and `LastError` separately when a native export shares state with a Win32 API.

## Windows calling conventions

| Boundary | Check |
| --- | --- |
| x86 arguments | Count DWORD slots. A by-value `POINT`, wide integer, or `double` can consume two. A pointer to that value consumes one. Account for implicit objects and register arguments in `thiscall` or `fastcall`. |
| x86 return and cleanup | Check the catalog against decorated names and SDK signatures. Record slots in DWORDs and exclude the implicit `this`. Check ESP through the real export on every normal exit, including failure. The caller releases `cdecl` arguments. |
| Windows x64 hooks | Integer/pointer positions use `RCX`, `RDX`, `R8`, `R9`, then stack slots after shadow space. Floating-point positions and varargs need their own checks. Account for the engine's interception point. |
| Windows syscall entry | Use the guest build's service mapping when available. Check the raw service number and entry PC on a miss. Use the ABI for the actual trap and leave the guest stub to return and clean its arguments. |
| Other guests and drivers | Use the supported guest's own ABI and privilege boundary. Sharing pointer width does not make Windows ARM64, x64, and driver calls interchangeable. |

Declare each export in `windows_exports!` and include its group in the library catalog. Use the same identifier in the DLL signature enum. Reuse an existing prototype or frame for a shared ABI. Put policy-only names in `unsupported`. Check the layout of each alias even if several exports share one function. Use the typed export for known Rust calls and a real gateway for guest calls. Verify cache invalidation when changing module registration. Use the existing `NtApi` prototype for a native service and preserve the incoming ABI. For a partial handler, test `ApiExit::Unsupported` in strict mode and in simulation with Banzai disabled. Verify that simulation uses the registered x86 frame exactly once and preserves the guest alias.

## Return values, error state, and ownership

- `BOOL`, pointers, handle sentinels, `NTSTATUS`, `HRESULT`, direct error returns, and Winsock errors have different success tests. A nonzero `HRESULT` is not automatically failure.
- Update `LastError`, Winsock error state, or CRT `errno` only as the API requires. NT results do not automatically set Win32 `LastError`, and success does not generally clear it. Check per-thread storage and any TEB synchronization rather than assuming a global helper models them.
- Use guest field widths: a `DWORD` remains 32 bits on x64. Pointers, `SIZE_T`, and structures may differ. Verify output widths, buffer ownership, query-size behavior, and handle lifetime through related APIs.
- Unsupported partial work must not claim success with unusable outputs. Describe and test the behavior the model supports without claiming full Windows parity or silently changing the configured unsupported-call policy.

## A/W and string families

- Keep a related A/W family in one module when appropriate. Share common behavior through an encoding flag or existing adapter, while retaining differences in signatures, structure layouts, return counts, and validation.
- Count bytes or UTF-16 code units as required. Preserve raw units in copy operations: supplementary characters and unpaired surrogates expose accidental lossy conversion. ANSI APIs can depend on a code page and are not universally UTF-8.
- Check size-query results, signed lengths, zero/one capacity, terminators, embedded NULs, and truncation. An unsuffixed export, an SDK macro, and an A variant are not interchangeable without evidence.
- Preserve the invoked A/W name in tracing, including aliases. Do not make a W call appear as A merely because both use a common implementation.

## Loader and runtime checks

- Check the PE machine, CLR flags and entry point before selecting guest DLLs. Cover both automatic selection and an explicit guest for AnyCPU images.
- For synthetic DLLs, resolve names and ordinals through both the emulator and the export table in guest memory. Keep name pointers sorted and preserve ordinal mappings.
- Compare shared Win32 and NT results in the same guest. Exercise API interception and guest DLL startup through SSDT separately when both paths change.
- Verify what the guest did after loading. Check EXE output and exit status, or DLL attachment and a call to an export. For managed code, distinguish loading an assembly from invoking its entry point.

## References

- [Argument passing and naming conventions](https://learn.microsoft.com/en-us/cpp/cpp/argument-passing-and-naming-conventions)
- [Windows x64 calling convention](https://learn.microsoft.com/en-us/cpp/build/x64-calling-convention)
- [Encoding-neutral prototypes](https://learn.microsoft.com/en-us/windows/win32/intl/conventions-for-function-prototypes)

Use the per-function documentation and applicable SDK/WDK declaration for the API under review. These overview pages do not define every contract.
