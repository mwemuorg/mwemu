#![forbid(unsafe_code)]
#![allow(unexpected_cfgs)]

use clap::{App, Arg, ArgMatches};
use fast_log::Config;
use fast_log::appender::{Command, FastLogRecord, RecordFormat};
use fast_log::filter::Filter;
use libmwemu::ApiMode;
use libmwemu::arch::{Arch, OperatingSystem};
use libmwemu::config::DepPolicy;
use libmwemu::debug::crashlog;
use libmwemu::disable_color;
use libmwemu::emu::{Emu, PeTarget};
use libmwemu::emu_context::log_emu_state;
use libmwemu::gdb::GdbServer;
use libmwemu::kernel::KernelOs;
use libmwemu::script::Script;
use libmwemu::serialization::Serialization;
use std::collections::VecDeque;
use std::fs;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::process;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

#[cfg(test)]
mod tests;

struct CrashLog<'a> {
    directory: &'a str,
    recent: Arc<Mutex<VecDeque<String>>>,
}

/// Drop log records emitted by `goblin::*` (Mach-O / ELF / PE parser). It uses
/// `debug!()` to dump every load command, header, and Ctx — under `-vv` (which
/// raises our level to TRACE) those drown out our own emulator trace lines.
struct DropNoisyDepsFilter {
    crash_diagnostics: Option<Arc<Mutex<VecDeque<String>>>>,
}

impl Filter for DropNoisyDepsFilter {
    fn do_log(&self, record: &log::Record) -> bool {
        let m = record.module_path().unwrap_or("");
        // Drop chatty third-party crates so they don't bury mwemu's own output:
        // goblin (PE parsing) and the HTTPS/TLS stack behind `--winver` fetches
        // (ureq/rustls/ring/webpki spam OCSP responses and HTTP headers at debug).
        const NOISY: &[&str] = &[
            "goblin",
            "gdbstub",
            "rustyline",
            "ureq",
            "rustls",
            "webpki",
            "ring",
            "native_tls",
            "openssl",
            "hyper",
            "h2",
            "mio",
            "want",
            "tungstenite",
            "sct",
            "http",
            "httparse",
            "tokio",
        ];
        if NOISY.iter().any(|p| m.starts_with(p)) {
            return false;
        }
        if record.level() <= log::Level::Warn
            && let Some(recent) = &self.crash_diagnostics
        {
            let message: String = record.args().to_string().chars().take(512).collect();
            if let Ok(mut recent) = recent.lock() {
                if recent.len() == 32 {
                    recent.pop_front();
                }
                recent.push_back(format!("{} {message}", record.level()));
            }
        }
        true
    }
}

macro_rules! clap_arg {
    // Basic argument with just name, short, long, and help
    ($name:expr, $short:expr, $long:expr, $help:expr) => {
        Arg::with_name($name)
            .short($short)
            .long($long)
            .help($help)
            .takes_value(false)
    };

    // Argument that takes a value
    ($name:expr, $short:expr, $long:expr, $help:expr, $value_name:expr) => {
        Arg::with_name($name)
            .short($short)
            .long($long)
            .help($help)
            .takes_value(true)
            .value_name($value_name)
    };

    // Multiple flag variant (using true/false as explicit boolean)
    ($name:expr, $short:expr, $long:expr, $help:expr, multiple: $multiple:expr) => {
        Arg::with_name($name)
            .short($short)
            .long($long)
            .help($help)
            .multiple($multiple)
            .takes_value(false)
    };
}

pub struct CustomLogFormat {}

impl RecordFormat for CustomLogFormat {
    fn do_format(&self, arg: &mut FastLogRecord) {
        match &arg.command {
            Command::CommandRecord => {
                arg.formated = format!("{}\n", arg.args);
            }
            Command::CommandExit => {}
            Command::CommandFlush(_) => {}
        }
    }
}

impl Default for CustomLogFormat {
    fn default() -> Self {
        Self::new()
    }
}

impl CustomLogFormat {
    pub fn new() -> CustomLogFormat {
        Self {}
    }
}

fn cli() -> App<'static, 'static> {
    App::new("MWEMU emulator for malware")
        .version(env!("CARGO_PKG_VERSION"))
        .author("@sha0coder")
        .arg(clap_arg!("filename", "f", "filename", "set the shellcode or binary file.", "FILE"))
        .arg(clap_arg!("dump", "d", "dump", "load from dump.", "FILE"))
        .arg(clap_arg!("crashlog", "", "crashlog", "save a crash report and radare2 annotations in a new directory on failure or memory-safety findings", "DIR"))
        .arg(clap_arg!("verbose", "v", "verbose", "-v syscalls+api calls, -vv assembly, -vvv reps; default shows only syscalls", multiple: true))
        .arg(clap_arg!("verbose_at", "V", "verbose_at", "enable assembly display from position N (-V N) or between positions (-V N-M)", "RANGE"))
        .arg(clap_arg!("64bits", "6", "64bits", "select x86_64 for native x64, AnyCPU or raw code"))
        .arg(clap_arg!("aarch64", "", "aarch64", "enable AArch64/ARM64 architecture emulation"))
        .arg(clap_arg!("arch", "", "arch", "guest architecture: x86, x86_64 (x64/amd64), aarch64 (arm64). AnyCPU defaults to x86_64", "ARCH"))
        .arg(clap_arg!("sys", "", "sys", "target OS override: windows (or win), linux, macos (or osx/darwin). Defaults to the file format, or Windows for raw code", "OS"))
        .arg(clap_arg!("trace_memory", "m", "trace_memory", "trace all the memory accesses read and write."))
        .arg(clap_arg!("flags", "", "flags", "trace the flags hex value in every instruction."))
        .arg(clap_arg!("maps", "M", "maps", "select the memory maps folder", "PATH"))
        .arg(clap_arg!("iso", "", "iso", "extract the genuine system32 DLLs from a Windows installation ISO (download it yourself) and use them as the maps folder, e.g. --iso ~/Downloads/win11.iso", "ISO"))
        .arg(clap_arg!("winver", "", "winver", "fetch genuine system DLLs from Microsoft's symbol server on demand instead of an ISO; accepts a friendly name (win11 is the recommended stable base; also win11@22h2, win11@21h2, win10, win2019) or an exact build (26100.7920). e.g. --winver win11", "VERSION"))
        .arg(clap_arg!("winver_offline", "", "winver-offline", "use cached DLLs only for --winver, including DLLs requested during emulation").requires("winver").conflicts_with("iso"))
        .arg(clap_arg!("trace_registers", "r", "trace_registers", "print the register values in every step."))
        .arg(clap_arg!("register", "R", "trace_register", "trace a specific register in every step, value and content", "REGISTER1,REGISTER2"))
        .arg(clap_arg!("console", "c", "console", "select in which moment will spawn the console to inspect.", "NUMBER"))
        .arg(clap_arg!("loops", "l", "loops", "show loop iterations, it is slow."))
        .arg(clap_arg!("noloops", "", "noloops", "stop when an instruction address reaches the limit set by --loop-limit"))
        .arg(clap_arg!("loop_limit", "", "loop-limit", "maximum visits per instruction address with --noloops (0 disables the limit)", "N")
            .default_value("1000000")
            .validator(|value| value.parse::<u64>().map(drop).map_err(|error| error.to_string())))
        .arg(clap_arg!("nocolors", "n", "nocolors", "print without colors for redirecting to a file >out"))
        .arg(clap_arg!("ioctl_scan", "", "ioctl-scan", "kernel driver (.sys): after DriverEntry, harvest the IOCTL codes from the driver's code and send each one, reporting the privileged operations (MSR, port I/O, physical memory) it reaches"))
        .arg(clap_arg!("ioctl", "", "ioctl", "kernel driver (.sys): after DriverEntry send one IOCTL. CODE[:INPUT_HEX[:OUTPUT_LEN]], e.g. 0x9c402404:4142434400000000:64", "SPEC"))
        .arg(clap_arg!("string", "s", "string", "monitor string on a specific address", "ADDRESS"))
        .arg(clap_arg!("inspect", "i", "inspect", "monitor memory like: -i 'dword ptr [ebp + 0x24]", "DIRECTION"))
        //.arg(clap_arg!("endpoint", "e", "endpoint", "perform communications with the endpoint, use tor or vpn!"))
        .arg(clap_arg!("console_addr", "C", "console_addr", "spawn console on first eip = address", "ADDRESS"))
        .arg(clap_arg!("entry_point", "a", "entry", "entry point of the shellcode, by default starts from the beginning.", "ADDRESS"))
        .arg(clap_arg!("exit_position", "e", "exit", "exit position of the shellcode", "POSITION"))
        .arg(Arg::with_name("guest_memory_limit").long("guest-memory-limit").value_name("BYTES").takes_value(true)
            .validator(|s| s.parse::<u64>().map(|_| ()).map_err(|_| "expected a byte count".to_string()))
            .help("Limit total backing bytes for guest memory across the emulated process tree. Shared views count once."))
        .arg(clap_arg!("code_base_address", "b", "base", "set base address for code", "ADDRESS"))
        .arg(clap_arg!("stack_address", "", "stack_address", "set stack address", "ADDRESS"))
        .arg(clap_arg!("handle", "h", "handle", "handle Ctrl+C to spawn console"))
        .arg(clap_arg!("stack_trace", "p", "stack_trace", "trace stack on push/pop"))
        .arg(clap_arg!("test_mode", "t", "test", "test mode"))
        .arg(clap_arg!("banzai", "", "banzai", "skip unimplemented instructions and enable x86 cleanup fallback; default to simulate-success with a warning unless --api-mode or --strict-api is set"))
        .arg(
            Arg::with_name("dep_policy")
                .long("dep-policy")
                .takes_value(true)
                .possible_values(&["opt-in", "opt-out", "always-on", "always-off"])
                .conflicts_with("dump")
                .help("system DEP policy for the emulated Windows x86 process (default: opt-in)"),
        )
        .arg(clap_arg!("strict_api", "", "strict-api", "force strict Windows API policy, overriding --api-mode and --banzai"))
        .arg(Arg::with_name("api_mode").long("api-mode").takes_value(true).possible_values(&["strict", "simulate-fail", "simulate-success"]).help("unsupported Windows API policy: strict by default, simulate-success with --banzai; both simulation modes use generic fallback when no model exists"))
        .arg(clap_arg!("realistic_tick", "", "realistic-tick", "GetTickCount/GetTickCount64 tick at 64 Hz (15.625 ms) and reading them does not advance time, like real Windows; by default every read advances the clock by 1 ms"))
        .arg(clap_arg!("script", "x", "script", "launch an emulation script, see examples/", "SCRIPT"))
        .arg(Arg::with_name("args")
            .short("A")
            .long("args")
            .help("provide arguments to the EXE like: --args '-l' or --args 'aa bb'")
            .takes_value(true)
            .value_name("ARGS")
            .allow_hyphen_values(true))
        .arg(clap_arg!("trace_filename", "T", "trace_filename", "write an instruction trace in CSV format", "TRACE_FILENAME"))
        .arg(clap_arg!("trace_start", "S", "trace_start", "first instruction number to include in the CSV trace (hex)", "TRACE_START"))
        .arg(clap_arg!("log","L", "log", "log output to file", "LOG_FILENAME")) 
        .arg(clap_arg!("fpu","F", "fpu", "trace the fpu states."))
        .arg(clap_arg!("rax", "", "rax", "set rax register", "RAX"))
        .arg(clap_arg!("rbx", "", "rbx", "set rbx register", "RBX"))
        .arg(clap_arg!("rcx", "", "rcx", "set rcx register", "RCX"))
        .arg(clap_arg!("rdx", "", "rdx", "set rdx register", "RDX"))
        .arg(clap_arg!("rsp", "", "rsp", "set rsp register", "RSP"))
        .arg(clap_arg!("rbp", "", "rbp", "set rbp register", "RBP"))
        .arg(clap_arg!("rip", "", "rip", "set rip register", "RIP"))
        .arg(clap_arg!("rsi", "", "rsi", "set rsi register", "RSI"))
        .arg(clap_arg!("rdi", "", "rdi", "set rdi register", "RDI"))
        .arg(clap_arg!("r8", "", "r8", "set r8 register", "R8"))
        .arg(clap_arg!("r9", "", "r9", "set r9 register", "R9"))
        .arg(clap_arg!("r10", "", "r10", "set r10 register", "R10"))
        .arg(clap_arg!("r11", "", "r11", "set r11 register", "R11"))
        .arg(clap_arg!("r12", "", "r12", "set r12 register", "R12"))
        .arg(clap_arg!("r13", "", "r13", "set r13 register", "R13"))
        .arg(clap_arg!("r14", "", "r14", "set r14 register", "R14"))
        .arg(clap_arg!("r15", "", "r15", "set r15 register", "R15"))
        .arg(clap_arg!("rflags", "", "rflags", "set rflags register", "RFLAGS"))
        .arg(clap_arg!("mxcsr", "", "mxcsr", "set mxcsr register", "MXCSR"))
        .arg(clap_arg!("call", "", "call", "enable call tracer"))
        .arg(clap_arg!("cmd", "", "cmd", "launch a console command", "COMMAND"))
        .arg(clap_arg!("entropy", "", "entropy", "display changes in the entropy"))
        .arg(clap_arg!("multithread", "", "multithread", "enable multithread emulation"))
        .arg(clap_arg!("is_shellcode", "", "is_shellcode", "Force the binary to be shellcode"))
        // `--ssdt` runs real PE bytes (ntdll, kernel32, kernelbase, …) and
        // intercepts only at the `syscall` instruction — the opposite of the
        // default API-stub path. `--syscall-mode` is a more descriptive alias.
        .arg(
            Arg::with_name("ssdt")
                .long("ssdt")
                .alias("syscall-mode")
                .help(
                    "run real DLL PE bytes and intercept only at syscalls \
                     (alias: --syscall-mode). Slower but more accurate against \
                     anti-emulation checks.",
                )
                .takes_value(false),
        )
        // `--libc` is the Linux counterpart of `--ssdt`: it maps the real
        // libc/ld code and executes it, intercepting only at the `syscall`
        // instruction instead of hooking each libc function in Rust.
        .arg(
            Arg::with_name("libc")
                .long("libc")
                .alias("linux-syscall-mode")
                .help(
                    "run the real mapped libc/ld code and intercept only at \
                     syscalls (alias: --linux-syscall-mode). Linux counterpart \
                     of --ssdt.",
                )
                .takes_value(false),
        )
        .arg(clap_arg!("memory_guard", "", "memory-guard", "enable heap memory-safety analysis: detects use-after-free, double-free, heap overflow and leaks"))
        .arg(clap_arg!("rootfs", "", "rootfs", "jail all guest filesystem access under this host directory; without it every file I/O syscall returns ENOENT", "PATH"))
        .arg(clap_arg!("gdb", "g", "gdb", "enable GDB remote debugging server"))
        .arg(clap_arg!("gdb_port", "P", "gdb-port", "set GDB server port (default: 9001)", "PORT"))
        .arg(clap_arg!("gdb_wait", "W", "gdb-wait", "wait for GDB connection before starting"))
        .arg(clap_arg!("seed", "", "seed", "seed the emulator's random source (rdrand/rdseed) so the run is reproducible", "NUMBER"))
}

fn cli_loop_limit(matches: &ArgMatches) -> Option<u64> {
    if matches.is_present("noloops") {
        matches.value_of("loop_limit")?.parse().ok()
    } else {
        None
    }
}

fn cli_dep_policy(
    matches: &ArgMatches,
    arch: Arch,
    windows: bool,
) -> Result<Option<DepPolicy>, String> {
    let Some(value) = matches.value_of("dep_policy") else {
        return Ok(None);
    };
    if !windows || arch != Arch::X86 {
        return Err("--dep-policy requires a 32-bit Windows guest".to_owned());
    }
    match value {
        "always-off" => Ok(Some(DepPolicy::AlwaysOff)),
        "always-on" => Ok(Some(DepPolicy::AlwaysOn)),
        "opt-in" => Ok(Some(DepPolicy::OptIn)),
        "opt-out" => Ok(Some(DepPolicy::OptOut)),
        _ => Err(format!("invalid --dep-policy: {value}")),
    }
}

fn cli_api_mode(matches: &ArgMatches) -> (Option<ApiMode>, bool) {
    if matches.is_present("strict_api") {
        return (Some(ApiMode::Strict), false);
    }
    match matches.value_of("api_mode") {
        Some(mode) => (
            Some(match mode {
                "simulate-fail" => ApiMode::SimulateFail,
                "simulate-success" => ApiMode::SimulateSuccess,
                _ => ApiMode::Strict,
            }),
            false,
        ),
        None if matches.is_present("banzai") => (Some(ApiMode::SimulateSuccess), true),
        None => (None, false),
    }
}

fn parse_option<T: FromStr>(name: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("invalid {name}: {value}"))
}

fn hex_digits(value: &str) -> Option<&str> {
    value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
}

fn hex_option(matches: &ArgMatches, name: &str) -> Result<Option<u64>, String> {
    matches
        .value_of(name)
        .map(|value| {
            u64::from_str_radix(hex_digits(value).unwrap_or(value), 16)
                .map_err(|_| format!("invalid hexadecimal {name}: {value}"))
        })
        .transpose()
}

fn number(name: &str, value: &str) -> Result<u64, String> {
    match hex_digits(value) {
        Some(digits) => {
            u64::from_str_radix(digits, 16).map_err(|_| format!("invalid {name}: {value}"))
        }
        None => parse_option(name, value),
    }
}

fn set_registers(emu: &mut Emu, matches: &ArgMatches) -> Result<(), String> {
    const REGISTERS: &[&str] = &[
        "rax", "rbx", "rcx", "rdx", "rsp", "rip", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11",
        "r12", "r13", "r14", "r15", "rflags", "mxcsr",
    ];
    for &name in REGISTERS {
        let Some(value) = hex_option(matches, name)? else {
            continue;
        };
        if !emu.cfg.arch.is_x86() {
            return Err(format!("--{name} requires an x86 or x86-64 guest"));
        }
        match name {
            "rflags" => emu.flags_mut().load(value as u32),
            "mxcsr" => emu.fpu_mut().mxcsr = value as u32,
            _ => {
                emu.regs_mut().set_reg_by_name(name, value);
            }
        }
    }
    Ok(())
}

fn main() -> process::ExitCode {
    match run(&cli().get_matches()) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("[mwemu] error: {message}");
            process::ExitCode::FAILURE
        }
    }
}

fn guest_arch(matches: &ArgMatches, target: Option<PeTarget>) -> Result<Arch, String> {
    let requested = if let Some(value) = matches.value_of("arch") {
        Some(parse_option("--arch", value)?)
    } else if matches.is_present("aarch64") {
        Some(Arch::Aarch64)
    } else if matches.is_present("64bits") {
        Some(Arch::X86_64)
    } else {
        None
    };
    if matches.is_present("ssdt") {
        match target {
            Some(PeTarget::Fixed(Arch::X86 | Arch::X86_64)) => {}
            None if requested == Some(Arch::X86_64) => {}
            Some(PeTarget::AnyCpu) => {
                return Err("AnyCPU startup requires WinAPI interception".to_owned());
            }
            _ => return Err("--ssdt requires an x86 PE or an x86-64 guest".to_owned()),
        }
    }
    let Some(mut target) = target else {
        return Ok(requested.unwrap_or(Arch::X86));
    };
    // A native entry override bypasses the managed entry thunk.
    if target == PeTarget::AnyCpu && matches.is_present("entry_point") {
        target = PeTarget::Fixed(Arch::X86);
    }
    target.resolve(requested).map_err(str::to_owned)
}

fn run(matches: &ArgMatches) -> Result<process::ExitCode, String> {
    let filename = matches
        .value_of("filename")
        .ok_or("specify an input with -f <FILENAME>")?;

    // Decide before provisioning maps, including --winver and --iso.
    let target = if matches.is_present("is_shellcode") {
        None
    } else {
        fs::read(filename)
            .ok()
            .and_then(|bytes| PeTarget::detect(&bytes))
    };
    let mut emu = Emu::new(guest_arch(matches, target)?);
    emu.disable_ctrlc();
    emu.running_script = false;
    if let Some(limit) = matches.value_of("guest_memory_limit") {
        emu.maps
            .set_guest_memory_limit(Some(parse_option("--guest-memory-limit", limit)?))
            .map_err(|error| error.to_string())?;
    }

    // `--handle`: Ctrl-C → spawn console. Set this BEFORE any emulation runs
    // (in SSDT mode `load_code` already runs ntdll!LdrInitializeThunk, and the
    // global current-emu snapshot is taken before load), so the handler covers
    // the whole run including init.
    if !matches.is_present("script") && !matches.is_present("gdb") && matches.is_present("handle") {
        emu.cfg.console_enabled = true;
        emu.enable_ctrlc();
    }

    emu.cfg.filename = filename.to_owned();

    // verbose
    emu.cfg.verbose = matches.occurrences_of("verbose") as u32;
    emu.set_verbose(emu.cfg.verbose);
    if emu.cfg.verbose == 0 {
        log::info!("use -vv to see the assembly code emulated, and -v to see the messages");
    }

    // tracing
    emu.cfg.trace_mem = matches.is_present("trace_memory");
    emu.cfg.trace_regs = matches.is_present("trace_registers");
    emu.cfg.trace_calls = matches.is_present("call") || matches.is_present("crashlog");

    if matches.is_present("entropy") {
        emu.cfg.entropy = true;
    }

    if let Some(regs) = matches.value_of("register") {
        emu.cfg.trace_reg = true;
        emu.cfg.reg_names = regs.split(',').map(str::to_owned).collect();
    }
    if let Some(address) = hex_option(matches, "string")? {
        emu.cfg.trace_string = true;
        emu.cfg.string_addr = address;
    }
    emu.cfg.trace_filename = matches.value_of("trace_filename").map(str::to_owned);
    if let Some(position) = hex_option(matches, "trace_start")? {
        emu.cfg.trace_start = position;
    }
    emu.cfg.emulate_winapi = matches.is_present("ssdt");
    if matches.is_present("libc") {
        if !emu.cfg.arch.is_x86() || !emu.cfg.is_x64() {
            return Err("--libc requires an x86-64 guest".to_owned());
        }
        emu.cfg.linux_real_libc = true;
    }
    if let Some(range) = matches.value_of("verbose_at") {
        let (start, end) = range.split_once('-').unwrap_or((range, ""));
        let start = parse_option("-V start position", start.trim())?;
        if end.trim().is_empty() {
            emu.cfg.verbose_at = Some(start);
        } else {
            emu.cfg.verbose_start = start;
            emu.cfg.verbose_end = parse_option("-V end position", end.trim())?;
        }
    }

    if let Some(position) = matches.value_of("console") {
        emu.cfg.console = true;
        emu.cfg.console_enabled = true;
        emu.cfg.console_num = parse_option("--console", position)?;
        emu.spawn_console_at(emu.cfg.console_num);
    }
    emu.cfg.loops = matches.is_present("loops");

    if let Some(limit) = cli_loop_limit(matches) {
        emu.cfg.loop_limit = limit;
    }
    emu.cfg.nocolors = matches.is_present("nocolors");

    if let Some(sequence) = matches.value_of("inspect") {
        emu.cfg.inspect = true;
        emu.cfg.inspect_seq = sequence.to_owned();
    }

    let (api_mode, implicit_api_mode) = cli_api_mode(matches);
    if let Some(mode) = api_mode {
        emu.set_api_mode(mode);
    }
    if implicit_api_mode {
        eprintln!(
            "[mwemu] warning: --banzai without --api-mode defaults to simulate-success. \
             Known result models may report success without implementing the operation. \
             Select --api-mode explicitly to choose the simulation policy."
        );
    }

    if matches.is_present("strict_api") {
        emu.cfg.stop_on_unimplemented = true;
    }

    if matches.is_present("realistic_tick") {
        emu.cfg.realistic_tick = true;
    }

    // banzai
    if matches.is_present("banzai") {
        emu.cfg.skip_unimplemented = true;
        emu.maps.set_banzai(true);
    }

    let target_os = matches
        .value_of("sys")
        .map(str::parse::<OperatingSystem>)
        .transpose()
        .map_err(|error| error.to_string())?;
    let is_non_windows_target = if let Some(os) = target_os {
        emu.set_os(os);
        !os.is_windows()
    } else {
        target.is_none() && Emu::is_non_windows_file(filename, matches.is_present("is_shellcode"))
    };

    if let Some(policy) = cli_dep_policy(matches, emu.cfg.arch, !is_non_windows_target)? {
        emu.cfg.set_dep_policy(policy);
    }

    // maps
    if let Some(iso) = matches.value_of("iso") {
        // The logger isn't initialized yet here and extracting from a multi-GB
        // ISO is slow, so talk to the user directly on stderr.
        eprintln!("[mwemu] extracting genuine system32 from {} ...", iso);
        match emu.set_maps_from_iso(iso) {
            Ok(()) => eprintln!("[mwemu] system32 ready: {}", emu.cfg.maps_folder),
            Err(e) => {
                return Err(format!("--iso failed: {e}"));
            }
        }
    } else if is_non_windows_target {
        if let Some(folder) = matches.value_of("maps") {
            emu.cfg.set_maps_folder(folder);
        }
    } else if let Some(winver) = matches.value_of("winver") {
        emu.cfg
            .set_winver_downloads(!matches.is_present("winver_offline"));
        match emu.set_maps_from_winver(winver) {
            Ok(()) => eprintln!("[mwemu] system32 ready: {}", emu.cfg.maps_folder),
            Err(e) => {
                return Err(format!("--winver failed: {e}"));
            }
        }
    } else if let Some(folder) = matches.value_of("maps") {
        emu.set_maps_folder(folder);
    } else {
        // No --iso/--winver/--maps: stay offline and use the bundled maps. The
        // symbol server is contacted only when the user opts in with
        // `--winver <ver>` (fetch genuine system DLLs) or `--iso <file>`, so a
        // plain run never touches Microsoft's servers.
        let legacy = match emu.cfg.arch {
            Arch::X86 => "maps/windows/x86/",
            Arch::X86_64 => "maps/windows/x86_64/",
            Arch::Aarch64 => "maps/windows/aarch64/",
        };
        eprintln!(
            "[mwemu] using bundled maps ({}); pass --winver win11 to fetch genuine system DLLs",
            legacy
        );
        emu.set_maps_folder(legacy);
    }

    if let Some(address) = hex_option(matches, "code_base_address")? {
        emu.cfg.code_base_addr = address;
        if !matches.is_present("entry_point") && target.is_none() {
            return Err("--base requires --entry for input without a PE entry point".to_owned());
        }
    }
    if let Some(address) = hex_option(matches, "stack_address")? {
        emu.cfg.stack_addr = address;
    }
    set_registers(&mut emu, matches)?;

    if matches.is_present("multithread") {
        emu.cfg.enable_threading = true;
    }

    if matches.is_present("memory_guard") {
        emu.cfg.memory_guard = true;
    }

    if let Some(rootfs) = matches.value_of("rootfs") {
        emu.cfg.set_rootfs(rootfs);
    }

    // endpoint
    if matches.is_present("endpoint") {
        //TODO: emu::endpoint::warning();
        emu.cfg.endpoint = true;
    }

    if let Some(address) = hex_option(matches, "console_addr")? {
        emu.cfg.console2 = true;
        emu.cfg.console_enabled = true;
        emu.cfg.console_addr = address;
        emu.spawn_console_at_addr(address);
    }
    if let Some(address) = hex_option(matches, "entry_point")? {
        emu.cfg.entry_point = address;
    }
    if let Some(position) = matches.value_of("exit_position") {
        emu.cfg.exit_position = number("--exit", position)?;
    }
    if let Some(seed) = matches.value_of("seed") {
        emu.set_seed(number("--seed", seed)?);
    }

    // stack trace (push/pop logging in stack.rs)
    if matches.is_present("stack_trace") {
        emu.cfg.stack_trace = true;
    }

    // test mode
    if matches.is_present("test_mode") {
        emu.cfg.test_mode = true;
    }

    // trace fpu
    if matches.is_present("fpu") {
        emu.fpu_mut().trace = true;
    }

    // trace flags
    if matches.is_present("flags") {
        emu.cfg.trace_flags = true;
    }

    emu.cfg.command = matches.value_of("cmd").map(str::to_owned);
    emu.cfg.shellcode = matches.is_present("is_shellcode");
    if let Some(args) = matches.value_of("args") {
        emu.cfg.arguments = args.replace('"', "");
    }

    let crash_log = matches.value_of("crashlog").map(|directory| CrashLog {
        directory,
        recent: Arc::new(Mutex::new(VecDeque::new())),
    });
    let filter = DropNoisyDepsFilter {
        crash_diagnostics: crash_log.as_ref().map(|log| Arc::clone(&log.recent)),
    };

    let logger = Config::new()
        .format(CustomLogFormat::new())
        .chan_len(Some(100_000))
        .add_filter(filter);
    let logger = if let Some(filename) = matches.value_of("log") {
        emu.cfg.nocolors = true;
        disable_color();
        emu.colors.disable();
        logger.file(filename)
    } else {
        logger.console()
    };
    fast_log::init(logger).map_err(|error| format!("cannot initialize logging: {error}"))?;

    // Run the emulation under `catch_unwind` so a panic anywhere in the run
    // still gets the state dump: once the stack has unwound we own `emu`
    // again and can read it safely (no global pointer to a borrowed `Emu`).
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        execute(&mut emu, matches, filename, target_os, crash_log.as_ref())
    }));
    match outcome {
        Ok(code) => {
            log::logger().flush();
            Ok(code)
        }
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("unknown panic");
            write_crashlog(
                &emu,
                crash_log.as_ref(),
                Some(&format!("Host panic: {message}")),
            );
            log_emu_state(&emu);
            if emu.cfg.dump_on_exit
                && let Some(dump_filename) = emu.cfg.dump_filename.as_ref()
                && let Err(e) = Serialization::dump(&emu, dump_filename)
            {
                eprintln!("[mwemu] dump failed: {e}");
            }
            log::logger().flush();
            panic::resume_unwind(payload)
        }
    }
}

fn write_crashlog(emu: &Emu, crash_log: Option<&CrashLog<'_>>, error: Option<&str>) {
    let Some(crash_log) = crash_log else {
        return;
    };
    let reason = error
        .map(str::to_owned)
        .or_else(|| crashlog::automatic_reason(emu));
    if let Some(reason) = reason {
        let directory = crash_log.directory;
        let diagnostics = crash_log
            .recent
            .lock()
            .map(|recent| recent.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        match crashlog::write(emu, Path::new(directory), &reason, &diagnostics) {
            Ok(()) => eprintln!("[mwemu] crash report saved in {directory}"),
            Err(error) => eprintln!("[mwemu] cannot save crash report in '{directory}': {error}"),
        }
    }
}

/// Load the binary and drive it in the mode the command line selected
/// What a Windows driver exposed after DriverEntry, then the requests the
/// user asked for (`--ioctl`, `--ioctl-scan`) and every privileged operation
/// they reached: the summary a BYOVD assessment starts from.
fn report_windows_driver(emu: &mut Emu, matches: &ArgMatches) -> Option<String> {
    for d in emu.kernel_devices() {
        println!(
            "device   {:<40} 0x{:x} type 0x{:x} ext {}",
            d.name, d.addr, d.device_type, d.extension_size
        );
    }
    for (link, target) in emu.kernel_symlinks() {
        println!("symlink  {} -> {}", link, target);
    }
    for (_, name, addr) in emu.kernel_dispatch_table() {
        println!("dispatch {:<32} 0x{:x}", name, addr);
    }
    let unresolved = emu
        .kernel
        .as_ref()
        .map(|k| k.module.unresolved.clone())
        .unwrap_or_default();
    if !unresolved.is_empty() {
        println!("imports without implementation: {}", unresolved.join(", "));
    }
    let after_init = emu.kernel_privops().len();
    for p in emu.kernel_privops() {
        println!("privileged (DriverEntry): {}", p.report());
    }

    let mut error = None;
    if let Some(spec) = matches.value_of("ioctl") {
        let mut parts = spec.split(':');
        let code = parts
            .next()
            .and_then(|c| u32::from_str_radix(c.trim_start_matches("0x"), 16).ok());
        let input: Vec<u8> = parts
            .next()
            .map(|h| {
                (0..h.len())
                    .step_by(2)
                    .filter_map(|i| u8::from_str_radix(h.get(i..i + 2).unwrap_or(""), 16).ok())
                    .collect()
            })
            .unwrap_or_default();
        let out_len: usize = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0x100);
        match code {
            Some(code) => match emu.kernel_ioctl(0, code, &input, out_len) {
                Ok(r) => {
                    println!(
                        "ioctl 0x{:08x} -> status 0x{:08x} (io 0x{:08x}) information {}{}",
                        code,
                        r.status,
                        r.io_status,
                        r.information,
                        r.error
                            .as_ref()
                            .map(|e| format!(" fault: {e}"))
                            .unwrap_or_default()
                    );
                    let shown = r
                        .output
                        .iter()
                        .take(64)
                        .map(|b| format!("{:02x}", b))
                        .collect::<String>();
                    if !shown.is_empty() {
                        println!("output: {}", shown);
                    }
                    for p in &r.privops {
                        println!("privileged: {}", p.report());
                    }
                    if !r.unimplemented.is_empty() {
                        println!("unimplemented kernel API: {}", r.unimplemented.join(", "));
                    }
                    error = r.error;
                }
                Err(e) => {
                    let message = format!("ioctl 0x{code:08x} could not be delivered: {e}");
                    println!("{message}");
                    error = Some(message);
                }
            },
            None => println!("--ioctl: cannot parse control code in '{}'", spec),
        }
    }

    if matches.is_present("ioctl_scan") {
        let candidates = emu.kernel_ioctl_candidates();
        println!(
            "ioctl scan: {} candidate code(s) harvested from the driver's code",
            candidates.len()
        );
        for probe in emu.kernel_scan_ioctls(0, 0x1000) {
            println!("{}", probe.report());
        }
        let reached: Vec<_> = emu.kernel_privops().iter().skip(after_init).collect();
        if reached.is_empty() {
            println!("no privileged operation reached from the scanned IOCTLs");
        }
    }
    error
}

/// (script, GDB server, kernel module init, or a plain run).
fn execute(
    emu: &mut Emu,
    matches: &ArgMatches,
    filename: &str,
    target_os: Option<OperatingSystem>,
    crash_log: Option<&CrashLog<'_>>,
) -> process::ExitCode {
    // Trace loader execution for fresh runs. Snapshot runs attach the output after restore.
    if !matches.is_present("dump")
        && let Err(error) = emu.try_open_trace_file()
    {
        eprintln!("[mwemu] {error}");
        return process::ExitCode::FAILURE;
    }

    // load code
    if let Err(e) = emu.load_code(filename) {
        eprintln!("[mwemu] load failed: {}", e);
        write_crashlog(emu, crash_log, Some(&format!("Load failed: {e}")));
        return process::ExitCode::FAILURE;
    }

    // Header-based loaders select their own OS. Preserve the explicit runtime override.
    if let Some(os) = target_os {
        emu.set_os(os);
    }

    // memory guard: init heap ledger after loading so the binary is already mapped
    if emu.cfg.memory_guard && emu.kernel.is_none() {
        emu.memory_guard_init();
    }

    // Restore guest state before attaching any host resources.
    if let Some(dump_filename) = matches.value_of("dump") {
        log::info!("loading dump from {}", dump_filename);
        let mut loaded = match Serialization::load(dump_filename) {
            Ok(loaded) => loaded,
            Err(error) => {
                eprintln!("[mwemu] cannot load snapshot '{dump_filename}': {error}");
                write_crashlog(
                    emu,
                    crash_log,
                    Some(&format!("Cannot load snapshot: {error}")),
                );
                return process::ExitCode::FAILURE;
            }
        };
        if let Err(error) = loaded
            .maps
            .set_guest_memory_limit(emu.maps.guest_memory_limit())
        {
            eprintln!("[mwemu] {error}");
            return process::ExitCode::FAILURE;
        }
        loaded.cfg = mem::take(&mut emu.cfg);
        if let Err(error) = loaded.try_open_trace_file() {
            eprintln!("[mwemu] {error}");
            return process::ExitCode::FAILURE;
        }
        if let (Some(mode), _) = cli_api_mode(matches) {
            loaded.set_api_mode(mode);
        }
        *emu = loaded;
        emu.maps.set_banzai(emu.cfg.skip_unimplemented);
    }

    if let Err(error) = emu.init_guest_file_system() {
        log::error!("Cannot initialize guest filesystem: {error}");
        write_crashlog(emu, crash_log, Some("Cannot initialize guest filesystem"));
        return process::ExitCode::from(1u8);
    }

    // script
    if let Some(path) = matches.value_of("script") {
        emu.disable_ctrlc();
        let mut script = Script::new();
        if let Err(error) = script.load(path) {
            eprintln!("[mwemu] {path}: {error}");
            return process::ExitCode::FAILURE;
        }
        if let Err(error) = script.run(emu) {
            eprintln!("[mwemu] {path}: {error}");
            return process::ExitCode::FAILURE;
        }
    } else if matches.is_present("gdb") {
        // GDB server mode
        let port = match matches
            .value_of("gdb_port")
            .map(|value| parse_option("--gdb-port", value))
            .transpose()
        {
            Ok(port) => port.unwrap_or(9001),
            Err(error) => {
                eprintln!("[mwemu] error: {error}");
                return process::ExitCode::FAILURE;
            }
        };

        log::info!("Starting GDB remote debugging server...");

        let mut server = GdbServer::new(port, emu.cfg.arch);
        match server.run(emu) {
            Ok(()) => {
                log::info!("GDB session ended normally");
            }
            Err(e) => {
                log::error!("GDB server error: {}", e);
                write_crashlog(emu, crash_log, Some(&e.to_string()));
                return process::ExitCode::SUCCESS;
            }
        }
    } else {
        // Kernel module (.ko): its "entry" is init_module, and load_code left PC
        // there with the return address pointing at the kernel retpad. The
        // generic run loop would execute the retpad's HLT and report a spurious
        // "emulation error"; run_module_init drives it through kernel_call, which
        // stops cleanly when init returns to the pad. Then print whatever the
        // slab ledger caught — this is the point of loading a driver at all.
        if emu.kernel.as_ref().and_then(|k| k.module.init).is_some() {
            let init = emu.run_module_init();
            match &init {
                Ok(ret) => log::info!("module init returned {} (0 = success)", *ret as i64),
                Err(e) => {
                    log::error!("module init error: {}", e);
                    write_crashlog(emu, crash_log, Some(&e.message));
                }
            }
            let driver_error = if emu
                .kernel
                .as_ref()
                .is_some_and(|k| k.os == KernelOs::Windows)
            {
                report_windows_driver(emu, matches)
            } else {
                None
            };
            let findings = emu.kernel_findings();
            if findings.is_empty() {
                log::info!("no kernel memory-safety findings after init");
            } else {
                log::warn!("{} kernel memory-safety finding(s):", findings.len());
                for f in findings {
                    println!("{}", f.report());
                }
            }
            if init.is_ok() {
                write_crashlog(emu, crash_log, driver_error.as_deref());
            }
            return process::ExitCode::SUCCESS;
        }

        // `--handle` was already applied before load_code (Ctrl-C → console must
        // cover the SSDT LdrInitializeThunk init that runs during load).
        let result = emu.run(None);

        // --memory-guard: check leaks and report all findings
        if emu.cfg.memory_guard {
            emu.kernel_check_leaks();
            let findings = emu.kernel_findings();
            if findings.is_empty() {
                log::info!("memory-guard: no heap memory-safety findings");
            } else {
                log::warn!(
                    "memory-guard: {} heap memory-safety finding(s):",
                    findings.len()
                );
                for f in findings {
                    println!("{}", f.report());
                }
            }
        }

        if let Err(e) = result {
            write_crashlog(emu, crash_log, Some(&e.message));
            if e.message != "empty code block" {
                log_emu_state(emu);
                log::error!("{e}");
            }
            return process::ExitCode::from(1u8);
        }
    }

    write_crashlog(emu, crash_log, None);
    process::ExitCode::SUCCESS
}
