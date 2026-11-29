//! Whether this computer can run the built-in model, and which model to recommend.
//!
//! The engine is a macOS arm64 build, so any other computer is "not supported". The model
//! recommended is the largest that fits in RAM.

use std::path::Path;

use super::catalog::Model;

/// This computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Machine {
    pub macos: bool,
    /// Apple Silicon.
    pub arm64: bool,
    /// All of its RAM, in bytes.
    pub ram: u64,
}

#[derive(Debug, PartialEq)]
pub enum Choice<'a> {
    Unsupported(&'static str),
    /// A supported computer on which not even the smallest model fits in RAM.
    NoneFits,
    Pick(&'a Model),
}

/// Why this computer is not supported; `None` when it is.
pub fn unsupported(machine: &Machine) -> Option<&'static str> {
    if !machine.macos {
        Some("내장 모델은 macOS 에서만 쓸 수 있습니다.")
    } else if !machine.arm64 {
        Some("내장 모델은 Apple Silicon Mac 에서만 쓸 수 있습니다.")
    } else {
        None
    }
}

pub fn fits(model: &Model, machine: &Machine) -> bool {
    model.min_ram <= machine.ram
}

/// The one of `models` to recommend here: the largest that fits in RAM.
pub fn recommend<'a>(models: &'a [Model], machine: &Machine) -> Choice<'a> {
    if let Some(reason) = unsupported(machine) {
        return Choice::Unsupported(reason);
    }
    match models.iter().filter(|m| fits(m, machine)).max_by_key(|m| m.min_ram) {
        Some(model) => Choice::Pick(model),
        None => Choice::NoneFits,
    }
}

/// This computer.
pub fn this() -> Machine {
    Machine { macos: cfg!(target_os = "macos"), arm64: sysctl("hw.optional.arm64") == Some(1), ram: sysctl("hw.memsize").unwrap_or(0) }
}

/// One integer from `sysctlbyname`: a 4-byte value (`hw.optional.arm64`) or an 8-byte one.
#[cfg(target_os = "macos")]
fn sysctl(name: &str) -> Option<u64> {
    let name = std::ffi::CString::new(name).ok()?;
    let mut value: u64 = 0;
    let mut size = std::mem::size_of::<u64>();
    // SAFETY: `value` is `size` writable bytes, and the kernel writes no more than that.
    let rc = unsafe {
        libc::sysctlbyname(name.as_ptr(), (&mut value as *mut u64).cast(), &mut size, std::ptr::null_mut(), 0)
    };
    (rc == 0).then_some(value)
}

#[cfg(not(target_os = "macos"))]
fn sysctl(_name: &str) -> Option<u64> {
    None
}

/// The bytes this user may still write on the volume of `path` (or of its nearest existing parent).
#[cfg(unix)]
pub fn free_disk(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let at = path.ancestors().find(|p| p.exists())?;
    let c = std::ffi::CString::new(at.as_os_str().as_bytes()).ok()?;
    // SAFETY: `stat` is the struct `statvfs` fills, and `c` ends in a NUL.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    Some(stat.f_bavail as u64 * stat.f_frsize as u64)
}

#[cfg(not(unix))]
pub fn free_disk(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::localmodel::catalog::MODELS;

    const GIB: u64 = 1 << 30;

    fn mac(ram_gib: u64) -> Machine {
        Machine { macos: true, arm64: true, ram: ram_gib * GIB }
    }

    fn picked(machine: &Machine) -> Option<&'static str> {
        match recommend(MODELS, machine) {
            Choice::Pick(model) => Some(model.id),
            _ => None,
        }
    }

    #[test]
    fn the_largest_model_that_fits_is_recommended() {
        assert_eq!(recommend(MODELS, &mac(4)), Choice::NoneFits);
        assert_eq!(picked(&mac(8)), Some("gemma-4-e2b"));
        assert_eq!(picked(&mac(16)), Some("gemma-4-e4b"));
        assert_eq!(picked(&mac(24)), Some("gemma-4-12b"));
        assert_eq!(picked(&mac(32)), Some("gemma-4-26b-a4b"));
        assert_eq!(picked(&mac(64)), Some("gemma-4-26b-a4b"));
        // A byte short of 16 GiB is not 16 GiB.
        assert_eq!(picked(&Machine { ram: 16 * GIB - 1, ..mac(0) }), Some("gemma-4-e2b"));
    }

    #[test]
    fn only_an_apple_silicon_mac_is_supported() {
        let intel = Machine { arm64: false, ..mac(64) };
        assert!(matches!(recommend(MODELS, &intel), Choice::Unsupported(r) if r.contains("Apple Silicon")));
        let other = Machine { macos: false, ..mac(64) };
        assert!(matches!(recommend(MODELS, &other), Choice::Unsupported(r) if r.contains("macOS")));
        assert_eq!(unsupported(&mac(8)), None);
    }

    #[test]
    fn this_machine_is_read() {
        let here = this();
        assert_eq!(here.macos, cfg!(target_os = "macos"));
        if here.macos {
            assert!(here.ram >= 4 * GIB, "{here:?}");
            // Not the other way: an x86_64 build under Rosetta is on Apple Silicon too.
            assert!(here.arm64 || !cfg!(target_arch = "aarch64"), "{here:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(free_disk(&dir.path().join("not/yet")).is_some_and(|b| b > 0));
    }
}
