use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

use libmwemu::{emu64, serialization::Serialization};
use tempfile::tempdir;

fn cli() -> Command {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../libmwemu/src/tests/fixtures/elf64_x86_64_linux_hello.bin");
    let mut command = Command::new(env!("CARGO_BIN_EXE_mwemu"));
    command.args(["-6", "-n", "-f"]).arg(fixture);
    command
}

#[test]
fn continue_and_step_share_the_csv_instruction_sequence() -> io::Result<()> {
    let dir = tempdir()?;
    let script = dir.path().join("debug.mwemu");
    let trace = dir.path().join("trace.csv");
    // Stop at the first nop, single-step it, then continue through the ret.
    fs::write(
        &script,
        "mca code_probe 0x50000000 64
mwb 0x50000000 90 90 c3 90
rc rip 0x50000000
push 0x50000003
ba rip
c
n
bi 2
c
bc
cr
r rip
q",
    )?;
    let output = cli()
        .args(["-S", "2", "-T"])
        .arg(&trace)
        .arg("-x")
        .arg(script)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("rip: 0x50000003"));
    assert!(!stdout.contains("trace: \""), "{stdout}");
    let csv = fs::read_to_string(trace)?;
    let rows: Vec<_> = csv.lines().skip(1).collect();
    assert_eq!(rows.len(), 2, "{csv}");
    assert!(rows[0].contains("0000000050000001"), "{csv}");
    assert!(rows[1].contains("0000000050000002"), "{csv}");
    Ok(())
}

#[test]
fn flushes_script_output_to_stdout_and_log_file_before_exit() -> io::Result<()> {
    const RECORDS: usize = 8192;
    let dir = tempdir()?;
    let script = dir.path().join("logging.mwemu");
    let log_file = dir.path().join("output.log");
    fs::write(&script, "p record\n".repeat(RECORDS) + "p complete\nq\n")?;
    for to_file in [false, true] {
        let mut command = cli();
        if to_file {
            command.arg("--log").arg(&log_file);
        }
        let output = command.arg("-x").arg(&script).output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = if to_file {
            fs::read_to_string(&log_file)?
        } else {
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        assert_eq!(
            log.lines().filter(|line| *line == "record").count(),
            RECORDS
        );
        assert!(log.lines().any(|line| line == "complete"));
    }
    Ok(())
}

#[test]
fn rejects_an_unwritable_trace_destination() -> io::Result<()> {
    let dir = tempdir()?;
    let output = cli().arg("-T").arg(dir.path()).output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot open instruction trace"));
    Ok(())
}

#[test]
fn restored_guest_writes_to_the_requested_csv() -> io::Result<()> {
    let dir = tempdir()?;
    let snapshot = dir.path().join("guest.bin");
    let old_trace = dir.path().join("previous.csv");
    fs::write(&old_trace, "previous run")?;
    let mut emu = emu64();
    emu.cfg.trace_filename = Some(old_trace.to_string_lossy().into_owned());
    Serialization::dump(&emu, &snapshot.to_string_lossy())?;
    let script = dir.path().join("step.mwemu");
    fs::write(
        &script,
        "mca probe 0x50000000 16\nmwb 0x50000000 90\nrc rip 0x50000000\nn\nq\n",
    )?;
    let trace = dir.path().join("resumed.csv");
    let output = cli()
        .arg("-T")
        .arg(&trace)
        .arg("-d")
        .arg(snapshot)
        .arg("-x")
        .arg(script)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let csv = fs::read_to_string(trace)?;
    assert_eq!(csv.lines().count(), 2, "{csv}");
    assert!(csv.contains("0000000050000000"));
    assert_eq!(fs::read_to_string(old_trace)?, "previous run");
    Ok(())
}

#[test]
fn invalid_options_report_a_cli_error_without_panicking() -> io::Result<()> {
    for args in [
        &["--rax", "bad-value"][..],
        &["--seed", "0x"],
        &["-V", "12-x"],
        &["--stack_address", "not-hex"],
        &["-g", "--gdb-port", "70000"],
        &["--arch", "x86", "--ssdt"],
        &["--arch", "x86", "--libc"],
        &["--arch", "arm64", "--rax", "2"],
    ] {
        let output = cli().args(args).output()?;
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(!error.contains("panicked"), "{args:?}: {error}");
        assert!(error.contains("error"), "{args:?}: {error}");
    }
    Ok(())
}
