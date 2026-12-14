//! The Apps page: installed apps on every drive, with uninstall and repair.
use crate::{
    app_icons,
    apps::{self, Action, App, Finished, Inventory},
    environment_facts::sort_key,
    table::{Col, Sort, Table, compare_text},
    ui::*,
    worker,
};
use eframe::egui::{self, RichText};
use egui_extras::Column;
use std::{cmp::Ordering, sync::mpsc::Receiver};

type Job<T> = Option<Receiver<Result<T, String>>>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum By {
    #[default]
    Name,
    Version,
    Drive,
    Size,
    Date,
}

/// Offered in the sort menu, which also covers the date without a column.
const SORTS: [Sort<By>; 3] = [
    Sort::ascending(By::Name),
    Sort::descending(By::Size),
    Sort::descending(By::Date),
];

fn sort_label(sort: Sort<By>) -> &'static str {
    match (sort.by, sort.descending) {
        (By::Name, false) => "Sort by name",
        (By::Name, true) => "Name, Z to A",
        (By::Version, false) => "Lowest version first",
        (By::Version, true) => "Highest version first",
        (By::Drive, false) => "Sort by drive",
        (By::Drive, true) => "Drive, Z to A",
        (By::Size, false) => "Smallest first",
        (By::Size, true) => "Largest first",
        (By::Date, false) => "Oldest first",
        (By::Date, true) => "Newest first",
    }
}

#[derive(Default)]
pub struct Apps {
    inventory: Option<Inventory>,
    reading: Job<Inventory>,
    acting: Job<Finished>,
    /// Describes the running action.
    running: String,
    confirmation: Option<(App, Action)>,
    notice: Option<(String, bool)>,
    error: Option<String>,
    query: String,
    drive: Option<char>,
    sort: Sort<By>,
    /// An uninstaller may still be open, so returning to the window reads the list.
    watching: bool,
    focused: bool,
}

impl Apps {
    pub fn poll(&mut self) {
        if let Some(result) = self.reading.as_ref().and_then(worker::poll) {
            self.reading = None;
            match result {
                Ok(inventory) => self.inventory = Some(inventory),
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(result) = self.acting.as_ref().and_then(worker::poll) {
            self.acting = None;
            self.watching = true;
            self.notice = Some(match result {
                Ok(finished) => {
                    self.inventory = Some(finished.inventory);
                    (finished.text, finished.failed)
                }
                Err(error) => (error, true),
            });
        }
    }

    fn read(&mut self) {
        self.error = None;
        self.reading = Some(worker::spawn(apps::inventory));
    }

    fn act(&mut self, app: App, action: Action) {
        self.notice = None;
        self.running = match action {
            Action::Uninstall => format!("Uninstalling {}…", app.name),
            Action::Repair => format!("Repairing {}…", app.name),
            Action::Change => format!("Waiting for the setup of {}…", app.name),
        };
        self.acting = Some(worker::spawn(move || apps::act(&app, action)));
    }

    /// Reads the list again when the user returns from an uninstaller's window.
    fn refresh_on_return(&mut self, ctx: &egui::Context) {
        let focused = ctx.input(|input| input.focused);
        let returned = focused && !self.focused;
        self.focused = focused;
        if returned && self.watching && self.reading.is_none() && self.acting.is_none() {
            self.read();
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        self.refresh_on_return(ctx);
        if self.inventory.is_none() && self.reading.is_none() && self.error.is_none() {
            self.read();
        }
        egui::CentralPanel::default()
            .frame(canvas(28))
            .show(ctx, |ui| {
                self.header(ui);
                ui.add_space(18.0);
                self.status(ui);
                let Some(inventory) = &self.inventory else {
                    if self.reading.is_some() {
                        caption(ui, "Reading installed apps…");
                    }
                    return;
                };
                if let Some(problem) = &inventory.problem {
                    ui.label(RichText::new(problem).size(13.0).color(WARNING));
                    ui.add_space(8.0);
                }
                let mut drives: Vec<_> = inventory.apps.iter().filter_map(|a| a.drive).collect();
                drives.sort_unstable();
                drives.dedup();
                if self.drive.is_some_and(|drive| !drives.contains(&drive)) {
                    self.drive = None;
                }
                ui.horizontal_wrapped(|ui| {
                    text_input(ui, &mut self.query, "Search apps…", 236.0);
                    let label = |drive: Option<char>| {
                        drive.map_or_else(|| "All drives".to_owned(), |d| format!("Drive {d}:"))
                    };
                    egui::ComboBox::from_id_salt("apps-drive")
                        .selected_text(label(self.drive))
                        .show_ui(ui, |ui| {
                            let drives = drives.iter().copied().map(Some);
                            for drive in std::iter::once(None).chain(drives) {
                                ui.selectable_value(&mut self.drive, drive, label(drive));
                            }
                        });
                    egui::ComboBox::from_id_salt("apps-sort")
                        .selected_text(sort_label(self.sort))
                        .show_ui(ui, |ui| {
                            for sort in SORTS {
                                ui.selectable_value(&mut self.sort, sort, sort_label(sort));
                            }
                        });
                });
                ui.add_space(12.0);
                let rows = rows(&inventory.apps, &self.query, self.drive, self.sort);
                caption(
                    ui,
                    &format!("{} / {} APPS", rows.len(), inventory.apps.len()),
                );
                ui.add_space(8.0);
                if rows.is_empty() {
                    caption(ui, "No apps match your filters.");
                    return;
                }
                let idle = self.acting.is_none() && self.reading.is_none();
                if let Some(request) = table(ui, &rows, &mut self.sort, idle) {
                    self.confirmation = Some(request);
                }
            });
        self.confirm(ctx);
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading("Apps");
                ui.label(RichText::new("Installed apps on all drives").color(MUTED));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let idle = self.reading.is_none() && self.acting.is_none();
                let button = egui::Button::new(RichText::new("Refresh").color(ACCENT));
                if ui.add_enabled(idle, button).clicked() {
                    self.notice = None;
                    self.read();
                }
                if self.reading.is_some() {
                    ui.spinner();
                }
            });
        });
    }

    /// Errors, the running action, and the result of the last one.
    fn status(&mut self, ui: &mut egui::Ui) {
        if let Some(error) = &self.error {
            ui.label(RichText::new(error).color(DANGER));
            ui.add_space(8.0);
        }
        if self.acting.is_some() {
            let mut stop = false;
            ui.horizontal(|ui| {
                ui.spinner();
                stop = ui
                    .button("Stop waiting")
                    .on_hover_text("The app's setup keeps running")
                    .clicked();
                ui.add(egui::Label::new(&self.running).truncate());
            });
            ui.add_space(12.0);
            if stop {
                self.acting = None;
                self.watching = true;
                self.read();
            }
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

    fn confirm(&mut self, ctx: &egui::Context) {
        let Some((app, action)) = &self.confirmation else {
            return;
        };
        let action = *action;
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::new("apps_confirm")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.horizontal(|ui| {
                app_icons::show(ui, &app.icon, &app.name, 32.0);
                ui.add_space(4.0);
                let title = format!("{} {}?", action.label(), app.name);
                ui.add(egui::Label::new(RichText::new(title).size(22.0)).wrap());
            });
            ui.add_space(8.0);
            if !app.location.is_empty() {
                field(ui, "FOLDER", &app.location);
            }
            ui.label(match (action, app.store) {
                (Action::Uninstall, true) => {
                    "Windows removes the app and its data for your account right away."
                }
                (Action::Uninstall, false) => {
                    "This starts the app's own uninstaller. Some remove the app without asking \
                     again. Close the app first."
                }
                (Action::Repair, true) => {
                    "Windows registers the app again and keeps its data. Close the app first."
                }
                (Action::Repair, false) => {
                    "This starts the app's own repair, which can replace its files and settings. \
                     Close the app first."
                }
                (Action::Change, _) => {
                    "This opens the app's own setup. Many setups offer a repair there."
                }
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
                let color = if action == Action::Uninstall {
                    WARNING
                } else {
                    ACCENT
                };
                if ui
                    .button(RichText::new(action.label()).color(color))
                    .clicked()
                {
                    answer = Some(true);
                }
            });
        });
        if answer == Some(true) {
            if let Some((app, action)) = self.confirmation.take() {
                self.act(app, action);
            }
        } else if answer == Some(false) || modal.should_close() {
            self.confirmation = None;
        }
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self, confirm: bool) {
        const GB: u64 = 1024 * 1024 * 1024;
        let apps: Vec<_> = [
            ("Example Archiver", 'C', GB / 200, Some(Action::Repair)),
            ("Example Browser", 'C', GB / 2, None),
            ("Example Code Editor", 'C', GB / 3, None),
            (
                "Example Development Tools",
                'D',
                9 * GB,
                Some(Action::Change),
            ),
            ("Example Game", 'E', 84 * GB, None),
            ("Example Runtime (x64)", 'C', GB / 40, Some(Action::Repair)),
        ]
        .into_iter()
        .map(|(name, drive, size, repair)| App::preview(name, drive, size, repair))
        .collect();
        if confirm {
            self.confirmation = Some((apps[4].clone(), Action::Uninstall));
        }
        self.inventory = Some(Inventory {
            apps,
            problem: None,
        });
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview_ready(&self) -> bool {
        self.inventory.is_some() && self.reading.is_none()
    }
}

fn rows<'a>(apps: &'a [App], query: &str, drive: Option<char>, sort: Sort<By>) -> Vec<&'a App> {
    let query = query.trim().to_lowercase();
    let mut rows: Vec<_> = apps
        .iter()
        .filter(|app| (drive.is_none() || app.drive == drive) && app.matches(&query))
        .collect();
    // The list is already in name order, which stable sorting keeps for ties.
    rows.sort_by(|a, b| sort.apply(compare(a, b, sort.by)));
    rows
}

fn compare(a: &App, b: &App, by: By) -> Ordering {
    match by {
        By::Name => compare_text(&a.name, &b.name),
        By::Version => sort_key(&a.version).cmp(&sort_key(&b.version)),
        By::Drive => a.drive.cmp(&b.drive),
        By::Size => a.size.cmp(&b.size),
        By::Date => a.date.cmp(&b.date),
    }
}

fn size(bytes: Option<u64>) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    match bytes {
        None => "—".into(),
        Some(bytes) if bytes as f64 >= 1024.0 * MB => {
            format!("{:.1} GB", bytes as f64 / MB / 1024.0)
        }
        Some(bytes) => format!("{:.1} MB", bytes as f64 / MB),
    }
}

/// Returns the action the user asks for.
fn table(
    ui: &mut egui::Ui,
    rows: &[&App],
    sort: &mut Sort<By>,
    idle: bool,
) -> Option<(App, Action)> {
    let mut request = None;
    let columns = [
        Col::new("App", Column::remainder().at_least(150.0).clip(true)).sort(By::Name),
        Col::new("Version", Column::exact(104.0).clip(true)).sort(By::Version),
        Col::new("Drive", Column::exact(48.0)).sort(By::Drive),
        Col::new("Size", Column::exact(72.0)).sort_desc(By::Size),
        Col::new("Actions", Column::exact(186.0)),
    ];
    Table::new("apps-table", columns).show(ui, sort, 48.0, rows.len(), |mut row| {
        let app = rows[row.index()];
        row.col(|ui| {
            app_icons::show(ui, &app.icon, &app.name, app_icons::LARGE);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(6.0);
                let name = ui.add(egui::Label::new(&app.name).truncate());
                if !app.location.is_empty() {
                    name.on_hover_text(&app.location);
                }
                let about = [app.publisher.as_str(), app.date.as_str()]
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                let about = RichText::new(about).size(12.0).color(MUTED);
                ui.add(egui::Label::new(about).truncate());
            });
        });
        row.col(|ui| {
            let version = RichText::new(&app.version).size(13.0).color(TEXT_2);
            ui.add(egui::Label::new(version).truncate());
        });
        row.col(|ui| {
            let drive = app.drive.map_or("—".into(), |drive| format!("{drive}:"));
            caption(ui, &drive);
        });
        row.col(|ui| caption(ui, &size(app.size)));
        row.col(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let repair = app.repair_action();
            let hint = match repair {
                Some(Action::Change) => "Opens the app's setup, where many offer a repair",
                Some(_) => "Repairs the app's files",
                None => "This app offers no repair",
            };
            let action = repair.unwrap_or(Action::Repair);
            let button = egui::Button::new(action.label()).min_size(egui::vec2(76.0, 30.0));
            if ui
                .add_enabled(idle && repair.is_some(), button)
                .on_hover_text(hint)
                .on_disabled_hover_text(hint)
                .clicked()
            {
                request = Some((app.clone(), action));
            }
            let button = egui::Button::new(RichText::new("Uninstall").color(WARNING))
                .min_size(egui::vec2(88.0, 30.0));
            if ui
                .add_enabled(idle && app.can_uninstall(), button)
                .on_disabled_hover_text(if app.can_uninstall() {
                    "Wait for the current action"
                } else {
                    "Its uninstaller is missing, or Windows does not allow removing it"
                })
                .clicked()
            {
                request = Some((app.clone(), Action::Uninstall));
            }
        });
    });
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "ui-preview")]
    #[test]
    fn sorts_by_every_column() {
        let mut page = Apps::default();
        page.preview(false);
        let mut apps = page.inventory.unwrap().apps;
        for app in &mut apps {
            app.version = "3.9".into();
        }
        apps[2].version = "3.13".into();
        let first = |sort| rows(&apps, "", None, sort)[0].name.clone();
        assert_eq!(first(Sort::ascending(By::Name)), "Example Archiver");
        assert_eq!(first(Sort::descending(By::Name)), "Example Runtime (x64)");
        assert_eq!(first(Sort::descending(By::Size)), "Example Game");
        assert_eq!(first(Sort::descending(By::Drive)), "Example Game");
        assert_eq!(first(Sort::descending(By::Version)), "Example Code Editor");
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(size(None), "—");
        assert_eq!(size(Some(1024 * 1024 * 3 / 2)), "1.5 MB");
        assert_eq!(size(Some(84 * 1024 * 1024 * 1024)), "84.0 GB");
    }

    #[test]
    fn a_stopped_worker_is_reported_and_the_page_stays_usable() {
        let mut apps = Apps::default();
        let (tx, rx) = std::sync::mpsc::channel();
        apps.acting = Some(rx);
        drop(tx);
        apps.poll();
        assert!(apps.acting.is_none() && apps.notice.unwrap().1);
    }
}
