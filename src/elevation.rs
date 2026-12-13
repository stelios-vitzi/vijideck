//! Starts programs through the Windows shell, which can ask for administrator
//! permission. Windows shows its own prompt; callers must only do this after an
//! explicit user action.
use std::{
    ffi::OsStr,
    os::windows::{
        ffi::OsStrExt,
        io::{FromRawHandle, OwnedHandle},
    },
    path::Path,
};

pub enum Failure {
    Cancelled,
    Other(String),
}

/// Starts this executable again as administrator. `parameters` must be built from
/// validated values: Windows receives it as one command line.
pub fn run_self(parameters: &str) -> Result<(), Failure> {
    launch(&current_exe()?, parameters, None, true).map(|_| ())
}

fn current_exe() -> Result<std::path::PathBuf, Failure> {
    std::env::current_exe().map_err(|error| Failure::Other(error.to_string()))
}

fn launch(
    file: &Path,
    parameters: &str,
    folder: Option<&Path>,
    elevated: bool,
) -> Result<Option<OwnedHandle>, Failure> {
    use windows_sys::Win32::{
        Foundation::{ERROR_CANCELLED, GetLastError},
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::{
            Shell::{
                SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
                ShellExecuteExW,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };
    let wide = |text: &OsStr| -> Vec<u16> { text.encode_wide().chain(Some(0)).collect() };
    let file = wide(file.as_os_str());
    let parameters = wide(OsStr::new(parameters));
    let folder = folder.map(|folder| wide(folder.as_os_str()));
    let verb = wide(OsStr::new("runas"));
    // SAFETY: All strings are NUL-terminated and outlive the call, COM is only
    // uninitialized when this function initialized it, and the returned process
    // handle is owned by nobody else.
    unsafe {
        let initialized = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0;
        let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS;
        if elevated {
            info.lpVerb = verb.as_ptr();
        }
        info.lpFile = file.as_ptr();
        info.lpParameters = parameters.as_ptr();
        info.lpDirectory = folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr());
        info.nShow = SW_SHOWNORMAL;
        let error = (ShellExecuteExW(&mut info) == 0).then(|| GetLastError());
        if initialized {
            CoUninitialize();
        }
        match error {
            None => {
                Ok((!info.hProcess.is_null()).then(|| OwnedHandle::from_raw_handle(info.hProcess)))
            }
            Some(ERROR_CANCELLED) => Err(Failure::Cancelled),
            Some(code) => Err(Failure::Other(
                std::io::Error::from_raw_os_error(code as i32).to_string(),
            )),
        }
    }
}

pub fn is_elevated() -> bool {
    // SAFETY: The function takes no arguments and only inspects the current token.
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}
