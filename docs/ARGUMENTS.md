
# Arguments 


## Select shellcode 

Use `-f` or `--file` to select the input. For raw files, the default target is Windows. Use `--sys linux` or `--sys macos` to select the OS before loading. Choose the architecture separately.

```
target/release/mwemu -f path/shellcode.bin
```

But it will try to locate the maps files in "maps/" if the maps are not there see "Memory maps" chapter.


## Memory maps

Use `-M` or `--maps` to select a local folder.

Mach-O guests use built-in libSystem handlers by default. To load local dylibs, put the files for the guest architecture in one directory and pass it with `--maps`. On Apple Silicon, `make dyld` extracts libraries from the local shared cache into `maps/macos/aarch64/`. Use `--maps maps/macos/aarch64` to select them. See [Linux and macOS hooks](API.md#linux-and-macos-hooks) for how imports resolve.

`--winver win11` selects a Windows build and downloads missing DLLs on demand. Add `--winver-offline` to use only `maps/winver/<build>/<arch>/`. The loader checks `ntdll.dll`, `kernel32.dll` and `kernelbase.dll` at startup. Later DLL requests also stay offline. A missing DLL follows the usual guest loading rules.

In Rust, call `emu.cfg.set_winver_downloads(false)` before `emu.set_maps_from_winver("win11")`. The C equivalent is `mwemu_set_winver_downloads(emu, 0)`. Restoring a library snapshot keeps its build and disables downloads.

The maps are TEB and PEB and other structures, and also memory headers and library code mapped in different memory maps.

Use the console m command to see the memory maps.

A Windows guest EXE or DLL that opts into ASLR with `DYNAMIC_BASE` can load at an aligned free address. Use `--seed` to reproduce placement with the same inputs and maps. Fixed images need their preferred range. For a PE, `--base` overrides automatic placement and preserves the entry RVA unless you also supply `--entry`.

## Windows execution

By default, mwemu intercepts calls to Windows APIs. For native x86 and x64 EXEs, `--syscall-mode` (alias `--ssdt`) runs the guest DLLs and intercepts system calls. Use `--maps` with DLLs for the guest architecture. On 64-bit Windows, `SysWOW64` contains the x86 DLLs and `System32` contains the x64 DLLs.

For a 32-bit Windows guest, `--dep-policy` selects the guest system policy for data execution prevention (DEP). The default `opt-in` honors the PE image's `NX_COMPAT` flag. With `opt-out`, processes start with DEP enabled. The fixed policies `always-on` and `always-off` prevent the guest process from changing the setting. The option leaves the PE section permissions, image placement and host settings unchanged. A restored snapshot keeps its saved policy.

## Banzai & API mode

`--api-mode strict|simulate-fail|simulate-success` selects the unsupported Windows API policy. Without either policy flag, the CLI defaults to `Strict`, or to `SimulateSuccess` with a one-time warning when `--banzai` is present. An explicit `--api-mode` overrides that default; `--strict-api` always forces strict behavior. Banzai also enables instruction skipping and fallback x86 cleanup metadata, subject to subsystem ABI rules. See [Windows API policy](API.md#windows-api-policy) for combinations and metadata requirements.

## Verbose

Without verbose only the Windows API and Linux syscalls are shown in red.

One level of verbosity `-v` shows messages, like "/!\ polymorfic code" or "/!\ poping a code address" etc.

Two level of verbosity `-vv` shows also the assembly code, this mode is cool but not showing the asm is even faster.

## Console

Every line start with an identificator of the emulation moment. We can stop in a specific moment and spawn a console to inspect or edit the emulator status using the flag `-c num` for example to stop in the emulation step 1000 `-c 1000`

It's like a debugger, but with the difference that the code is not executed, it's emulated which is safer, ideal for analyzing malware.

More information about the console in [CONSOLE.md](CONSOLE.md)

Also it's possible to spawn the console at specific address with `-C addr`

## Loop limit

`--noloops` stops before an instruction address exceeds one million visits in the same run. Set `--loop-limit N` to change that limit. Zero disables it. The counter stores one entry per distinct address and counts a repeated string instruction once each time control reaches it.

## Guest memory limit

`--guest-memory-limit BYTES` sets a separate limit on guest memory backing. The default is unlimited. Private maps consume their byte length. Views of a shared section share one charge. A guest fork charges its copy, and a pending exec image shares the same limit until it replaces the old image.

A request that fits the limit exactly succeeds. The loader or run stops on the first refusal and reports the limit, bytes already in use and additional bytes requested. Existing backing stays readable. Host-side allocations for parsing, serialization, tracing and the filesystem, as well as allocator overhead, fall outside this count. Use a process limit to bound total host memory.

In Rust, call `emu.maps.set_guest_memory_limit(Some(bytes))` before loading. Read `emu.maps.backing_bytes_used()` and `emu.maps.guest_memory_limit_exceeded()` after a run or step. The first refusal stays available until the host sets a valid limit again. After loading a snapshot, apply the reader's limit to the restored backing.

C callers can use `mwemu_set_guest_memory_limit` and query the refusal with `mwemu_get_guest_memory_limit_exceeded`. In Python the properties are `guest_memory_limit`, `backing_bytes_used` and `guest_memory_limit_exceeded`. MCP accepts `guest_memory_limit` in `mwemu_config` and reports all three fields in `mwemu_status`.

## Guest architecture

For PE files, mwemu chooses the guest before it loads Windows DLLs. Native images use their machine type. An IL-only AnyCPU EXE uses the x64 CLR by default even though its file is PE32. A 32-bit requirement or preference, a native entry point or native TLS keeps a PE32 image on x86.

Use `--arch x86`, `--arch x64` or `--arch aarch64` to select the guest explicitly. The `--arch` option takes precedence over `-6` (`--64bits`) and `--aarch64`. An incompatible selection fails before loading the PE. Raw code defaults to x86.

AnyCPU startup requires WinAPI interception. Supplying `--entry` selects a native PE32 entry point and requires x86. Without an instruction limit, a managed invocation allows 524,288 IL steps. With a limit, it uses the remaining instruction allowance up to 16,777,216 steps.

## Registers

Its possible to display all the registers in every step with `-r` or `--regs` often used together with `-vv`.

```
22325 0x3c0078: add       edi,eax
        eax: 0x72 ebx: 0x775a80d0 ecx: 0x6b7 edx: 0x77570000 esi: 0x775b4536 edi: 0xc17800e2
22326 0x3c007a: cmp       al,ah
        cmp: 0x72 > 0x0
        eax: 0x72 ebx: 0x775a80d0 ecx: 0x6b7 edx: 0x77570000 esi: 0x775b4536 edi: 0xc17800e2
22327 0x3c007c: jne       short 003C0072h taken 
        eax: 0x72 ebx: 0x775a80d0 ecx: 0x6b7 edx: 0x77570000 esi: 0x775b4536 edi: 0xc17800e2
22328 0x3c0072: xor       eax,eax
        eax: 0x0 ebx: 0x775a80d0 ecx: 0x6b7 edx: 0x77570000 esi: 0x775b4536 edi: 0xc17800e2
22329 0x3c0074: ror       edi,0Dh
        eax: 0x0 ebx: 0x775a80d0 ecx: 0x6b7 edx: 0x77570000 esi: 0x775b4536 edi: 0x7160bc0
22330 0x3c0077: lodsb
        eax: 0x0 ebx: 0x775a80d0 ecx: 0x6b7 edx: 0x77570000 esi: 0x775b4537 edi: 0x7160bc0
22331 0x3c0078: add       edi,eax
        eax: 0x0 ebx: 0x775a80d0 ecx: 0x6b7 edx: 0x77570000 esi: 0x775b4537 edi: 0x7160bc0
```


But more detail is provided if you specify a register ie `--reg esi`

This allow to do a tracing of what is going on or guessing for what is used every register.

```
54351 esi: 0x775b31cc 2002465228 'ZwCreatePor' (ntdll_text)
54352 esi: 0x775b31cc 2002465228 'ZwCreatePor' (ntdll_text)
54353 esi: 0x775b31cc 2002465228 'ZwCreatePor' (ntdll_text)
54354 esi: 0x431a3 274851
54355 esi: 0x775b31a3 2002465187 'ZwCreateNamedPipeFil' (ntdll_text)
54356 esi: 0x775b31a3 2002465187 'ZwCreateNamedPipeFil' (ntdll_text)
54357 esi: 0x775b31a3 2002465187 'ZwCreateNamedPipeFil' (ntdll_text)
54358 esi: 0x775b31a3 2002465187 'ZwCreateNamedPipeFil' (ntdll_text)
54359 esi: 0x775b31a4 2002465188 'wCreateNamedPipeFil' (ntdll_text)
54360 esi: 0x775b31a4 2002465188 'wCreateNamedPipeFil' (ntdll_text)
54361 esi: 0x775b31a4 2002465188 'wCreateNamedPipeFil' (ntdll_text)
54362 esi: 0x775b31a4 2002465188 'wCreateNamedPipeFil' (ntdll_text)
54363 esi: 0x775b31a4 2002465188 'wCreateNamedPipeFil' (ntdll_text)
54364 esi: 0x775b31a4 2002465188 'wCreateNamedPipeFil' (ntdll_text)
54365 esi: 0x775b31a5 2002465189 'CreateNamedPipeFil' (ntdll_text)
54366 esi: 0x775b31a5 2002465189 'CreateNamedPipeFil' (ntdll_text)
54367 esi: 0x775b31a5 2002465189 'CreateNamedPipeFil' (ntdll_text)
54368 esi: 0x775b31a5 2002465189 'CreateNamedPipeFil' (ntdll_text)
```


## Memory

Sometimes could be strategic to trace the memory usage. The argument `-m` will trace all memory operations both read and write, specifying if its a 32bits, 16 bits or 8 bits operation, address, content and the memory map. 

```
1677856 mem trace read 32 bits ->  0x22de44: 0xe0df0fea  map:'stack'
1677861 mem trace read 32 bits ->  0x775a971c: 0x42e14  map:'ntdll_text'
1678032 mem trace read 32 bits ->  0x22de18: 0x3e9a174f  map:'stack'
1678033 mem trace read 32 bits ->  0x22de44: 0xe0df0fea  map:'stack'
1678038 mem trace read 32 bits ->  0x775a9718: 0x42dfc  map:'ntdll_text'
1678185 mem trace read 32 bits ->  0x22de18: 0x3e9a174f  map:'stack'
1678186 mem trace read 32 bits ->  0x22de44: 0xe0df0fea  map:'stack'
1678191 mem trace read 32 bits ->  0x775a9714: 0x42de0  map:'ntdll_text'
1678362 mem trace read 32 bits ->  0x22de18: 0x3e9a174f  map:'stack'
1678363 mem trace read 32 bits ->  0x22de44: 0xe0df0fea  map:'stack'
1678368 mem trace read 32 bits ->  0x775a9710: 0x42dc8  map:'ntdll_text'
1678515 mem trace read 32 bits ->  0x22de18: 0x3e9a174f  map:'stack'
1678516 mem trace read 32 bits ->  0x22de44: 0xe0df0fea  map:'stack'
1678521 mem trace read 32 bits ->  0x775a970c: 0x42dac  map:'ntdll_text'
1678692 mem trace read 32 bits ->  0x22de18: 0x3e9a174f  map:'stack'
1678693 mem trace read 32 bits ->  0x22de44: 0xe0df0fea  map:'stack'
```

Its also possible to inspect memory with `-i` or `--inspect` providing a more complex argument like `-i 'dword ptr [esi + 0xa]'`

```
dword ptr [esi] (0x775b3339): 0x41677562 1097299298 'bugActiveProcess' {62 75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 }
dword ptr [esi] (0x775b3339): 0x41677562 1097299298 'bugActiveProcess' {62 75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 }
dword ptr [esi] (0x775b3339): 0x41677562 1097299298 'bugActiveProcess' {62 75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 }
dword ptr [esi] (0x775b3339): 0x41677562 1097299298 'bugActiveProcess' {62 75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 }
dword ptr [esi] (0x775b3339): 0x41677562 1097299298 'bugActiveProcess' {62 75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 }
dword ptr [esi] (0x775b3339): 0x41677562 1097299298 'bugActiveProcess' {62 75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 }
dword ptr [esi] (0x775b333a): 0x63416775 1665230709 'ugActiveProcess' {75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 00 }
dword ptr [esi] (0x775b333a): 0x63416775 1665230709 'ugActiveProcess' {75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 00 }
dword ptr [esi] (0x775b333a): 0x63416775 1665230709 'ugActiveProcess' {75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 00 }
dword ptr [esi] (0x775b333a): 0x63416775 1665230709 'ugActiveProcess' {75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 00 }
dword ptr [esi] (0x775b333a): 0x63416775 1665230709 'ugActiveProcess' {75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 00 }
dword ptr [esi] (0x775b333a): 0x63416775 1665230709 'ugActiveProcess' {75 67 41 63 74 69 76 65 50 72 6f 63 65 73 73 00 }
```

## No-Color

If your purpose is to log to file the output, is better disable the colorized mode with option `-n`

## Exit position

Use `-e POSITION` or `--exit POSITION` to stop emulation at the specified instruction count.

## Entry Point and Base address

By default the entrypoint is the first instruction in the binary blob provided with `-f shellcode.bin` but its possible to specify a different entry point with `-a addr`

For avoiding having to rebase the IDA/Ghidra/Rdare to have a common base with this tool, its possible to set an address with `-b addr` but make sure this address is not already mapped.

If you select a base you have to select also the entry point for exmaple `-b 0x4c000000 -e 0x4c000000`

## Greppable output

The tool can be used with grep to filter the output, for example for see only the calls or the branches.

To analyze the logic of the algorithm you can use this filter:

```bash
target/release/mwemu -f shellcode.bin -vv | egrep '(j|cmp|test)'
```

Or for correlating the ghidra/ida/radare functions with mwemu use a call filter.

```bash
target/release/mwemu -f shellcode.bin -vv | grep 'call'
```

