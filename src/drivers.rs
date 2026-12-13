//! Installed drivers and firmware, and the updates offered for them.
//!
//! `inventory` only reads the machine. `check` goes online, and `install` changes the
//! system, so both must follow a user action. Updates that cannot be installed from
//! here, such as a BIOS, say where to get them instead.
#[cfg(windows)]
#[path = "drivers/install.rs"]
mod install;
#[cfg_attr(windows, path = "drivers/windows.rs")]
#[cfg_attr(target_os = "linux", path = "drivers/linux.rs")]
#[cfg_attr(target_os = "macos", path = "drivers/macos.rs")]
mod platform;
mod vendor;

#[cfg(windows)]
pub use install::{HELPER_ARGUMENT, run_helper};

use crate::command::{self, Limits};
use serde_json::{Value, json};
use std::{
    cmp::Ordering,
    process::Command,
    sync::{
        Mutex, PoisonError,
        atomic::{self, AtomicBool},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Firmware,
    System,
    Driver,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Firmware, Self::System, Self::Driver];

    pub fn label(self) -> &'static str {
        match self {
            Self::Firmware => "BIOS and firmware",
            Self::System => "Operating system",
            Self::Driver => "Drivers",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Driver {
    pub device: String,
    pub class: String,
    pub provider: String,
    pub version: String,
    /// `YYYY-MM-DD`, or empty when not reported.
    pub date: String,
    pub hardware_id: String,
    /// Ships with the operating system and is updated with it.
    pub built_in: bool,
}

/// The computer or motherboard maker and the installed BIOS.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub maker: String,
    pub model: String,
    pub board_maker: String,
    pub board: String,
    pub bios: String,
    pub bios_date: String,
    pub system: String,
    /// Windows 11 rather than an earlier version.
    pub windows_11: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    pub machine: Machine,
    pub drivers: Vec<Driver>,
}

impl Inventory {
    /// The form kept between launches.
    pub fn to_json(&self) -> Value {
        let m = &self.machine;
        let drivers: Vec<_> = self
            .drivers
            .iter()
            .map(|d| {
                json!([
                    d.device,
                    d.class,
                    d.provider,
                    d.version,
                    d.date,
                    d.hardware_id,
                    d.built_in
                ])
            })
            .collect();
        json!({
            "machine": [m.maker, m.model, m.board_maker, m.board, m.bios, m.bios_date, m.system],
            "windows_11": m.windows_11,
            "drivers": drivers,
        })
    }

    /// `None` when the saved value has another form or lists nothing.
    pub fn from_json(value: &Value) -> Option<Self> {
        let text = |row: &Value, index: usize| row[index].as_str().map(str::to_owned);
        let m = &value["machine"];
        let drivers: Vec<_> = value["drivers"]
            .as_array()?
            .iter()
            .map(|d| {
                Some(Driver {
                    device: text(d, 0)?,
                    class: text(d, 1)?,
                    provider: text(d, 2)?,
                    version: text(d, 3)?,
                    date: text(d, 4)?,
                    hardware_id: text(d, 5)?,
                    built_in: d[6].as_bool()?,
                })
            })
            .collect::<Option<_>>()?;
        (!drivers.is_empty()).then_some(Self {
            machine: Machine {
                maker: text(m, 0)?,
                model: text(m, 1)?,
                board_maker: text(m, 2)?,
                board: text(m, 3)?,
                bios: text(m, 4)?,
                bios_date: text(m, 5)?,
                system: text(m, 6)?,
                windows_11: value["windows_11"].as_bool()?,
            },
            drivers,
        })
    }
}

/// Where the user gets an update.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    #[cfg_attr(not(windows), allow(dead_code))]
    WindowsUpdate,
    #[cfg_attr(not(windows), allow(dead_code))]
    OptionalUpdates,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    SoftwareUpdate,
    Page(String),
    /// A command to run in a terminal.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Terminal(String),
}

/// How VijiDeck can install an update itself.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Install {
    /// The identity Windows Update gave it.
    WindowsUpdate(String),
    /// A zip file with ASUS's own setup.
    Asus {
        url: String,
        sha256: String,
    },
    Nvidia {
        url: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub kind: Kind,
    pub title: String,
    pub installed: String,
    pub offered: String,
    pub date: String,
    /// Who offers it, for example "Windows Update".
    pub origin: &'static str,
    pub note: String,
    pub source: Source,
    pub install: Option<Install>,
    /// The user should decide on this one, for example because it is older than
    /// the installed driver.
    pub caution: bool,
}

impl Update {
    /// Whether "Update all" includes it. Firmware is always a separate decision.
    pub fn routine(&self) -> bool {
        self.install.is_some() && !self.caution && self.kind != Kind::Firmware
    }
}

/// Shared between the installing worker and the page.
#[derive(Default)]
pub struct Progress {
    text: Mutex<String>,
    cancel: AtomicBool,
    installing: AtomicBool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Progress {
    pub fn text(&self) -> String {
        self.text
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn say(&self, text: &str) {
        *self.text.lock().unwrap_or_else(PoisonError::into_inner) = text.into();
    }

    /// Only downloads can be cancelled. Stopping an installation halfway could
    /// leave a device without a driver.
    pub fn can_cancel(&self) -> bool {
        !self.installing.load(atomic::Ordering::Relaxed) && !self.cancelled()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, atomic::Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(atomic::Ordering::Relaxed)
    }

    fn installing(&self) {
        self.installing.store(true, atomic::Ordering::Relaxed);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    pub restart: bool,
    pub failures: Vec<String>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Outcome {
    /// Records one result, where `Ok(true)` asks for a restart.
    fn add(&mut self, subject: &str, result: Result<bool, String>) {
        match result {
            Ok(restart) => self.restart |= restart,
            Err(error) => self.failures.push(format!("{subject}: {error}")),
        }
    }
}

/// A maker whose updates cannot be read automatically.
#[derive(Clone, Debug, PartialEq)]
pub struct Manual {
    pub subject: String,
    pub reason: &'static str,
    pub url: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub updates: Vec<Update>,
    pub manual: Vec<Manual>,
    /// Sources that could not be checked, so the list may be incomplete.
    pub problems: Vec<String>,
    /// Sources that answered.
    pub checked: Vec<&'static str>,
}

impl Report {
    /// Adds the updates of one source, or records why it is missing.
    fn add(&mut self, origin: &'static str, result: Result<Vec<Update>, String>) {
        match result {
            Ok(updates) => {
                self.checked.push(origin);
                self.updates.extend(updates);
            }
            Err(error) => self.problems.push(format!("{origin}: {error}")),
        }
    }
}

pub fn inventory() -> Result<Inventory, String> {
    let mut inventory = platform::inventory()?;
    inventory.drivers.sort_by(|a, b| {
        (a.built_in, a.device.to_lowercase(), &a.version).cmp(&(
            b.built_in,
            b.device.to_lowercase(),
            &b.version,
        ))
    });
    // Several identical devices, such as USB hubs, share one driver.
    inventory
        .drivers
        .dedup_by(|a, b| a.device == b.device && a.version == b.version && a.class == b.class);
    Ok(inventory)
}

/// Looks for updates online.
pub fn check(inventory: &Inventory) -> Report {
    let mut report = Report::default();
    std::thread::scope(|scope| {
        let platform = scope.spawn(|| {
            let mut report = Report::default();
            platform::check(inventory, &mut report);
            report
        });
        vendor::check(inventory, &mut report);
        match platform.join() {
            Ok(system) => {
                report.updates.extend(system.updates);
                report.problems.extend(system.problems);
                report.checked.extend(system.checked);
            }
            Err(_) => report
                .problems
                .push("The system update check stopped unexpectedly.".into()),
        }
    });
    report
        .updates
        .sort_by(|a, b| (a.kind, &a.title).cmp(&(b.kind, &b.title)));
    report
}

/// Downloads and installs the updates that have an [`Install`].
#[cfg(windows)]
pub fn install(updates: &[Update], progress: &Progress) -> Outcome {
    install::install(updates, progress)
}

#[cfg(not(windows))]
pub fn install(_: &[Update], _: &Progress) -> Outcome {
    Outcome::default()
}

/// Opens the place an update comes from. `Terminal` commands are only copied.
pub fn open(source: &Source) -> Result<(), String> {
    platform::open(source)
}

/// Compares dotted numeric versions. `None` when either one has other characters.
fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let parse = |version: &str| -> Option<Vec<u64>> {
        version.split('.').map(|part| part.parse().ok()).collect()
    };
    let (mut a, mut b) = (parse(a)?, parse(b)?);
    let length = a.len().max(b.len());
    a.resize(length, 0);
    b.resize(length, 0);
    Some(a.cmp(&b))
}

fn newer(offered: &str, installed: &str) -> bool {
    compare_versions(offered, installed) == Some(Ordering::Greater)
}

struct Output {
    code: Option<i32>,
    text: String,
    error: String,
}

fn run(command: Command, seconds: u64) -> Result<Output, String> {
    let output = command::capture(
        command,
        Limits {
            timeout: Duration::from_secs(seconds),
            output_bytes: 8 * 1024 * 1024,
        },
    )
    .map_err(|error| error.to_string())?;
    Ok(Output {
        code: output.status.code(),
        text: String::from_utf8_lossy(&output.stdout).into_owned(),
        error: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_as_numbers() {
        assert!(newer("4005", "3886"));
        assert!(newer("1125.27.50.919", "1125.21.903.2024"));
        assert!(newer("8.09.10.2141", "7.01.08.129"));
        assert!(!newer("6.0.9686.1", "6.0.9686.1"));
        assert!(!newer("1.2", "1.2.0"));
        assert!(!newer("1.2b", "1.1"), "unknown formats are never offered");
        assert!(!newer("", "1.1"));
    }

    #[test]
    fn a_failed_source_is_reported_and_not_counted_as_checked() {
        let mut report = Report::default();
        report.add("Good", Ok(Vec::new()));
        report.add("Bad", Err("offline".into()));
        assert_eq!(report.checked, ["Good"]);
        assert_eq!(report.problems, ["Bad: offline"]);
    }

    #[test]
    fn a_saved_inventory_is_read_back_and_damage_is_ignored() {
        let inventory = Inventory {
            machine: Machine {
                board: "Board".into(),
                windows_11: true,
                ..Default::default()
            },
            drivers: vec![Driver {
                device: "Card".into(),
                hardware_id: "PCI\\X".into(),
                built_in: true,
                ..Default::default()
            }],
        };
        let mut saved = inventory.to_json();
        assert_eq!(Inventory::from_json(&saved), Some(inventory));
        saved["drivers"][0][3] = json!(5);
        assert_eq!(Inventory::from_json(&saved), None);
        assert_eq!(Inventory::from_json(&Inventory::default().to_json()), None);
        assert_eq!(Inventory::from_json(&json!("junk")), None);
    }

    #[test]
    fn update_all_leaves_out_firmware_and_doubtful_offers() {
        let update = |kind, install, caution| Update {
            kind,
            title: String::new(),
            installed: String::new(),
            offered: String::new(),
            date: String::new(),
            origin: "Example",
            note: String::new(),
            source: Source::WindowsUpdate,
            install,
            caution,
        };
        let install = || Some(Install::WindowsUpdate("key".into()));
        assert!(update(Kind::Driver, install(), false).routine());
        assert!(update(Kind::System, install(), false).routine());
        assert!(!update(Kind::Driver, install(), true).routine());
        assert!(!update(Kind::Firmware, install(), false).routine());
        assert!(!update(Kind::Driver, None, false).routine());
    }

    /// Reads this computer and goes online: `cargo test print_real_drivers -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads the real system and uses the internet"]
    fn print_real_drivers() {
        let inventory = inventory().unwrap();
        println!("{:#?}", inventory.machine);
        for driver in inventory.drivers.iter().filter(|d| !d.built_in) {
            println!("{driver:?}");
        }
        println!("{:#?}", check(&inventory));
    }
}
