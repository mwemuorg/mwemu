- reveiew: WinAPI64 ABI must use the parameter getter instead of harcoded stack offsets every time that could lead in errors or unmaintainbility.
- In MacOS more tests are applied than for Linux
- end the WinAPI full-coverage kernel32 98.9%→100%, winhttp 13%→más, iphlpapi 2.6%→más, gdi32 10%→más


# For  Drivers Windows 

- mov crN, reg / mov reg, crN: add cr0, cr2, cr3, cr4, cr8 to the register file with sane defaults (cr0 = paging+protection bits, cr4 with PAE/PGE/OSXSAVE/SMEP, cr3 = a plausible kernel PML4 physical address), log a cr_read/cr_write privileged op. iced reports these as Mnemonic::Mov with a CR* register operand, so it is one branch at the top of the mov handler.
- mov drN the same way, usually only read for anti-debug.
- sgdt/sidt/sldt/str: store a 10-byte pseudo-descriptor pointing at a fake GDT/IDT in kernel data; lgdt/lidt/ltr: record and log (a driver writing the IDT is a hook primitive worth flagging).
- swapgs: swap gs_base with a kernel GS base (a fake KPCR); only matters if a driver reads gs:[...] for the current thread, which the KTHREAD fake already covers.
- invlpg, wbinvd, invd, clts, lfence-style serialisation: no-ops.
- xsetbv, rdtscp, rdpid, monitor/mwait: trivial.


# x87 FPU

- Status word exception flags: precision (PE), underflow (UE), overflow (OE), denormal (DE) and zero divide (ZE) are not raised. Only invalid operation (IE) is set, and C1 does not report the rounding direction.
- Unmasked exceptions never trap. The exception masks in the control word are stored but not acted on.
- fucom, fucomp, fucompp, fucomi and fucomip do not raise invalid operation for a signaling NaN.
- Transcendentals (fsin, fcos, fsincos, fptan, fpatan, fyl2x, fyl2xp1, f2xm1) return the correctly rounded result. A real processor can differ by one unit in the last place, e.g. fptan(1.0) gives ...2dc6 on hardware and ...2dc5 here.
- finit and fnsave go through FPU::clear, which also zeroes the unused xmm array of the FPU struct. Remove that field or stop clearing it.
- Legacy f64 helpers remain in fpu.rs and f80.rs (get_st, set_st, set_streg, frexp, fxsave/fxrstor on FPUState, to_bcd_packed/from_bcd_packed). The x87 handlers no longer compute through them. Remove or convert them.


# SSDT tests failing since PR #267

Six asset tests in tests::loaders::pe::ssdt fail on main at 6a6b45bd7 and passed at bb5a9e57b, with the same DLL set (ntdll 10.0.26100.7920):

- enigma_ssdt_installs_the_tls_vector_in_the_teb
- exe64win_enigma_ssdt_runs_deep
- ssdt_msgbox_reaches_messageboxa
- win11_ssdt_executes_enigma_entry (already failed before PR #267, for a different reason)
- win11_ssdt_executes_messagebox_entry
- win11_ssdt_executes_mingw_entry

All stop with "Windows API call stopped at ntdll!NtSetInformationProcess at 0x7ff000171e12: StrictPolicy". The loader calls NtSetInformationProcess(current process, class 0x3f, size 8, first dword 1), which the syscall handler does not support. The handler did not change in PR #267, so find which guest state change sends the loader down that branch, then decide whether to restore the old path or implement the class. prek does not run these tests.
