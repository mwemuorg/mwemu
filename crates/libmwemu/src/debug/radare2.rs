//! Interactive radare2 access to the live emulator through GDB remote protocol.

use std::io::{self, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use super::crashlog::write_live_annotations;
use crate::arch::Arch;
use crate::debug::gdb::GdbServer;
use crate::emu::Emu;

/// Open radare2 on live guest memory and registers, without creating a dump.
pub fn spawn(emu: &mut Emu, address: u64) -> io::Result<()> {
    run(emu, address, &mut Command::new("radare2"))
}

fn run(emu: &mut Emu, address: u64, command: &mut Command) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let (arch, bits) = match emu.cfg.arch {
        Arch::X86 => ("x86", "32"),
        Arch::X86_64 => ("x86", "64"),
        Arch::Aarch64 => ("arm", "64"),
    };
    let mut annotations = tempfile::NamedTempFile::new()?;
    write_live_annotations(emu, annotations.as_file_mut())?;
    write_binary_symbols(emu, annotations.as_file_mut())?;
    annotations.as_file_mut().flush()?;
    let mut child = command
        .args([
            "-n",
            "-N",
            "-d",
            "-a",
            arch,
            "-b",
            bits,
            "-s",
            &format!("0x{address:x}"),
            "-e",
            "dbg.exitkills=false",
            "-e",
            "cfg.fortunes=false",
        ])
        .arg("-i")
        .arg(annotations.path())
        .arg(format!("gdb://127.0.0.1:{port}"))
        .spawn()?;

    let connection = accept_child(&listener, &mut child);
    drop(listener);
    // radare2 owns the terminal while it runs: suppress all emulator output
    let log_level = log::max_level();
    let saved_verbose = emu.cfg.verbose;
    log::set_max_level(log::LevelFilter::Error);
    emu.cfg.verbose = 0;
    let result = connection.and_then(|stream| {
        GdbServer::new(port, emu.cfg.arch)
            .serve_connection(emu, stream)
            .map_err(io::Error::other)
    });
    emu.cfg.verbose = saved_verbose;
    log::set_max_level(log_level);
    if result.is_err() {
        // A failed connection must not leave a child waiting for a dead server.
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(io::Error::other(format!("radare2 exited with {status}")));
    }
    Ok(())
}

fn accept_child(listener: &TcpListener, child: &mut Child) -> io::Result<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Ok(stream),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "radare2 exited before connecting: {status}"
            )));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "radare2 did not connect within 30 seconds",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn write_binary_symbols(emu: &Emu, mut out: impl Write) -> io::Result<()> {
    write_binary_symbols_inner(emu, &mut out)
}

fn write_binary_symbols_inner(emu: &Emu, out: &mut dyn Write) -> io::Result<()> {
    if let Some(kernel) = &emu.kernel {
        let module = &kernel.module;

        let total: u64 = module.sections.iter().map(|s| s.size).sum();
        let has_sections = total > 0
            && module
                .sections
                .iter()
                .any(|s| s.size > 0 && emu.maps.try_read_bytes(s.addr, s.size as usize).is_some());
        if has_sections {
            writeln!(out, "e io.cache=true")?;
            writeln!(out, "om-*")?;
            writeln!(out, "on malloc://{total}")?;
            for sec in &module.sections {
                if sec.size == 0 {
                    continue;
                }
                if let Some(bytes) = emu.maps.try_read_bytes(sec.addr, sec.size as usize) {
                    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                    let perm = format!(
                        "{}{}{}",
                        if sec.perm.read { "r" } else { "" },
                        if sec.perm.write { "w" } else { "" },
                        if sec.perm.execute { "x" } else { "" },
                    );
                    let name = sec
                        .name
                        .chars()
                        .map(|c| {
                            if c.is_alphanumeric() || c == '_' || c == '.' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect::<String>();
                    writeln!(
                        out,
                        "omu 4 0x{:x} 0x{:x} 0x0 {perm} {name}",
                        sec.addr, sec.size
                    )?;
                    writeln!(out, "wx {hex} @ 0x{:x}", sec.addr)?;
                }
            }
        }

        writeln!(out, "fs symbols")?;
        let mut funcs: Vec<(u64, String)> = Vec::new();
        for sym in &module.symbols {
            if sym.addr == 0 {
                continue;
            }
            let name: String = sym
                .name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let prefix = if sym.is_func { "sym" } else { "obj" };
            writeln!(out, "f {prefix}.{name} 1 0x{:x}", sym.addr)?;
            if sym.is_func {
                funcs.push((sym.addr, name));
            }
        }
        if let Some(init) = module.init {
            writeln!(out, "f entry0 1 0x{init:x}")?;
        }
        writeln!(out, "fs *")?;

        writeln!(out, "e anal.jmptbl=true")?;
        for (addr, name) in &funcs {
            writeln!(out, "af {name} 0x{addr:x}")?;
        }

        if has_sections {
            writeln!(out, "om+ 3")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::io::{self, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::{accept_child, run, write_binary_symbols};
    use crate::arch::Arch;
    use crate::debug::{crashlog::write_live_annotations, gdb::GdbServer};
    use crate::maps::mem64::Permission;
    use crate::{emu_aarch64, emu32, emu64};

    #[test]
    fn missing_radare2_returns_an_error() {
        let mut emu = emu64();
        let mut command = Command::new("/nonexistent/mwemu-test-radare2");
        let result = run(&mut emu, 0x1000, &mut command);
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::NotFound));
    }

    #[cfg(unix)]
    #[test]
    fn child_exit_before_connect_does_not_hang() {
        let mut emu = emu64();
        let result = run(&mut emu, 0x1000, &mut Command::new("true"));
        assert!(matches!(result, Err(error) if error.to_string().contains("before connecting")));
    }

    #[test]
    #[ignore = "requires radare2 and the driver fixture"]
    fn radare2_finds_driver_functions_via_gdb() -> Result<(), Box<dyn Error>> {
        let driver = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../drivers/windows/tlm/tlm.sys"
        );
        assert!(
            Path::new(driver).is_file(),
            "missing {driver}, run make windows-driver"
        );
        let mut emu = emu64();
        emu.load_sys_driver(driver)?;
        emu.enable_console();

        let script = "s 0xfffff80000401200; afi~name; s 0xfffff8000040137e; afi~name; sf.; s 0xfffff8000040166d; afi~name; sf.; afl; :detach; q!";
        let mut command = Command::new("radare2");
        command.args(["-q", "-c", script]);

        // Capture r2 stdout
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (arch_name, bits) = ("x86", "64");
        let pc = emu.pc();

        let mut annotations = tempfile::NamedTempFile::new()?;
        write_live_annotations(&emu, annotations.as_file_mut())?;
        write_binary_symbols(&emu, annotations.as_file_mut())?;
        annotations.as_file_mut().flush()?;

        let mut child = command
            .args([
                "-n",
                "-N",
                "-d",
                "-a",
                arch_name,
                "-b",
                bits,
                "-s",
                &format!("0x{pc:x}"),
                "-e",
                "dbg.exitkills=false",
                "-e",
                "cfg.fortunes=false",
            ])
            .arg("-i")
            .arg(annotations.path())
            .arg(format!("gdb://127.0.0.1:{port}"))
            .spawn()?;

        // Accept and serve GDB connection
        let connection = accept_child(&listener, &mut child);
        drop(listener);
        let _ = connection.and_then(|stream| {
            GdbServer::new(port, emu.cfg.arch)
                .serve_connection(&mut emu, stream)
                .map_err(io::Error::other)
        });

        let output = child.wait_with_output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprintln!("r2 stdout:\n{stdout}");
        eprintln!("r2 stderr:\n{stderr}");

        // afi at 0x401200 should find the dispatch function (sf/afi test)
        assert!(
            stdout.contains("name: tlm_dispatch") || stdout.contains("name: IRP_MJ_DEVICE_CONTROL"),
            "afi did not resolve function at mid-address"
        );

        // Check that key functions appear in afl output
        assert!(
            stdout.contains("tlm_dispatch") || stdout.contains("IRP_MJ_DEVICE_CONTROL"),
            "tlm_dispatch not found in afl"
        );
        assert!(
            stdout.contains("DriverEntry"),
            "DriverEntry not found in afl"
        );

        // Check tlm_dispatch has >500 bytes (should be ~1187, not 184)
        for line in stdout.lines() {
            if line.contains("tlm_dispatch") || line.contains("IRP_MJ_DEVICE_CONTROL") {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if let Some(size_str) = parts.get(2) {
                    let size: usize = size_str.parse().unwrap_or(0);
                    eprintln!("tlm_dispatch size: {size}");
                    assert!(
                        size > 500,
                        "tlm_dispatch too small: {size} (expected ~1187)"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires an installed radare2 with the GDB plugin; no downloads"]
    fn installed_radare2_edits_live_memory_and_registers() -> Result<(), Box<dyn Error>> {
        for arch in [Arch::X86, Arch::X86_64, Arch::Aarch64] {
            let mut emu = match arch {
                Arch::X86 => emu32(),
                Arch::X86_64 => emu64(),
                Arch::Aarch64 => emu_aarch64(),
            };
            for (name, address) in [("code", 0x1000), ("data", 0x2000)] {
                emu.maps
                    .create_map(name, address, 0x100, Permission::READ_WRITE_EXECUTE)?;
            }
            emu.set_pc(0x1000);
            emu.enable_console();
            assert!(emu.maps.write_bytes(0x1000, &[0xde, 0xad, 0xbe, 0xef]));
            let register = match arch {
                Arch::X86 => "eax",
                Arch::X86_64 => "rax",
                Arch::Aarch64 => "x0",
            };
            let script = format!(
                "y 4 @ mwemu.stop.pc; yy @ mwemu.map.data.2000; wx 11223344 @ mwemu.stop.pc; dr {register}=0x12345678; :detach; q!"
            );
            let mut command = Command::new("radare2");
            command.args(["-NN", "-q", "-c", &script]);
            run(&mut emu, 0x1000, &mut command)?;
            assert_eq!(emu.maps.read_dword(0x1000), Some(0x44332211));
            assert_eq!(emu.maps.read_dword(0x2000), Some(0xefbeadde));
            let value = if arch == Arch::Aarch64 {
                emu.regs_aarch64().x[0]
            } else {
                emu.regs().rax
            };
            assert_eq!(value, 0x12345678);
            assert!(emu.cfg.console_enabled);
            assert_eq!(emu.pc(), 0x1000);
        }
        Ok(())
    }
}
