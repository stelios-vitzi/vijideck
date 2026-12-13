//! The Drivers page: available updates and their installation, makers to check by
//! hand, and the inventory, which is kept between launches.
use crate::{
    drivers::{
        self, Driver, Install, Inventory, Kind, Machine, Outcome, Progress, Report, Source, Update,
    },
    storage::Storage,
    ui::*,
    worker,
};
use eframe::egui::{self, RichText};
use std::sync::{Arc, mpsc::Receiver};

type Job<T> = Option<Receiver<Result<T, String>>>;

const CACHE_KEY: &str = "drivers";

struct Installing {
    job: Receiver<Result<Outcome, String>>,
    progress: Arc<Progress>,
    count: usize,
}

#[derive(Default)]
pub struct Drivers {
    /// Whether the saved list was looked up.
    loaded: bool,
    inventory: Option<Inventory>,
    /// When the inventory was read, in Unix seconds.
    read_at: i64,
    report: Option<Report>,
    reading: Job<Inventory>,
    checking: Job<Report>,
    installing: Option<Installing>,
    /// Updates waiting for the user's confirmation.
    confirmation: Vec<Update>,
    /// The last installation's result and whether it needs attention.
    notice: Option<(String, bool)>,
    error: Option<String>,
    show_installed: bool,
    show_built_in: bool,
    query: String,
}

impl Drivers {
    pub fn poll(&mut self) {
        if let Some(result) = self.reading.as_ref().and_then(worker::poll) {
            self.reading = None;
            match result {
                Ok(inventory) => {
                    self.read_at = chrono::Utc::now().timestamp();
                    self.save(&inventory);
                    self.checking = Some({
                        let inventory = inventory.clone();
                        worker::spawn(move || Ok(drivers::check(&inventory)))
                    });
                    self.inventory = Some(inventory);
                }
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(result) = self.checking.as_ref().and_then(worker::poll) {
            self.checking = None;
            match result {
                Ok(report) => self.report = Some(report),
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(installing) = &self.installing
            && let Some(result) = worker::poll(&installing.job)
        {
            self.notice = Some(match result {
                Ok(outcome) => summary(&outcome, installing.count),
                Err(error) => (error, true),
            });
            self.installing = None;
            // The old offers no longer describe this computer.
            self.check();
        }
    }

    /// Shows the list saved by an earlier check. Nothing is read from the system.
    fn load(&mut self) {
        self.loaded = true;
        if self.inventory.is_some() {
            return;
        }
        let saved = Storage::open_cache().and_then(|s| s.load_cache(CACHE_KEY).ok().flatten());
        if let Some(saved) = saved {
            self.restore(&saved);
        }
    }

    fn restore(&mut self, saved: &serde_json::Value) {
        if let Some(inventory) = Inventory::from_json(&saved["inventory"]) {
            self.inventory = Some(inventory);
            self.read_at = saved["read_at"].as_i64().unwrap_or_default();
            self.show_installed = true;
        }
    }

    fn saved(&self, inventory: &Inventory) -> serde_json::Value {
        serde_json::json!({ "read_at": self.read_at, "inventory": inventory.to_json() })
    }

    fn save(&self, inventory: &Inventory) {
        let value = self.saved(inventory);
        if let Some(store) = Storage::open_cache()
            && let Err(error) = store.save_cache(CACHE_KEY, &value)
        {
            eprintln!("Could not save the driver list: {error}");
        }
    }

    /// Reads the installed drivers again, then looks for updates online.
    fn check(&mut self) {
        self.error = None;
        self.show_installed = false;
        self.reading = Some(worker::spawn(drivers::inventory));
    }

    fn busy(&self) -> bool {
        self.reading.is_some() || self.checking.is_some() || self.installing.is_some()
    }

    fn install(&mut self, updates: Vec<Update>) {
        let progress = Arc::new(Progress::default());
        let shared = progress.clone();
        self.notice = None;
        self.installing = Some(Installing {
            count: updates.len(),
            job: worker::spawn(move || Ok(drivers::install(&updates, &shared))),
            progress,
        });
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.loaded {
            self.load();
        }
        egui::CentralPanel::default()
            .frame(canvas(28))
            .show(ctx, |ui| {
                if self.inventory.is_none() {
                    self.first_check(ui);
                    return;
                }
                self.header(ui);
                ui.add_space(18.0);
                self.status(ui);
                let Some(inventory) = &self.inventory else {
                    return;
                };
                let offers = self.report.as_ref().map_or(0, |r| r.updates.len());
                let installed = inventory.drivers.iter().filter(|d| !d.built_in).count();
                ui.horizontal(|ui| {
                    let updates = if self.report.is_some() {
                        format!("Updates · {offers}")
                    } else {
                        "Updates".to_owned()
                    };
                    if tab(ui, !self.show_installed, &updates).clicked() {
                        self.show_installed = false;
                    }
                    let label = format!("Installed · {installed}");
                    if tab(ui, self.show_installed, &label).clicked() {
                        self.show_installed = true;
                    }
                    if self.show_installed {
                        ui.add_space(8.0);
                        text_input(ui, &mut self.query, "Search drivers…", 220.0);
                        ui.checkbox(&mut self.show_built_in, "Show built-in")
                            .on_hover_text("Drivers that are updated with the operating system");
                    }
                });
                ui.add_space(16.0);
                let mut request = None;
                egui::ScrollArea::vertical()
                    .id_salt(("drivers_scroll", self.show_installed))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Keeps the floating scrollbar off the buttons.
                        ui.set_width(ui.available_width() - 14.0);
                        if self.show_installed {
                            let query = self.query.trim().to_lowercase();
                            installed_list(ui, inventory, &query, self.show_built_in);
                        } else {
                            machine(ui, &inventory.machine);
                            ui.add_space(28.0);
                            let checking = self.reading.is_some() || self.checking.is_some();
                            let idle = !checking && self.installing.is_none();
                            request = updates(ui, self.report.as_ref(), checking, idle);
                        }
                        ui.add_space(24.0);
                    });
                match request {
                    Some(Request::Open(source)) => {
                        if let Err(error) = open(ui, &source) {
                            self.error = Some(error);
                        }
                    }
                    Some(Request::Install(updates)) => self.confirmation = updates,
                    None => {}
                }
            });
        self.confirm(ctx);
    }

    /// Shown until the first check has read the installed drivers.
    fn first_check(&mut self, ui: &mut egui::Ui) {
        ui.heading("Drivers");
        ui.label(RichText::new("Drivers, BIOS and operating system updates").color(MUTED));
        ui.add_space((ui.available_height() / 2.0 - 110.0).max(24.0));
        ui.vertical_centered(|ui| {
            if self.reading.is_some() {
                ui.add(egui::Spinner::new().size(28.0));
                ui.add_space(10.0);
                ui.label(RichText::new("Reading installed drivers…").font(light(23.0)));
                return;
            }
            ui.label(RichText::new("Find your drivers and their updates").font(light(23.0)));
            ui.add_space(4.0);
            ui.scope(|ui| {
                ui.set_max_width(460.0);
                caption(ui, CONTACTED);
            });
            ui.add_space(18.0);
            let button =
                egui::Button::new(RichText::new("Check now").font(medium(15.0)).color(ACCENT))
                    .min_size(egui::vec2(168.0, 42.0));
            if ui.add(button).clicked() {
                self.check();
            }
            if let Some(error) = &self.error {
                ui.add_space(14.0);
                ui.label(RichText::new(error).color(DANGER));
            }
        });
    }

    /// Errors, the running installation, and the result of the last one.
    fn status(&mut self, ui: &mut egui::Ui) {
        if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(DANGER));
            ui.add_space(8.0);
        }
        if let Some(installing) = &self.installing {
            ui.horizontal(|ui| {
                ui.spinner();
                if installing.progress.can_cancel() && ui.button("Cancel").clicked() {
                    installing.progress.cancel();
                }
                ui.add(egui::Label::new(installing.progress.text()).wrap());
            });
            ui.add_space(12.0);
        }
        if let Some((text, attention)) = &self.notice {
            let color = if *attention { WARNING } else { ACCENT };
            let mut dismissed = false;
            ui.horizontal(|ui| {
                dismissed = ui.small_button("Dismiss").clicked();
                ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
            });
            ui.add_space(12.0);
            if dismissed {
                self.notice = None;
            }
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading("Drivers");
                ui.label(RichText::new("Drivers, BIOS and operating system updates").color(MUTED));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.report.is_some() {
                    "Check again"
                } else {
                    "Check for updates"
                };
                let button = egui::Button::new(RichText::new(label).color(ACCENT));
                if ui
                    .add_enabled(!self.busy(), button)
                    .on_hover_text(CONTACTED)
                    .clicked()
                {
                    self.notice = None;
                    self.check();
                }
                if self.reading.is_some() || self.checking.is_some() {
                    ui.spinner();
                } else if let Some(read) = chrono::DateTime::from_timestamp(self.read_at, 0)
                    && self.read_at > 0
                {
                    let read = read.with_timezone(&chrono::Local);
                    caption(ui, &format!("List from {}", read.format("%Y-%m-%d %H:%M")));
                }
            });
        });
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        if self.confirmation.is_empty() {
            return;
        }
        let updates = &self.confirmation;
        let (title, accept) = match updates.len() {
            1 => ("Install this update?".to_owned(), "Install".to_owned()),
            count => (
                format!("Install {count} updates?"),
                format!("Install {count} updates"),
            ),
        };
        let modal = dialog(ctx, "drivers_confirm", 460.0, |ui| {
            ui.label(RichText::new(title).font(medium(20.0)));
            ui.add_space(8.0);
            let height = (ctx.content_rect().height() - 380.0).clamp(120.0, 260.0);
            egui::ScrollArea::vertical()
                .max_height(height)
                .show(ui, |ui| {
                    for (index, update) in updates.iter().enumerate() {
                        if index > 0 {
                            rule(ui);
                        }
                        chosen(ui, update);
                    }
                });
            ui.add_space(10.0);
            before_installing(ui, updates);
            ui.add_space(12.0);
            caption(ui, "Installing accepts the maker's license terms.");
            ui.add_space(12.0);
            dialog_buttons(ui, &accept, ACCENT)
        });
        let answer = modal.inner;
        if answer == Some(true) {
            let updates = std::mem::take(&mut self.confirmation);
            self.install(updates);
        } else if answer == Some(false) || modal.should_close() {
            self.confirmation.clear();
        }
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self, view: &str) {
        self.loaded = true;
        if view == "drivers-first" {
            return;
        }
        self.read_at = 1_797_000_000;
        let driver =
            |device: &str, class: &str, provider: &str, version: &str, date: &str| Driver {
                device: device.into(),
                class: class.into(),
                provider: provider.into(),
                version: version.into(),
                date: date.into(),
                ..Default::default()
            };
        self.inventory = Some(Inventory {
            machine: Machine {
                board_maker: "Example Computer Inc.".into(),
                board: "Example Board X1".into(),
                bios: "1020".into(),
                bios_date: "2026-01-15".into(),
                system: "Example OS 11 (build 26300)".into(),
                ..Default::default()
            },
            drivers: vec![
                driver(
                    "Example Graphics 9000",
                    "DISPLAY",
                    "Example",
                    "610.88",
                    "2026-07-22",
                ),
                driver(
                    "Example 2.5GbE Controller",
                    "NET",
                    "Example",
                    "1125.21",
                    "2024-09-03",
                ),
                driver(
                    "Example Bluetooth Adapter",
                    "BLUETOOTH",
                    "Example",
                    "1.1038",
                    "",
                ),
            ],
        });
        self.show_installed = view == "drivers-installed";
        if view == "drivers" || self.show_installed {
            return;
        }
        let update =
            |kind, title: &str, versions: (&str, &str), note: &str, source| drivers::Update {
                kind,
                title: title.into(),
                installed: versions.0.into(),
                offered: versions.1.into(),
                date: "2026-10-27".into(),
                origin: "Example",
                note: note.into(),
                install: (kind != Kind::Firmware).then(|| Install::WindowsUpdate("example".into())),
                caution: false,
                source,
            };
        let page = || Source::Page("https://example.com".into());
        self.report = Some(Report {
            updates: vec![
                update(
                    Kind::Firmware,
                    "Example Board X1 BIOS",
                    ("1020", "1104"),
                    "Read the maker's steps first. An interrupted BIOS update can stop the computer from starting.",
                    page(),
                ),
                update(
                    Kind::System,
                    "2026-12 Security Update (KB0000000)",
                    ("", ""),
                    "Security Updates",
                    Source::WindowsUpdate,
                ),
                update(
                    Kind::Driver,
                    "Example Graphics 9000",
                    ("610.88", "621.47"),
                    "",
                    page(),
                ),
                update(
                    Kind::Driver,
                    "Example 2.5GbE Controller",
                    ("1125.21", "1125.27"),
                    "Download name: Example 2.5GbE LAN driver",
                    Source::Terminal("example update".into()),
                ),
            ],
            manual: vec![drivers::Manual {
                subject: "Example Wi-Fi".into(),
                reason: "This maker has no automatic list.",
                url: "https://example.com",
            }],
            problems: vec!["Example: the service did not answer.".into()],
            checked: vec!["Example"],
        });
        if view == "drivers-confirm-one" {
            let mut update = update(
                Kind::Driver,
                "Example Bluetooth Adapter with a long product name for Example Board X1",
                ("1.1038", "1.1012"),
                "Older than the installed driver.",
                page(),
            );
            update.install = Some(Install::Asus {
                url: "https://example.com".into(),
                sha256: String::new(),
            });
            update.caution = true;
            self.confirmation = vec![update];
        } else if view == "drivers-confirm"
            && let Some(report) = &self.report
        {
            self.confirmation = report
                .updates
                .iter()
                .filter(|u| u.routine())
                .cloned()
                .collect();
        }
    }
}

const CONTACTED: &str = if cfg!(windows) {
    "Asks Windows Update. Also sends the board model to ASUS on ASUS boards, \
     and asks NVIDIA when an NVIDIA card is installed."
} else if cfg!(target_os = "linux") {
    "Asks fwupd and the package manager. Also sends the board model to ASUS on ASUS boards."
} else {
    "Asks Apple's Software Update."
};

/// Text for a finished installation, and whether it needs attention.
fn summary(outcome: &Outcome, count: usize) -> (String, bool) {
    let mut lines = outcome.failures.clone();
    if outcome.failures.is_empty() {
        lines.push(match count {
            1 => "The installation finished.".into(),
            count => format!("The installation of {count} updates finished."),
        });
    }
    if outcome.restart {
        lines.push("Restart the computer to finish.".into());
    }
    (lines.join("\n"), !outcome.failures.is_empty())
}

/// What the user asks for on the Updates page.
enum Request {
    Open(Source),
    Install(Vec<Update>),
}

fn open(ui: &egui::Ui, source: &Source) -> Result<(), String> {
    match source {
        Source::Page(url) => {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            Ok(())
        }
        Source::Terminal(command) => {
            ui.ctx().copy_text(command.clone());
            Ok(())
        }
        _ => drivers::open(source),
    }
}

/// The installed board, BIOS, and system, separated by space.
fn machine(ui: &mut egui::Ui, machine: &Machine) {
    let known = |text: &str| !text.is_empty() && !text.starts_with("To be filled");
    let model = if known(&machine.board) {
        format!("{} {}", machine.board_maker, machine.board)
    } else {
        format!("{} {}", machine.maker, machine.model)
    };
    let bios = if machine.bios_date.is_empty() {
        machine.bios.clone()
    } else {
        format!("{} · {}", machine.bios, machine.bios_date)
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 40.0;
        for (label, value) in [
            ("Board", model.trim()),
            ("BIOS", &bios),
            ("System", &machine.system),
        ] {
            if known(value) {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    caption(ui, label);
                    ui.add(egui::Label::new(value).selectable(true));
                });
            }
        }
    });
}

/// `idle` allows new installations.
fn updates(
    ui: &mut egui::Ui,
    report: Option<&Report>,
    checking: bool,
    idle: bool,
) -> Option<Request> {
    let mut request = None;
    if checking {
        ui.horizontal(|ui| {
            ui.spinner();
            caption(ui, "Looking for updates. This can take a minute.");
        });
        ui.add_space(20.0);
    }
    let Some(report) = report else {
        if !checking {
            ui.label(RichText::new("Not checked since VijiDeck started.").font(light(23.0)));
            ui.add_space(2.0);
            caption(ui, CONTACTED);
        }
        return None;
    };
    for problem in &report.problems {
        ui.label(RichText::new(problem).size(13.0).color(WARNING));
    }
    if !report.problems.is_empty() {
        ui.add_space(16.0);
    }
    if report.updates.is_empty() && !report.checked.is_empty() {
        ui.label(RichText::new("No updates found.").font(light(23.0)));
        caption(ui, &format!("Checked: {}", report.checked.join(", ")));
        ui.add_space(24.0);
    }
    let routine: Vec<_> = report.updates.iter().filter(|u| u.routine()).collect();
    if routine.len() > 1 {
        let label = format!("Update all · {}", routine.len());
        let button = egui::Button::new(RichText::new(label).color(ACCENT));
        if ui
            .add_enabled(idle, button)
            .on_hover_text("Leaves out BIOS and firmware, and offers with a warning")
            .clicked()
        {
            request = Some(Request::Install(routine.into_iter().cloned().collect()));
        }
        ui.add_space(20.0);
    }
    for kind in Kind::ALL {
        let mut rows = report.updates.iter().filter(|u| u.kind == kind).peekable();
        if rows.peek().is_none() {
            continue;
        }
        eyebrow(ui, kind.label());
        ui.add_space(4.0);
        for (index, update) in rows.enumerate() {
            if index > 0 {
                rule(ui);
            }
            let (button, hint) = match &update.source {
                Source::WindowsUpdate => ("Open Windows Update", String::new()),
                Source::OptionalUpdates => (
                    "Open Windows Update",
                    "Listed under Optional updates, Driver updates".to_owned(),
                ),
                Source::SoftwareUpdate => ("Open Software Update", String::new()),
                Source::Page(url) => ("Open download page", url.clone()),
                Source::Terminal(command) => ("Copy command", command.clone()),
            };
            let action = Action {
                install: update.install.is_some(),
                enabled: idle,
                open: button,
                hint: &hint,
            };
            let clicked = row(ui, (kind, index), action, |ui| {
                ui.label(RichText::new(&update.title).font(medium(14.0)));
                let versions = versions(update);
                if !versions.is_empty() {
                    ui.label(RichText::new(versions).monospace().size(13.0).color(G_MEM));
                }
                let mut details = vec![update.origin];
                details.extend(
                    [update.date.as_str(), update.note.as_str()]
                        .into_iter()
                        .filter(|text| !text.is_empty()),
                );
                caption(ui, &details.join(" · "));
            });
            match clicked {
                Some(Clicked::Install) => request = Some(Request::Install(vec![update.clone()])),
                Some(Clicked::Open) => request = Some(Request::Open(update.source.clone())),
                None => {}
            }
        }
        ui.add_space(28.0);
    }
    if !report.manual.is_empty() {
        eyebrow(ui, "Check by hand");
        ui.add_space(4.0);
        for (index, manual) in report.manual.iter().enumerate() {
            if index > 0 {
                rule(ui);
            }
            let action = Action {
                install: false,
                enabled: true,
                open: "Open page",
                hint: manual.url,
            };
            let clicked = row(ui, ("manual", index), action, |ui| {
                ui.label(RichText::new(&manual.subject).font(medium(14.0)));
                caption(ui, manual.reason);
            });
            if clicked.is_some() {
                request = Some(Request::Open(Source::Page(manual.url.into())));
            }
        }
    }
    request
}

fn versions(update: &Update) -> String {
    match (update.installed.as_str(), update.offered.as_str()) {
        ("", "") => String::new(),
        ("", offered) => offered.to_owned(),
        (installed, "") => format!("{installed} installed"),
        (installed, offered) => format!("{installed} → {offered}"),
    }
}

/// An update in the confirmation.
fn chosen(ui: &mut egui::Ui, update: &Update) {
    ui.add_space(4.0);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.add(egui::Label::new(RichText::new(&update.title).font(medium(14.0))).wrap());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size.y = 0.0;
            let versions = versions(update);
            if !versions.is_empty() {
                ui.label(RichText::new(versions).monospace().size(12.0).color(G_MEM));
            }
            caption(ui, update.origin);
        });
        if update.caution && !update.note.is_empty() {
            let note = RichText::new(&update.note).size(12.0).color(WARNING);
            ui.add(egui::Label::new(note).wrap());
        }
    });
    ui.add_space(4.0);
}

/// What the user should know before accepting.
fn before_installing(ui: &mut egui::Ui, updates: &[Update]) {
    let asus = updates
        .iter()
        .any(|update| matches!(update.install, Some(Install::Asus { .. })));
    panel(SURFACE, 14).corner_radius(8).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.label(RichText::new("Save your work first").font(medium(13.0)));
        let mut notes = vec![
            "The screen, sound or network can stop for a moment.",
            "Windows will ask for administrator permission.",
            "VijiDeck never restarts the computer.",
        ];
        if asus {
            notes.push("ASUS opens its own setup window. Finish the installation there.");
        }
        for note in notes {
            ui.add(egui::Label::new(RichText::new(note).size(13.0).color(TEXT_2)).wrap());
        }
    });
}

struct Action<'a> {
    /// Offers "Update now", with opening the source as the second choice.
    install: bool,
    enabled: bool,
    open: &'a str,
    hint: &'a str,
}

enum Clicked {
    Install,
    Open,
}

/// Text on the left and its buttons on the right.
fn row(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    action: Action<'_>,
    contents: impl FnOnce(&mut egui::Ui),
) -> Option<Clicked> {
    const BUTTON: f32 = 168.0;
    let mut clicked = None;
    ui.add_space(8.0);
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            let width = (ui.available_width() - BUTTON - 24.0).max(160.0);
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 3.0;
                contents(ui);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut hint = action.hint.to_owned();
                let open = if action.install {
                    let update = egui::Button::new(RichText::new("Update now").color(ACCENT));
                    if ui
                        .add_enabled_ui(action.enabled, |ui| ui.add_sized([110.0, 32.0], update))
                        .inner
                        .clicked()
                    {
                        clicked = Some(Clicked::Install);
                    }
                    hint = format!("{}\n{hint}", action.open).trim_end().to_owned();
                    ui.add_sized(
                        [BUTTON - 120.0, 32.0],
                        egui::Button::new(RichText::new("Open").color(MUTED)).frame(false),
                    )
                } else {
                    ui.add_sized([BUTTON, 32.0], egui::Button::new(action.open))
                };
                let open = if hint.is_empty() {
                    open
                } else {
                    open.on_hover_text(hint)
                };
                if open.clicked() {
                    clicked = Some(Clicked::Open);
                }
            });
        });
    });
    ui.add_space(8.0);
    clicked
}

fn matches(driver: &Driver, query: &str) -> bool {
    query.split_whitespace().all(|word| {
        [
            &driver.device,
            &driver.class,
            &driver.provider,
            &driver.version,
        ]
        .iter()
        .any(|text| text.to_lowercase().contains(word))
    })
}

fn installed_list(ui: &mut egui::Ui, inventory: &Inventory, query: &str, built_in: bool) {
    let rows: Vec<_> = inventory
        .drivers
        .iter()
        .filter(|driver| (built_in || !driver.built_in) && matches(driver, query))
        .collect();
    if rows.is_empty() {
        caption(ui, "No drivers to show.");
        return;
    }
    let details = 210.0;
    for (index, driver) in rows.into_iter().enumerate() {
        if index > 0 {
            rule(ui);
        }
        ui.horizontal(|ui| {
            let width = (ui.available_width() - details - 20.0).max(160.0);
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(&driver.device).truncate());
                let class = driver.class.to_lowercase();
                let about = [driver.provider.as_str(), class.as_str()]
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                ui.add(egui::Label::new(RichText::new(about).size(12.0).color(MUTED)).truncate());
            });
            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(
                    egui::Label::new(
                        RichText::new(&driver.version)
                            .monospace()
                            .size(13.0)
                            .color(TEXT_2),
                    )
                    .truncate()
                    .selectable(true),
                );
                caption(ui, &driver.date);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_launch_starts_with_the_saved_list() {
        let inventory = Inventory {
            drivers: vec![Driver {
                device: "Card".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let first = Drivers {
            read_at: 5,
            ..Default::default()
        };
        let mut next = Drivers::default();
        next.restore(&first.saved(&inventory));
        assert_eq!((next.inventory, next.read_at), (Some(inventory), 5));
        assert!(next.show_installed && next.report.is_none());
        let mut damaged = Drivers::default();
        damaged.restore(&serde_json::json!({"read_at": 5}));
        assert!(damaged.inventory.is_none() && !damaged.show_installed);
    }

    #[test]
    fn summarizes_an_installation() {
        let mut outcome = Outcome::default();
        assert_eq!(
            summary(&outcome, 1),
            ("The installation finished.".into(), false)
        );
        outcome.restart = true;
        assert!(summary(&outcome, 2).0.contains("Restart"));
        outcome.failures = vec!["Card: failed".into()];
        let (text, attention) = summary(&outcome, 2);
        assert!(attention && text.starts_with("Card: failed") && text.contains("Restart"));
        assert!(!text.contains("finished"));
    }

    #[test]
    fn search_requires_every_word() {
        let driver = Driver {
            device: "Example Wi-Fi".into(),
            provider: "Maker".into(),
            ..Default::default()
        };
        assert!(matches(&driver, "") && matches(&driver, "wi-fi maker"));
        assert!(!matches(&driver, "wi-fi other"));
    }
}
