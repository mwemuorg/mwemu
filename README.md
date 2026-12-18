# MWEmu

[![CI](https://github.com/mwemuorg/mwemu/actions/workflows/ci.yaml/badge.svg)](https://github.com/mwemuorg/mwemu/actions/workflows/ci.yaml)
[![mwemu crates.io](https://img.shields.io/crates/v/mwemu.svg)](https://crates.io/crates/mwemu)
[![libmwemu crates.io](https://img.shields.io/crates/v/libmwemu.svg)](https://crates.io/crates/libmwemu)
[![Docs.rs](https://docs.rs/libmwemu/badge.svg)](https://docs.rs/libmwemu)
[![PyPI](https://img.shields.io/pypi/v/pymwemu.svg)](https://pypi.org/project/pymwemu/)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](./LICENSE)
[![MSRV](https://img.shields.io/badge/rustc-1.95+-orange.svg)](https://blog.rust-lang.org/)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/servers/mwemu-github-io)

Written in Rust, MWEmu emulates a CPU and simulates a guest process. It lets analysts inspect malware, including PE files and raw shellcode, one instruction at a time. It supports 32-bit and 64-bit x86 and AArch64. Windows has the broadest coverage. Linux and macOS support includes ELF and Mach-O loaders, system calls and libc shims.

[Official documentation](https://mwemu.github.io) · [Build instructions](docs/COMPILATION.md) · [CLI options](docs/ARGUMENTS.md) · [Testing](TEST.md) · [Contributing](CONTRIBUTING.md)

![MWEMU Logo](./docs/pics/mwemu_logo.png)

## Using MWEmu

| Interface | Entry point |
| --- | --- |
| Command line | [mwemu](https://github.com/mwemuorg/mwemu) |
| Rust | [libmwemu](https://crates.io/crates/libmwemu) |
| C | [cmwemu](https://github.com/mwemuorg/mwemu/tree/main/crates/cmwemu) |
| Python | [pymwemu](https://pypi.org/project/pymwemu/) |

The project was originally called scemu. The name changed because “scemu” has a negative meaning in Italian.

The [r2con 2025 talk](https://www.youtube.com/watch?v=-TFL-_-nIqA) shows how to use radare2 for static analysis and visualization at a specific point in an emulation. [More demos](https://www.youtube.com/@JesusOlmos-wm8ch/videos) are available on YouTube.

## Features

- emulator core and [iced-x86](https://github.com/icedland/iced) decoder written in Rust, with more than 850 CPU instructions implemented across x86, x64 and AArch64
- about 13 million instructions per second in the [Enigma benchmark](BENCHMARK.md) on an Apple M4 with a native arm64 build (20 million instructions in 1.53 seconds). Run `make test_speed` to measure a release build on your host
- loop detection, memory allocation, register and memory tracking, colorized traces and interactive inspection or modification of CPU state
- `INT3` handling and a `CPUID` model for a guest running outside a debugger
- 32-bit and 64-bit shellcode, Linux ELF and macOS Mach-O loading, and system call emulation on Windows and Linux
- [kernel-mode driver emulation](docs/KERNEL.md) for `.sys` and `.ko` files, including `--ioctl`, pool allocation tracking and BYOVD detection
- full emulation of known payloads from Metasploit (shellcode and encoders), Cobalt Strike, Shellgen, Mars Stealer (PE32) and Bumblebee
- partial emulation of complex functions in GuLoader, XLoader and DanaBot

### Windows PE emulation

- x86 (PE32) and x64 (PE32+) executables and DLLs, including base relocations and ASLR
- dynamic linking, IAT binding, delay-load imports and startup TLS callbacks
- process and thread structures (PEB, TEB) and loader module lists
- emulation of Windows APIs on x86 and x64
- vectored exception handlers, x86 SEH chains and x64 stack unwinding

### Malware analysis with pymwemu

| Task | Examples |
| --- | --- |
| String decryption | Raccoon, Vidar, DanaBot and ZLoader |
| Decryption and key recovery | XLoader decryption, key generation and URL encryption |
| API analysis | LokiBot API deobfuscation and Enigma loader API deobfuscation and drop decryption |
| Indicator extraction | Mars unpacking and Shikata decoding |
| Unpacking | BugSleep and Bumblebee (25,515,274,634 instructions in the Bumblebee run) |
| Prediction | Gozi BSS decryption and domain generation algorithm (DGA) prediction |

## Usage

The instruction counter identifies a point in a run. Use `-c` to stop at that count and inspect the guest in the console. Run `mwemu --help` for the full list of options.

| Task | Selected options |
| --- | --- |
| Input | `-f, --filename FILE` loads an executable or shellcode. `-d, --dump FILE` loads a dump. `-6, --64bits` selects x86-64. Pass guest arguments with `-A, --args '"aa" "bb"'`. |
| Execution | `-b, --base ADDRESS` sets the code base. `-a, --entry ADDRESS` overrides the starting point. `-e, --exit POSITION` sets a stop position. `-t, --test` enables test mode. |
| Windows libraries | `-M, --maps PATH` selects the maps directory. `--iso ISO` extracts System32 DLLs from a Windows ISO such as `$HOME/Downloads/win11.iso`. `--winver-offline` restricts `--winver` to cached DLLs. |
| API policy | `--api-mode` accepts `strict`, `simulate-fail` or `simulate-success`. `--banzai` skips unimplemented instructions and enables fallback x86 stack cleanup. It selects `simulate-success` unless an explicit mode takes precedence. `--strict-api` forces strict mode. |
| Console | `-c, --console NUMBER` stops at an instruction count. `-C, --console_addr ADDRESS` stops at an address. `-h, --handle` opens the console on Ctrl+C. `--cmd COMMAND` runs a console command. |
| Scripts | `-x, --script SCRIPT` runs an emulation script. See the [example scripts](examples/README.md). |
| Output | `-L, --log FILE` writes a log. `-n, --nocolors` removes color codes. `-v, --verbose` adds messages, `-vv` adds assembly and `-vvv` shows REP iterations. `-V, --verbose_at RANGE` selects a starting position or range. `-l, --loops` shows loop iterations and can slow execution. |
| Memory | `-m, --trace_memory` logs reads and writes. `-i, --inspect 'dword ptr [ebp + 0x24]'` monitors an operand. `-s, --string ADDRESS` monitors a string. `-p, --stack_trace` logs pushes and pops. |
| Registers | `-r, --trace_registers` shows registers at each step. `-R, --trace_register REGISTERS` selects registers and their contents. `--flags` displays flags in hex. `-F, --fpu` traces FPU state. |
| Initial state | Set `--stack_address`, `--mxcsr`, `--rflags`, `--rax`, `--rbx`, `--rcx`, `--rdx`, `--rsi`, `--rdi`, `--rbp`, `--rsp`, `--r8`, `--r9`, `--r10`, `--r11`, `--r12`, `--r13`, `--r14` or `--r15`. |
| CSV tracing | `-T, --trace_filename FILE` writes an instruction trace. `-S, --trace_start HEX` selects the first instruction to include. |
| Information | `--help` lists options. `--version` prints the version. |

## Command-line examples

Use `-6` for raw x86-64 shellcode, `-vv` for assembly output and `-c` to open the console at a specific instruction count.

```bash
cargo run --release -- -f /tmp/shellcode.bin -6 -vv -c 19291
cargo run --release -- -f /bin/ls -6 -A '"-l"' -v
cargo run --release -- -f calc.exe -6 --winver win11
cargo run --release -- -f calc.exe -6 --winver win11 --syscall-mode
cargo run --release -- -f driver.sys
```

## Testing and contributing

Run `cargo test --locked` for the offline suite. [TEST.md](TEST.md) covers guest fixtures, host-dependent regressions and benchmarks.

Install [prek](https://prek.j178.dev/) and run `prek install` in this checkout to enable pre-commit checks. Run `prek run --all-files` to check the entire workspace. [CONTRIBUTING.md](CONTRIBUTING.md) covers Rust style, guest data layouts and the checks that also run in CI.

## Console walkthroughs

### Inspecting shellcode

The first trace shows a Linux `execve` call. Older screenshots use the original project name, scemu.

![exploring basic shellcode](docs/pics/basic_shellcode1.png)

Stop at the instruction count shown in the trace and inspect memory.

![inspecting basic shellcode](docs/pics/basic_shellcode2.png)

After nearly two million instructions of a 32-bit Windows GuLoader sample on Linux, the trace reaches a `SIGTRAP` after several `CPUID` checks.

![exception handlers](docs/pics/guloader1.png)

The console can dump memory while the API loader runs.

![exception handlers](docs/pics/memdump.png)

The emulator starts with several memory maps. Calls such as `LoadLibraryA` can add more, and the console can create them manually.

![exception handlers](docs/pics/maps.png)

This Windows example calls `LdrLoadDll` and displays a message box.

![msgbox](docs/pics/msgbox.png)

### Console commands

Use `h` to list commands for inspecting and editing CPU state. See the [console guide](docs/CONSOLE.md) for details.

```
--- console ---
=>h
--- help ---
q ...................... quit
cls .................... clear screen
h ...................... help
s ...................... stack
v ...................... vars
r ...................... register show all
r reg .................. show reg
rc ..................... register change
f ...................... show all flags
fc ..................... clear all flags
fz ..................... toggle flag zero
fs ..................... toggle flag sign
c ...................... continue
ba ..................... breakpoint on address
bi ..................... breakpoint on instruction number
bmr .................... breakpoint on read memory
bmw .................... breakpoint on write memory
bc ..................... clear breakpoint
n ...................... next instruction
eip .................... change eip
push ................... push dword to the stack
pop .................... pop dword from stack
fpu .................... fpu view
md5 .................... check the md5 of a memory map
seh .................... view SEH
veh .................... view vectored exception pointer
m ...................... memory maps
ma ..................... memory allocs
mc ..................... memory create map
mn ..................... memory name of an address
ml ..................... memory load file content to map
mr ..................... memory read, specify e.g. dword ptr [esi]
mw ..................... memory read, specify e.g. dword ptr [esi]  and then: 1af
md ..................... memory dump
mrd .................... memory read dwords
mds .................... memory dump string
mdw .................... memory dump wide string
mdd .................... memory dump to disk
mt ..................... memory test
ss ..................... search string
sb ..................... search bytes
sba .................... search bytes in all the maps
ssa .................... search string in all the maps
ll ..................... linked list walk
d ...................... disassemble
dt ..................... dump structure
enter .................. step into
```

### API and encoder traces

These Cobalt Strike and Metasploit samples share an API loader.

![api loader](docs/pics/metasploit_api_loader.png)

The Cobalt Strike trace shows the resolved API call.

![cobalt strike](docs/pics/cobalt_strike.png)

The Metasploit reverse shell trace shows its API calls.

![msf rshell](docs/pics/metasploit_rshell.png)

This Metasploit SGN trace includes the encoder’s FPU instructions.

![msf encoded](docs/pics/msf_encoded.png)

This Shikata Ga Nai example also starts with FPU instructions.

![msf encoded](docs/pics/shikata.png)

### Windows structures

Use `dt` to inspect the process environment block (PEB).

```
=>dt
structure=>peb
address=>0x7ffdf000
PEB {
    reserved1: [
        0x0,
        0x0,
    ],
    being_debugged: 0x0,
    reserved2: 0x0,
    reserved3: [
        0xffffffff,
        0x400000,
    ],
    ldr: 0x77647880,
    process_parameters: 0x2c1118,
    reserved4: [
        0x0,
        0x2c0000,
        0x77647380,
    ],
    alt_thunk_list_ptr: 0x0,
    reserved5: 0x0,
    reserved6: 0x6,
    reserved7: 0x773cd568,
    reserved8: 0x0,
    alt_thunk_list_ptr_32: 0x0,
    reserved9: [
        0x0,
...
```

Follow `ldr` to `PEB_LDR_DATA`.

```
=>dt
structure=>PEB_LDR_DATA
address=>0x77647880
PebLdrData {
    length: 0x30,
    initializated: 0x1,
    sshandle: 0x0,
    in_load_order_module_list: ListEntry {
        flink: 0x2c18b8,
        blink: 0x2cff48,
    },
    in_memory_order_module_list: ListEntry {
        flink: 0x2c18c0,
        blink: 0x2cff50,
    },
    in_initialization_order_module_list: ListEntry {
        flink: 0x2c1958,
        blink: 0x2d00d0,
    },
    entry_in_progress: ListEntry {
        flink: 0x0,
        blink: 0x0,
    },
}
=>
```

Inspect `LDR_DATA_TABLE_ENTRY` and the first module name.

```
=>dt
structure=>LDR_DATA_TABLE_ENTRY
address=>0x2c18c0
LdrDataTableEntry {
    reserved1: [
        0x2c1950,
        0x77647894,
    ],
    in_memory_order_module_links: ListEntry {
        flink: 0x0,
        blink: 0x0,
    },
    reserved2: [
        0x0,
        0x400000,
    ],
    dll_base: 0x4014e0,
    entry_point: 0x1d000,
    reserved3: 0x40003e,
    full_dll_name: 0x2c1716,
    reserved4: [
        0x0,
        0x0,
        0x0,
        0x0,
        0x0,
        0x0,
        0x0,
        0x0,
    ],
    reserved5: [
        0x17440012,
        0x4000002c,
        0xffff0000,
    ],
    checksum: 0x1d6cffff,
    reserved6: 0xa640002c,
    time_date_stamp: 0xcdf27764,
}
=>
```

### Exception handling

This trace shows a sample installing an exception handler.
```
3307726 0x4f9673: push  ebp
3307727 0x4f9674: push  edx
3307728 0x4f9675: push  eax
3307729 0x4f9676: push  ecx
3307730 0x4f9677: push  ecx
3307731 0x4f9678: push  4F96F4h
3307732 0x4f967d: push  dword ptr fs:[0]
Reading SEH 0x0
-------
3307733 0x4f9684: mov   eax,[51068Ch]
--- console ---
=>
```

Inspect the exception record with `dt`.

```
--- console ---
=>r esp
        esp: 0x22de98
=>dt
structure=>cppeh_record
address=>0x22de98
CppEhRecord {
    old_esp: 0x0,
    exc_ptr: 0x4f96f4,
    next: 0xfffffffe,
    exception_handler: 0xfffffffe,
    scope_table: PScopeTableEntry {
        enclosing_level: 0x278,
        filter_func: 0x51068c,
        handler_func: 0x288,
    },
    try_level: 0x288,
}
=>
```

The record points to the handler at `0x4f96f4` and the filter at `0x51068c`.

## Star history

[![Star History Chart](https://star-history.dera.page/svg?repos=mwemuorg/mwemu&type=date&legend=top-left)](https://star-history.dera.page/#mwemuorg/mwemu&type=date&legend=top-left)
