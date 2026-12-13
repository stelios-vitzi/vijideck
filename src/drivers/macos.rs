//! macOS ships drivers and firmware with the system, so Software Update covers all.
use super::{Driver, Inventory, Kind, Machine, Report, Source, Update, run};
use serde_json::Value;
use std::process::Command;

const ORIGIN: &str = "Software Update";

pub(super) fn inventory() -> Result<Inventory, String> {
    let system = sysinfo::System::long_os_version().unwrap_or_default();
    let mut command = Command::new("system_profiler");
    command.args(["SPHardwareDataType", "-json"]);
    let output = run(command, 30)?;
    let value: Value = serde_json::from_str(&output.text).unwrap_or_default();
    let hardware = &value["SPHardwareDataType"][0];
    let text = |key: &str| hardware[key].as_str().unwrap_or_default().to_owned();
    Ok(Inventory {
        machine: Machine {
            maker: "Apple".into(),
            model: text("machine_name"),
            bios: text("boot_rom_version"),
            system: system.clone(),
            ..Default::default()
        },
        drivers: vec![Driver {
            device: "Drivers included with macOS".into(),
            provider: "Apple".into(),
            version: system,
            ..Default::default()
        }],
    })
}

pub(super) fn check(_: &Inventory, report: &mut Report) {
    let mut command = Command::new("softwareupdate");
    command.arg("--list");
    report.add(
        ORIGIN,
        run(command, 180).and_then(|output| {
            if output.code == Some(0) {
                Ok(parse_updates(&output.text))
            } else {
                Err(output.error)
            }
        }),
    );
}

/// Each update is a `* Label:` line followed by `Title: …, Version: …, …`.
fn parse_updates(output: &str) -> Vec<Update> {
    output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Title: "))
        .map(|line| {
            let (title, rest) = line.split_once(", Version: ").unwrap_or((line, ""));
            Update {
                kind: Kind::System,
                title: title.into(),
                installed: String::new(),
                offered: rest.split(',').next().unwrap_or_default().trim().into(),
                date: String::new(),
                origin: ORIGIN,
                note: String::new(),
                source: Source::SoftwareUpdate,
                install: None,
                caution: false,
            }
        })
        .collect()
}

pub(super) fn open(source: &Source) -> Result<(), String> {
    if *source != Source::SoftwareUpdate {
        return Ok(());
    }
    Command::new("open")
        .arg("x-apple.systempreferences:com.apple.Software-Update-Settings.extension")
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open Software Update: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_offered_updates() {
        let output = "Software Update found the following new or updated software:\n* Label: macOS 26.2\n\tTitle: macOS Tahoe 26.2, Version: 26.2, Size: 1KiB, Recommended: YES,\n";
        let updates = parse_updates(output);
        assert_eq!(updates.len(), 1);
        assert_eq!(
            (updates[0].title.as_str(), updates[0].offered.as_str()),
            ("macOS Tahoe 26.2", "26.2")
        );
        assert!(parse_updates("No new software available.").is_empty());
    }
}
