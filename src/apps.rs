//! Installed apps on Windows: the programs registered for uninstalling, and Store
//! apps of the current user.
//!
//! Windows keeps one list for all drives. Uninstalling and repairing always go
//! through the app's own setup, Windows Installer, or the Store's package manager;
//! VijiDeck deletes no files or registry entries itself.
use crate::{
    command::{self, Limits},
    elevation::{self, Failure},
};
use serde_json::Value;
use std::{ffi::OsStr, path::Path, process::Command, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Uninstall,
    Repair,
    /// Opens the app's setup, which can offer a repair but does not have to.
    Change,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Uninstall => "Uninstall",
            Self::Repair => "Repair",
            Self::Change => "Change",
        }
    }
}

/// How one action is carried out.
#[derive(Clone, Debug, PartialEq)]
enum Task {
    /// Windows Installer with these parameters.
    Msi(String),
    /// A program and its parameters.
    Program(String, String),
    /// A Store package, by its full name.
    Store,
}

#[derive(Clone, Debug, PartialEq)]
pub struct App {
    /// Registry root and key, or the Store package's full name.
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    /// `YYYY-MM-DD`, or empty when not reported.
    pub date: String,
    /// As reported by the app's setup, in bytes.
    pub size: Option<u64>,
    pub location: String,
    pub drive: Option<char>,
    /// Where Windows finds its icon, or empty. See `app_icons`.
    pub icon: String,
    pub store: bool,
    uninstall: Option<Task>,
    repair: Option<(Action, Task)>,
}

impl App {
    pub fn can_uninstall(&self) -> bool {
        self.uninstall.is_some()
    }

    /// Repair, or Change for setups that only offer that.
    pub fn repair_action(&self) -> Option<Action> {
        self.repair.as_ref().map(|(action, _)| *action)
    }

    pub fn matches(&self, query: &str) -> bool {
        query.split_whitespace().all(|word| {
            [&self.name, &self.publisher, &self.version, &self.location]
                .iter()
                .any(|text| text.to_lowercase().contains(word))
        })
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview(name: &str, drive: char, size: u64, repair: Option<Action>) -> Self {
        Self {
            id: name.into(),
            name: name.into(),
            publisher: "Example publisher".into(),
            version: "1.4.2".into(),
            date: "2026-04-18".into(),
            size: Some(size),
            location: format!(r"{drive}:\Apps\{name}"),
            drive: Some(drive),
            icon: String::new(),
            store: false,
            uninstall: Some(Task::Store),
            repair: repair.map(|action| (action, Task::Store)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    pub apps: Vec<App>,
    /// Why Store apps are missing from the list.
    pub problem: Option<String>,
}

/// The state after an action, read again from Windows.
pub struct Finished {
    pub inventory: Inventory,
    pub text: String,
    pub failed: bool,
}

// Fixed and read-only: nothing is interpolated.
const INVENTORY: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$roots = [ordered]@{
    machine = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall'
    machine32 = 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
    user = 'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall'
}
# Windows Installer keeps icons under the product code with its digits reordered.
function Get-ProductIcon($code) {
    $hex = $code -replace '[{}-]'
    if ($hex.Length -ne 32) { return '' }
    $order = @(7,6,5,4,3,2,1,0,11,10,9,8,15,14,13,12) + @(8..15 | ForEach-Object { 2 * $_ + 1; 2 * $_ })
    $packed = -join ($order | ForEach-Object { $hex[$_] })
    foreach ($root in 'HKLM:\SOFTWARE\Classes\Installer\Products', 'HKCU:\SOFTWARE\Microsoft\Installer\Products') {
        $key = Get-Item -LiteralPath "$root\$packed" -ErrorAction SilentlyContinue
        if ($key -and $key.GetValue('ProductIcon')) { return [string]$key.GetValue('ProductIcon') }
    }
    return ''
}
$programs = @(foreach ($root in $roots.Keys) {
    foreach ($key in @(Get-ChildItem -LiteralPath $roots[$root] -ErrorAction SilentlyContinue)) {
        $value = { param($name) try { [string]$key.GetValue($name) } catch { '' } }
        $name = & $value 'DisplayName'
        if (!$name -or (& $value 'SystemComponent') -eq '1' -or (& $value 'ParentKeyName')) { continue }
        $msi = (& $value 'WindowsInstaller') -eq '1'
        $icon = [Environment]::ExpandEnvironmentVariables((& $value 'DisplayIcon')).Replace('/', '\')
        if (!$icon -and $msi) { $icon = Get-ProductIcon $key.PSChildName }
        [PSCustomObject]@{
            id = $root + '\' + $key.PSChildName; key = $key.PSChildName; name = $name
            publisher = & $value 'Publisher'; version = & $value 'DisplayVersion'
            date = & $value 'InstallDate'; size = & $value 'EstimatedSize'
            location = & $value 'InstallLocation'; icon = $icon
            uninstall = & $value 'UninstallString'; modify = & $value 'ModifyPath'
            bundle = & $value 'BundleCachePath'; release = & $value 'ReleaseType'
            msi = $msi
            noRemove = (& $value 'NoRemove') -eq '1'
            noRepair = (& $value 'NoRepair') -eq '1'
            noModify = (& $value 'NoModify') -eq '1'
        }
    }
})
$store = @(); $problem = ''
try {
    $start = @(Get-StartApps)
    # Packages only carry resource names; the Start menu has the readable ones.
    $names = @{}; $ids = @{}
    foreach ($entry in $start) {
        $family = ($entry.AppID -split '!')[0]
        if ($entry.AppID.Contains('!') -and !$names.ContainsKey($family)) { $names[$family] = $entry.Name; $ids[$family] = $entry.AppID }
    }
    # Some setups register no icon, or one that an update removed, but their Start menu entry has one.
    foreach ($program in $programs) {
        $file = $program.icon -replace ',\s*-?\d+$' -replace '"'
        if ([System.IO.File]::Exists($file)) { continue }
        foreach ($entry in $start) {
            # The registered name often ends with a version, such as "Example x64 1.2".
            $same = '^' + [regex]::Escape($entry.Name) + '([\s-]+((version|x64|x86)\s+)?v?\d[\w.]*)?$'
            if ($program.name -match $same) { $program.icon = 'shell:AppsFolder\' + $entry.AppID; break }
        }
    }
    $store = @(Get-AppxPackage | Where-Object {
        !$_.IsFramework -and !$_.NonRemovable -and $_.SignatureKind -ne 'System' -and
        $_.Name -ne 'Microsoft.WindowsStore' -and $names.ContainsKey($_.PackageFamilyName)
    } | ForEach-Object {
        [PSCustomObject]@{
            id = $_.PackageFullName; name = $names[$_.PackageFamilyName]
            version = [string]$_.Version; location = [string]$_.InstallLocation
            icon = 'shell:AppsFolder\' + $ids[$_.PackageFamilyName]
        }
    })
} catch { $problem = $_.Exception.Message }
ConvertTo-Json -Compress -Depth 3 ([PSCustomObject]@{ programs = $programs; store = $store; problem = $problem })
"#;

// The package name arrives in an environment variable and must match exactly.
const STORE_UNINSTALL: &str = r#"
$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
try {
    $package = @(Get-AppxPackage | Where-Object { $_.PackageFullName -eq $env:VIJIDECK_PACKAGE })
    if ($package.Count -ne 1) { throw 'The app changed. Refresh the list.' }
    Remove-AppxPackage -Package $package[0].PackageFullName
} catch { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }
"#;

// Registers the installed files again, which keeps the app's data.
const STORE_REPAIR: &str = r#"
$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
try {
    $package = @(Get-AppxPackage | Where-Object { $_.PackageFullName -eq $env:VIJIDECK_PACKAGE })
    if ($package.Count -ne 1) { throw 'The app changed. Refresh the list.' }
    $manifest = Join-Path $package[0].InstallLocation 'AppxManifest.xml'
    Add-AppxPackage -Register $manifest -DisableDevelopmentMode
} catch { [Console]::Error.WriteLine($_.Exception.Message); exit 1 }
"#;

fn powershell(script: &str, package: Option<&str>, seconds: u64) -> Result<String, String> {
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);
    if let Some(package) = package {
        command.env("VIJIDECK_PACKAGE", package);
    }
    let output = command::capture(
        command,
        Limits {
            timeout: Duration::from_secs(seconds),
            output_bytes: 8 * 1024 * 1024,
        },
    )
    .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    let error: String = error.trim().chars().take(400).collect();
    Err(if error.is_empty() {
        "Windows did not answer.".into()
    } else {
        error
    })
}

pub fn inventory() -> Result<Inventory, String> {
    let failed = |error: String| format!("Installed apps could not be read: {error}");
    let output = powershell(INVENTORY, None, 60).map_err(failed)?;
    let value: Value = serde_json::from_str(output.trim_start_matches('\u{feff}'))
        .map_err(|error| failed(error.to_string()))?;
    Ok(parse(&value, |path| Path::new(path).is_file()))
}

fn parse(value: &Value, exists: impl Fn(&str) -> bool) -> Inventory {
    let rows = |key: &str| value[key].as_array().into_iter().flatten();
    let mut apps: Vec<_> = rows("programs")
        .filter_map(|row| program(row, &exists))
        .chain(rows("store").map(store_app))
        .collect();
    apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.version.clone()));
    let problem = text(value, "problem");
    Inventory {
        apps,
        problem: (!problem.is_empty()).then(|| format!("Store apps could not be read: {problem}")),
    }
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().trim().to_owned()
}

fn program(row: &Value, exists: &impl Fn(&str) -> bool) -> Option<App> {
    let flag = |key: &str| row[key] == true;
    // Updates of other programs are not apps.
    if matches!(
        text(row, "release").as_str(),
        "Update" | "Hotfix" | "Security Update" | "Update Rollup" | "Service Pack"
    ) {
        return None;
    }
    let command = |key: &str| split_command(&text(row, key), exists);
    let key = text(row, "key");
    let msi = flag("msi") && valid_product(&key);
    let uninstall = if flag("noRemove") {
        None
    } else if msi {
        Some(Task::Msi(format!("/X{key}")))
    } else {
        command("uninstall").map(|(file, parameters)| Task::Program(file, parameters))
    };
    let bundle = text(row, "bundle");
    let repair = if msi {
        (!flag("noRepair")).then(|| (Action::Repair, Task::Msi(format!("/f{key}"))))
    } else if !bundle.is_empty() && exists(&bundle) {
        // WiX bundles, such as the Visual C++ runtimes, all understand this.
        (!flag("noRepair")).then(|| (Action::Repair, Task::Program(bundle, "/repair".into())))
    } else if flag("noModify") {
        None
    } else {
        command("modify").map(|(file, parameters)| {
            let action = if parameters.to_lowercase().contains("repair") {
                Action::Repair
            } else {
                Action::Change
            };
            (action, Task::Program(file, parameters))
        })
    };
    let location = text(row, "location").trim_matches('"').to_owned();
    let program = match &uninstall {
        Some(Task::Program(file, _)) => file.as_str(),
        _ => "",
    };
    let icon = text(row, "icon");
    Some(App {
        id: text(row, "id"),
        name: text(row, "name"),
        publisher: text(row, "publisher"),
        version: text(row, "version"),
        date: day(&text(row, "date")),
        size: text(row, "size")
            .parse::<u64>()
            .ok()
            .filter(|size| *size > 0)
            .and_then(|size| size.checked_mul(1024)),
        drive: drive(&location).or_else(|| {
            [icon.trim_matches('"'), program]
                .into_iter()
                .filter(|path| !shared(path))
                .find_map(drive)
        }),
        location,
        icon,
        store: false,
        uninstall,
        repair,
    })
}

fn store_app(row: &Value) -> App {
    let location = text(row, "location");
    App {
        id: text(row, "id"),
        name: text(row, "name"),
        publisher: "Microsoft Store".into(),
        version: text(row, "version"),
        date: String::new(),
        size: None,
        drive: drive(&location),
        icon: text(row, "icon"),
        store: true,
        uninstall: Some(Task::Store),
        // Without a folder there is nothing to register again.
        repair: (!location.is_empty()).then_some((Action::Repair, Task::Store)),
        location,
    }
}

/// `{8-4-4-4-12}` hexadecimal digits.
fn valid_product(key: &str) -> bool {
    key.len() == 38
        && key.bytes().enumerate().all(|(index, byte)| match index {
            0 => byte == b'{',
            37 => byte == b'}',
            9 | 14 | 19 | 24 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn day(date: &str) -> String {
    chrono::NaiveDate::parse_from_str(date, "%Y%m%d")
        .map_or_else(|_| String::new(), |date| date.to_string())
}

fn drive(path: &str) -> Option<char> {
    let mut letters = path.chars();
    let letter = letters.next()?.to_ascii_uppercase();
    (letter.is_ascii_uppercase() && letters.next() == Some(':') && letters.next() == Some('\\'))
        .then_some(letter)
}

/// Setup files kept in shared folders say nothing about the app's own drive.
fn shared(path: &str) -> bool {
    let path = path.to_lowercase();
    [
        r":\windows\",
        r":\programdata\",
        r"\installshield installation information\",
        r"\common files\",
    ]
    .iter()
    .any(|folder| path.contains(folder))
}

/// Splits a registered command into the program and its parameters. Unquoted paths
/// with spaces are common, so those end at the first program that exists.
fn split_command(command: &str, exists: &impl Fn(&str) -> bool) -> Option<(String, String)> {
    let command = command.trim();
    if let Some(quoted) = command.strip_prefix('"') {
        let (file, parameters) = quoted.split_once('"')?;
        return (!file.is_empty()).then(|| (file.to_owned(), parameters.trim().to_owned()));
    }
    let ends = || {
        command
            .match_indices(' ')
            .map(|(index, _)| index)
            .chain(Some(command.len()))
    };
    let split = |end: usize| (command[..end].to_owned(), command[end..].trim().to_owned());
    // Only names that already have a program's extension count, so a stray
    // `C:\Program.exe` is never started instead.
    let program = |end: &usize| {
        let file = command[..*end].to_lowercase();
        [".exe", ".bat", ".cmd", ".com"]
            .iter()
            .any(|extension| file.ends_with(extension))
            && exists(&command[..*end])
    };
    if let Some(end) = ends().find(program) {
        return Some(split(end));
    }
    // Names without a folder, such as `winget`, are looked up by Windows.
    let (file, parameters) = split(ends().next()?);
    (!file.is_empty() && !file.contains(['\\', '/'])).then_some((file, parameters))
}

/// Runs an action and waits for it. The entry is read again first, so a command that
/// changed since the list was shown is never started.
pub fn act(app: &App, action: Action) -> Result<Finished, String> {
    let current = inventory()?;
    let current = current
        .apps
        .iter()
        .find(|entry| *entry == app)
        .ok_or_else(|| format!("{} changed since the list was read. Refresh it.", app.name))?;
    let task = match action {
        Action::Uninstall => current.uninstall.as_ref(),
        _ => current
            .repair
            .as_ref()
            .filter(|(offered, _)| *offered == action)
            .map(|(_, task)| task),
    }
    .ok_or_else(|| format!("{} does not offer this.", app.name))?;
    let result = match task {
        Task::Msi(parameters) => start("msiexec.exe", parameters).and_then(msi_result),
        // Other setups have their own exit codes, so only the new list counts.
        Task::Program(file, parameters) => start(file, parameters).map(|_| false),
        Task::Store => {
            let script = if action == Action::Uninstall {
                STORE_UNINSTALL
            } else {
                STORE_REPAIR
            };
            powershell(script, Some(&app.id), 900).map(|_| false)
        }
    };
    let inventory = inventory()?;
    let remains = inventory.apps.iter().any(|entry| entry.id == app.id);
    let (text, failed) = describe(&app.name, action, result, remains);
    Ok(Finished {
        inventory,
        text,
        failed,
    })
}

fn start(file: &str, parameters: &str) -> Result<Option<i32>, String> {
    elevation::run_and_wait(OsStr::new(file), parameters, None, false).map_err(|failure| {
        match failure {
            Failure::Cancelled => failure.text(),
            Failure::Other(error) => format!("Its setup could not be started: {error}"),
        }
    })
}

/// `Ok(true)` when Windows must restart to finish.
fn msi_result(code: Option<i32>) -> Result<bool, String> {
    match code {
        Some(0) | None => Ok(false),
        Some(1641 | 3010) => Ok(true),
        Some(1602) => Err("Cancelled.".into()),
        Some(1605) => Err("Windows Installer no longer knows this app.".into()),
        Some(1612) => Err("The original setup file is missing.".into()),
        Some(1618) => Err("Another installation is running. Try again later.".into()),
        Some(code) => Err(format!("Windows Installer ended with error {code}.")),
    }
}

/// Text for a finished action, and whether it needs attention.
fn describe(
    name: &str,
    action: Action,
    result: Result<bool, String>,
    remains: bool,
) -> (String, bool) {
    match (result, action) {
        (Err(error), _) => (format!("{name}: {error}"), true),
        (Ok(restart), Action::Uninstall) if !remains => {
            let restart = if restart {
                " Restart the computer to finish."
            } else {
                ""
            };
            (format!("{name} was uninstalled.{restart}"), false)
        }
        (Ok(true), _) => (format!("{name}: restart the computer to finish."), false),
        // Many uninstallers start a second program and end at once.
        (Ok(false), Action::Uninstall) => (
            format!(
                "{name} is still installed. If its uninstaller is open, finish there. \
                 The list updates when you come back."
            ),
            false,
        ),
        (Ok(false), Action::Repair) => (format!("The repair of {name} ended."), false),
        (Ok(false), Action::Change) => (format!("The setup of {name} was closed."), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PRODUCT: &str = "{0123ABCD-0000-1111-2222-333344445555}";

    fn row(values: Value) -> Value {
        let mut row = json!({"id": "machine\\x", "key": "x", "name": "Example"});
        for (key, value) in values.as_object().unwrap() {
            row[key] = value.clone();
        }
        row
    }

    fn read(values: Value) -> Option<App> {
        program(&row(values), &|path| !path.contains("missing"))
    }

    #[test]
    fn splits_registered_commands() {
        let split = |command: &str| {
            split_command(command, &|path| {
                path == r"C:\Program Files\My App\uninst.exe" || path == r"C:\Program.exe"
            })
        };
        let pair = |file: &str, rest: &str| Some((file.to_owned(), rest.to_owned()));
        assert_eq!(
            split(r#""C:\A B\setup.exe" /x "D:\Y Z""#),
            pair(r"C:\A B\setup.exe", r#"/x "D:\Y Z""#)
        );
        assert_eq!(
            split(r"C:\Program Files\My App\uninst.exe /u"),
            pair(r"C:\Program Files\My App\uninst.exe", "/u")
        );
        assert_eq!(
            split("winget uninstall --product-code X"),
            pair("winget", "uninstall --product-code X")
        );
        // Nothing is started when the program is gone, not even a similar name.
        assert_eq!(split(r"C:\Program Files\Gone\uninst.exe /u"), None);
        for invalid in ["", "  ", "\"", "\"\" /x", "\"C:\\unclosed"] {
            assert_eq!(split(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn picks_the_safest_way_to_act() {
        let msi = read(json!({"msi": true, "key": PRODUCT, "uninstall": "MsiExec.exe /I{X}"}));
        let msi = msi.unwrap();
        assert_eq!(msi.uninstall, Some(Task::Msi(format!("/X{PRODUCT}"))));
        assert_eq!(msi.repair_action(), Some(Action::Repair));
        // A key that is no product code never reaches Windows Installer.
        let odd = read(json!({"msi": true, "key": "{x} /qn"})).unwrap();
        assert!(!odd.can_uninstall() && odd.repair.is_none());

        let bundle = read(json!({
            "bundle": r"C:\Cache\vc.exe", "modify": r#""C:\Cache\vc.exe" /modify"#
        }));
        assert_eq!(
            bundle.unwrap().repair,
            Some((
                Action::Repair,
                Task::Program(r"C:\Cache\vc.exe".into(), "/repair".into())
            ))
        );
        let change = read(json!({"modify": r#""C:\a.exe" modify"#})).unwrap();
        assert_eq!(change.repair_action(), Some(Action::Change));
        let repair = read(json!({"modify": r"C:\a.exe /repair"})).unwrap();
        assert_eq!(repair.repair_action(), Some(Action::Repair));
        let fixed = read(json!({
            "modify": r"C:\a.exe", "uninstall": r"C:\a.exe", "noModify": true, "noRemove": true
        }));
        let fixed = fixed.unwrap();
        assert!(!fixed.can_uninstall() && fixed.repair.is_none());
        assert!(read(json!({"release": "Hotfix"})).is_none());
    }

    #[test]
    fn finds_the_drive_of_an_app() {
        let drive = |values| read(values).unwrap().drive;
        assert_eq!(drive(json!({"location": "\"e:\\Games\\X\""})), Some('E'));
        assert_eq!(drive(json!({"icon": "\"D:\\App\\a.exe\",0"})), Some('D'));
        assert_eq!(
            drive(json!({"uninstall": r"E:\Steam\uninstall.exe"})),
            Some('E')
        );
        assert_eq!(drive(json!({"icon": r"C:\Windows\Installer\a.ico"})), None);
        assert_eq!(drive(json!({"uninstall": "winget uninstall X"})), None);
    }

    #[test]
    fn reads_dates_sizes_and_store_apps() {
        let app = read(json!({"date": "20260418", "size": "91000"})).unwrap();
        assert_eq!(
            (app.date.as_str(), app.size),
            ("2026-04-18", Some(91_000 * 1024))
        );
        let app = read(json!({"date": "4/18/2026", "size": ""})).unwrap();
        assert_eq!((app.date.as_str(), app.size), ("", None));
        let inventory = parse(
            &json!({"programs": [row(json!({}))], "store": [
                {"id": "A_1_x64", "name": "Also", "version": "1", "location": "D:\\WindowsApps\\A"},
                {"id": "B_1_x64", "name": "Broken", "version": "1", "location": ""}
            ], "problem": ""}),
            |_| true,
        );
        let names: Vec<_> = inventory.apps.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["Also", "Broken", "Example"]);
        assert!(inventory.apps[0].store && inventory.apps[0].drive == Some('D'));
        assert!(inventory.apps[0].repair.is_some() && inventory.apps[1].repair.is_none());
        assert!(inventory.problem.is_none() && inventory.apps[0].matches("also store"));
    }

    #[test]
    fn says_what_happened() {
        let text = |result, remains| describe("Example", Action::Uninstall, result, remains).0;
        assert!(text(Ok(false), false).contains("was uninstalled"));
        assert!(text(Ok(false), true).contains("still installed"));
        assert!(text(Ok(true), false).contains("Restart"));
        assert!(describe("Example", Action::Repair, msi_result(Some(1602)), true).1);
        assert_eq!(msi_result(Some(3010)), Ok(true));
    }

    #[test]
    fn an_entry_that_changed_is_never_started() {
        let app = read(json!({"uninstall": "vijideck-fixture /x"})).unwrap();
        let error = act(&app, Action::Uninstall).err().unwrap();
        assert!(error.contains("changed"), "{error}");
    }

    /// Registers a disposable entry for this user, whose uninstaller only removes that
    /// entry: `cargo test uninstalls_a_disposable -- --ignored`.
    #[test]
    #[ignore = "writes a temporary entry to the user's registry"]
    fn uninstalls_a_disposable_entry() {
        const KEY: &str =
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\VijiDeckFixture";
        let reg = |arguments: &[&str]| {
            let status = Command::new("reg.exe").args(arguments).status().unwrap();
            assert!(status.success());
        };
        let uninstall = format!("reg.exe delete {KEY} /f");
        reg(&[
            "add",
            KEY,
            "/v",
            "DisplayName",
            "/d",
            "VijiDeck fixture",
            "/f",
        ]);
        reg(&["add", KEY, "/v", "UninstallString", "/d", &uninstall, "/f"]);
        let apps = inventory().unwrap().apps;
        let app = apps.iter().find(|app| app.name == "VijiDeck fixture");
        let finished = act(app.unwrap(), Action::Uninstall).unwrap();
        assert!(!finished.failed, "{}", finished.text);
        assert_eq!(finished.text, "VijiDeck fixture was uninstalled.");
        assert_eq!(finished.inventory.apps.len(), apps.len() - 1);
    }

    /// `cargo test print_real_apps -- --ignored --nocapture` changes nothing.
    #[test]
    #[ignore = "reads the real system"]
    fn print_real_apps() {
        let inventory = inventory().unwrap();
        for app in &inventory.apps {
            println!("{app:?}");
        }
        println!("{} apps, {:?}", inventory.apps.len(), inventory.problem);
    }
}
