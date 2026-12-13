//! Programs that Windows starts when the user signs in: the Run registry keys, the
//! Startup folders, and startup tasks of Store apps.
//!
//! Turning an entry off uses the same switches as Task Manager and Windows Settings,
//! so nothing is deleted and either side can turn it on again.
use crate::{
    command::{self, Limits},
    elevation::{self, Failure},
};
use serde_json::Value;
use std::{
    ffi::{OsStr, OsString},
    process::Command,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_BINARY, REG_DWORD, RRF_RT_REG_BINARY,
        RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW,
    },
};

pub const HELPER_ARGUMENT: &str = "--vijideck-startup-app";
/// Helper exit code for arguments that name no entry.
const INVALID: i32 = -1;

const APPROVED: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";
const STORE_TASKS: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    UserRun,
    UserFolder,
    MachineRun,
    /// The Run key of 32-bit programs.
    MachineRun32,
    MachineFolder,
    Store,
}

impl Source {
    const ALL: [Self; 6] = [
        Self::UserRun,
        Self::UserFolder,
        Self::MachineRun,
        Self::MachineRun32,
        Self::MachineFolder,
        Self::Store,
    ];

    /// Name shared with the inventory script and the helper's arguments.
    fn key(self) -> &'static str {
        match self {
            Self::UserRun => "user-run",
            Self::UserFolder => "user-folder",
            Self::MachineRun => "machine-run",
            Self::MachineRun32 => "machine-run32",
            Self::MachineFolder => "machine-folder",
            Self::Store => "store",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::UserRun | Self::MachineRun | Self::MachineRun32 => "Registry",
            Self::UserFolder | Self::MachineFolder => "Startup folder",
            Self::Store => "Store app",
        }
    }

    /// Applies to every account, so changing it needs administrator permission.
    pub fn all_users(self) -> bool {
        matches!(
            self,
            Self::MachineRun | Self::MachineRun32 | Self::MachineFolder
        )
    }

    /// Where Windows keeps the switch of a Run or Startup folder entry.
    fn approved(self) -> Option<(HKEY, String)> {
        let (root, key) = match self {
            Self::UserRun => (HKEY_CURRENT_USER, "Run"),
            Self::UserFolder => (HKEY_CURRENT_USER, "StartupFolder"),
            Self::MachineRun => (HKEY_LOCAL_MACHINE, "Run"),
            Self::MachineRun32 => (HKEY_LOCAL_MACHINE, "Run32"),
            Self::MachineFolder => (HKEY_LOCAL_MACHINE, "StartupFolder"),
            Self::Store => return None,
        };
        Some((root, format!(r"{APPROVED}\{key}")))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub source: Source,
    /// Registry value, file name, or `family\task` of a Store app.
    id: String,
    pub name: String,
    pub description: String,
    pub publisher: String,
    pub command: String,
    /// The program's file, when it could be told from the command.
    pub file: String,
    /// Where Windows finds its icon, or empty. See `app_icons`.
    pub icon: String,
    pub missing: bool,
    pub enabled: bool,
    /// Set by an administrator's policy.
    pub locked: bool,
}

impl Entry {
    pub fn matches(&self, query: &str) -> bool {
        query.split_whitespace().all(|word| {
            [
                &self.name,
                &self.description,
                &self.publisher,
                &self.command,
            ]
            .iter()
            .any(|text| text.to_lowercase().contains(word))
        })
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview(name: &str, description: &str, source: Source, enabled: bool) -> Self {
        Self {
            source,
            id: name.into(),
            name: name.into(),
            description: description.into(),
            publisher: "Example publisher".into(),
            command: format!(r#""C:\Apps\{name}.exe" --background"#),
            file: format!(r"C:\Apps\{name}.exe"),
            icon: String::new(),
            missing: false,
            enabled,
            locked: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    pub entries: Vec<Entry>,
    /// Why Store apps are missing from the list.
    pub problem: Option<String>,
}

// Fixed and read-only: nothing is interpolated.
const INVENTORY: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$approved = 'SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved'
function Find-Program($command) {
    if ($command -match '^\s*"([^"]+)"') { return $matches[1] }
    # Unquoted paths with spaces are common, so those end at the first program that exists.
    $words = $command.Trim() -split ' '
    for ($i = 0; $i -lt $words.Count; $i++) {
        $path = $words[0..$i] -join ' '
        if ($path -match '^[A-Za-z]:\\.*\.(exe|com|bat|cmd)$' -and (Test-Path -LiteralPath $path -PathType Leaf)) { return $path }
    }
    if ($command -match '^\s*([A-Za-z]:\\.+?\.(exe|com|bat|cmd))(\s|$)') { return $matches[1] }
    return ''
}
function New-Entry($source, $id, $name, $command, $file, $icon, $switch) {
    $description = ''; $publisher = ''; $missing = $false
    if ($file -match '^[A-Za-z]:\\') {
        try {
            if (Test-Path -LiteralPath $file) {
                $version = [System.Diagnostics.FileVersionInfo]::GetVersionInfo($file)
                $description = [string]$version.FileDescription; $publisher = [string]$version.CompanyName
            } else { $missing = $true }
        } catch { }
    }
    [PSCustomObject]@{
        source = $source; id = $id; name = $name; command = $command; file = $file; icon = $icon
        description = $description; publisher = $publisher; missing = $missing; state = $switch
    }
}
function Read-Switch($key, $id) {
    $value = if ($key) { ,$key.GetValue($id) }
    if ($value -is [byte[]] -and $value.Length -gt 0) { [int]$value[0] } else { $null }
}
$entries = @()
foreach ($run in @(
    @('user-run', 'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run', "HKCU:\$approved\Run"),
    @('machine-run', 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Run', "HKLM:\$approved\Run"),
    @('machine-run32', 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run', "HKLM:\$approved\Run32")
)) {
    $key = Get-Item -LiteralPath $run[1] -ErrorAction SilentlyContinue
    if (!$key) { continue }
    $switches = Get-Item -LiteralPath $run[2] -ErrorAction SilentlyContinue
    foreach ($id in $key.GetValueNames()) {
        $command = [Environment]::ExpandEnvironmentVariables([string]$key.GetValue($id))
        if (!$id -or !$command.Trim()) { continue }
        $file = Find-Program $command
        $entries += New-Entry $run[0] $id $id $command $file $file (Read-Switch $switches $id)
    }
}
$shell = New-Object -ComObject WScript.Shell
foreach ($folder in @(
    @('user-folder', [Environment]::GetFolderPath('Startup'), "HKCU:\$approved\StartupFolder"),
    @('machine-folder', [Environment]::GetFolderPath('CommonStartup'), "HKLM:\$approved\StartupFolder")
)) {
    if (!$folder[1]) { continue }
    $switches = Get-Item -LiteralPath $folder[2] -ErrorAction SilentlyContinue
    foreach ($item in @(Get-ChildItem -LiteralPath $folder[1] -File -ErrorAction SilentlyContinue)) {
        if ($item.Name -eq 'desktop.ini') { continue }
        $command = $item.FullName; $file = $item.FullName
        if ($item.Extension -eq '.lnk') {
            try {
                $link = $shell.CreateShortcut($item.FullName)
                if ($link.TargetPath) { $file = $link.TargetPath; $command = ('"{0}" {1}' -f $file, $link.Arguments).Trim() }
            } catch { }
        }
        $entries += New-Entry $folder[0] $item.Name $item.BaseName $command $file $item.FullName (Read-Switch $switches $item.Name)
    }
}
$problem = ''
try {
    $start = @(Get-StartApps)
    # Run entries often name an updater, which lacks the icon of its app.
    foreach ($item in $entries) {
        $match = @($start | Where-Object { $_.Name -eq $item.name })
        if ($match -and $item.source -like '*-run*') { $item.icon = 'shell:AppsFolder\' + $match[0].AppID }
    }
    # Packages only carry resource names; the Start menu has the readable ones.
    $names = @{}; $ids = @{}
    foreach ($entry in $start) {
        $family = ($entry.AppID -split '!')[0]
        if ($entry.AppID.Contains('!') -and !$names.ContainsKey($family)) { $names[$family] = $entry.Name; $ids[$family] = $entry.AppID }
    }
    $root = 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData'
    foreach ($package in Get-AppxPackage) {
        $family = $package.PackageFamilyName
        foreach ($task in @(Get-ChildItem -LiteralPath "$root\$family" -ErrorAction SilentlyContinue)) {
            # Other data of the app is stored here too; only startup tasks have both values.
            $values = $task.GetValueNames()
            if ($values -notcontains 'State' -or $values -notcontains 'UserEnabledStartupOnce') { continue }
            $name = if ($names.ContainsKey($family)) { $names[$family] } else { $package.Name }
            $entries += [PSCustomObject]@{
                source = 'store'; id = $family + '\' + $task.PSChildName; name = $name
                command = [string]$package.InstallLocation; file = ''; description = $task.PSChildName
                publisher = ''; missing = $false; state = [int]$task.GetValue('State')
                icon = $(if ($ids.ContainsKey($family)) { 'shell:AppsFolder\' + $ids[$family] } else { '' })
            }
        }
    }
} catch { $problem = $_.Exception.Message }
ConvertTo-Json -Compress -Depth 3 ([PSCustomObject]@{ entries = @($entries); problem = $problem })
"#;

pub fn inventory() -> Result<Inventory, String> {
    let failed = |error: String| format!("Startup apps could not be read: {error}");
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        INVENTORY,
    ]);
    let limits = Limits {
        timeout: Duration::from_secs(60),
        output_bytes: 8 * 1024 * 1024,
    };
    let output = command::capture(command, limits).map_err(|error| failed(error.to_string()))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(failed(error.trim().chars().take(400).collect()));
    }
    let output = String::from_utf8_lossy(&output.stdout);
    let value: Value = serde_json::from_str(output.trim_start_matches('\u{feff}'))
        .map_err(|error| failed(error.to_string()))?;
    Ok(parse(&value))
}

fn parse(value: &Value) -> Inventory {
    let mut entries: Vec<_> = value["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(entry)
        .collect();
    entries.sort_by_cached_key(|entry| (entry.name.to_lowercase(), entry.id.clone()));
    let problem = value["problem"].as_str().unwrap_or_default().trim();
    Inventory {
        entries,
        problem: (!problem.is_empty()).then(|| format!("Store apps could not be read: {problem}")),
    }
}

fn entry(row: &Value) -> Option<Entry> {
    let text = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
    let source = Source::from_key(row["source"].as_str()?)?;
    let state = row["state"].as_u64();
    let (enabled, locked) = match source {
        // 0 off, 1 turned off by the user, 2 on, 3 and 4 off and on by policy.
        Source::Store => (matches!(state, Some(2 | 4)), matches!(state, Some(3 | 4))),
        // Windows starts entries it has no switch for.
        _ => (state.is_none_or(|state| state & 1 == 0), false),
    };
    Some(Entry {
        source,
        id: text("id"),
        name: text("name"),
        description: text("description").trim().into(),
        publisher: text("publisher").trim().into(),
        command: text("command"),
        file: text("file"),
        icon: text("icon"),
        missing: row["missing"] == true,
        enabled,
        locked,
    })
}

/// Turns an entry on or off and returns the list with the change. The entry is read
/// again first, so one that changed since the list was shown is left alone.
pub fn set(entry: &Entry, enabled: bool) -> Result<Inventory, String> {
    let mut inventory = inventory()?;
    let current = inventory
        .entries
        .iter_mut()
        .find(|current| *current == entry)
        .ok_or_else(|| {
            format!(
                "{} changed since the list was read. Refresh it.",
                entry.name
            )
        })?;
    if current.locked {
        return Err(format!("{} is managed by a policy.", entry.name));
    }
    let code = if entry.source.all_users() && !elevation::is_elevated() {
        let parameters = parameters(entry.source, &entry.id, enabled);
        elevation::run_self_and_wait(&parameters)
            .map_err(Failure::text)?
            .ok_or("Windows did not report whether the change was made. Refresh the list.")?
    } else {
        write(entry.source, &entry.id, enabled) as i32
    };
    match code {
        0 => {}
        INVALID => return Err(format!("{} cannot be changed.", entry.name)),
        code if code == ERROR_ACCESS_DENIED as i32 => {
            return Err(format!(
                "Windows does not allow changing {}. A policy or security app may protect it.",
                entry.name
            ));
        }
        code => return Err(std::io::Error::from_raw_os_error(code).to_string()),
    }
    current.enabled = enabled;
    Ok(inventory)
}

/// The name is hex encoded because Windows receives one command line.
fn parameters(source: Source, id: &str, enabled: bool) -> String {
    let id: String = id.bytes().map(|byte| format!("{byte:02x}")).collect();
    let state = if enabled { "on" } else { "off" };
    format!("{HELPER_ARGUMENT} {} {state} {id}", source.key())
}

/// Elevated side: `arguments` are the ones after [`HELPER_ARGUMENT`]. It can only
/// change the switch of an entry for all users, never what is started.
pub fn run_helper(arguments: &[OsString]) -> i32 {
    match helper_request(arguments) {
        Some((source, id, enabled)) => write(source, &id, enabled) as i32,
        None => INVALID,
    }
}

fn helper_request(arguments: &[OsString]) -> Option<(Source, String, bool)> {
    let [source, state, id] = arguments else {
        return None;
    };
    let source = Source::from_key(source.to_str()?).filter(|source| source.all_users())?;
    let enabled = match state.to_str()? {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    let id = id.to_str().filter(|id| !id.is_empty())?;
    let bytes: Option<Vec<u8>> = id
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let pair = std::str::from_utf8(pair).ok().filter(|p| p.len() == 2)?;
            u8::from_str_radix(pair, 16).ok()
        })
        .collect();
    let id = String::from_utf8(bytes?).ok()?;
    (!id.contains('\0')).then_some((source, id, enabled))
}

/// Returns a Windows error code.
fn write(source: Source, id: &str, enabled: bool) -> u32 {
    if let Some((root, key)) = source.approved() {
        let mut old = [0_u8; 12];
        // A missing switch, or one Windows would ignore, starts from zero.
        let found = read(root, &key, id, RRF_RT_REG_BINARY, &mut old) == ERROR_SUCCESS;
        let first = if found { old[0] } else { 0 };
        return store(root, &key, id, REG_BINARY, &switch(first, enabled));
    }
    let Some((family, task)) = id.split_once('\\') else {
        return ERROR_FILE_NOT_FOUND;
    };
    let root = HKEY_CURRENT_USER;
    let key = format!(r"{STORE_TASKS}\{family}\{task}");
    // Only change tasks that exist; writing would create the key.
    let error = read(root, &key, "State", RRF_RT_REG_DWORD, &mut [0; 4]);
    if error != ERROR_SUCCESS {
        return error;
    }
    let number = |value: u32| value.to_ne_bytes();
    let state = number(if enabled { 2 } else { 1 });
    let error = store(root, &key, "State", REG_DWORD, &state);
    if error != ERROR_SUCCESS || !enabled {
        return error;
    }
    store(root, &key, "UserEnabledStartupOnce", REG_DWORD, &number(1))
}

/// Task Manager's format: an odd first byte is off, followed by the time it was
/// turned off. Other bits of the first byte are kept.
fn switch(first: u8, enabled: bool) -> [u8; 12] {
    let mut value = [0; 12];
    value[0] = (first & !1) | 2 | u8::from(!enabled);
    if !enabled {
        const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |now| (now.as_nanos() / 100) as u64);
        value[4..].copy_from_slice(&(now + UNIX_EPOCH_AS_FILETIME).to_le_bytes());
    }
    value
}

fn wide(text: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(text).encode_wide().chain(Some(0)).collect()
}

fn read(root: HKEY, key: &str, name: &str, kind: u32, data: &mut [u8]) -> u32 {
    let (key, name) = (wide(key), wide(name));
    let mut size = data.len() as u32;
    // SAFETY: The strings are NUL-terminated and outlive the call, and `size` is the
    // length of the writable buffer.
    unsafe {
        RegGetValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            kind,
            std::ptr::null_mut(),
            data.as_mut_ptr().cast(),
            &mut size,
        )
    }
}

fn store(root: HKEY, key: &str, name: &str, kind: u32, data: &[u8]) -> u32 {
    let (key, name) = (wide(key), wide(name));
    // SAFETY: The strings are NUL-terminated, and the length belongs to `data`.
    unsafe {
        RegSetKeyValueW(
            root,
            key.as_ptr(),
            name.as_ptr(),
            kind,
            data.as_ptr().cast(),
            data.len() as u32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn arguments(source: Source, id: &str, enabled: bool) -> Vec<OsString> {
        let parameters = parameters(source, id, enabled);
        parameters.split(' ').skip(1).map(Into::into).collect()
    }

    #[test]
    fn reads_switches_like_windows() {
        let state = |source: &str, state: Value| {
            let row = json!({"source": source, "id": "a", "name": "A", "state": state});
            entry(&row).map(|entry| (entry.enabled, entry.locked))
        };
        for (byte, enabled) in [(0, true), (2, true), (3, false), (6, true), (7, false)] {
            assert_eq!(state("user-run", json!(byte)), Some((enabled, false)));
        }
        assert_eq!(state("machine-folder", Value::Null), Some((true, false)));
        let store = [
            (false, false),
            (false, false),
            (true, false),
            (false, true),
            (true, true),
        ];
        for (number, expected) in store.into_iter().enumerate() {
            assert_eq!(state("store", json!(number)), Some(expected));
        }
        assert_eq!(state("elsewhere", json!(2)), None);
    }

    #[test]
    fn switches_keep_other_bits_and_record_when_turned_off() {
        assert_eq!(switch(3, true), [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(switch(7, true)[0], 6);
        assert_eq!(switch(6, false)[0], 7);
        let off = switch(0, false);
        assert_eq!(off[..4], [3, 0, 0, 0]);
        assert!(off[4..].iter().any(|byte| *byte != 0));
    }

    #[test]
    fn names_survive_the_helper_command_line() {
        for id in ["Plain", r#"Quote" & space \"#, "Ελληνικά.lnk"] {
            let arguments = arguments(Source::MachineRun32, id, false);
            assert_eq!(
                helper_request(&arguments),
                Some((Source::MachineRun32, id.into(), false))
            );
        }
    }

    // Uses the parser, because an accepted request would change the real switch.
    #[test]
    fn helper_rejects_anything_but_entries_for_all_users() {
        for source in [Source::UserRun, Source::UserFolder, Source::Store] {
            assert_eq!(helper_request(&arguments(source, "a", true)), None);
        }
        for invalid in [
            vec![],
            vec!["machine-run", "on"],
            vec!["machine-run", "maybe", "61"],
            vec!["machine-run", "on", ""],
            vec!["machine-run", "on", "6"],
            vec!["machine-run", "on", "zz"],
            vec!["machine-run", "on", "00"],
            vec!["machine-run", "on", "é1"],
        ] {
            let arguments: Vec<OsString> = invalid.iter().map(Into::into).collect();
            assert_eq!(helper_request(&arguments), None, "{invalid:?}");
        }
        assert_eq!(run_helper(&[]), INVALID);
    }

    #[test]
    #[ignore = "reads this computer's startup apps"]
    fn print_real_startup_apps() {
        let inventory = inventory().unwrap();
        for entry in &inventory.entries {
            println!("{entry:?}");
        }
        println!("{:?}", inventory.problem);
    }

    #[test]
    #[ignore = "registers a temporary startup entry for the current user"]
    fn toggles_a_disposable_entry() {
        use windows_sys::Win32::System::Registry::{REG_SZ, RegDeleteKeyValueW};
        const RUN: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
        struct Fixture(String);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let approved = Source::UserRun.approved().unwrap().1;
                for key in [RUN, approved.as_str()] {
                    let (key, name) = (wide(key), wide(&self.0));
                    // SAFETY: Both strings are NUL-terminated and outlive the call.
                    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
                }
            }
        }
        let fixture = Fixture(format!("VijiDeck fixture {}", std::process::id()));
        let command: Vec<u8> = wide(r#""C:\vijideck-missing\none.exe" --x"#)
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        let stored = store(HKEY_CURRENT_USER, RUN, &fixture.0, REG_SZ, &command);
        assert_eq!(stored, ERROR_SUCCESS);

        let find = |inventory: Inventory| {
            let mut entries = inventory.entries.into_iter();
            entries.find(|entry| entry.id == fixture.0).unwrap()
        };
        let original = find(inventory().unwrap());
        assert!(original.enabled && original.missing);
        let off = find(set(&original, false).unwrap());
        assert!(!off.enabled);
        assert_eq!(find(inventory().unwrap()), off);
        // The first snapshot is stale now.
        assert!(set(&original, false).is_err());
        set(&off, true).unwrap();
        assert_eq!(find(inventory().unwrap()), original);
    }
}
