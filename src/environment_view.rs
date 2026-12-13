//! Rows of the Runtimes & tools tab: one card per technology group.
use crate::environment_catalog::spec;
use crate::environment_installs::{AppCopy, Install, Overview, Status, version_number};
use crate::ui::*;
use eframe::egui::{self, RichText};
use std::path::PathBuf;

/// An action chosen from an installation's menu.
pub enum Request {
    ChangePath {
        dir: PathBuf,
        add: bool,
    },
    CheckVersion(PathBuf),
    Show(PathBuf),
    #[cfg(windows)]
    AliasSettings,
}

/// One line about the group, shown while its card is closed.
pub fn summary(overview: &Overview) -> String {
    let mut parts = Vec::new();
    let installed = overview.installs.len();
    if installed > 0 {
        parts.push(format!("{installed} installed"));
    }
    let copies: usize = overview.apps.iter().map(|app| app.installs.len()).sum();
    if copies > 0 {
        let only = if installed == 0 { "only " } else { "" };
        parts.push(format!("{copies} {only}inside other apps"));
    }
    parts.join(" · ")
}

/// Totals over all groups.
pub fn totals(overviews: &[(&str, Overview)]) -> String {
    let installed: usize = overviews.iter().map(|(_, o)| o.installs.len()).sum();
    let copies: usize = overviews
        .iter()
        .flat_map(|(_, overview)| &overview.apps)
        .map(|app| app.installs.len())
        .sum();
    format!("{installed} installed · {copies} inside other apps")
}

/// Versions of the group's own installations, with the terminal's default first.
pub fn versions(ui: &mut egui::Ui, group: &str, overview: &Overview) {
    let mut shown: Vec<String> = Vec::new();
    for install in &overview.installs {
        let primary = spec(install.title).is_some_and(|spec| spec.primary);
        // Groups of unrelated tools need the tool's name beside its version.
        let text = match (&install.version, primary) {
            (Some(version), true) => version.clone(),
            (_, true) => continue,
            (_, false) if spec_has_primary(group) => continue,
            (_, false) => install.label(),
        };
        if shown.contains(&text) {
            continue;
        }
        let (color, hint) = match &install.status {
            Status::Default => (ACCENT, "Your terminal uses this one"),
            Status::Hidden(_) => (MUTED, "On PATH, but another one comes first"),
            Status::OffPath => (MUTED, "Not on PATH"),
        };
        ui.scope(|ui| badge(ui, &text, color))
            .response
            .on_hover_text(hint);
        shown.push(text);
    }
}

fn spec_has_primary(group: &str) -> bool {
    crate::environment_catalog::TOOLS
        .iter()
        .any(|spec| spec.group == group && spec.primary)
}

/// The open card. `searching` also opens the list of copies inside apps.
pub fn body(
    ui: &mut egui::Ui,
    group: &str,
    overview: &Overview,
    searching: bool,
) -> Option<Request> {
    let mut request = None;
    if let Some(text) = &overview.placeholder {
        ui.add_space(8.0);
        ui.add(egui::Label::new(RichText::new(text).size(13.0).color(WARNING)).wrap());
        #[cfg(windows)]
        ui.horizontal_wrapped(|ui| {
            let button = egui::Button::new("Open Windows settings").fill(FILL_2);
            if ui.add(button).clicked() {
                request = Some(Request::AliasSettings);
            }
            caption(
                ui,
                "Choose “App execution aliases” and turn off python.exe to stop this.",
            );
        });
        ui.add_space(4.0);
    }
    for (index, install) in overview.installs.iter().enumerate() {
        if index > 0 {
            rule(ui);
        }
        let alone = overview
            .installs
            .iter()
            .filter(|other| other.title == install.title)
            .count()
            == 1;
        if let Some(chosen) = row(ui, install, alone) {
            request = Some(chosen);
        }
    }
    if overview.apps.is_empty() {
        return request;
    }
    if !overview.installs.is_empty() {
        rule(ui);
    }
    let copies: usize = overview.apps.iter().map(|app| app.installs.len()).sum();
    ui.add_space(4.0);
    let title = RichText::new(format!("Inside other apps ({copies})"))
        .size(13.0)
        .color(TEXT_2);
    egui::CollapsingHeader::new(title)
        .id_salt(("environment-apps", group))
        .default_open(overview.installs.is_empty())
        .open(searching.then_some(true))
        .show(ui, |ui| {
            caption(
                ui,
                "These apps and projects bring their own copy. Your terminal does not use them.",
            );
            ui.add_space(4.0);
            for app in &overview.apps {
                for (index, copies) in same_version(app).iter().enumerate() {
                    let owner = if index == 0 { app.owner.as_str() } else { "" };
                    if let Some(chosen) = app_row(ui, owner, copies) {
                        request = Some(chosen);
                    }
                }
            }
        });
    request
}

/// Copies of one app that only differ in their folder share a row.
fn same_version<'a, 'b>(app: &'b AppCopy<'a>) -> Vec<Vec<&'b Install<'a>>> {
    let mut rows: Vec<Vec<&Install>> = Vec::new();
    for install in &app.installs {
        match rows
            .iter_mut()
            .find(|row| row[0].label() == install.label())
        {
            Some(row) => row.push(install),
            None => rows.push(vec![install]),
        }
    }
    rows
}

/// `alone` means there is no other installation of the same tool to choose from.
fn row(ui: &mut egui::Ui, install: &Install, alone: bool) -> Option<Request> {
    let mut request = None;
    let path = install.main().path.to_string_lossy();
    ui.add_space(6.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width((ui.available_width() - 40.0).max(120.0));
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().interact_size.y = 20.0;
                ui.label(RichText::new(install.label()).font(medium(14.0)));
                status(ui, &install.status, alone);
                if install.version.is_none() {
                    caption(ui, "version unknown");
                }
            });
            let mut about = install.source.clone().unwrap_or_default();
            if !install.includes.is_empty() {
                let includes = install.includes.join(", ");
                about = if about.is_empty() {
                    format!("Includes {includes}")
                } else {
                    format!("{about} · includes {includes}")
                };
            }
            let facts = &install.main().facts;
            let lines = [
                about,
                list("SDKs", &facts.sdks),
                list("Runtimes", &facts.runtimes),
            ];
            for line in lines.iter().filter(|line| !line.is_empty()) {
                let text = RichText::new(line).size(12.0).color(TEXT_2);
                ui.add(egui::Label::new(text).wrap());
            }
            let text = RichText::new(path.as_ref())
                .monospace()
                .size(11.0)
                .color(MUTED);
            ui.add(egui::Label::new(text).selectable(true).truncate())
                .on_hover_text(path.as_ref());
        });
        request = menu(ui, install);
    });
    ui.add_space(6.0);
    request
}

fn app_row(ui: &mut egui::Ui, owner: &str, copies: &[&Install]) -> Option<Request> {
    let mut request = None;
    let paths = copies
        .iter()
        .map(|install| install.main().path.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n");
    ui.horizontal(|ui| {
        let width = ui.available_width() - 40.0;
        let cell = |ui: &mut egui::Ui, share: f32, text: RichText| {
            ui.allocate_ui_with_layout(
                egui::vec2(width * share, 28.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(width * share);
                    ui.add(egui::Label::new(text).truncate())
                        .on_hover_text(&paths);
                },
            );
        };
        cell(ui, 0.55, RichText::new(owner).size(13.0));
        let mut label = copies[0].label();
        if copies[0].version.is_none() {
            label.push_str(" · version unknown");
        }
        if copies.len() > 1 {
            label = format!("{label} · {} copies", copies.len());
        }
        cell(ui, 0.42, RichText::new(label).size(12.0).color(TEXT_2));
        request = menu(ui, copies[0]);
    });
    request
}

fn status(ui: &mut egui::Ui, status: &Status, alone: bool) {
    let (text, color, hint) = match status {
        Status::Default => (
            if alone { "On PATH" } else { "Terminal default" },
            ACCENT,
            "Typing the command in a terminal runs this one".to_owned(),
        ),
        Status::Hidden(by) => (
            "On PATH, not used",
            WARNING,
            format!("On PATH, but {by} comes first, so a terminal runs that instead"),
        ),
        Status::OffPath => (
            "Not on PATH",
            MUTED,
            "A terminal only finds this one by its full path".to_owned(),
        ),
    };
    ui.scope(|ui| badge(ui, text, color))
        .response
        .on_hover_text(hint);
}

fn list(label: &str, versions: &[String]) -> String {
    if versions.is_empty() {
        String::new()
    } else {
        format!("{label}: {}", versions.join(", "))
    }
}

fn menu(ui: &mut egui::Ui, install: &Install) -> Option<Request> {
    let mut request = None;
    let main = install.main();
    ui.push_id(&main.path, |ui| {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
        let active = response.hovered() || response.has_focus();
        if active {
            ui.painter().rect_filled(rect, 4.0, FILL_2);
        }
        for offset in [-5.0, 0.0, 5.0] {
            ui.painter().circle_filled(
                rect.center() + egui::vec2(0.0, offset),
                1.4,
                if active { ACCENT } else { MUTED },
            );
        }
        let response = response.on_hover_text("Actions");
        egui::Popup::menu(&response).show(|ui| {
            if ui.button("Copy path").clicked() {
                ui.ctx().copy_text(main.path.to_string_lossy().into_owned());
            }
            if ui.button(crate::file_manager::SHOW_LABEL).clicked() {
                request = Some(Request::Show(main.path.clone()));
            }
            if version_number(&main.version).is_none()
                && main.version == crate::environment::UNCHECKED
                && ui.button("Run to check version…").clicked()
            {
                request = Some(Request::CheckVersion(main.path.clone()));
            }
            let mut dirs: Vec<PathBuf> = Vec::new();
            for entry in install.entries.iter().filter(|entry| entry.on_path) {
                if let Some(dir) = entry.path.parent()
                    && !dirs.iter().any(|known| known == dir)
                {
                    dirs.push(dir.to_owned());
                }
            }
            for dir in &dirs {
                let label = match dir.file_name() {
                    Some(name) if dirs.len() > 1 => {
                        format!("Remove {} folder from PATH…", name.to_string_lossy())
                    }
                    _ => "Remove from PATH…".to_owned(),
                };
                if ui
                    .button(label)
                    .on_hover_text(dir.to_string_lossy())
                    .clicked()
                {
                    request = Some(Request::ChangePath {
                        dir: dir.clone(),
                        add: false,
                    });
                }
            }
            if dirs.is_empty()
                && let Some(dir) = main.path.parent()
                && ui.button("Add to PATH…").clicked()
            {
                request = Some(Request::ChangePath {
                    dir: dir.to_owned(),
                    add: true,
                });
            }
            if let Some(url) = spec(main.name).and_then(|spec| spec.release_url)
                && ui.button("Official downloads").clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(url));
            }
        });
    });
    request
}
