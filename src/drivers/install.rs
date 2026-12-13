//! Downloads and installs updates on Windows after the user confirmed them.
//!
//! Windows Update packages are installed by Windows itself, through an elevated copy
//! of this program that only accepts update identities. Maker packages are checked
//! before they run: ASUS publishes a SHA-256 for each file, and NVIDIA's installer
//! must carry NVIDIA's signature. BIOS files never get here.
use super::{Install, Outcome, Progress, Update, run};
use crate::elevation::{self, Failure};
use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const HELPER_ARGUMENT: &str = "--vijideck-install-updates";
const MAX_PACKAGE: u64 = 4 * 1024 * 1024 * 1024;
const RESTART: i32 = 3010;
/// Exit codes of [`INSTALL`] that are not Windows error codes.
const NOT_OFFERED: i32 = 10;
const BUSY: i32 = 11;
const RESTART_FIRST: i32 = 12;

// Nothing is interpolated: the identities arrive in an environment variable and are
// only compared with what Windows offers.
const INSTALL: &str = r#"
$ErrorActionPreference = 'Stop'
try {
    $wanted = $env:VIJIDECK_UPDATES -split ' '
    $session = New-Object -ComObject Microsoft.Update.Session
    $session.ClientApplicationID = 'VijiDeck'
    $searcher = $session.CreateUpdateSearcher()
    $searcher.Online = $true
    $updates = New-Object -ComObject Microsoft.Update.UpdateColl
    foreach ($update in $searcher.Search('IsInstalled=0 and IsHidden=0').Updates) {
        $key = '{0}:{1}' -f $update.Identity.UpdateID, $update.Identity.RevisionNumber
        if ($wanted -contains $key) {
            if (!$update.EulaAccepted) { $update.AcceptEula() }
            [void]$updates.Add($update)
        }
    }
    if ($updates.Count -eq 0) { exit 10 }
    $installer = $session.CreateUpdateInstaller()
    if ($installer.IsBusy) { exit 11 }
    if ($installer.RebootRequiredBeforeInstallation) { exit 12 }
    $downloader = $session.CreateUpdateDownloader()
    $downloader.Updates = $updates
    $result = $downloader.Download()
    if ($result.ResultCode -ne 2) {
        for ($i = 0; $i -lt $updates.Count; $i++) {
            $code = $result.GetUpdateResult($i).HResult
            if ($code -ne 0) { exit $code }
        }
        exit 1
    }
    $installer.Updates = $updates
    $result = $installer.Install()
    for ($i = 0; $i -lt $updates.Count; $i++) {
        $code = $result.GetUpdateResult($i).HResult
        if ($result.GetUpdateResult($i).ResultCode -ne 2 -and $code -ne 0) { exit $code }
    }
    if ($result.ResultCode -ne 2) { exit 1 }
    if ($result.RebootRequired) { exit 3010 }
    exit 0
} catch {
    $code = $_.Exception.HResult
    if ($_.Exception.InnerException) { $code = $_.Exception.InnerException.HResult }
    if ($code -eq 0) { $code = 1 }
    exit $code
}
"#;

/// An update identity as `GUID:revision`.
pub(super) fn valid_key(key: &str) -> bool {
    key.split_once(':').is_some_and(|(id, revision)| {
        id.len() == 36
            && id.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
            && revision.parse::<u32>().is_ok()
    })
}

/// Elevated side: `arguments` are the ones after [`HELPER_ARGUMENT`]. The exit code
/// is the whole answer.
pub fn run_helper(arguments: &[OsString]) -> i32 {
    let keys: Option<Vec<_>> = arguments
        .iter()
        .map(|key| key.to_str().filter(|key| valid_key(key)))
        .collect();
    let Some(keys) = keys.filter(|keys| !keys.is_empty()) else {
        return NOT_OFFERED;
    };
    let mut command = Command::new(system_tool(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            INSTALL,
        ])
        .env("VIJIDECK_UPDATES", keys.join(" "));
    run(command, 3 * 60 * 60)
        .ok()
        .and_then(|output| output.code)
        .unwrap_or(1)
}

fn system_tool(name: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
        .join("System32")
        .join(name)
}

/// Installs `updates` one after the other. A failure does not stop the others.
pub(super) fn install(updates: &[Update], progress: &Progress) -> Outcome {
    let mut outcome = Outcome::default();
    let mut keys = Vec::new();
    let mut setups = Vec::new();
    for update in updates {
        match &update.install {
            Some(Install::WindowsUpdate(key)) => keys.push(key.as_str()),
            Some(Install::Asus { url, sha256 }) => {
                setups.push((update, download_asus(update, url, sha256, progress)));
            }
            Some(Install::Nvidia { url }) => {
                setups.push((update, download_nvidia(update, url, progress)));
            }
            None => {}
        }
    }
    progress.installing();
    if !keys.is_empty() && !progress.cancelled() {
        progress.say("Windows is downloading and installing updates. This can take a while.");
        outcome.add("Windows Update", windows_update(&keys));
    }
    for (update, setup) in setups {
        let result = setup.and_then(|setup| {
            if progress.cancelled() {
                return Err("Cancelled.".into());
            }
            progress.say(&format!("Installing {}. {}", update.title, setup.hint));
            setup.run()
        });
        outcome.add(&update.title, result);
    }
    outcome
}

/// `Ok(true)` when Windows must restart to finish.
fn windows_update(keys: &[&str]) -> Result<bool, String> {
    if !keys.iter().all(|key| valid_key(key)) {
        return Err("Windows gave an update identity that could not be read.".into());
    }
    let code = elevation::run_self_and_wait(&format!("{HELPER_ARGUMENT} {}", keys.join(" ")))
        .map_err(Failure::text)?;
    result(code)
}

fn result(code: Option<i32>) -> Result<bool, String> {
    Err(match code {
        Some(0) => return Ok(false),
        Some(RESTART) => return Ok(true),
        Some(NOT_OFFERED) => "Windows no longer offers this update. Check again.".into(),
        Some(BUSY) => "Windows is already installing something. Try again later.".into(),
        Some(RESTART_FIRST) => "Restart Windows first, then try again.".into(),
        Some(code) if code < 0 => format!("Windows could not install it (0x{code:08X})."),
        _ => "The installation did not finish.".into(),
    })
}

/// A checked installer that is ready to run.
struct Setup {
    file: PathBuf,
    parameters: &'static str,
    hint: &'static str,
    /// ASUS's setup can leave a child running from its folder, so that folder stays
    /// until a later installation removes it.
    keep: bool,
    /// Stops other programs from replacing the file between the check and the start.
    _lock: fs::File,
    folder: Folder,
}

impl Setup {
    fn run(self) -> Result<bool, String> {
        let code = elevation::run_and_wait(
            self.file.as_os_str(),
            self.parameters,
            self.file.parent(),
            true,
        )
        .map_err(Failure::text)?;
        if self.keep {
            std::mem::forget(self.folder);
        }
        // Setup programs use their own codes, so the new check shows what changed.
        match code {
            Some(0) | None => Ok(false),
            Some(RESTART) => Ok(true),
            Some(code) => Err(format!(
                "Its setup ended with code {code}. It may need a restart, or it was closed early."
            )),
        }
    }
}

fn download_asus(
    update: &Update,
    url: &str,
    sha256: &str,
    progress: &Progress,
) -> Result<Setup, String> {
    let folder = Folder::new()?;
    let archive = folder.0.join("package.zip");
    download(&update.title, url, &archive, progress)?;
    if !crate::update::sha256(&archive)?.eq_ignore_ascii_case(sha256) {
        return Err("The download does not match the checksum that ASUS published.".into());
    }
    let contents = folder.0.join("package");
    fs::create_dir(&contents).map_err(|error| error.to_string())?;
    let mut tar = Command::new(system_tool("tar.exe"));
    tar.arg("-xf").arg(&archive).arg("-C").arg(&contents);
    let output = run(tar, 600)?;
    if output.code != Some(0) {
        return Err(format!("The package could not be opened. {}", output.error));
    }
    let _ = fs::remove_file(&archive);
    let file = contents.join("AsusSetup.exe");
    let lock = lock(&file).map_err(|_| "The package has no setup that VijiDeck knows.")?;
    signed_by(&file, "ASUSTeK COMPUTER INC.")?;
    Ok(Setup {
        file,
        parameters: "",
        hint: "Follow the ASUS setup window.",
        keep: true,
        _lock: lock,
        folder,
    })
}

fn download_nvidia(update: &Update, url: &str, progress: &Progress) -> Result<Setup, String> {
    let folder = Folder::new()?;
    let file = folder.0.join("nvidia-setup.exe");
    download(&update.title, url, &file, progress)?;
    let lock = lock(&file).map_err(|error| error.to_string())?;
    signed_by(&file, "NVIDIA Corporation")?;
    Ok(Setup {
        file,
        parameters: "-s -noreboot -noeula",
        hint: "The screen can flicker or go black for a moment.",
        keep: false,
        _lock: lock,
        folder,
    })
}

/// Opens a file so that others can read but not change or delete it.
fn lock(file: &Path) -> std::io::Result<fs::File> {
    const FILE_SHARE_READ: u32 = 1;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(file)
}

/// Requires a signature that Windows trusts, made by exactly this publisher.
fn signed_by(file: &Path, publisher: &str) -> Result<(), String> {
    let mut command = Command::new(system_tool(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            r#"$ErrorActionPreference = 'Stop'
            $signature = Get-AuthenticodeSignature -LiteralPath $env:VIJIDECK_FILE
            if ($signature.Status -ne 'Valid') { exit 1 }
            $signature.SignerCertificate.GetNameInfo('SimpleName', $false)"#,
        ])
        .env("VIJIDECK_FILE", file)
        // A PowerShell 7 parent would otherwise hide the module with this command.
        .env_remove("PSModulePath");
    let output = run(command, 180)?;
    if output.code == Some(0) && output.text.trim() == publisher {
        Ok(())
    } else {
        Err(format!(
            "The download is not signed by {publisher}, so it was not started."
        ))
    }
}

fn download(title: &str, url: &str, target: &Path, progress: &Progress) -> Result<(), String> {
    let failed = |error: String| format!("The download failed. {error}");
    progress.say(&format!("Downloading {title}…"));
    let body = crate::update::fetch(url, 2 * 60 * 60, "*/*").map_err(failed)?;
    let total = body.content_length();
    if total.is_some_and(|total| total > MAX_PACKAGE) {
        return Err("The download is larger than expected.".into());
    }
    let mut content = body.into_reader();
    let mut file = fs::File::create_new(target).map_err(|error| error.to_string())?;
    let mut buffer = vec![0; 256 * 1024];
    let mut size = 0;
    loop {
        if progress.cancelled() {
            return Err("Cancelled.".into());
        }
        let read = content
            .read(&mut buffer)
            .map_err(|error| failed(error.to_string()))?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > MAX_PACKAGE {
            return Err("The download is larger than expected.".into());
        }
        file.write_all(&buffer[..read])
            .map_err(|error| error.to_string())?;
        if let Some(total) = total.filter(|total| *total > 0) {
            progress.say(&format!("Downloading {title}… {}%", size * 100 / total));
        }
    }
    if total.is_some_and(|total| total != size) {
        return Err("The download stopped early. Try again.".into());
    }
    Ok(())
}

/// A private download folder, removed when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Result<Self, String> {
        let root = crate::storage::data_dir()
            .filter(|path| path.is_absolute())
            .ok_or("The user data directory is unavailable.")?
            .join("driver-updates");
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        remove_old(&root);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_nanos();
        let path = root.join(format!("{}-{nonce}", std::process::id()));
        fs::create_dir(&path).map_err(|error| error.to_string())?;
        Ok(Self(path))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Removes folders that an earlier installation kept or left behind.
fn remove_old(root: &Path) {
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .ok()
            .filter(fs::Metadata::is_dir)
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > DAY);
        if old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "0123abcd-0000-1111-2222-333344445555:200";

    #[test]
    fn the_helper_accepts_only_update_identities() {
        assert!(valid_key(KEY));
        for invalid in [
            "",
            "0123abcd-0000-1111-2222-333344445555",
            "0123abcd-0000-1111-2222-333344445555:-1",
            "0123abcd-0000-1111-2222-33334444555g:1",
            "0123abcd00000-1111-2222-333344445555:1",
            "0123abcd-0000-1111-2222-333344445555:1;calc",
        ] {
            assert!(!valid_key(invalid), "{invalid}");
            assert_eq!(run_helper(&[KEY.into(), invalid.into()]), NOT_OFFERED);
        }
        assert_eq!(run_helper(&[]), NOT_OFFERED);
    }

    #[test]
    fn explains_exit_codes() {
        assert_eq!(result(Some(0)), Ok(false));
        assert_eq!(result(Some(RESTART)), Ok(true));
        let error = result(Some(0x8024_0044_u32 as i32)).unwrap_err();
        assert!(error.contains("0x80240044"), "{error}");
        assert!(result(None).is_err() && result(Some(1)).is_err());
    }

    #[test]
    fn unsigned_or_foreign_files_are_refused() {
        let folder = Folder::new().unwrap();
        let file = folder.0.join("setup.exe");
        fs::write(&file, b"MZ not a program").unwrap();
        assert!(signed_by(&file, "NVIDIA Corporation").is_err());
        let windows = system_tool(r"WindowsPowerShell\v1.0\powershell.exe");
        assert!(signed_by(&windows, "NVIDIA Corporation").is_err());
        assert_eq!(signed_by(&windows, "Microsoft Windows"), Ok(()));
    }

    #[test]
    fn a_locked_installer_cannot_be_replaced() {
        let folder = Folder::new().unwrap();
        let file = folder.0.join("setup.exe");
        fs::write(&file, b"checked").unwrap();
        let lock = lock(&file).unwrap();
        assert!(fs::write(&file, b"replaced").is_err());
        assert!(fs::remove_file(&file).is_err());
        drop(lock);
        let path = folder.0.clone();
        drop(folder);
        assert!(!path.exists());
    }

    /// Asks Windows for an update that does not exist, so nothing can be installed:
    /// `cargo test an_unknown_update -- --ignored`.
    #[test]
    #[ignore = "uses the internet"]
    fn an_unknown_update_is_reported() {
        assert_eq!(run_helper(&[KEY.into()]), NOT_OFFERED);
    }

    /// Downloads and checks what is offered for this computer, and runs nothing:
    /// `cargo test downloads_real_packages -- --ignored --nocapture`.
    #[test]
    #[ignore = "downloads up to a few gigabytes"]
    fn downloads_real_packages() {
        let report = super::super::check(&super::super::inventory().unwrap());
        let progress = Progress::default();
        for update in &report.updates {
            let setup = match &update.install {
                Some(Install::Asus { url, sha256 }) => {
                    download_asus(update, url, sha256, &progress)
                }
                Some(Install::Nvidia { url }) => download_nvidia(update, url, &progress),
                other => {
                    println!("{}: {other:?}", update.title);
                    continue;
                }
            };
            let setup = setup.unwrap_or_else(|error| panic!("{}: {error}", update.title));
            println!("{}: {} is ready", update.title, setup.file.display());
        }
    }
}
