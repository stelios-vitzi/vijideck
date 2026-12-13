//! Driver inventory through WMI, and offers from the Windows Update service.
use super::{
    Driver, Install, Inventory, Kind, Machine, Report, Source, Update, install::valid_key, run,
    vendor::CHIPSET_CLASS,
};
use serde_json::Value;
use std::process::Command;

const ORIGIN: &str = "Windows Update";

fn powershell(script: &str, seconds: u64) -> Result<Value, String> {
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);
    let output = run(command, seconds)?;
    if output.code != Some(0) {
        let error = output.error.lines().next().unwrap_or_default().to_owned();
        return Err(if error.is_empty() {
            "Windows did not answer.".into()
        } else {
            error
        });
    }
    serde_json::from_str(output.text.trim_start_matches('\u{feff}'))
        .map_err(|_| "Windows gave an answer that could not be read.".into())
}

// Fixed, read-only queries: nothing is interpolated into these scripts.
const INVENTORY: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
function Day($date) { if ($date) { $date.ToUniversalTime().ToString('yyyy-MM-dd') } else { '' } }
function One($class) { try { Get-CimInstance $class -OperationTimeoutSec 15 | Select-Object -First 1 } catch { } }
$drivers = @(Get-CimInstance Win32_PnPSignedDriver -OperationTimeoutSec 50 |
    Where-Object { $_.DeviceName -and $_.DriverVersion } | ForEach-Object {
        [PSCustomObject]@{
            device = $_.DeviceName; class = [string]$_.DeviceClass; provider = [string]$_.DriverProviderName
            version = $_.DriverVersion; date = Day $_.DriverDate; id = [string]$_.HardWareID
        }
    })
$chipset = Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\AMD_Chipset_IODrivers' -ErrorAction SilentlyContinue
$computer = One Win32_ComputerSystem
$board = One Win32_BaseBoard
$bios = One Win32_BIOS
$system = One Win32_OperatingSystem
ConvertTo-Json -Compress -Depth 3 ([PSCustomObject]@{
    drivers = $drivers
    chipset = [string]$chipset.DisplayVersion
    maker = [string]$computer.Manufacturer; model = [string]$computer.Model
    boardMaker = [string]$board.Manufacturer; board = [string]$board.Product
    bios = [string]$bios.SMBIOSBIOSVersion; biosDate = Day $bios.ReleaseDate
    system = [string]$system.Caption; build = [string]$system.BuildNumber
})
"#;

// Searching needs no administrator permission. Nothing is downloaded or installed.
const SEARCH: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
try {
    $session = New-Object -ComObject Microsoft.Update.Session
    $session.ClientApplicationID = 'VijiDeck'
    $searcher = $session.CreateUpdateSearcher()
    $searcher.Online = $true
    $result = $searcher.Search('IsInstalled=0 and IsHidden=0')
} catch {
    $code = $_.Exception.HResult
    if ($_.Exception.InnerException) { $code = $_.Exception.InnerException.HResult }
    [Console]::Error.WriteLine('The update search failed (0x{0:X8}).' -f $code)
    exit 1
}
# 2 is success; 3 is success with errors in some sources.
if ($result.ResultCode -ne 2 -and $result.ResultCode -ne 3) {
    [Console]::Error.WriteLine('The update search did not finish.')
    exit 1
}
$rows = @(foreach ($update in $result.Updates) {
    [PSCustomObject]@{
        title = $update.Title; driver = ($update.Type -eq 2); class = [string]$update.DriverClass
        id = [string]$update.DriverHardwareID; model = [string]$update.DriverModel
        date = if ($update.DriverVerDate) { $update.DriverVerDate.ToString('yyyy-MM-dd') } else { '' }
        key = '{0}:{1}' -f $update.Identity.UpdateID, $update.Identity.RevisionNumber
        categories = @($update.Categories | ForEach-Object { $_.Name }) -join ', '
    }
})
ConvertTo-Json -Compress -Depth 3 ([PSCustomObject]@{ updates = $rows; partial = ($result.ResultCode -eq 3) })
"#;

pub(super) fn inventory() -> Result<Inventory, String> {
    powershell(INVENTORY, 90)
        .map(|value| parse_inventory(&value))
        .map_err(|error| format!("Installed drivers could not be read: {error}"))
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().trim().to_owned()
}

fn parse_inventory(value: &Value) -> Inventory {
    let mut drivers: Vec<_> = value["drivers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let provider = text(row, "provider");
            Driver {
                device: text(row, "device"),
                class: text(row, "class").to_uppercase(),
                built_in: provider == "Microsoft",
                provider,
                version: text(row, "version"),
                date: text(row, "date"),
                hardware_id: text(row, "id"),
            }
        })
        .collect();
    let chipset = text(value, "chipset");
    if !chipset.is_empty() {
        drivers.push(Driver {
            device: "AMD Chipset Software".into(),
            class: CHIPSET_CLASS.into(),
            provider: "AMD".into(),
            version: chipset,
            ..Default::default()
        });
    }
    let build = text(value, "build");
    Inventory {
        drivers,
        machine: Machine {
            maker: text(value, "maker"),
            model: text(value, "model"),
            board_maker: text(value, "boardMaker"),
            board: text(value, "board"),
            bios: text(value, "bios"),
            bios_date: text(value, "biosDate"),
            windows_11: build.parse::<u32>().is_ok_and(|build| build >= 22_000),
            system: format!(
                "{} (build {build})",
                text(value, "system").trim_start_matches("Microsoft ")
            ),
        },
    }
}

pub(super) fn check(inventory: &Inventory, report: &mut Report) {
    let result = powershell(SEARCH, 240);
    if let Ok(value) = &result
        && value["partial"] == true
    {
        report
            .problems
            .push(format!("{ORIGIN}: some update sources did not answer."));
    }
    report.add(
        ORIGIN,
        result.map(|value| parse_updates(&value, &inventory.drivers)),
    );
}

fn parse_updates(value: &Value, installed: &[Driver]) -> Vec<Update> {
    value["updates"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let title = text(row, "title");
            let install = Some(text(row, "key"))
                .filter(|key| valid_key(key))
                .map(Install::WindowsUpdate);
            if row["driver"] != true {
                return Update {
                    kind: Kind::System,
                    title,
                    installed: String::new(),
                    offered: String::new(),
                    date: String::new(),
                    origin: ORIGIN,
                    note: text(row, "categories"),
                    source: Source::WindowsUpdate,
                    install,
                    caution: false,
                };
            }
            let (id, date) = (text(row, "id"), text(row, "date"));
            let current = installed
                .iter()
                .find(|driver| !id.is_empty() && driver.hardware_id.eq_ignore_ascii_case(&id));
            let note = match current {
                None => "The device is not connected, or Windows lists it under another name.",
                Some(driver) if !driver.date.is_empty() && driver.date > date => {
                    "Older than the installed driver, so you can leave it."
                }
                Some(_) => "",
            };
            Update {
                kind: if text(row, "class").eq_ignore_ascii_case("firmware") {
                    Kind::Firmware
                } else {
                    Kind::Driver
                },
                offered: title_version(&title).unwrap_or_default(),
                title: current.map_or(title, |driver| driver.device.clone()),
                installed: current.map_or_else(String::new, |driver| driver.version.clone()),
                date,
                origin: ORIGIN,
                note: note.into(),
                source: Source::OptionalUpdates,
                install,
                caution: !note.is_empty(),
            }
        })
        .collect()
}

/// Driver titles end in a version, as in "DTS Driver Update (1.16.7.0)".
fn title_version(title: &str) -> Option<String> {
    let version = title.trim_end().strip_suffix(')')?.rsplit_once('(')?.1;
    (version.contains('.')
        && version
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.'))
    .then(|| version.to_owned())
}

pub(super) fn open(source: &Source) -> Result<(), String> {
    let page = match source {
        Source::WindowsUpdate => "ms-settings:windowsupdate",
        Source::OptionalUpdates => "ms-settings:windowsupdate-optionalupdates",
        _ => return Ok(()),
    };
    Command::new("explorer.exe")
        .arg(page)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open Windows Update: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_inventory_with_missing_values() {
        let inventory = parse_inventory(&json!({
            "drivers": [
                {"device": "Card ", "class": "Display", "provider": "NVIDIA", "version": "1.2", "date": "2026-07-22", "id": "PCI\\X"},
                {"device": "Disk", "class": null, "provider": "Microsoft", "version": "10.0"}
            ],
            "chipset": "7.01", "board": "Board", "build": "26300", "system": "Microsoft Windows 11 Pro"
        }));
        assert_eq!(inventory.drivers.len(), 3);
        assert_eq!(inventory.drivers[0].class, "DISPLAY");
        assert!(inventory.drivers[1].built_in && !inventory.drivers[0].built_in);
        assert_eq!(inventory.drivers[2].class, CHIPSET_CLASS);
        assert_eq!(inventory.machine.system, "Windows 11 Pro (build 26300)");
        assert!(inventory.machine.windows_11);
        assert!(
            !parse_inventory(&json!({"build": "19045"}))
                .machine
                .windows_11
        );
    }

    #[test]
    fn compares_offers_with_the_installed_driver() {
        let installed = [Driver {
            device: "DTS APO4x".into(),
            version: "1.14.8.0".into(),
            date: "2024-05-17".into(),
            hardware_id: "SWC\\VEN_DTSI&AID_DTSI2".into(),
            ..Default::default()
        }];
        let row = |title: &str, id: &str, class: &str, date: &str| json!({"title": title, "driver": true, "class": class, "id": id, "date": date});
        let value = json!({"updates": [
            row("DTS Driver Update (1.16.7.0)", "swc\\ven_dtsi&aid_dtsi2", "OtherHardware", "2026-09-10"),
            row("DTS Driver Update (1.0.0.0)", "swc\\ven_dtsi&aid_dtsi2", "OtherHardware", "2020-01-01"),
            row("LeMobile - Android ADB Interface", "usb\\x", "OtherHardware", "2016-08-28"),
            row("Surface (2.0)", "uefi\\res", "Firmware", "2026-01-01"),
            {"title": "2026-12 Security Update (KB1) (26300.1)", "driver": false, "categories": "Security Updates", "key": "0123abcd-0000-1111-2222-333344445555:1"}
        ]});
        let updates = parse_updates(&value, &installed);
        assert_eq!(
            (
                updates[0].title.as_str(),
                updates[0].installed.as_str(),
                updates[0].offered.as_str()
            ),
            ("DTS APO4x", "1.14.8.0", "1.16.7.0")
        );
        assert!(updates[0].note.is_empty());
        assert!(updates[1].note.starts_with("Older"));
        assert!(updates[2].note.contains("not connected") && updates[2].offered.is_empty());
        assert_eq!(updates[3].kind, Kind::Firmware);
        assert_eq!(updates[4].kind, Kind::System);
        assert!(updates[4].routine() && updates[0].install.is_none());
        assert!(!updates[0].caution && updates[1].caution && updates[2].caution);
        assert!(parse_updates(&json!({"updates": []}), &installed).is_empty());
    }
}
