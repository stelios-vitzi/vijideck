//! The Startup apps tab of Processes: what starts at sign-in, with a switch for each.
use crate::{
    app_icons,
    processes::{Page, folder_button, page_tabs},
    startup::{self, Entry, Inventory},
    ui::*,
    worker,
};
use eframe::egui::{self, RichText};
use egui_extras::{Column, TableBuilder};
use std::{path::PathBuf, sync::mpsc::Receiver};

type Job<T> = Option<Receiver<Result<T, String>>>;

#[derive(Clone, Copy, Default, PartialEq)]
enum Filter {
    #[default]
    All,
    Enabled,
    Disabled,
}

impl Filter {
    const ALL: [Self; 3] = [Self::All, Self::Enabled, Self::Disabled];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All states",
            Self::Enabled => "Enabled",
            Self::Disabled => "Disabled",
        }
    }

    fn accepts(self, entry: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::Enabled => entry.enabled,
            Self::Disabled => !entry.enabled,
        }
    }
}

enum Request {
    Set(Entry, bool),
    Show(PathBuf),
}

#[derive(Default)]
pub struct Startup {
    inventory: Option<Inventory>,
    reading: Job<Inventory>,
    changing: Job<Inventory>,
    showing: Job<()>,
    /// Shown once the running change succeeds.
    success: String,
    notice: Option<(String, bool)>,
    error: Option<String>,
    query: String,
    filter: Filter,
}

impl Startup {
    pub fn poll(&mut self) {
        if let Some(result) = self.reading.as_ref().and_then(worker::poll) {
            self.reading = None;
            match result {
                Ok(inventory) => self.inventory = Some(inventory),
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(result) = self.changing.as_ref().and_then(worker::poll) {
            self.changing = None;
            self.notice = Some(match result {
                Ok(inventory) => {
                    self.inventory = Some(inventory);
                    (std::mem::take(&mut self.success), false)
                }
                Err(error) => (error, true),
            });
        }
        if let Some(result) = self.showing.as_ref().and_then(worker::poll) {
            self.showing = None;
            if let Err(error) = result {
                self.notice = Some((error, true));
            }
        }
    }

    fn read(&mut self) {
        self.error = None;
        self.reading = Some(worker::spawn(startup::inventory));
    }

    fn act(&mut self, request: Request) {
        self.notice = None;
        match request {
            Request::Set(entry, enabled) => {
                self.success = if enabled {
                    format!("{} starts at the next sign-in.", entry.name)
                } else {
                    format!("{} no longer starts at sign-in.", entry.name)
                };
                self.changing = Some(worker::spawn(move || startup::set(&entry, enabled)));
            }
            Request::Show(file) => {
                self.showing = Some(worker::spawn(move || crate::file_manager::show(&file)));
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, page: &mut Page) {
        if self.inventory.is_none() && self.reading.is_none() && self.error.is_none() {
            self.read();
        }
        egui::CentralPanel::default()
            .frame(canvas(28))
            .show(ctx, |ui| {
                page_tabs(ui, page);
                self.header(ui);
                ui.add_space(18.0);
                self.status(ui);
                let Some(inventory) = &self.inventory else {
                    if self.reading.is_some() {
                        caption(ui, "Reading startup apps…");
                    }
                    return;
                };
                if let Some(problem) = &inventory.problem {
                    ui.label(RichText::new(problem).size(13.0).color(WARNING));
                    ui.add_space(8.0);
                }
                ui.horizontal_wrapped(|ui| {
                    text_input(ui, &mut self.query, "Search startup apps…", 236.0);
                    egui::ComboBox::from_id_salt("startup-filter")
                        .selected_text(self.filter.label())
                        .show_ui(ui, |ui| {
                            for filter in Filter::ALL {
                                ui.selectable_value(&mut self.filter, filter, filter.label());
                            }
                        });
                });
                ui.add_space(12.0);
                let query = self.query.trim().to_lowercase();
                let entries = &inventory.entries;
                let rows: Vec<_> = entries
                    .iter()
                    .filter(|entry| self.filter.accepts(entry) && entry.matches(&query))
                    .collect();
                let enabled = entries.iter().filter(|entry| entry.enabled).count();
                let (shown, total) = (rows.len(), entries.len());
                caption(
                    ui,
                    &format!("{shown} / {total} STARTUP APPS · {enabled} ENABLED"),
                );
                ui.add_space(8.0);
                if rows.is_empty() {
                    caption(
                        ui,
                        if entries.is_empty() {
                            "No apps start at sign-in."
                        } else {
                            "No startup apps match your filters."
                        },
                    );
                    return;
                }
                let idle = self.changing.is_none() && self.reading.is_none();
                if let Some(request) = table(ui, &rows, idle) {
                    self.act(request);
                }
            });
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading("Startup apps");
                ui.label(RichText::new("Apps that start when you sign in").color(MUTED));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let idle = self.reading.is_none() && self.changing.is_none();
                let button = egui::Button::new(RichText::new("Refresh").color(ACCENT));
                if ui.add_enabled(idle, button).clicked() {
                    self.notice = None;
                    self.read();
                }
                if !idle {
                    ui.spinner();
                }
            });
        });
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(DANGER));
            ui.add_space(8.0);
        }
        if let Some((text, failed)) = &self.notice {
            let color = if *failed { WARNING } else { ACCENT };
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

    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self) {
        use startup::Source::*;
        let mut entries: Vec<_> = [
            ("Example Audio", "Audio control panel", MachineRun, true),
            ("Example Chat", "Chat client", UserRun, true),
            ("Example Cloud Sync", "File sync helper", UserRun, true),
            ("Example Game Launcher", "Game library", UserRun, false),
            ("Example Music", "MusicStartup", Store, false),
            ("Example Remote", "Remote access", MachineFolder, true),
            ("Example Updater", "", MachineRun32, false),
        ]
        .into_iter()
        .map(|(name, about, source, enabled)| Entry::preview(name, about, source, enabled))
        .collect();
        entries[6].missing = true;
        self.inventory = Some(Inventory {
            entries,
            problem: None,
        });
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview_ready(&self) -> bool {
        self.inventory.is_some() && self.reading.is_none()
    }
}

/// Returns what the user asks for.
fn table(ui: &mut egui::Ui, rows: &[&Entry], idle: bool) -> Option<Request> {
    let mut request = None;
    TableBuilder::new(ui)
        .id_salt("startup-table")
        .striped(true)
        .resizable(false)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        .column(Column::remainder().at_least(150.0).clip(true))
        .column(Column::exact(100.0))
        .column(Column::exact(72.0))
        .column(Column::exact(84.0))
        .column(Column::exact(128.0))
        .header(30.0, |mut header| {
            for label in ["APP", "SOURCE", "USERS", "STATE", "ACTIONS"] {
                header.col(|ui| caption(ui, label));
            }
        })
        .body(|body| {
            body.rows(48.0, rows.len(), |mut row| {
                let entry = rows[row.index()];
                row.col(|ui| {
                    app_icons::show(ui, &entry.icon, &entry.name, app_icons::LARGE);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add_space(6.0);
                        ui.add(egui::Label::new(&entry.name).truncate())
                            .on_hover_text(&entry.command);
                        let (about, color) = if entry.missing {
                            (format!("File not found: {}", entry.file), WARNING)
                        } else {
                            let about = [&entry.description, &entry.publisher]
                                .into_iter()
                                .filter(|text| !text.is_empty() && **text != entry.name)
                                .map(String::as_str)
                                .collect::<Vec<_>>()
                                .join(" · ");
                            (about, MUTED)
                        };
                        let about = RichText::new(about).size(12.0).color(color);
                        ui.add(egui::Label::new(about).truncate());
                    });
                });
                row.col(|ui| caption(ui, entry.source.label()));
                row.col(|ui| {
                    let all = entry.source.all_users();
                    caption(ui, if all { "All users" } else { "Only you" });
                });
                row.col(|ui| {
                    if entry.enabled {
                        badge(ui, "Enabled", ACCENT);
                    } else {
                        badge(ui, "Disabled", MUTED);
                    }
                });
                row.col(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (label, color) = if entry.enabled {
                        ("Disable", WARNING)
                    } else {
                        ("Enable", ACCENT)
                    };
                    let button = egui::Button::new(RichText::new(label).color(color))
                        .min_size(egui::vec2(80.0, 30.0));
                    let mut response = ui
                        .add_enabled(idle && !entry.locked, button)
                        .on_disabled_hover_text(if entry.locked {
                            "Managed by a policy"
                        } else {
                            "Wait for the current action"
                        });
                    if entry.source.all_users() {
                        response = response.on_hover_text("Needs administrator permission");
                    }
                    if response.clicked() {
                        request = Some(Request::Set(entry.clone(), !entry.enabled));
                    }
                    let shown = !entry.file.is_empty() && !entry.missing;
                    if folder_button(ui, shown).clicked() {
                        request = Some(Request::Show(entry.file.clone().into()));
                    }
                });
            });
        });
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_worker_is_reported_and_the_page_stays_usable() {
        let mut startup = Startup::default();
        let (tx, rx) = std::sync::mpsc::channel();
        startup.changing = Some(rx);
        drop(tx);
        startup.poll();
        assert!(startup.changing.is_none() && startup.notice.unwrap().1);
    }
}
