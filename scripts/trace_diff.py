#!/usr/bin/env python3
"""
Compare two instruction traces (x64dbg-style `idx | RIP | bytes | disasm | …` or mwemu CSV
with columns Index, Address, Bytes, Disassembly).

Find the first step where normalized keys differ. Use image bases so comparison is by RVA
(aligns different load addresses). Optional start RVA `-a` skips to a common entry (e.g.
LdrInitializeThunk / LdrpInitializeProcess) in both files independently.

Typical workflow (sync with mwemu `-a` / `-b`):
  cargo run --release -- -f sample.bin -6 --ssdt -vv -T /tmp/mw.txt \
    -b 0x140000000 -a 0x1000
  python3 scripts/trace_diff.py trace_LdrInitializeThunk.txt /tmp/mw.txt \
    -b 0x7FFE68000000 -B 0x180000000 -a 0x8CD0

  -b  base (ImageBase) of the *reference* trace (e.g. ntdll in x64dbg).
  -B  base of the *candidate* trace (e.g. mwemu maps/windows/x86_64 ntdll base); defaults to -b if omitted.
  -a  RVA (hex) — first line in each trace with this RVA starts the diff (omit to start from the top).
"""
from __future__ import annotations

import argparse
import csv
from itertools import zip_longest
import re
import sys
from dataclasses import dataclass
from typing import Optional, Tuple

# x64dbg / pipe trace: step | RIP | bytes | disassembly | ...
PIPE_LINE = re.compile(
    r"^\s*(\d+)\s*\|\s*([0-9A-Fa-f]+)\s*\|\s*([^|]*?)\s*\|\s*([^|]*)",
    re.IGNORECASE,
)


def parse_hex(s: str) -> int:
    return int(s.strip(), 16)


@dataclass
class Step:
    index: int
    rip: int
    bytes_raw: str
    disasm: str
    raw: str


def parse_pipe_line(line: str) -> Optional[Step]:
    m = PIPE_LINE.match(line)
    if not m:
        return None
    idx_s, rip_s, bytes_s, disasm_s = m.groups()
    return Step(
        index=int(idx_s, 10),
        rip=int(rip_s, 16),
        bytes_raw=bytes_s.strip(),
        disasm=disasm_s.strip(),
        raw=line.rstrip("\n"),
    )


def parse_csv_line(line: str) -> Optional[Step]:
    """mwemu header: "Index","Address","Bytes","Disassembly",..."""
    line = line.strip()
    try:
        row = next(csv.reader([line]))
        if len(row) < 4:
            return None
        return Step(int(row[0]), parse_hex(row[1]), row[2].strip(), row[3].strip(), line)
    except (csv.Error, ValueError, StopIteration):
        return None


def steps(stream, base, entry, limit, syscall_only):
    """Align before filtering. The step limit includes the lead-in to the requested RVA."""
    parser = None
    started = entry is None
    parsed = 0
    for line in stream:
        if parser is None:
            parser = parse_pipe_line if PIPE_LINE.match(line) else parse_csv_line
            step = parser(line)
            if step is None:
                parser = None
                continue
        else:
            step = parser(line)
            if step is None:
                continue
        if not started:
            started = rva(step.rip, base) == entry
        if started:
            key = compare_key(step, base, syscall_only)
            if key is not None:
                yield parsed, key, step.raw
        parsed += 1
        if limit is not None and parsed >= limit:
            break
    if not started:
        raise ValueError(f"{stream.name}: no instruction at RVA {entry:#x}")


def rva(rip: int, base: int) -> int:
    return (rip - base) & 0xFFFFFFFFFFFFFFFF


def normalize_bytes(s: str) -> str:
    # "40:53" / "[40, 53]" / "4053" -> 4053
    t = re.sub(r"[^0-9a-fA-F]", "", s)
    return t.lower()


def mnemonic(disasm: str) -> str:
    d = disasm.strip().lower()
    if not d:
        return ""
    for token in d.split():
        if token not in {"rep", "repne", "repe", "lock"}:
            return token
    return ""


def compare_key(step: Step, base: int, syscall_only: bool) -> Optional[Tuple]:
    operation = mnemonic(step.disasm)
    offset = rva(step.rip, base)
    if operation == "syscall":
        return ("syscall", offset)
    if syscall_only:
        return None
    return (offset, normalize_bytes(step.bytes_raw), operation)


def compare(args):
    with open(args.reference, encoding="utf-8-sig", errors="replace") as ref, \
         open(args.candidate, encoding="utf-8-sig", errors="replace") as candidate:
        other = args.base_ref if args.base_mine is None else args.base_mine
        options = (args.entry, args.max_lines, args.syscall_only)
        pairs = zip_longest(steps(ref, args.base_ref, *options), steps(candidate, other, *options))
        count = 0
        for left, right in pairs:
            if left is None or right is None or left[1] != right[1]:
                print("First difference:", file=sys.stderr)
                for label, item in (("ref", left), ("mine", right)):
                    if item is None:
                        print(f"  {label}: no more matching steps", file=sys.stderr)
                    else:
                        index, key, raw = item
                        print(f"  {label}[{index}] key={key!r} {raw[:200]}", file=sys.stderr)
                print(f"compared_steps={count + int(left is not None and right is not None)}")
                return 1
            count += 1
    if not count:
        raise ValueError("no comparable instructions in the selected traces")
    print(f"compared_steps={count}")
    return 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(
        description="Diff two execution traces by RVA (+ bytes + mnemonic), with per-trace bases.",
    )
    ap.add_argument("reference", help="Reference trace (e.g. trace_LdrInitializeThunk.txt)")
    ap.add_argument("candidate", help="mwemu or second trace")
    ap.add_argument(
        "-b",
        "--base-ref",
        required=True, type=parse_hex,
        help="Image base for reference trace (hex), e.g. 0x7FFE68000000",
    )
    ap.add_argument(
        "-B",
        "--base-mine", type=parse_hex,
        default=None,
        help="Image base for candidate trace (hex). Default: same as -b",
    )
    ap.add_argument(
        "-a",
        "--entry", type=parse_hex,
        default=None,
        help="Start at this RVA (hex) in *both* traces (first matching RIP per file)",
    )
    ap.add_argument(
        "--max-lines",
        type=int,
        default=None,
        help="Stop after this many parsed steps per file (huge traces)",
    )
    ap.add_argument(
        "--syscall-only",
        action="store_true",
        help="Only compare syscall instructions",
    )
    args = ap.parse_args(argv)
    if args.max_lines is not None and args.max_lines < 1:
        ap.error("--max-lines must be positive")
    try:
        return compare(args)
    except (OSError, ValueError) as error:
        print(error, file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
