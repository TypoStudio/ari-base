//! What the module asks of Windows itself: the computer's memory and free disk, a Job Object to hold
//! the engine, which process listens on a loopback port, and which file a process runs.

use std::net::Ipv4Addr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::RawHandle;
use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_UILIMIT,
};
use windows::Win32::System::SystemInformation::{GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

/// Every `JOB_OBJECT_UILIMIT_*`: no clipboard, desktop, display or system settings, global atoms,
/// window handles from outside the job, or logging off.
const UILIMIT_ALL: u32 = 0x1ff;
const AF_INET: u32 = 2;

/// The RAM installed, in bytes, as a Mac's `hw.memsize` counts it: what the board holds, not the
/// part left after the firmware and the GPU took theirs (an "8 GB" laptop reports 7.8 GiB usable).
/// The usable total when the firmware does not say.
pub fn installed_ram() -> u64 {
    let mut kib = 0u64;
    // SAFETY: `kib` is a writable u64.
    if unsafe { GetPhysicallyInstalledSystemMemory(&mut kib) }.is_ok() && kib > 0 {
        return kib.saturating_mul(1024);
    }
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `status` is the struct, with its length set.
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
        status.ullTotalPhys
    } else {
        0
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// The bytes this user may still write on the volume of `path` (or of its nearest existing parent).
pub fn free_disk(path: &Path) -> Option<u64> {
    let at = path.ancestors().find(|p| p.exists())?;
    let name = wide(at);
    let mut free = 0u64;
    // SAFETY: `name` ends in a NUL and `free` is a writable u64.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(name.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// A Job Object holding the engine: it is ended with the job — by [`Job::terminate`], or when the
/// app's handle closes because the app ended in any way — it may start no other process, it dies
/// on an unhandled exception instead of waiting on an error dialog, and it may not touch the
/// clipboard, the desktop or other programs' windows.
pub struct Job(HANDLE);

// SAFETY: a job handle is a kernel handle, usable from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    pub fn new() -> Result<Job, String> {
        let fail = |e: windows::core::Error| format!("작업 개체를 만들지 못했습니다: {e}");
        // SAFETY: no attributes and no name.
        let job = Job(unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(fail)?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: JOB_OBJECT_UILIMIT(UILIMIT_ALL) };
        // SAFETY: each pointer is to the struct its class names, with that struct's size.
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
            .map_err(fail)?;
            SetInformationJobObject(
                job.0,
                JobObjectBasicUIRestrictions,
                (&ui as *const JOBOBJECT_BASIC_UI_RESTRICTIONS).cast(),
                std::mem::size_of_val(&ui) as u32,
            )
            .map_err(fail)?;
        }
        Ok(job)
    }

    /// Puts the process of `handle` (a child's handle, open for as long as this call) in the job.
    pub fn assign(&self, handle: RawHandle) -> Result<(), String> {
        // SAFETY: `handle` is a live process handle the caller owns.
        unsafe { AssignProcessToJobObject(self.0, HANDLE(handle)) }.map_err(|e| format!("서버를 작업 개체에 넣지 못했습니다: {e}"))
    }

    /// Ends every process in the job.
    pub fn terminate(&self) {
        // SAFETY: the handle is the job's, open until drop.
        let _ = unsafe { TerminateJobObject(self.0, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle is the job's and closed once. With KILL_ON_JOB_CLOSE this ends what
        // is still in it.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The pid of every IPv4 TCP listener on `port`, with the address it is bound to.
pub fn listeners(port: u16) -> Option<Vec<(Ipv4Addr, u32)>> {
    let mut size = 0u32;
    // SAFETY: the first call only reports the size needed.
    unsafe { GetExtendedTcpTable(None, &mut size, false, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0) };
    for _ in 0..4 {
        // u32 words, so the table is aligned for its rows.
        let mut buf = vec![0u32; (size as usize).div_ceil(4) + 1];
        let mut len = (buf.len() * 4) as u32;
        // SAFETY: `buf` is `len` writable bytes.
        let rc = unsafe { GetExtendedTcpTable(Some(buf.as_mut_ptr().cast()), &mut len, false, AF_INET, TCP_TABLE_OWNER_PID_LISTENER, 0) };
        if rc == 122 {
            // ERROR_INSUFFICIENT_BUFFER: a listener came meanwhile.
            size = len;
            continue;
        }
        if rc != 0 {
            return None;
        }
        let count = buf[0] as usize;
        let rows_bytes = (buf.len() - 1) * 4;
        if count * std::mem::size_of::<MIB_TCPROW_OWNER_PID>() > rows_bytes {
            return None;
        }
        // SAFETY: the table is `dwNumEntries` then that many rows, which fit in `buf` (checked).
        let rows = unsafe { std::slice::from_raw_parts(buf.as_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(), count) };
        return Some(
            rows.iter()
                .filter(|r| u16::from_be((r.dwLocalPort & 0xffff) as u16) == port)
                .map(|r| (Ipv4Addr::from(r.dwLocalAddr.to_ne_bytes()), r.dwOwningPid))
                .collect(),
        );
    }
    None
}

/// The file `pid` is running.
pub fn executable_of(pid: u32) -> Option<PathBuf> {
    // SAFETY: a query-only handle, closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is `len` writable u16s.
    let named = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    // SAFETY: opened above, closed once.
    let _ = unsafe { CloseHandle(process) };
    named.ok()?;
    Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize])))
}

/// `path` without the `\\?\` prefix `canonicalize` puts on a drive path, for a program that reads
/// its arguments as ordinary paths. A UNC path (`\\?\UNC\…`) is left as it is.
pub fn plain(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") && rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computer_is_read() {
        assert!(installed_ram() >= 1 << 30);
        let dir = tempfile::tempdir().unwrap();
        assert!(free_disk(&dir.path().join("not/yet")).is_some_and(|b| b > 0));
        let me = executable_of(std::process::id()).unwrap();
        assert_eq!(me.canonicalize().unwrap(), std::env::current_exe().unwrap().canonicalize().unwrap());
    }

    #[test]
    fn a_listener_is_found_with_its_pid() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert_eq!(listeners(port), Some(vec![(Ipv4Addr::LOCALHOST, std::process::id())]));
        drop(listener);
        assert_eq!(listeners(port), Some(vec![]));
    }

    #[test]
    fn a_drive_path_loses_its_verbatim_prefix_and_nothing_else_does() {
        assert_eq!(plain(Path::new(r"\\?\C:\Users\a\m.gguf")), PathBuf::from(r"C:\Users\a\m.gguf"));
        assert_eq!(plain(Path::new(r"\\?\UNC\srv\share\m.gguf")), PathBuf::from(r"\\?\UNC\srv\share\m.gguf"));
        assert_eq!(plain(Path::new(r"C:\m.gguf")), PathBuf::from(r"C:\m.gguf"));
    }

    #[test]
    fn a_job_ends_its_process() {
        let job = Job::new().unwrap();
        let mut child = std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        use std::os::windows::io::AsRawHandle;
        job.assign(child.as_raw_handle()).unwrap();
        job.terminate();
        assert!(!child.wait().unwrap().success());
    }
}
