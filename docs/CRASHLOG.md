# Crash reports and radare2 annotations

Save a post-mortem report when a guest run fails or reports a memory-safety finding.

```sh
cargo run --locked -p mwemu -- -f ./program --crashlog ./crash-run
```

Choose a new directory under an existing parent for each capture. This option saves reports for load and execution errors, unhandled guest exceptions, host panics during the run, and kernel or memory-guard findings. It enables the resolved API call log for the run. Clean exits without findings leave the directory absent.

- `report.json` records the stop reason, guest architecture and OS, image base, threads, current registers, bounded code and stack samples, and mapping permissions. It includes the latest recorded exception, up to 32 resolved API calls, the tracked x86 call stack, and any memory-safety findings with their allocation and free provenance. Reports saved by `--crashlog` also carry up to 32 recent warnings and errors. Guest addresses and register values use hexadecimal strings.
- `annotations.r2` defines flags and comments in the `mwemu` flag space. The script can also be used with an existing r2 session at the captured guest addresses.

The report describes the state at capture. A finding can refer to an earlier instruction, so compare its PC and step with the stop PC and step. `last_exception.unhandled` identifies an exception that ended dispatch with a stop. An earlier handled exception can appear in a report for a later, unrelated stop.

## Inspect a paused guest

Start the emulator with a console breakpoint. Add `--call` to record resolved calls when you are using a manual capture without `--crashlog`.

```sh
cargo run --locked -p mwemu -- -f ./program --console 1 --call
```

At the mwemu prompt, use `crashlog ./Paused Run` to save the current state to a directory named `Paused Run`. Use `r2` to attach to live memory with the current annotations loaded automatically. `r2 0xADDRESS` sets the initial seek while keeping the stop and finding flags at their original addresses.

In radare2, list the annotation flags and jump to the stop.

```text
fs mwemu
f
s mwemu.stop.pc
CC.
pd 12
s mwemu.stop.sp
px 64
```

- `f~mwemu.finding` lists each finding's `.pc`, touched `.address`, and any known `.object`, `.alloc`, and `.free` locations. Use `s FLAG` and `CC.` to read the comment at a location. Use `px` to examine object bytes in the live guest.
- `f~mwemu.api` lists resolved call targets. Comments at the corresponding call sites show the observed target names and addresses.
- `f~mwemu.map` lists mapped ranges. Each flag carries the range size, with the original map name and permissions in its comment. Windows TEB addresses also get thread flags when available. `f~mwemu.exception` lists the last guest exception PC and, for a recorded access violation, its read, write, or execute address.

Use `fs *` to return to the full flag list. Quit radare2 to return to the mwemu prompt.

## Reopen a report

Read `report.json` directly, or import its annotations into radare2. For an executable with ordinary image-relative addresses, use the image base from `guest.image_base` when opening the original file.

```sh
radare2 -B "$GUEST_IMAGE_BASE" -i ./crash-run/annotations.r2 ./program
```

In an already open radare2 session, use `. ./crash-run/annotations.r2`. The flags use absolute guest virtual addresses. Heap, stack, runtime-generated code, and relocated driver sections require matching live guest memory or a separately saved capture mapped at the recorded addresses. The original executable provides its on-disk bytes.

For a kernel-mode run, pass `--crashlog` when loading a driver, for example `-f test/linux_uaf_driver.ko --crashlog ./driver-report`. A report can be produced when the driver returns normally if the allocator ledger recorded a finding. See [Kernel emulation](KERNEL.md) for fixture setup.
