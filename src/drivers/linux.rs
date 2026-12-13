//! PCI drivers from `lspci`, firmware offers from fwupd, and package updates from
//! the distribution's package manager. No command here installs anything.
use super::{Driver, Inventory, Kind, Machine, Report, Source, Update, run};
use serde_json::Value;
use std::{fs, process::Command};

const FIRMWARE: &str = "fwupd";
const PACKAGES: &str = "Package manager";

pub(super) fn inventory() -> Result<Inventory, String> {
    let dmi = |name: &str| {
        fs::read_to_string(format!("/sys/class/dmi/id/{name}"))
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    };
    let kernel = sysinfo::System::kernel_version().unwrap_or_default();
    let machine = Machine {
        maker: dmi("sys_vendor"),
        model: dmi("product_name"),
        board_maker: dmi("board_vendor"),
        board: dmi("board_name"),
        bios: dmi("bios_version"),
        bios_date: day(&dmi("bios_date")),
        system: sysinfo::System::long_os_version().unwrap_or_default(),
        windows_11: false,
    };
    let mut command = Command::new("lspci");
    command.arg("-vmmk");
    // Minimal systems and virtual machines may not have lspci.
    let drivers = run(command, 15)
        .map(|output| {
            parse_devices(&output.text, &kernel, |module| {
                fs::read_to_string(format!("/sys/module/{module}/version"))
                    .ok()
                    .map(|version| version.trim().to_owned())
            })
        })
        .unwrap_or_default();
    Ok(Inventory { machine, drivers })
}

/// Firmware dates are written as `MM/DD/YYYY`.
fn day(date: &str) -> String {
    chrono::NaiveDate::parse_from_str(date, "%m/%d/%Y")
        .map_or_else(|_| date.to_owned(), |date| date.to_string())
}

/// Drivers without a version of their own are part of the kernel.
fn parse_devices(
    output: &str,
    kernel: &str,
    version: impl Fn(&str) -> Option<String>,
) -> Vec<Driver> {
    output
        .split("\n\n")
        .filter_map(|record| {
            let field = |name: &str| {
                record
                    .lines()
                    .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
                    .map(|value| value.trim().to_owned())
            };
            let module = field("Driver")?;
            let own = version(&module);
            Some(Driver {
                device: format!(
                    "{} {}",
                    field("Vendor").unwrap_or_default(),
                    field("Device").unwrap_or_default()
                )
                .trim()
                .to_owned(),
                class: field("Class").unwrap_or_default(),
                built_in: own.is_none(),
                version: own.unwrap_or_else(|| kernel.to_owned()),
                provider: module,
                ..Default::default()
            })
        })
        .collect()
}

pub(super) fn check(_: &Inventory, report: &mut Report) {
    let mut command = Command::new("fwupdmgr");
    command.args(["get-updates", "--json"]);
    report.add(
        FIRMWARE,
        match run(command, 60) {
            // fwupd exits with 2 when there is nothing to do.
            Ok(output) if matches!(output.code, Some(0 | 2)) => Ok(parse_firmware(&output.text)),
            Ok(output) => Err(output.error),
            Err(_) => Err("Install fwupd to check BIOS and device firmware.".into()),
        },
    );
    report.add(PACKAGES, packages());
}

fn parse_firmware(output: &str) -> Vec<Update> {
    let value: Value = serde_json::from_str(output).unwrap_or_default();
    value["Devices"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|device| {
            let text =
                |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_owned();
            let release = device["Releases"].as_array()?.first()?;
            Some(Update {
                kind: Kind::Firmware,
                title: format!("{} {}", text(device, "Vendor"), text(device, "Name"))
                    .trim()
                    .to_owned(),
                installed: text(device, "Version"),
                offered: text(release, "Version"),
                date: String::new(),
                origin: FIRMWARE,
                note: "Keep the computer plugged in while firmware updates.".into(),
                source: Source::Terminal("fwupdmgr update".into()),
                install: None,
                caution: false,
            })
        })
        .collect()
}

/// Uses the package lists already on this computer; refreshing them needs root.
fn packages() -> Result<Vec<Update>, String> {
    // Program, arguments, whether a line names an update, and the install command.
    type Manager = (
        &'static str,
        &'static [&'static str],
        fn(&str) -> bool,
        &'static str,
    );
    const MANAGERS: [Manager; 4] = [
        (
            "apt",
            &["list", "--upgradable"],
            |line| line.contains("[upgradable"),
            "sudo apt update && sudo apt upgrade",
        ),
        (
            "dnf",
            &["-q", "check-update"],
            |line| !line.starts_with(' ') && line.split_whitespace().count() == 3,
            "sudo dnf upgrade",
        ),
        (
            "checkupdates",
            &[],
            |line| line.contains("->"),
            "sudo pacman -Syu",
        ),
        (
            "zypper",
            &["-q", "list-updates"],
            |line| line.starts_with("v "),
            "sudo zypper update",
        ),
    ];
    for (program, arguments, is_update, install) in MANAGERS {
        let mut command = Command::new(program);
        command.args(arguments).env("LC_ALL", "C");
        let Ok(output) = run(command, 120) else {
            continue;
        };
        // dnf exits with 100 when updates exist, checkupdates with 2 when none do.
        if !matches!(output.code, Some(0 | 2 | 100)) {
            return Err(output.error);
        }
        let names: Vec<_> = output
            .text
            .lines()
            .filter(|line| is_update(line))
            .filter_map(|line| line.trim_start_matches("v | ").split(['/', ' ']).next())
            .collect();
        return Ok(package_update(&names, install).into_iter().collect());
    }
    Err("No supported package manager was found.".into())
}

fn package_update(names: &[&str], install: &str) -> Option<Update> {
    let drivers = names
        .iter()
        .filter(|name| {
            ["linux-image", "kernel", "linux-firmware", "nvidia", "mesa"]
                .iter()
                .any(|part| name.starts_with(part))
        })
        .count();
    (!names.is_empty()).then(|| Update {
        kind: Kind::System,
        title: format!("{} package updates", names.len()),
        installed: String::new(),
        offered: String::new(),
        date: String::new(),
        origin: PACKAGES,
        note: if drivers == 0 {
            String::new()
        } else {
            format!("{drivers} of them update the kernel, firmware or graphics drivers.")
        },
        source: Source::Terminal(install.into()),
        install: None,
        caution: false,
    })
}

pub(super) fn open(_: &Source) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_devices_that_have_a_driver() {
        let output = "Slot:\t00:00.0\nClass:\tHost bridge\nVendor:\tAMD\nDevice:\tRoot\n\n\
            Slot:\t01:00.0\nClass:\tVGA compatible controller\nVendor:\tNVIDIA\nDevice:\tCard\nDriver:\tnvidia\n\n\
            Slot:\t02:00.0\nClass:\tEthernet controller\nVendor:\tRealtek\nDevice:\tLAN\nDriver:\tr8169\n";
        let drivers = parse_devices(output, "6.8", |module| {
            (module == "nvidia").then(|| "620.1".into())
        });
        assert_eq!(drivers.len(), 2);
        assert_eq!(
            (drivers[0].version.as_str(), drivers[0].built_in),
            ("620.1", false)
        );
        assert_eq!(
            (drivers[1].version.as_str(), drivers[1].built_in),
            ("6.8", true)
        );
        assert_eq!(day("06/24/2026"), "2026-06-24");
        assert_eq!(day("unknown"), "unknown");
    }

    #[test]
    fn reads_firmware_and_package_updates() {
        let updates = parse_firmware(
            r#"{"Devices":[{"Name":"System Firmware","Vendor":"Dell","Version":"1.2","Releases":[{"Version":"1.3"},{"Version":"1.2"}]},{"Name":"No update"}]}"#,
        );
        assert_eq!(updates.len(), 1);
        assert_eq!(
            (updates[0].installed.as_str(), updates[0].offered.as_str()),
            ("1.2", "1.3")
        );
        assert!(parse_firmware("").is_empty());
        assert!(package_update(&[], "x").is_none());
        let update = package_update(&["linux-image-generic", "curl"], "x").unwrap();
        assert!(update.title.starts_with('2') && update.note.starts_with('1'));
    }
}
