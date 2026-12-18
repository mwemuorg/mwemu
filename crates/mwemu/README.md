# MWEmu command-line tool

Run `mwemu --help` for all options. See the [CLI guide](../../docs/ARGUMENTS.md) for examples and the [main README](../../README.md) for setup.

## Main flags

| Option | Effect |
| --- | --- |
| `-f FILE` | Load a program or raw code. |
| `-M PATH`, `--maps PATH` | Use a custom maps directory. The default Windows paths are `maps/windows/x86/` and `maps/windows/x86_64/`. |
| `-6` | Select 64-bit x86 for raw code. Omit this flag for PE32 images. |
| `-c NUMBER` | Open the console after the specified number of instructions. |
| `-v`, `-vv`, `-vvv` | The default shows system calls. Add one `v` for API calls, two for assembly or three for individual REP iterations. |
| `-m`, `--trace_memory` | Trace memory operations. |

## Examples

```
32bits:
cargo run --release -- -f test/sc32win_donut.bin -vv

64bits:
cargo run --release -- -f test/sc64win_metasploit.bin -vv -6

console:
cargo run --release -- -f test/sc64win_metasploit.bin -vv -6 -c 100

memory trace:
cargo run --release -- -f test/sc32win_donut.bin -vvv -c 121 --trace_memory

register trace:
cargo run --release -- -f test/sc32win_donut.bin -vvv -c 121 --trace_register eax,ebx

stack trace:
cargo run --release -- -f test/sc32win_donut.bin --stack_trace

inspect memory: (experimental)
cargo run --release -- -f test/sc32win_donut.bin -i 'dword ptr [ebp + 0x24]'

```

## Library interfaces

Use [libmwemu](../libmwemu/README.md) from Rust or [pymwemu](../pymwemu/README.md) from Python.
