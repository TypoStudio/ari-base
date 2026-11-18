//! The two Windows calls behind the VC++ runtime install (IST-86-5). Standard library and the
//! `windows` crate only, so this file can be type-checked for Windows on its own.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_ELEVATION_REQUIRED, HANDLE, HWND, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_SIMPLE_DISPLAY_TYPE};
use windows::Win32::Security::WinTrust::{
    WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CHOICE_FILE,
    WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
    WTD_UI_NONE,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const FILE_SHARE_READ: u32 = 0x1;

/// The installer, held open so that nothing can write to it until it has been launched.
pub struct LockedFile(#[allow(dead_code)] File);

pub enum ElevatedError {
    Declined,
    NotAdmin,
    Other(String),
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// Checks the Authenticode signature and that its signer is `expected`, and keeps the file locked.
/// The message says why it was refused.
pub fn verify_signed_by(path: &Path, expected: &str) -> Result<LockedFile, String> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|e| format!("cannot open the installer: {e}"))?;
    let wide_path = wide(path.as_os_str());
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide_path.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file_info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let no_ui = HWND(INVALID_HANDLE_VALUE.0);
    // SAFETY: `data`, `file_info` and `wide_path` outlive the call and the closing call below, and the
    // state handle the first call fills in is only read before that closing call releases it.
    let result = unsafe {
        let status = WinVerifyTrust(no_ui, &mut action, &mut data as *mut _ as *mut _);
        let result = if status != 0 {
            Err(format!("the signature does not verify (0x{:08X})", status as u32))
        } else {
            signer_name(data.hWVTStateData).and_then(|name| {
                if name == expected {
                    Ok(())
                } else {
                    Err(format!("signed by \"{name}\""))
                }
            })
        };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        let _ = WinVerifyTrust(no_ui, &mut action, &mut data as *mut _ as *mut _);
        result
    };
    result.map(|()| LockedFile(file))
}

/// SAFETY: `state` must be the live state handle of a successful `WTD_STATEACTION_VERIFY`.
unsafe fn signer_name(state: HANDLE) -> Result<String, String> {
    const UNREADABLE: &str = "the signer could not be read";
    let provider = unsafe { WTHelperProvDataFromStateData(state) };
    if provider.is_null() {
        return Err(UNREADABLE.to_string());
    }
    let signer = unsafe { WTHelperGetProvSignerFromChain(provider, 0, false, 0) };
    if signer.is_null() {
        return Err(UNREADABLE.to_string());
    }
    let cert = unsafe { WTHelperGetProvCertFromChain(signer, 0) };
    if cert.is_null() || unsafe { (*cert).pCert }.is_null() {
        return Err(UNREADABLE.to_string());
    }
    let context = unsafe { (*cert).pCert };
    let mut buffer = [0u16; 256];
    let written = unsafe { CertGetNameStringW(context, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buffer)) } as usize;
    if written <= 1 {
        return Err(UNREADABLE.to_string());
    }
    Ok(String::from_utf16_lossy(&buffer[..written - 1]))
}

/// Runs `path` through the UAC prompt and waits for it. The exit code.
pub fn run_elevated(path: &Path, args: &str) -> Result<u32, ElevatedError> {
    // SAFETY: balanced on this thread by the `CoUninitialize` below when it succeeded.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let result = launch_and_wait(path, args);
    if com.is_ok() {
        // SAFETY: pairs with the successful `CoInitializeEx` above.
        unsafe { CoUninitialize() };
    }
    result
}

fn launch_and_wait(path: &Path, args: &str) -> Result<u32, ElevatedError> {
    let verb = wide(OsStr::new("runas"));
    let file = wide(path.as_os_str());
    let parameters = wide(OsStr::new(args));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; `info` is a correctly sized, initialised structure.
    if let Err(error) = unsafe { ShellExecuteExW(&mut info) } {
        let code = error.code();
        return Err(if code == HRESULT::from_win32(ERROR_CANCELLED.0) {
            ElevatedError::Declined
        } else if code == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) || code == HRESULT::from_win32(ERROR_ELEVATION_REQUIRED.0) {
            ElevatedError::NotAdmin
        } else {
            ElevatedError::Other(error.message())
        });
    }
    let process = info.hProcess;
    if process.is_invalid() {
        return Err(ElevatedError::Other("the installer did not start".to_string()));
    }
    let mut code = 0u32;
    // SAFETY: `process` is the handle `SEE_MASK_NOCLOSEPROCESS` returned, closed exactly once here.
    let waited = unsafe { WaitForSingleObject(process, INFINITE) };
    let read = unsafe { GetExitCodeProcess(process, &mut code) };
    let _ = unsafe { CloseHandle(process) };
    if waited != WAIT_OBJECT_0 {
        return Err(ElevatedError::Other("waiting for the installer failed".to_string()));
    }
    read.map_err(|e| ElevatedError::Other(e.message()))?;
    Ok(code)
}
