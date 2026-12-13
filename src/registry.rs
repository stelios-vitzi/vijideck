//! Registry entries that point to files which no longer exist.
//!
//! Only the places in [`AREAS`] are read or changed. Every removal is written to a
//! `.reg` backup first, and removes exactly what the backup holds.
use crate::{
    command::{self, Limits},
    elevation::{self, Failure},
};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_DATA},
    Storage::FileSystem::{DELETE, FILE_SHARE_READ},
    System::Registry::{KEY_READ, KEY_SET_VALUE, REG_LINK},
};

pub(crate) mod native;
mod target;
pub use native::Hive;
use native::Key;
use target::State;

pub const HELPER_ARGUMENT: &str = "--vijideck-registry";
const DONE: i32 = 0;
const INVALID: i32 = -1;
const IMPORT_FAILED: i32 = -2;

const HEADER: &str = "Windows Registry Editor Version 5.00";
const LINE: &str = "\r\n";
/// Separates the entries of a backup. Entries never contain it.
const GAP: &str = "\r\n\r\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Uninstall,
    Startup,
    AppPaths,
    OpenWith,
    SharedFiles,
    MuiCache,
    Com,
}

impl Category {
    pub const ALL: [Self; 7] = [
        Self::Uninstall,
        Self::Startup,
        Self::AppPaths,
        Self::OpenWith,
        Self::SharedFiles,
        Self::MuiCache,
        Self::Com,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Uninstall => "Uninstall entries",
            Self::Startup => "Startup entries",
            Self::AppPaths => "App paths",
            Self::OpenWith => "Open with programs",
            Self::SharedFiles => "Shared files",
            Self::MuiCache => "Remembered app names",
            Self::Com => "COM components",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Uninstall => "Apps still listed although their uninstaller is gone",
            Self::Startup => "Deleted programs that Windows tries to start at sign-in",
            Self::AppPaths => "Short names for the Run box that open nothing",
            Self::OpenWith => "Deleted programs still registered to open files",
            Self::SharedFiles => "Usage counts of deleted files",
            Self::MuiCache => "Names that Windows saved for deleted programs",
            Self::Com => "Building blocks of apps. Check these yourself",
        }
    }

    /// Selected without the user's choice, unless the entry has a caution.
    fn safe(self) -> bool {
        self != Self::Com
    }
}

#[derive(Clone, Copy)]
struct Area {
    category: Category,
    hive: Hive,
    path: &'static str,
}

const fn user(category: Category, path: &'static str) -> Area {
    Area {
        category,
        hive: Hive::User,
        path,
    }
}

const fn machine(category: Category, path: &'static str) -> Area {
    Area {
        category,
        hive: Hive::Machine,
        path,
    }
}

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const UNINSTALL_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";
const RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const RUN_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APP_PATHS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths";
const APPLICATIONS: &str = r"SOFTWARE\Classes\Applications";
const SHARED: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\SharedDLLs";
const SHARED_32: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\SharedDLLs";
const MUI_CACHE: &str =
    r"SOFTWARE\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache";
const CLSID: &str = r"SOFTWARE\Classes\CLSID";
const CLSID_32: &str = r"SOFTWARE\Classes\WOW6432Node\CLSID";

const AREAS: [Area; 17] = [
    user(Category::Uninstall, UNINSTALL),
    machine(Category::Uninstall, UNINSTALL),
    machine(Category::Uninstall, UNINSTALL_32),
    user(Category::Startup, RUN),
    machine(Category::Startup, RUN),
    machine(Category::Startup, RUN_32),
    user(Category::AppPaths, APP_PATHS),
    machine(Category::AppPaths, APP_PATHS),
    user(Category::OpenWith, APPLICATIONS),
    machine(Category::OpenWith, APPLICATIONS),
    machine(Category::SharedFiles, SHARED),
    machine(Category::SharedFiles, SHARED_32),
    user(Category::MuiCache, MUI_CACHE),
    user(Category::Com, CLSID),
    user(Category::Com, CLSID_32),
    machine(Category::Com, CLSID),
    machine(Category::Com, CLSID_32),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub category: Category,
    pub hive: Hive,
    key: String,
    /// The one value to remove, or the whole key when `None`.
    value: Option<String>,
    pub name: String,
    /// The file that no longer exists.
    pub file: String,
    /// Why this may still be in use.
    pub caution: Option<String>,
    /// The entry as it goes into the backup.
    export: String,
}

impl Finding {
    pub fn location(&self) -> String {
        let key = format!(r"{}\{}", self.hive.name(), self.key);
        match &self.value {
            Some(value) => format!("{key} → {value}"),
            None => key,
        }
    }

    pub fn likely(&self) -> bool {
        self.category.safe() && self.caution.is_none()
    }

    fn read(&self) -> Result<String, u32> {
        match &self.value {
            Some(value) => export_value(self.hive, &self.key, value),
            None => export_key(self.hive, &self.key),
        }
    }

    /// Removes the entry if it still is what was backed up. Returns a Windows error
    /// code.
    fn remove(&self) -> u32 {
        match self.read() {
            Ok(current) if current == self.export => {}
            Ok(_) => return ERROR_INVALID_DATA,
            Err(error) => return error,
        }
        match &self.value {
            Some(value) => native::delete_value(self.hive, &self.key, value),
            // Find out about protected parts before deleting the others.
            None => match deletable(self.hive, &self.key) {
                Ok(()) => native::delete_key(self.hive, &self.key),
                Err(error) => error,
            },
        }
    }

    #[cfg(any(test, feature = "ui-preview"))]
    pub fn preview(category: Category, hive: Hive, name: &str, caution: Option<&str>) -> Self {
        Self {
            category,
            hive,
            key: format!(r"SOFTWARE\Example\{category:?}\{name}"),
            value: None,
            name: name.into(),
            file: format!(r"C:\Program Files\{name}\app.exe"),
            caution: caution.map(Into::into),
            export: String::new(),
        }
    }
}

/// What one removal saved: a file for each hive.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    /// When it was made, which is also the start of the file names.
    pub name: String,
    pub entries: usize,
    pub files: Vec<(Hive, PathBuf)>,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub findings: Vec<Finding>,
    /// Newest first.
    pub backups: Vec<Backup>,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub removed: usize,
    pub failures: Vec<String>,
}

pub fn scan() -> Result<Scan, String> {
    let mut findings = find(&AREAS);
    findings.sort_by_cached_key(|finding| (finding.name.to_lowercase(), finding.location()));
    Ok(Scan {
        findings,
        backups: backups(&backup_folder()?),
    })
}

fn find(areas: &[Area]) -> Vec<Finding> {
    areas.iter().flat_map(find_in).collect()
}

/// Entries that cannot be read, or could not be backed up, are left out.
fn find_in(area: &Area) -> Vec<Finding> {
    let Ok(root) = Key::open(area.hive, area.path, KEY_READ) else {
        return Vec::new();
    };
    let finding = |key: String, value: Option<String>, name: String, file: String, caution| {
        let mut finding = Finding {
            category: area.category,
            hive: area.hive,
            key,
            value,
            name,
            file,
            caution,
            export: String::new(),
        };
        finding.export = finding.read().ok()?;
        Some(finding)
    };
    let by_value = matches!(
        area.category,
        Category::Startup | Category::SharedFiles | Category::MuiCache
    );
    if by_value {
        let values = root.values().unwrap_or_default().into_iter();
        return values
            .filter(|value| !value.name.is_empty())
            .filter_map(|value| {
                let (name, file) = match area.category {
                    Category::Startup => {
                        let file = target::missing_program(&value.text()?)?;
                        (value.name.clone(), file)
                    }
                    Category::MuiCache => {
                        let file = [".FriendlyAppName", ".ApplicationCompany"]
                            .iter()
                            .find_map(|end| value.name.strip_suffix(end))?;
                        (file_name(file), gone(file)?)
                    }
                    _ => (file_name(&value.name), gone(&value.name)?),
                };
                finding(area.path.into(), Some(value.name), name, file, None)
            })
            .collect();
    }
    let subkeys = root.subkeys().unwrap_or_default().into_iter();
    subkeys
        .filter_map(|subkey| {
            let key = format!(r"{}\{subkey}", area.path);
            let (name, file, caution) = match area.category {
                Category::Uninstall => uninstall(area.hive, &key)?,
                Category::AppPaths => {
                    let program = default_text(area.hive, &key)?;
                    (None, target::missing_program(&program)?, None)
                }
                Category::OpenWith => (None, open_with(area.hive, &key)?, None),
                _ => {
                    let file = component(area.hive, &key)?;
                    (default_text(area.hive, &key), file, None)
                }
            };
            let name = name.filter(|name| !name.trim().is_empty());
            finding(key, None, name.unwrap_or(subkey), file, caution)
        })
        .collect()
}

fn gone(path: &str) -> Option<String> {
    (target::state(path) == State::Gone).then(|| path.trim_matches('"').to_owned())
}

fn uninstall(hive: Hive, key: &str) -> Option<(Option<String>, String, Option<String>)> {
    let values = Key::open(hive, key, KEY_READ).ok()?.values().ok()?;
    let value = |name: &str| {
        values
            .iter()
            .find(|value| value.name.eq_ignore_ascii_case(name))
    };
    let text = |name: &str| value(name).and_then(native::Value::text);
    let is_on = |name: &str| value(name).is_some_and(native::Value::is_one);
    // Windows Installer and Windows itself keep their own records of these.
    if is_on("WindowsInstaller") || is_on("SystemComponent") || value("ParentKeyName").is_some() {
        return None;
    }
    let file = target::missing_program(&text("UninstallString")?)?;
    let exists = |path: &String| matches!(target::state(path), State::File | State::Folder);
    let icon = text("DisplayIcon").map(|icon| match icon.rsplit_once(',') {
        Some((file, index)) if index.trim().parse::<i32>().is_ok() => file.to_owned(),
        _ => icon,
    });
    let caution = text("InstallLocation")
        .filter(exists)
        .or(icon.filter(exists))
        .map(|path| format!("The app may still be installed: {path}"));
    Some((text("DisplayName"), file, caution))
}

/// The missing program when none of the registered commands works.
fn open_with(hive: Hive, key: &str) -> Option<String> {
    let shell = format!(r"{key}\shell");
    let verbs = Key::open(hive, &shell, KEY_READ).ok()?.subkeys().ok()?;
    let mut missing = None;
    for verb in verbs {
        let command = format!(r"{shell}\{verb}\command");
        let values = match Key::open(hive, &command, KEY_READ) {
            Ok(key) => key.values().ok()?,
            Err(ERROR_FILE_NOT_FOUND) => continue,
            Err(_) => return None,
        };
        // A COM handler does the work, whatever the command says.
        if values.iter().any(|value| value.name == "DelegateExecute") {
            return None;
        }
        let command = values.iter().find(|value| value.name.is_empty())?.text()?;
        missing = Some(target::missing_program(&command)?);
    }
    missing
}

/// The missing file when none of the component's servers exists.
fn component(hive: Hive, key: &str) -> Option<String> {
    let mut missing = None;
    for server in ["InprocServer32", "LocalServer32"] {
        let values = match Key::open(hive, &format!(r"{key}\{server}"), KEY_READ) {
            Ok(key) => key.values().ok()?,
            Err(ERROR_FILE_NOT_FOUND) => continue,
            Err(_) => return None,
        };
        let path = values.iter().find(|value| value.name.is_empty())?.text()?;
        missing = Some(if server == "LocalServer32" {
            target::missing_program(&path)?
        } else {
            gone(&path)?
        });
    }
    missing
}

fn default_text(hive: Hive, key: &str) -> Option<String> {
    Key::open(hive, key, KEY_READ).ok()?.value("").ok()?.text()
}

fn file_name(path: &str) -> String {
    path.rsplit('\\').next().unwrap_or(path).to_owned()
}

fn export_value(hive: Hive, key: &str, name: &str) -> Result<String, u32> {
    let value = Key::open(hive, key, KEY_READ)?.value(name)?;
    Ok(section(hive, key)? + &line(&value)?)
}

/// The key with all its values and subkeys.
fn export_key(hive: Hive, path: &str) -> Result<String, u32> {
    let key = Key::open(hive, path, KEY_READ)?;
    let mut text = section(hive, path)?;
    for value in key.values()? {
        text += &line(&value)?;
    }
    for subkey in key.subkeys()? {
        text += &export_key(hive, &format!(r"{path}\{subkey}"))?;
    }
    Ok(text)
}

fn section(hive: Hive, key: &str) -> Result<String, u32> {
    Ok(format!(r"[{}\{}]{LINE}", hive.name(), writable(key)?))
}

/// Every type is written as bytes, so restoring gives back exactly the same data.
fn line(value: &native::Value) -> Result<String, u32> {
    if value.kind == REG_LINK {
        return Err(ERROR_INVALID_DATA);
    }
    let name = value_name(&value.name)?;
    let data: Vec<_> = value.data.iter().map(|b| format!("{b:02x}")).collect();
    let data = data.join(",");
    Ok(format!("{name}=hex({:x}):{data}{LINE}", value.kind))
}

/// A value name as `.reg` files write it.
pub(crate) fn value_name(name: &str) -> Result<String, u32> {
    Ok(match writable(name)? {
        "" => "@".into(),
        name => quoted(name),
    })
}

pub(crate) fn quoted(text: &str) -> String {
    format!(r#""{}""#, text.replace('\\', r"\\").replace('"', r#"\""#))
}

/// Refuses names that a `.reg` file cannot hold.
pub(crate) fn writable(name: &str) -> Result<&str, u32> {
    let broken = name.contains(|c: char| c.is_control() || c == char::REPLACEMENT_CHARACTER);
    (!broken).then_some(name).ok_or(ERROR_INVALID_DATA)
}

fn deletable(hive: Hive, path: &str) -> Result<(), u32> {
    let key = Key::open(hive, path, KEY_READ | KEY_SET_VALUE | DELETE)?;
    for subkey in key.subkeys()? {
        deletable(hive, &format!(r"{path}\{subkey}"))?;
    }
    Ok(())
}

fn backup_folder() -> Result<PathBuf, String> {
    crate::storage::data_dir()
        .map(|folder| folder.join("registry-backups"))
        .ok_or_else(|| "The folder for backups is unavailable.".into())
}

fn suffix(hive: Hive) -> &'static str {
    match hive {
        Hive::User => " user.reg",
        Hive::Machine => " computer.reg",
    }
}

fn backups(folder: &Path) -> Vec<Backup> {
    let mut backups: Vec<Backup> = Vec::new();
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let file = entry.file_name();
        let Some((name, hive)) = file.to_str().and_then(|file| {
            [Hive::User, Hive::Machine]
                .into_iter()
                .find_map(|hive| Some((file.strip_suffix(suffix(hive))?, hive)))
        }) else {
            continue;
        };
        let text = File::open(entry.path()).ok().and_then(read_backup);
        let Some(entries) = text.map(|text| blocks(&text).count()) else {
            continue;
        };
        let saved = (hive, entry.path());
        match backups.iter_mut().find(|backup| backup.name == name) {
            Some(backup) => {
                backup.entries += entries;
                backup.files.push(saved);
            }
            None => backups.push(Backup {
                name: name.into(),
                entries,
                files: vec![saved],
            }),
        }
    }
    backups.sort_by(|a, b| b.name.cmp(&a.name));
    backups
}

fn write_backup(
    folder: &Path,
    name: &str,
    chosen: &[Finding],
) -> std::io::Result<Vec<(Hive, PathBuf)>> {
    fs::create_dir_all(folder)?;
    let mut files = Vec::new();
    for hive in [Hive::Machine, Hive::User] {
        let entries: Vec<_> = chosen
            .iter()
            .filter(|finding| finding.hive == hive)
            .map(|finding| finding.export.as_str())
            .collect();
        if entries.is_empty() {
            continue;
        }
        let text = format!("\u{feff}{HEADER}{GAP}{}", entries.join(LINE));
        let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let path = folder.join(format!("{name}{}", suffix(hive)));
        let mut file = File::create_new(&path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        files.push((hive, path));
    }
    Ok(files)
}

/// The entries of a backup, or `None` for any other file.
fn read_backup(file: impl Read) -> Option<String> {
    const LIMIT: u64 = 64 * 1024 * 1024;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT || bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let text = String::from_utf16(&units).ok()?;
    let text = text.strip_prefix('\u{feff}')?.strip_prefix(HEADER)?;
    text.strip_prefix(GAP).map(str::to_owned)
}

fn blocks(text: &str) -> impl Iterator<Item = &str> {
    text.split(GAP).map(str::trim_end).filter(|b| !b.is_empty())
}

/// Removes `chosen`, after checking each one again and saving it to a backup.
pub fn clean(chosen: &[Finding]) -> Result<Outcome, String> {
    let name = chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string();
    clean_in(&AREAS, &backup_folder()?, &name, chosen)
}

fn clean_in(
    areas: &[Area],
    folder: &Path,
    name: &str,
    chosen: &[Finding],
) -> Result<Outcome, String> {
    let current = find(areas);
    let mut outcome = Outcome::default();
    let (chosen, changed): (Vec<_>, Vec<_>) = chosen
        .iter()
        .cloned()
        .partition(|finding| current.contains(finding));
    for finding in changed {
        let failure = format!("{}: it changed since the scan", finding.name);
        outcome.failures.push(failure);
    }
    if chosen.is_empty() {
        return Ok(outcome);
    }
    let files = write_backup(folder, name, &chosen)
        .map_err(|error| format!("Nothing was removed. The backup could not be saved: {error}"))?;
    let elevated = elevation::is_elevated();
    if let Some((_, file)) = files.iter().find(|(hive, _)| *hive == Hive::Machine)
        && !elevated
    {
        // First, so that refusing permission leaves everything as it was.
        if let Err(error) = run_helper_elevated("clean", file) {
            for (_, file) in &files {
                fs::remove_file(file).ok();
            }
            return Err(format!("Nothing was removed. {}", error.text()));
        }
    }
    for finding in &chosen {
        if finding.hive == Hive::User || elevated {
            finding.remove();
        }
        // What counts is what the registry holds now.
        if finding.read() == Err(ERROR_FILE_NOT_FOUND) {
            outcome.removed += 1;
        } else {
            let failure = format!("{}: Windows did not allow removing it", finding.name);
            outcome.failures.push(failure);
        }
    }
    Ok(outcome)
}

/// Puts everything in the backup back.
pub fn restore(backup: &Backup) -> Result<(), String> {
    let mut files = backup.files.clone();
    // First, so that refusing permission leaves everything as it was.
    files.sort_by_key(|(hive, _)| *hive == Hive::User);
    for (hive, file) in files {
        let code = if hive == Hive::Machine && !elevation::is_elevated() {
            run_helper_elevated("restore", &file).map_err(Failure::text)?
        } else {
            Some(import(&AREAS, hive, &file))
        };
        match code {
            Some(DONE) => {}
            Some(INVALID) => return Err("The backup file was changed or is damaged.".into()),
            _ => return Err("Windows could not restore all entries of this backup.".into()),
        }
    }
    Ok(())
}

/// The path is hex encoded because Windows receives one command line.
fn run_helper_elevated(action: &str, file: &Path) -> Result<Option<i32>, Failure> {
    let file = file
        .to_str()
        .ok_or_else(|| Failure::Other("The backup folder has an unsupported name.".into()))?;
    let file = to_hex(file);
    elevation::run_self_and_wait(&format!("{HELPER_ARGUMENT} {action} {file}"))
}

/// Text that is safe in a Windows command line.
pub(crate) fn to_hex(text: &str) -> String {
    text.bytes().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn from_hex(text: &str) -> Option<String> {
    let bytes: Option<Vec<u8>> = text
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair).ok().filter(|p| p.len() == 2)?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect();
    String::from_utf8(bytes?).ok()
}

/// Elevated side: `arguments` are the ones after [`HELPER_ARGUMENT`]. It only changes
/// entries for all users in [`AREAS`]. Cleaning does its own scan, and the backup
/// merely picks from what that finds.
pub fn run_helper(arguments: &[OsString]) -> i32 {
    match helper_request(arguments) {
        Some((Action::Clean, file)) => clean_machine(&file),
        Some((Action::Restore, file)) => import(&AREAS, Hive::Machine, &file),
        None => INVALID,
    }
}

#[derive(Debug, PartialEq)]
enum Action {
    Clean,
    Restore,
}

fn helper_request(arguments: &[OsString]) -> Option<(Action, PathBuf)> {
    let [action, file] = arguments else {
        return None;
    };
    let action = match action.to_str()? {
        "clean" => Action::Clean,
        "restore" => Action::Restore,
        _ => return None,
    };
    let file = PathBuf::from(from_hex(file.to_str()?)?);
    file.is_absolute().then_some((action, file))
}

fn clean_machine(file: &Path) -> i32 {
    let Some(text) = File::open(file).ok().and_then(read_backup) else {
        return INVALID;
    };
    let saved: HashSet<_> = blocks(&text).collect();
    let areas = AREAS.iter().filter(|area| area.hive == Hive::Machine);
    for finding in areas.flat_map(find_in) {
        if saved.contains(finding.export.trim_end()) {
            // The caller reads the registry to see what is left.
            finding.remove();
        }
    }
    DONE
}

/// Imports a backup that only adds values inside `areas` of `hive`.
fn import(areas: &[Area], hive: Hive, path: &Path) -> i32 {
    // Nobody can change or replace the file between the check and the import.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path);
    let Ok(file) = file else {
        return INVALID;
    };
    if !read_backup(&file).is_some_and(|text| only_adds_to(areas, hive, &text)) {
        return INVALID;
    }
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command = Command::new(Path::new(&root).join(r"System32\reg.exe"));
    command.arg("import").arg(path);
    let limits = Limits {
        timeout: Duration::from_secs(120),
        output_bytes: 64 * 1024,
    };
    let output = command::capture(command, limits);
    drop(file);
    match output {
        Ok(output) if output.status.success() => DONE,
        _ => IMPORT_FAILED,
    }
}

fn only_adds_to(areas: &[Area], hive: Hive, text: &str) -> bool {
    let known = |key: &str| {
        areas.iter().filter(|area| area.hive == hive).any(|area| {
            let root = format!(r"{}\{}", hive.name(), area.path);
            key.strip_prefix(&root)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
        })
    };
    // Values are always bytes, which excludes the syntax for deleting.
    let value = |line: &str| {
        line.starts_with(['"', '@'])
            && line.rsplit_once("=hex(").is_some_and(|(_, data)| {
                data.bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || b"):,".contains(&byte))
            })
    };
    !text.is_empty()
        && text.lines().all(|line| match line.strip_prefix('[') {
            Some(key) => key.strip_suffix(']').is_some_and(known),
            None => line.is_empty() || value(line),
        })
}

#[cfg(test)]
mod tests;
