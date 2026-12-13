//! Registry page of Cleanup: reviews entries of deleted files before removing them.
use crate::{
    registry::{self, Backup, Category, Finding, Hive, Outcome, Scan},
    ui::*,
};
use eframe::egui::{self, RichText};
use std::{collections::HashSet, path::PathBuf, sync::mpsc::Receiver};

const ROW: f32 = 46.0;

enum Done {
    Scanned(Scan),
    Cleaned(Outcome),
    Restored(usize),
    Shown,
}

enum Request {
    Select(Vec<String>, bool),
    Open(Category, bool),
}

#[derive(Default)]
pub struct Registry {
    scan: Option<Scan>,
    /// Locations of the selected entries.
    selected: HashSet<String>,
    /// Entries already shown once, so a rescan keeps the user's own choices.
    seen: HashSet<String>,
    open: HashSet<Category>,
    job: Option<Receiver<Result<Done, String>>>,
    /// What the running job does.
    activity: &'static str,
    /// Text and whether it reports a problem.
    notice: Option<(String, bool)>,
    failures: Vec<String>,
    confirmation: bool,
    backups_open: bool,
    opened: bool,
    /// Synthetic data: never scan or change anything.
    preview: bool,
}

impl Registry {
    fn start(
        &mut self,
        activity: &'static str,
        job: impl FnOnce() -> Result<Done, String> + Send + 'static,
    ) {
        if self.job.is_none() && !self.preview {
            self.activity = activity;
            self.job = Some(crate::worker::spawn(job));
        }
    }

    fn start_scan(&mut self) {
        self.start("Scanning", || registry::scan().map(Done::Scanned));
    }

    fn start_clean(&mut self) {
        let chosen: Vec<_> = self.chosen().into_iter().cloned().collect();
        self.confirmation = false;
        self.clear_notice();
        self.start("Saving a backup and removing", move || {
            registry::clean(&chosen).map(Done::Cleaned)
        });
    }

    fn start_restore(&mut self, backup: Backup) {
        self.backups_open = false;
        self.clear_notice();
        self.start("Restoring", move || {
            registry::restore(&backup).map(|()| Done::Restored(backup.entries))
        });
    }

    fn clear_notice(&mut self) {
        self.notice = None;
        self.failures.clear();
    }

    pub fn poll(&mut self) {
        let Some(result) = self.job.as_ref().and_then(crate::worker::poll) else {
            return;
        };
        self.job = None;
        match result {
            Ok(Done::Scanned(scan)) => self.accept(scan),
            Ok(Done::Cleaned(outcome)) => {
                let removed = entry_count(outcome.removed);
                let text = if outcome.removed == 0 {
                    "Nothing was removed.".into()
                } else {
                    format!("Removed {removed}. You can bring them back under Backups.")
                };
                self.notice = Some((text, !outcome.failures.is_empty()));
                self.failures = outcome.failures;
                // Anything that is left must be chosen again on purpose.
                self.selected.clear();
                self.start_scan();
            }
            Ok(Done::Restored(entries)) => {
                self.notice = Some((format!("Restored {}.", entry_count(entries)), false));
                self.start_scan();
            }
            Ok(Done::Shown) => {}
            Err(error) => self.notice = Some((error, true)),
        }
    }

    fn accept(&mut self, scan: Scan) {
        let mut current = HashSet::new();
        for finding in &scan.findings {
            let location = finding.location();
            if self.seen.insert(location.clone()) && finding.likely() {
                self.selected.insert(location.clone());
            }
            current.insert(location);
        }
        // `seen` keeps removed entries, so restored ones are not selected again.
        self.selected.retain(|location| current.contains(location));
        self.scan = Some(scan);
    }

    fn findings(&self) -> &[Finding] {
        self.scan.as_ref().map_or(&[], |scan| &scan.findings)
    }

    fn chosen(&self) -> Vec<&Finding> {
        self.findings()
            .iter()
            .filter(|finding| self.selected.contains(&finding.location()))
            .collect()
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if !self.opened {
            self.opened = true;
            self.start_scan();
        }
        self.header(ui);
        if let Some((text, problem)) = &self.notice {
            panel(SURFACE, 10).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(text).color(if *problem { WARNING } else { TEXT }));
                egui::ScrollArea::vertical()
                    .id_salt("registry_failures")
                    .max_height(64.0)
                    .show(ui, |ui| {
                        for failure in &self.failures {
                            ui.label(RichText::new(failure).size(12.0).color(TEXT_2));
                        }
                    });
            });
            ui.add_space(6.0);
        }
        let footer = 58.0;
        let height = (ui.available_height() - footer).max(80.0);
        ui.allocate_ui(egui::vec2(ui.available_width(), height), |ui| {
            ui.set_min_height(height);
            self.results(ui, height);
        });
        self.footer(ui);
        if self.confirmation {
            self.confirm(ui.ctx());
        }
        if self.backups_open {
            self.backups(ui.ctx());
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let (state, color) = if self.job.is_some() {
            (self.activity, ACCENT)
        } else if self.scan.is_some() {
            ("Complete", ACCENT)
        } else {
            ("Not scanned", MUTED)
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("Registry leftovers").size(25.0));
            ui.add_space(8.0);
            if self.job.is_some() {
                ui.add(egui::Spinner::new().size(14.0).color(color));
            } else {
                dot(ui, color);
            }
            ui.label(RichText::new(state).size(12.0).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let idle = self.job.is_none();
                if ui
                    .add_enabled(idle, egui::Button::new("Scan again"))
                    .clicked()
                {
                    self.clear_notice();
                    self.start_scan();
                }
                let saved = self.scan.as_ref().is_some_and(|s| !s.backups.is_empty());
                if ui
                    .add_enabled(idle && saved, egui::Button::new("Backups"))
                    .on_disabled_hover_text("No backups yet")
                    .clicked()
                {
                    self.backups_open = true;
                }
            });
        });
        ui.label(
            RichText::new(
                "Entries that point to deleted files. Removing them tidies up lists in Windows, but does not make it faster.",
            )
            .size(12.0)
            .color(MUTED),
        );
        ui.add_space(10.0);
        rule(ui);
        ui.add_space(8.0);
    }

    fn results(&mut self, ui: &mut egui::Ui, height: f32) {
        if self.scan.is_none() {
            if self.job.is_some() {
                caption(ui, "Looking for entries of deleted files…");
            }
            return;
        }
        if self.findings().is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No leftovers found").font(light(23.0)));
                caption(
                    ui,
                    "Every entry that was checked points to an existing file.",
                );
            });
            return;
        }
        enum Row<'a> {
            Category(Category, Vec<&'a Finding>),
            Finding(&'a Finding),
        }
        let mut rows = Vec::new();
        for category in Category::ALL {
            let findings: Vec<_> = self
                .findings()
                .iter()
                .filter(|finding| finding.category == category)
                .collect();
            if findings.is_empty() {
                continue;
            }
            rows.push(Row::Category(category, findings.clone()));
            if self.open.contains(&category) {
                rows.extend(findings.into_iter().map(Row::Finding));
            }
        }
        let mut request = None;
        egui::ScrollArea::vertical()
            .id_salt("registry_results")
            .max_height(height)
            .auto_shrink([false, false])
            .show_rows(ui, ROW, rows.len(), |ui, range| {
                for row in &rows[range] {
                    let size = egui::vec2(ui.available_width(), ROW);
                    let layout = egui::Layout::left_to_right(egui::Align::Center);
                    let asked = ui.allocate_ui_with_layout(size, layout, |ui| {
                        ui.set_min_size(size);
                        match row {
                            Row::Category(category, findings) => {
                                self.category_row(ui, *category, findings)
                            }
                            Row::Finding(finding) => self.finding_row(ui, finding),
                        }
                    });
                    request = request.take().or(asked.inner);
                }
            });
        match request {
            Some(Request::Select(locations, true)) => self.selected.extend(locations),
            Some(Request::Select(locations, false)) => {
                for location in locations {
                    self.selected.remove(&location);
                }
            }
            Some(Request::Open(category, true)) => drop(self.open.insert(category)),
            Some(Request::Open(category, false)) => drop(self.open.remove(&category)),
            None => {}
        }
    }

    fn category_row(
        &self,
        ui: &mut egui::Ui,
        category: Category,
        findings: &[&Finding],
    ) -> Option<Request> {
        let mut request = None;
        let locations: Vec<_> = findings.iter().map(|finding| finding.location()).collect();
        let count = locations
            .iter()
            .filter(|location| self.selected.contains(*location))
            .count();
        let mut all = count == locations.len();
        let checkbox = egui::Checkbox::without_text(&mut all)
            .indeterminate(count > 0 && count < findings.len());
        let checkbox = ui
            .add_enabled(self.job.is_none(), checkbox)
            .on_hover_text(format!("Select all {}", category.label().to_lowercase()));
        if checkbox.changed() {
            request = Some(Request::Select(locations, all));
        }
        ui.add_space(4.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let open = self.open.contains(&category);
            let button = egui::Button::new(if open { "Hide" } else { "Show" })
                .min_size(egui::vec2(64.0, 30.0));
            if ui.add(button).clicked() {
                request = Some(Request::Open(category, !open));
            }
            ui.add_space(8.0);
            ui.label(RichText::new(findings.len().to_string()).size(17.0))
                .on_hover_text(format!("{count} selected"));
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(5.0);
                ui.add(egui::Label::new(RichText::new(category.label()).color(TEXT)).truncate());
                let hint = RichText::new(category.hint()).size(12.0).color(MUTED);
                ui.add(egui::Label::new(hint).truncate());
            });
        });
        request
    }

    fn finding_row(&self, ui: &mut egui::Ui, finding: &Finding) -> Option<Request> {
        let mut request = None;
        let location = finding.location();
        ui.add_space(26.0);
        let mut selected = self.selected.contains(&location);
        let checkbox = egui::Checkbox::without_text(&mut selected);
        let checkbox = ui
            .add_enabled(self.job.is_none(), checkbox)
            .on_hover_text(format!("Select {}", finding.name));
        if checkbox.changed() {
            request = Some(Request::Select(vec![location.clone()], selected));
        }
        ui.add_space(4.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if finding.hive == Hive::Machine {
                caption(ui, "All users");
            }
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add_space(5.0);
                ui.add(egui::Label::new(&finding.name).truncate())
                    .on_hover_text(location);
                let (about, color) = match &finding.caution {
                    Some(caution) => (caution.clone(), WARNING),
                    None => (format!("Deleted: {}", finding.file), MUTED),
                };
                let text = RichText::new(&about).size(12.0).color(color);
                ui.add(egui::Label::new(text).truncate())
                    .on_hover_text(about);
            });
        });
        request
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        rule(ui);
        ui.add_space(8.0);
        let count = self.chosen().len();
        let empty = count == 0;
        ui.horizontal(|ui| {
            let color = if empty { MUTED } else { ACCENT };
            ui.label(RichText::new(count.to_string()).size(22.0).color(color));
            caption(ui, &format!("of {} selected", self.findings().len()));
            if !empty && ui.add(egui::Button::new("Clear").frame(false)).clicked() {
                self.selected.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label =
                    RichText::new("Review selected").color(if empty { MUTED } else { DANGER });
                let button = egui::Button::new(label).min_size(egui::vec2(145.0, 36.0));
                if ui
                    .add_enabled(!empty && self.job.is_none(), button)
                    .clicked()
                {
                    self.confirmation = true;
                }
            });
        });
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        let chosen = self.chosen();
        let empty = chosen.is_empty();
        let modal = dialog(ctx, "registry_confirm", 560.0, |ui| {
            let title = format!("Remove {}?", entry_count(chosen.len()));
            ui.label(RichText::new(title).size(23.0));
            ui.add_space(8.0);
            let row = ui.spacing().interact_size.y;
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() * 0.4).clamp(120.0, 300.0))
                .auto_shrink([false, true])
                .show_rows(ui, row, chosen.len(), |ui, range| {
                    for finding in &chosen[range] {
                        ui.horizontal(|ui| {
                            ui.set_height(row);
                            let color = if finding.likely() { TEXT } else { WARNING };
                            ui.label(RichText::new(&finding.name).color(color));
                            let file = RichText::new(&finding.file).size(12.0).color(MUTED);
                            ui.add(egui::Label::new(file).truncate())
                                .on_hover_text(finding.location());
                        });
                    }
                });
            ui.add_space(10.0);
            let shared = chosen
                .iter()
                .filter(|finding| finding.hive == Hive::Machine)
                .count();
            let mut text = "A backup is saved first, and each entry is checked again.".to_owned();
            if shared > 0 {
                text += &format!(
                    " Windows asks for administrator permission, because {} for all users.",
                    if shared == 1 {
                        "1 entry is".into()
                    } else {
                        format!("{shared} entries are")
                    }
                );
            }
            ui.label(RichText::new(text).size(13.0).color(TEXT_2));
            ui.add_space(14.0);
            dialog_buttons(ui, "Remove", DANGER)
        });
        let close = modal.should_close() || empty;
        match modal.inner {
            Some(true) => self.start_clean(),
            Some(false) => self.confirmation = false,
            None if close => self.confirmation = false,
            None => {}
        }
    }

    fn backups(&mut self, ctx: &egui::Context) {
        let backups = self.scan.as_ref().map_or(&[][..], |scan| &scan.backups);
        let mut restore = None;
        let mut show: Option<PathBuf> = None;
        let modal = dialog(ctx, "registry_backups", 520.0, |ui| {
            ui.label(RichText::new("Registry backups").size(23.0));
            caption(
                ui,
                "Restoring puts back every entry that was removed at that time.",
            );
            ui.add_space(10.0);
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() * 0.5).clamp(120.0, 340.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for backup in backups {
                        ui.horizontal(|ui| {
                            ui.set_height(38.0);
                            ui.label(&backup.name);
                            caption(ui, &entry_count(backup.entries));
                            let layout = egui::Layout::right_to_left(egui::Align::Center);
                            ui.with_layout(layout, |ui| {
                                let button = RichText::new("Restore").color(ACCENT);
                                if ui.button(button).clicked() {
                                    restore = Some(backup.clone());
                                }
                                if ui.button(crate::file_manager::SHOW_LABEL).clicked() {
                                    show = backup.files.first().map(|(_, file)| file.clone());
                                }
                            });
                        });
                    }
                });
            ui.add_space(12.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.button("Close").clicked()
            })
            .inner
        });
        if modal.should_close() || modal.inner {
            self.backups_open = false;
        }
        if let Some(backup) = restore {
            self.start_restore(backup);
        }
        if let Some(file) = show {
            self.start("Opening", move || {
                crate::file_manager::show(&file).map(|()| Done::Shown)
            });
        }
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self, mode: &str) {
        use Hive::*;
        if mode == "cleanup-registry" {
            return;
        }
        self.preview = true;
        self.opened = true;
        let installed = r"The app may still be installed: C:\Program Files\Example Studio";
        let mut findings: Vec<_> = [
            (Category::Uninstall, Machine, "Example Player", None),
            (
                Category::Uninstall,
                Machine,
                "Example Studio",
                Some(installed),
            ),
            (Category::Uninstall, User, "Example Chat", None),
            (Category::Startup, User, "Example Updater", None),
            (Category::AppPaths, Machine, "player.exe", None),
            (Category::OpenWith, User, "viewer.exe", None),
            (Category::Com, Machine, "Example Shell Extension", None),
            (Category::Com, User, "Example Preview Handler", None),
        ]
        .into_iter()
        .map(|(category, hive, name, caution)| Finding::preview(category, hive, name, caution))
        .collect();
        findings.extend((1..=40).map(|index| {
            let name = format!("Example tool {index}");
            Finding::preview(Category::MuiCache, User, &name, None)
        }));
        let backup = |name: &str, entries| Backup {
            name: name.into(),
            entries,
            files: Vec::new(),
        };
        if mode == "cleanup-registry-empty" {
            findings.clear();
        }
        self.accept(Scan {
            findings,
            backups: vec![
                backup("2026-12-12 18.40.05", 12),
                backup("2026-11-02 09.15.31", 1),
            ],
        });
        self.open.insert(Category::Uninstall);
        self.confirmation = mode == "cleanup-registry-confirm";
        self.backups_open = mode == "cleanup-registry-backups";
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview_ready(&self) -> bool {
        self.scan.is_some() && self.job.is_none()
    }
}

fn entry_count(count: usize) -> String {
    format!("{count} {}", if count == 1 { "entry" } else { "entries" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(names: &[&str]) -> Scan {
        let finding = |name: &&str| Finding::preview(Category::Uninstall, Hive::User, name, None);
        let mut findings: Vec<_> = names.iter().map(finding).collect();
        findings.push(Finding::preview(Category::Com, Hive::User, "com", None));
        findings.push(Finding::preview(
            Category::Uninstall,
            Hive::User,
            "check",
            Some("x"),
        ));
        Scan {
            findings,
            backups: Vec::new(),
        }
    }

    fn chosen(registry: &Registry) -> Vec<&str> {
        let chosen = registry.chosen();
        chosen.iter().map(|finding| finding.name.as_str()).collect()
    }

    #[test]
    fn only_safe_entries_are_preselected_and_choices_survive_a_rescan() {
        let mut registry = Registry::default();
        registry.accept(scan(&["a", "b"]));
        assert_eq!(chosen(&registry), ["a", "b"]);
        let a = registry.findings()[0].location();
        registry.selected.remove(&a);
        registry.accept(scan(&["a", "b", "c"]));
        assert_eq!(chosen(&registry), ["b", "c"]);
    }

    #[test]
    fn restored_entries_are_not_selected_again() {
        let mut registry = Registry::default();
        registry.accept(scan(&["a"]));
        registry.accept(scan(&[]));
        registry.accept(scan(&["a"]));
        assert!(chosen(&registry).is_empty());
    }
}
