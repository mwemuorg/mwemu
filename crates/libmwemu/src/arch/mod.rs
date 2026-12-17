pub mod aarch64;
pub mod x86;

use std::str;

use serde::{Deserialize, Serialize};

/// CPU architecture for emulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arch {
    X86,
    X86_64,
    Aarch64,
}

/// Target operating system for API/syscall emulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperatingSystem {
    Windows,
    Linux,
    MacOS,
}

impl OperatingSystem {
    /// Returns true if this is the Windows target.
    pub fn is_windows(self) -> bool {
        matches!(self, OperatingSystem::Windows)
    }

    /// Returns true if this is the Linux target.
    pub fn is_linux(self) -> bool {
        matches!(self, OperatingSystem::Linux)
    }

    /// Returns true if this is the macOS target.
    pub fn is_macos(self) -> bool {
        matches!(self, OperatingSystem::MacOS)
    }
}

impl std::fmt::Display for Arch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Arch::X86 => write!(f, "x86"),
            Arch::X86_64 => write!(f, "x86_64"),
            Arch::Aarch64 => write!(f, "aarch64"),
        }
    }
}

impl str::FromStr for Arch {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "x86" | "i386" | "i686" => Ok(Arch::X86),
            "x86_64" | "x64" | "amd64" => Ok(Arch::X86_64),
            "aarch64" | "arm64" => Ok(Arch::Aarch64),
            _ => Err(format!(
                "unknown architecture '{}', expected: x86, x86_64, aarch64",
                s
            )),
        }
    }
}

impl std::fmt::Display for OperatingSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OperatingSystem::Windows => write!(f, "windows"),
            OperatingSystem::Linux => write!(f, "linux"),
            OperatingSystem::MacOS => write!(f, "macos"),
        }
    }
}

impl str::FromStr for OperatingSystem {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "windows" | "win" => Ok(OperatingSystem::Windows),
            "linux" => Ok(OperatingSystem::Linux),
            "macos" | "osx" | "darwin" => Ok(OperatingSystem::MacOS),
            _ => Err(format!(
                "unknown OS '{}', expected: windows, linux, macos",
                s
            )),
        }
    }
}

impl Arch {
    /// True for any 64-bit address space (X86_64 or Aarch64).
    /// Use for pointer width, address space decisions (e.g., Maps).
    #[inline(always)]
    pub fn is_64bits(self) -> bool {
        matches!(self, Arch::X86_64 | Arch::Aarch64)
    }

    /// True for x86-64 specifically. Use for x86 32-vs-64 branching
    /// (decoder, registers, operand sizes, etc.).
    #[inline(always)]
    pub fn is_x64(self) -> bool {
        matches!(self, Arch::X86_64)
    }

    /// True for any x86 variant (32 or 64).
    #[inline(always)]
    pub fn is_x86(self) -> bool {
        matches!(self, Arch::X86 | Arch::X86_64)
    }

    /// True for AArch64 / ARM64.
    #[inline(always)]
    pub fn is_aarch64(self) -> bool {
        matches!(self, Arch::Aarch64)
    }
}
