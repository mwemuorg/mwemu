# MWEmu 
[![CI](https://github.com/mwemuorg/mwemu/actions/workflows/ci.yaml/badge.svg)](https://github.com/mwemuorg/mwemu/actions/workflows/ci.yaml)
[![mwemu crates.io](https://img.shields.io/crates/v/mwemu.svg)](https://crates.io/crates/mwemu)
[![libmwemu crates.io](https://img.shields.io/crates/v/libmwemu.svg)](https://crates.io/crates/libmwemu)
[![Docs.rs](https://docs.rs/libmwemu/badge.svg)](https://docs.rs/libmwemu)
[![PyPI](https://img.shields.io/pypi/v/pymwemu.svg)](https://pypi.org/project/pymwemu/)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](./LICENSE)
[![MSRV](https://img.shields.io/badge/rustc-1.95+-orange.svg)](https://blog.rust-lang.org/)
[![Listed on mcpservers.org](https://mcpservers.org/badge.svg)](https://mcpservers.org/servers/mwemu-github-io)

## Official documentation

[mwemu.github.io](https://mwemu.github.io)

## What is this?

It's a hardware emulator + OS process simulator implemented in Rust.

This approach is very useful for malware analysis, including PE files and shellcode.

Supports x86 32/64-bit and AArch64 architectures. The primary target OS is Windows (process emulation with PEB/TEB/LDR, WinAPI and syscall interception), with growing support for Linux and macOS (syscalls, ELF/Mach-O loaders, libc shims).


![MWEMU Logo](./docs/pics/mwemu_logo.png)


## Four ways of using the software

- mwemu commandline https://github.com/mwemuorg/mwemu
- libmwemu crate https://crates.io/crates/libmwemu
- cmwemu C binding https://github.com/mwemuorg/mwemu/tree/main/crates/cmwemu
- pymwemu https://pypi.org/project/pymwemu/


## note about scemu

The project was renamed from scemu to mwemu.

## Some Videos

[r2con2025](https://www.youtube.com/watch?v=-TFL-_-nIqA) using radare2 from mwemu for doing static analisys and visualization inside an emulation moment.

[some demos](https://www.youtube.com/@JesusOlmos-wm8ch/videos)

## Features

- 📦 rust safety, good for emulating malware. 
	- emulator core and x86 decoder written in Rust.
- ⚡ very fast emulation
    - [benchmarks](BENCHMARK.md)
    - ~13,000,000 instructions/second (20M in 1.53s on an Apple M4, native arm64 build)
    - test yourself: `make test_speed` (builds release and emulates 20M instructions of enigma, reporting elapsed time)
    
- powered by iced-x86 rust disassembler awesome library.
- command-line tool, Rust library, and C and Python bindings.
- iteration detector.
- memory and register tracking.
- colorized.
- stop at specific moment and explore the state or modify it.
- 850+ CPU instructions implemented (x86/x64, growing AArch64).
- syscall emulation on Windows and Linux.
- kernel-mode driver emulation (`.sys` and `.ko`) with `--ioctl`, pool ledger, BYOVD detection.
- memory allocator.
- react with int3.
- non debugged cpuid.
- 32bits and 64bits shellcode emulation.
- loaders for ELF (Linux) and Mach-O (macOS) binaries.
- full emulation of known payloads:
	- metasploit shellcodes.
	- metasploit encoders.
	- cobalt strike.
	- shellgen.
    - mars stealer pe32.
    - bumblebee.
- partial emulation with complex malware functions:
    - guloader
    - xloader
    - danabot

### Windows PE emulation

- x86 (PE32) and x64 (PE32+) executables and DLLs, including base relocations and ASLR.
- dynamic linking, IAT binding, delay-load imports and startup TLS callbacks.
- process and thread structures (PEB, TEB) and loader module lists.
- emulation of Windows APIs on x86 and x64.
- vectored exception handlers, x86 SEH chains and x64 stack unwinding.

## pymwemu vs malware

- raccoon, strings decryption
- vidar, strings decryption
- xloader, total decrypt, keygen, build url encryption.
- lokibot, api deobfuscation
- mars unpacking and getting ioc
- shikata decoding and getting ioc
- danabot strings decryption
- zloader strings decryption
- bumblebee unpacking after emulating  25,515,274,634 instructions.
- enigma loader api deobuscation and drop decryption
- bugsleep unpack
- gozi bss decrypt and dga predictor.


## Capture an emulation moment

During the emulation you can see the number of cpu instructions emulated, that's a unique ID for an emulation moment.

With -c flag you stop the emulation in a specific moment and inspect what is going on with the console.

## Usage

Selected options are shown below. Run `mwemu --help` for the full list.

```
MWEMU emulator for malware
@sha0coder

USAGE:
    mwemu [FLAGS] [OPTIONS]

FLAGS:
    -6, --64bits         enable 64bits architecture emulation
        --banzai         enable instruction skipping and fallback x86 stack cleanup.
                         Defaults to simulate-success unless an API mode is specified.
        --flags          trace the flags hex value in every instruction.
    -F, --fpu            trace the fpu states.
    -h, --handle         handle Ctrl+C to spawn console
        --help           Prints help information
    -l, --loops          show loop iterations, it is slow.
    -m, --trace_memory   trace all the memory accesses read and write.
    -n, --nocolors       print without colors for redirecting to a file >out
    -r, --trace_registers  print the register values in every step.
    -p, --stack_trace    trace stack on push/pop
    -t, --test           test mode
        --version        Prints version information
    -v, --verbose        -vv for view the assembly, -v only messages, without verbose only see the api calls and goes
                         faster

OPTIONS:
        --api-mode <MODE>              select strict, simulate-fail, or simulate-success
    -A, --args <ARGS>                  provide arguments to the EXE like: --args '"aa" "bb"'
        --cmd <COMMAND>                launch a console command
    -b, --base <ADDRESS>               set base address for code
    -c, --console <NUMBER>             select in which moment will spawn the console to inspect.
    -C, --console_addr <ADDRESS>       spawn console on first eip = address
    -d, --dump <FILE>                  load from dump.
    -a, --entry <ADDRESS>              entry point of the shellcode, by default starts from the beginning.
    -e, --exit <POSITION>              exit position of the shellcode
    -f, --filename <FILE>              set the shellcode binary file.
    -i, --inspect <DIRECTION>          monitor memory like: -i 'dword ptr [ebp + 0x24]
        --iso <ISO>                    extract genuine system32 DLLs from a Windows ISO and use them as the maps folder, e.g. --iso ~/Downloads/win11.iso
    -L, --log <LOG_FILENAME>           log output to file
    -M, --maps <PATH>                  select the memory maps folder
        --mxcsr <MXCSR>                set mxcsr register
        --r10 <R10>                    set r10 register
        --r11 <R11>                    set r11 register
        --r12 <R12>                    set r12 register
        --r13 <R13>                    set r13 register
        --r14 <R14>                    set r14 register
        --r15 <R15>                    set r15 register
        --r8 <R8>                      set r8 register
        --r9 <R9>                      set r9 register
        --rax <RAX>                    set rax register
        --rbp <RBP>                    set rbp register
        --rbx <RBX>                    set rbx register
        --rcx <RCX>                    set rcx register
        --rdi <RDI>                    set rdi register
        --rdx <RDX>                    set rdx register
    -R, --trace_register <REGISTERS>   trace a specific register in every step, value and content
        --rflags <RFLAGS>              set rflags register
        --rsi <RSI>                    set rsi register
        --rsp <RSP>                    set rsp register
    -x, --script <SCRIPT>              launch an emulation script, see scripts_examples folder
        --stack_address <ADDRESS>      set stack address
    -s, --string <ADDRESS>             monitor string on a specific address
    -T, --trace_filename <FILE>        write an instruction trace in CSV format
    -S, --trace_start <TRACE_START>    first instruction number to include in the CSV trace (hex)
    -V, --verbose_at <NUMBER>          start displaying assembly at specific position (is like -vv enabled in specific
                                       moment)
```

## Command line examples

Use -6 for raw x86-64 shellcode, -vv for viewing ASM, and -c for spawning console at specific moment:

```bash
cargo run --release -- -f /tmp/shellcode.bin -6 -vv -c 19291
cargo run --release -- -f /bin/ls -6 -A '"-l"' -v 
cargo run --release -- -f calc.exe -6 --winver win11
cargo run --release -- -f calc.exe -6 --winver win11 --syscall-mode
cargo run --release -- -f driver.sys
```

## Testing

Run `cargo test --locked` for the offline suite. [TEST.md](TEST.md) covers guest fixtures, host-dependent regressions and benchmarks.

## Some use cases

mwemu emulates a simple shellcode detecting the execve() interrupt.
note that I renamed this tool from scemu to mwemu (in italian scemu is a bad word)
![exploring basic shellcode](docs/pics/basic_shellcode1.png)

We select the line to stop and inspect the memory.
![inspecting basic shellcode](docs/pics/basic_shellcode2.png)

After emulating near 2 million instructions of GuLoader win32 in linux, faking cpuid's and other tricks in the way, arrives to a sigtrap to confuse debuggers. 
![exception handlers](docs/pics/guloader1.png)

Example of memory dump on the api loader.
![exception handlers](docs/pics/memdump.png)

There are several maps by default, and can be created more with apis like LoadLibraryA or manually from the console.

![exception handlers](docs/pics/maps.png)

Emulating basic windows shellcode based on LdrLoadDLl() that prints a message:
![msgbox](docs/pics/msgbox.png)

The console allow to view an edit the current state of the cpu:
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
veh .................... view vectored execption pointer
m ...................... memory maps
ma ..................... memory allocs
mc ..................... memory create map
mn ..................... memory name of an address
ml ..................... memory load file content to map
mr ..................... memory read, speficy ie: dword ptr [esi]
mw ..................... memory read, speficy ie: dword ptr [esi]  and then: 1af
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
d ...................... dissasemble
dt ..................... dump structure
enter .................. step into
```

The cobalt strike api loader is the same that metasploit, emulating it:
![api loader](docs/pics/metasploit_api_loader.png)

Cobalt Strike API called:
![cobalt strike](docs/pics/cobalt_strike.png)

Metasploit rshell API called:
![msf rshell](docs/pics/metasploit_rshell.png)

Metasploit SGN encoder using few fpu to hide the polymorfism:
![msf encoded](docs/pics/msf_encoded.png)

Metasploit shikata-ga-nai encoder that also starts with fpu:
![msf encoded](docs/pics/shikata.png)

Displaying PEB structure:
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

Displaying `PEB_LDR_DATA` structure:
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

Displaying `LDR_DATA_TABLE_ENTRY` and first module name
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



A malware is hiding something in an exception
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

Let's inspect exception structures:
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

And here we have the error routine 0x4f96f4 and the filter 0x51068c

## Star History

[![Star History Chart](https://star-history.dera.page/svg?repos=mwemuorg/mwemu&type=date&legend=top-left)](https://star-history.dera.page/#mwemuorg/mwemu&type=date&legend=top-left)



