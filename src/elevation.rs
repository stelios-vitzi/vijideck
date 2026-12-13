//! Starts programs through the Windows shell, which can ask for administrator
//! permission. Windows shows its own prompt; callers must only do this after an
//! explicit user action.
use std::{
    ffi::OsStr,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};

pub enum Failure {
    Cancelled,
    Other(String),
}

impl Failure {
    pub fn text(self) -> String {
        match self {
            Self::Cancelled => "Administrator permission was not given.".into(),
            Self::Other(error) => error,
        }
    }
}

/// Starts this executable again as administrator. `parameters` must be built from
/// validated values: Windows receives it as one command line.
pub fn run_self(parameters: &str) -> Result<(), Failure> {
    launch(&current_exe()?, parameters, None, true).map(|_| ())
}

/// Like [`run_self`], but waits and returns the exit code.
pub fn run_self_and_wait(parameters: &str) -> Result<Option<i32>, Failure> {
    run_and_wait(current_exe()?.as_os_str(), parameters, None, true)
}

/// Starts a program and waits for it. Returns its exit code, or `None` when Windows
/// handed the request to a program that was already running. Without `elevated` the
/// program's own manifest decides whether Windows asks for permission.
pub fn run_and_wait(
    file: &OsStr,
    parameters: &str,
    folder: Option<&Path>,
    elevated: bool,
) -> Result<Option<i32>, Failure> {
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, INFINITE, WaitForSingleObject,
    };
    let Some(process) = launch(Path::new(file), parameters, folder, elevated)? else {
        return Ok(None);
    };
    let mut code = 0;
    // SAFETY: The handle stays owned for both calls, and `code` is a live local.
    let read = unsafe {
        WaitForSingleObject(process.as_raw_handle(), INFINITE);
        GetExitCodeProcess(process.as_raw_handle(), &mut code)
    };
    Ok((read != 0).then_some(code as i32))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_a_program_and_returns_its_exit_code() {
        let run = |file: &str, parameters: &str| {
            run_and_wait(OsStr::new(file), parameters, None, false).map_err(Failure::text)
        };
        assert_eq!(run("cmd.exe", "/c exit 7"), Ok(Some(7)));
        assert!(run(r"C:\vijideck-missing\none.exe", "").is_err());
    }
}
