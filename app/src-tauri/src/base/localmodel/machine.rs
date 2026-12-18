//! Whether this computer can run the built-in model, and which model to recommend.
//!
//! The engine is a macOS arm64 build or a Windows x64 one (`catalog::ENGINE`), so any other computer
//! is "not supported". The model recommended is the largest that fits in RAM.

use std::path::Path;

use super::catalog::Model;

/// This computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Machine {
    pub macos: bool,
    /// Apple Silicon.
    pub arm64: bool,
    pub windows: bool,
    /// A Windows build for x64, the one the Windows engine is pinned for.
    pub x64: bool,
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
    if machine.windows {
        (!machine.x64).then_some("내장 모델은 Windows 에서는 x64 PC 에서만 쓸 수 있습니다.")
    } else if !machine.macos {
        Some("내장 모델은 macOS 와 Windows 에서만 쓸 수 있습니다.")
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

/// Under this, the app's instructions and tool definitions do not leave a turn room: a found model
/// whose own context is smaller is not offered, nor a hub one.
pub const MIN_CONTEXT: u64 = 4096;

/// The contexts a GGUF that is not in the catalog is tried at, largest first.
const FIT_CONTEXTS: [u64; 2] = [16384, 8192];

/// The context a GGUF of `file_bytes` that is not in the catalog (a found or hub model) runs with on
/// a computer of `ram_bytes`: the first of [`FIT_CONTEXTS`] — capped at the model's own
/// `context_length` when it is known — at which the file, its KV cache (0.08 GiB per 1024 tokens)
/// and 1.5 GiB for the rest come to at most 70 % of RAM. `None` when none does. Integer arithmetic,
/// everything times 100: `100·S + C·8 MiB + 150 GiB ≤ 70·RAM`. Catalog entries keep their `min_ram`
/// and `ctx_size`.
pub fn fit_ctx(file_bytes: u64, ram_bytes: u64, model_ctx: Option<u64>) -> Option<u32> {
    let budget = 70 * ram_bytes as u128;
    FIT_CONTEXTS
        .into_iter()
        .map(|c| model_ctx.filter(|m| *m > 0).map_or(c, |m| c.min(m)))
        .find(|&c| 100 * file_bytes as u128 + c as u128 * (8 << 20) + 150 * (1u128 << 30) <= budget)
        .map(|c| c as u32)
}

/// The contexts a model is run at, over the one it was added with, when RAM allows: an app that
/// gives the model many tools and long instructions (Ari Deck's maker) fills 16K in a few calls.
const RUN_CONTEXTS: [u64; 2] = [65536, 32768];

/// The context a model of `file_bytes`, added at `added` (its catalog `ctx_size` or [`fit_ctx`]'s
/// pick), is run at on a computer of `ram_bytes`: the first of [`RUN_CONTEXTS`] within the model's
/// own `context_length` that fits by the rule of [`fit_ctx`] — with the KV cache counted as f16, so
/// the 8-bit cache the server asks for leaves more room — else `added`. A model whose own context
/// is not known keeps `added`: run past what it was trained on, a model loses track.
pub fn run_ctx(file_bytes: u64, ram_bytes: u64, added: u32, model_ctx: Option<u64>) -> u32 {
    let Some(own) = model_ctx.filter(|c| *c > 0) else { return added };
    let budget = 70 * ram_bytes as u128;
    RUN_CONTEXTS
        .into_iter()
        .filter(|c| *c <= own && *c > added as u64)
        .find(|&c| 100 * file_bytes as u128 + c as u128 * (8 << 20) + 150 * (1u128 << 30) <= budget)
        .map_or(added, |c| c as u32)
}

/// What a model of `file_bytes` run at a context of `ctx` takes of RAM, by the rule of [`fit_ctx`]:
/// the file and its KV cache.
pub fn need(file_bytes: u64, ctx: u32) -> u64 {
    file_bytes.saturating_add(ctx as u64 * (8 << 20) / 100)
}

/// What the models running at once may take together on a computer of `ram_bytes`: 70 % of RAM —
/// 75 % from 36 GiB, about what Metal lets the GPU hold on such a Mac — less 1.5 GiB for the rest,
/// as in [`fit_ctx`].
pub fn budget(ram_bytes: u64) -> u64 {
    let share = if ram_bytes >= 36 << 30 { 75 } else { 70 };
    (ram_bytes / 100 * share).saturating_sub(3 << 29)
}

/// This computer.
#[cfg(not(windows))]
pub fn this() -> Machine {
    Machine {
        macos: cfg!(target_os = "macos"),
        arm64: sysctl("hw.optional.arm64") == Some(1),
        windows: false,
        x64: false,
        ram: sysctl("hw.memsize").unwrap_or(0),
    }
}

/// This computer. `x64` is this build's: the engine is pinned for the build, and an x64 build that
/// runs emulated on an Arm PC runs an emulated x64 engine as well.
#[cfg(windows)]
pub fn this() -> Machine {
    Machine { macos: false, arm64: false, windows: true, x64: cfg!(target_arch = "x86_64"), ram: super::win::installed_ram() }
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

#[cfg(not(any(target_os = "macos", windows)))]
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

#[cfg(windows)]
pub fn free_disk(path: &Path) -> Option<u64> {
    super::win::free_disk(path)
}

#[cfg(not(any(unix, windows)))]
pub fn free_disk(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::localmodel::catalog::MODELS;

    const GIB: u64 = 1 << 30;

    fn mac(ram_gib: u64) -> Machine {
        Machine { macos: true, arm64: true, windows: false, x64: false, ram: ram_gib * GIB }
    }

    fn pc(ram_gib: u64) -> Machine {
        Machine { macos: false, arm64: false, windows: true, x64: true, ram: ram_gib * GIB }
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
    fn only_an_apple_silicon_mac_and_an_x64_pc_are_supported() {
        let intel = Machine { arm64: false, ..mac(64) };
        assert!(matches!(recommend(MODELS, &intel), Choice::Unsupported(r) if r.contains("Apple Silicon")));
        let other = Machine { macos: false, ..mac(64) };
        assert!(matches!(recommend(MODELS, &other), Choice::Unsupported(r) if r.contains("macOS")));
        assert_eq!(unsupported(&mac(8)), None);
        assert_eq!(unsupported(&pc(8)), None);
        assert_eq!(picked(&pc(16)), Some("gemma-4-e4b"));
        let arm = Machine { x64: false, ..pc(64) };
        assert!(matches!(recommend(MODELS, &arm), Choice::Unsupported(r) if r.contains("x64")));
    }

    /// At 16 GiB: `100·S + 16384·8 MiB + 150 GiB ≤ 70·16 GiB` holds up to S = 842 GiB / 100, and at
    /// 8192 up to 906 GiB / 100; a byte more falls to the next context, and then to none.
    #[test]
    fn a_file_fits_at_the_largest_context_its_size_leaves_room_for() {
        let ram = 16 * GIB;
        let at_16k = 842 * GIB / 100;
        let at_8k = 906 * GIB / 100;
        assert_eq!(fit_ctx(at_16k, ram, None), Some(16384));
        assert_eq!(fit_ctx(at_16k + 1, ram, None), Some(8192));
        assert_eq!(fit_ctx(at_8k, ram, None), Some(8192));
        assert_eq!(fit_ctx(at_8k + 1, ram, None), None);
        assert_eq!(fit_ctx(GIB, ram, Some(4096)), Some(4096), "capped at the model's own context");
        assert_eq!(fit_ctx(GIB, ram, Some(0)), Some(16384), "a context of 0 is no context");
        assert_eq!(fit_ctx(at_8k, ram, Some(10000)), Some(8192), "the cap applies to every try");
        assert_eq!(fit_ctx(u64::MAX, u64::MAX, None), None, "no overflow");
        assert_eq!(fit_ctx(GIB, u64::MAX, Some(u64::MAX)), Some(16384));
        assert_eq!(fit_ctx(1, 0, None), None);
    }

    #[test]
    fn a_model_runs_at_a_larger_context_when_ram_and_its_own_context_allow() {
        let e4b = 5_154_941_280;
        let b26 = 14_439_363_584;
        assert_eq!(run_ctx(e4b, 16 * GIB, 16384, Some(131072)), 32768, "16 GiB: 32K, not 64K");
        assert_eq!(run_ctx(e4b, 32 * GIB, 16384, Some(131072)), 65536);
        assert_eq!(run_ctx(b26, 32 * GIB, 16384, Some(262144)), 65536);
        assert_eq!(run_ctx(b26, 24 * GIB, 16384, Some(262144)), 16384, "no room: as added");
        assert_eq!(run_ctx(e4b, 64 * GIB, 16384, Some(40960)), 32768, "never past the model's own");
        assert_eq!(run_ctx(e4b, 64 * GIB, 16384, Some(16384)), 16384);
        assert_eq!(run_ctx(e4b, 64 * GIB, 16384, None), 16384, "unknown: as added");
        assert_eq!(run_ctx(e4b, 64 * GIB, 8192, Some(0)), 8192);
        assert_eq!(run_ctx(u64::MAX, u64::MAX, 8192, Some(u64::MAX)), 8192, "no overflow");
        assert_eq!(run_ctx(GIB, u64::MAX, 8192, Some(u64::MAX)), 65536);
    }

    /// A model that fits alone fits the budget alone, by the same rule.
    #[test]
    fn what_fits_alone_fits_the_budget_for_models_at_once() {
        let ram = 48 * GIB;
        for bytes in [GIB, 14 * GIB, 20 * GIB, 30 * GIB] {
            if let Some(ctx) = fit_ctx(bytes, ram, None) {
                assert!(need(bytes, ctx) <= budget(ram), "{bytes}");
            }
        }
        // Gemma 4 26B (13.4 GiB) and an Ollama 27B in MLX form (16.9 GiB), both at 16384.
        let (gemma, qwen) = (need(14_439_363_584, 16384), need(18_175_000_000, 16384));
        assert!(gemma + qwen <= budget(48 * GIB), "both at once at 48 GiB");
        assert!(gemma + qwen > budget(32 * GIB), "not at 32 GiB");
        assert_eq!((budget(0), need(u64::MAX, 16384)), (0, u64::MAX), "no overflow");
    }

    #[test]
    fn this_machine_is_read() {
        let here = this();
        assert_eq!(here.macos, cfg!(target_os = "macos"));
        assert_eq!(here.windows, cfg!(windows));
        if here.windows {
            assert!(here.ram >= 4 * GIB, "{here:?}");
        }
        if here.macos {
            assert!(here.ram >= 4 * GIB, "{here:?}");
            // Not the other way: an x86_64 build under Rosetta is on Apple Silicon too.
            assert!(here.arm64 || !cfg!(target_arch = "aarch64"), "{here:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(free_disk(&dir.path().join("not/yet")).is_some_and(|b| b > 0));
    }
}
