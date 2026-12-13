//! Memory page of Cleanup: reviews leftover processes before ending them.
use crate::{
    app_icons,
    cleanup_ui::{bytes, number, summary_metric},
    leftovers::{self, Finding, Outcome, Scan},
    ui::*,
};
use eframe::egui::{self, RichText};
use std::{
    collections::{BTreeSet, HashSet},
    sync::mpsc::Receiver,
};

const IGNORED_KEY: &str = "memory_ignored";

enum Done {
    Scanned(Scan),
    Ended(Outcome),
}

#[derive(Default)]
pub struct Memory {
    scan: Option<Scan>,
    selected: HashSet<(u32, u64)>,
    /// Processes already shown once, so a rescan keeps the user's own choices.
    seen: HashSet<(u32, u64)>,
    ignored: BTreeSet<String>,
    job: Option<Receiver<Result<Done, String>>>,
    ending: bool,
    /// Text and whether it reports a problem.
    notice: Option<(String, bool)>,
    failures: Vec<String>,
    confirmation: bool,
    opened: bool,
    /// Synthetic data: never scan, end, or save anything.
    preview: bool,
}

impl Memory {
    fn start_scan(&mut self) {
        if self.job.is_none() && !self.preview {
            self.job = Some(crate::worker::spawn(|| {
                leftovers::scan().map(Done::Scanned)
            }));
        }
    }

    fn start_end(&mut self) {
        let chosen = self.chosen();
        self.confirmation = false;
        if self.job.is_some() || self.preview || chosen.is_empty() {
            return;
        }
        self.ending = true;
        self.notice = None;
        self.failures.clear();
        self.job = Some(crate::worker::spawn(move || {
            leftovers::end(&chosen).map(Done::Ended)
        }));
    }

    pub fn poll(&mut self) {
        let Some(result) = self.job.as_ref().and_then(crate::worker::poll) else {
            return;
        };
        self.job = None;
        self.ending = false;
        match result {
            Ok(Done::Scanned(scan)) => self.accept(scan),
            Ok(Done::Ended(outcome)) => {
                self.notice = Some((
                    format!(
                        "Ended {} and released {}.",
                        leftover_count(outcome.ended),
                        bytes(outcome.released)
                    ),
                    !outcome.failures.is_empty(),
                ));
                self.failures = outcome.failures;
                // Anything that survived must be chosen again on purpose.
                self.selected.clear();
                self.start_scan();
            }
            Err(error) => {
                self.notice = Some((error, true));
                self.selected.clear();
            }
        }
    }

    fn accept(&mut self, scan: Scan) {
        let current: HashSet<_> = scan.findings.iter().map(Finding::id).collect();
        self.selected.retain(|id| current.contains(id));
        for finding in &scan.findings {
            if self.seen.insert(finding.id())
                && finding.likely()
                && !self.ignored.contains(&finding.signature)
            {
                self.selected.insert(finding.id());
            }
            // A finding that gained a caution is no longer a safe default.
            if !finding.likely() && self.was_likely(finding.id()) {
                self.selected.remove(&finding.id());
            }
        }
        self.seen.retain(|id| current.contains(id));
        self.scan = Some(scan);
    }

    fn was_likely(&self, id: (u32, u64)) -> bool {
        self.scan.as_ref().is_some_and(|scan| {
            scan.findings
                .iter()
                .any(|finding| finding.id() == id && finding.likely())
        })
    }

    fn visible(&self) -> Vec<Finding> {
        self.scan
            .iter()
            .flat_map(|scan| &scan.findings)
            .filter(|finding| !self.ignored.contains(&finding.signature))
            .cloned()
            .collect()
    }

    fn chosen(&self) -> Vec<Finding> {
        let mut chosen = self.visible();
        chosen.retain(|finding| self.selected.contains(&finding.id()));
        chosen
    }

    fn load_ignored(&mut self) {
        if self.preview {
            return;
        }
        self.ignored = crate::storage::Storage::open_cache()
            .and_then(|store| store.load_cache(IGNORED_KEY).ok().flatten())
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
    }

    fn save_ignored(&mut self) {
        if self.preview {
            return;
        }
        let saved = crate::storage::Storage::open_cache()
            .ok_or_else(|| "storage is unavailable".to_owned())
            .and_then(|store| {
                store
                    .save_cache(IGNORED_KEY, &serde_json::json!(self.ignored))
                    .map_err(|error| error.to_string())
            });
        if let Err(error) = saved {
            self.notice = Some((format!("Could not save the ignore list: {error}"), true));
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        if !self.opened {
            self.opened = true;
            self.load_ignored();
            self.start_scan();
        }
        let visible = self.visible();
        self.summary(ui, &visible);
        if let Some((text, problem)) = &self.notice {
            panel(SURFACE, 10).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(text).color(if *problem { WARNING } else { TEXT }));
                egui::ScrollArea::vertical()
                    .id_salt("memory_failures")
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
        egui::ScrollArea::vertical()
            .id_salt("memory_results")
            .max_height(height)
            .auto_shrink([false, false])
            .show(ui, |ui| self.results(ui, &visible));
        self.footer(ui);
        if self.confirmation {
            self.confirm(ui.ctx());
        }
    }

    fn summary(&mut self, ui: &mut egui::Ui, visible: &[Finding]) {
        let (state, color) = if self.ending {
            ("Checking again and ending", WARNING)
        } else if self.job.is_some() {
            ("Scanning", ACCENT)
        } else if self.scan.is_some() {
            ("Complete", ACCENT)
        } else {
            ("Not scanned", MUTED)
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("Leftover processes").size(25.0));
            ui.add_space(8.0);
            if self.job.is_some() {
                ui.add(egui::Spinner::new().size(14.0).color(color));
            } else {
                dot(ui, color);
            }
            ui.label(RichText::new(state).size(12.0).color(color));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(self.job.is_none(), egui::Button::new("Scan again"))
                    .clicked()
                {
                    self.notice = None;
                    self.failures.clear();
                    self.start_scan();
                }
                if !self.ignored.is_empty()
                    && ui
                        .add(
                            egui::Button::new(format!("Restore {} ignored", self.ignored.len()))
                                .frame(false),
                        )
                        .on_hover_text("Show ignored programs in the results again")
                        .clicked()
                {
                    self.ignored.clear();
                    self.save_ignored();
                }
            });
        });
        ui.label(
            RichText::new(
                "Developer processes that kept running after the program or terminal that started them closed.",
            )
            .size(12.0)
            .color(MUTED),
        );
        ui.add_space(8.0);
        let likely = visible
            .iter()
            .filter(|finding| finding.likely())
            .map(Finding::memory)
            .sum();
        let width = (ui.available_width() - 20.0) / 3.0;
        let scan = self.scan.as_ref();
        let value = |text: String| scan.map_or_else(|| "—".to_owned(), |_| text);
        ui.horizontal(|ui| {
            summary_metric(
                ui,
                width,
                "Likely recoverable",
                &value(bytes(likely)),
                ACCENT,
            );
            summary_metric(
                ui,
                width,
                "Leftovers found",
                &value(number(visible.len())),
                TEXT,
            );
            let memory = scan.map_or_else(
                || "—".to_owned(),
                |scan| {
                    let gib = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
                    format!(
                        "{:.1} of {:.1} GiB",
                        gib(scan.used_memory),
                        gib(scan.total_memory)
                    )
                },
            );
            summary_metric(ui, width, "Memory in use", &memory, TEXT);
        });
        ui.add_space(6.0);
        rule(ui);
        ui.add_space(10.0);
    }

    fn results(&mut self, ui: &mut egui::Ui, visible: &[Finding]) {
        let Some(skipped) = self.scan.as_ref().map(|scan| scan.skipped) else {
            if self.job.is_some() {
                caption(
                    ui,
                    "Looking for leftover processes. This takes a few seconds…",
                );
            }
            return;
        };
        let (likely, check): (Vec<_>, Vec<_>) =
            visible.iter().partition(|finding| finding.likely());
        if visible.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No leftovers found").font(light(23.0)));
                caption(
                    ui,
                    "Every developer process still belongs to a running program or terminal.",
                );
            });
            ui.add_space(24.0);
        }
        for (title, hint, findings) in [
            (
                "Likely leftovers",
                "Idle, no window, no network use",
                likely,
            ),
            (
                "Check first",
                "May still be in use, so nothing here is selected for you",
                check,
            ),
        ] {
            if findings.is_empty() {
                continue;
            }
            ui.horizontal(|ui| {
                eyebrow(ui, title);
                caption(ui, hint);
            });
            ui.add_space(2.0);
            for finding in findings {
                self.row(ui, finding);
                ui.add_space(2.0);
            }
            ui.add_space(14.0);
        }
        if skipped > 0 {
            caption(
                ui,
                &format!(
                    "{skipped} other detached program{} left out because {} like a normal app, a service, or an open terminal.",
                    if skipped == 1 { " was" } else { "s were" },
                    if skipped == 1 {
                        "it looks"
                    } else {
                        "they look"
                    },
                ),
            );
        }
    }

    fn row(&mut self, ui: &mut egui::Ui, finding: &Finding) {
        let id = finding.id();
        // Outlined like the disk results: checkboxes share the raised fill.
        let card = egui::Frame::new()
            .stroke(egui::Stroke::new(1.0_f32, LINE))
            .corner_radius(8)
            .inner_margin(10);
        card.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let mut selected = self.selected.contains(&id);
                let checkbox = ui
                    .add_enabled(
                        self.job.is_none(),
                        egui::Checkbox::without_text(&mut selected),
                    )
                    .on_hover_text(format!("Select {}", finding.name));
                if checkbox.changed() {
                    if selected {
                        self.selected.insert(id);
                    } else {
                        self.selected.remove(&id);
                    }
                }
                app_icons::program(ui, finding.exe.as_deref(), &finding.name, app_icons::LARGE);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            self.job.is_none(),
                            egui::Button::new(RichText::new("Ignore").size(12.0).color(MUTED))
                                .frame(false),
                        )
                        .on_hover_text("Never list this program and script again")
                        .clicked()
                    {
                        self.ignored.insert(finding.signature.clone());
                        self.selected.remove(&id);
                        self.save_ignored();
                    }
                    ui.allocate_ui_with_layout(
                        egui::vec2(96.0, 36.0),
                        egui::Layout::top_down(egui::Align::Max),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.label(RichText::new(bytes(finding.memory())).strong().color(TEXT));
                            let count = finding.members.len();
                            let plural = if count == 1 { "" } else { "es" };
                            ui.label(
                                RichText::new(format!("{count} process{plural}"))
                                    .size(11.0)
                                    .color(MUTED),
                            )
                            .on_hover_text(members_text(finding));
                        },
                    );
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        let mut title = finding.name.clone();
                        if let Some(project) = &finding.project
                            && let Some(name) = project.file_name()
                        {
                            title = format!("{title}   in {}", name.to_string_lossy());
                        }
                        let title =
                            ui.add(egui::Label::new(RichText::new(title).strong()).truncate());
                        if let Some(project) = &finding.project {
                            title.on_hover_text(project.display().to_string());
                        }
                        let reasons = finding.reasons.join(" · ");
                        ui.add(
                            egui::Label::new(RichText::new(&reasons).size(12.0).color(MUTED))
                                .truncate(),
                        )
                        .on_hover_text(reasons);
                        if !finding.cautions.is_empty() {
                            let cautions = cautions_text(finding);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&cautions).size(12.0).color(WARNING),
                                )
                                .truncate(),
                            )
                            .on_hover_text(cautions);
                        }
                    });
                });
            });
        });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        rule(ui);
        ui.add_space(8.0);
        let chosen = self.chosen();
        let empty = chosen.is_empty();
        ui.horizontal(|ui| {
            let total = chosen.iter().map(Finding::memory).sum();
            ui.label(RichText::new(bytes(total)).size(22.0).color(if empty {
                MUTED
            } else {
                ACCENT
            }));
            caption(ui, &format!("{} selected", chosen.len()));
            if !empty && ui.add(egui::Button::new("Clear").frame(false)).clicked() {
                self.selected.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label =
                    RichText::new("Review selected").color(if empty { MUTED } else { DANGER });
                if ui
                    .add_enabled(
                        !empty && self.job.is_none(),
                        egui::Button::new(label).min_size(egui::vec2(145.0, 36.0)),
                    )
                    .clicked()
                {
                    self.confirmation = true;
                }
            });
        });
    }

    fn confirm(&mut self, ctx: &egui::Context) {
        let chosen = self.chosen();
        let mut end = false;
        let modal = egui::Modal::new(egui::Id::new("memory_confirm")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new(format!("End {}?", leftover_count(chosen.len()))).size(25.0));
            ui.label(
                RichText::new(bytes(chosen.iter().map(Finding::memory).sum()))
                    .size(30.0)
                    .color(ACCENT),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .max_height((ctx.content_rect().height() * 0.35).clamp(120.0, 260.0))
                .show(ui, |ui| {
                    for finding in &chosen {
                        panel(SURFACE, 10).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let file = finding.exe.as_deref();
                                app_icons::program(ui, file, &finding.name, app_icons::SMALL);
                                ui.label(RichText::new(&finding.name).strong());
                                ui.label(RichText::new(bytes(finding.memory())).color(MUTED));
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(members_text(finding)).size(11.0).color(MUTED),
                                )
                                .wrap(),
                            );
                            if !finding.cautions.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(cautions_text(finding))
                                            .size(12.0)
                                            .color(WARNING),
                                    )
                                    .wrap(),
                                );
                            }
                        });
                    }
                });
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "Unsaved work in these processes is lost. Each one is checked again first, and left running if it changed.",
                )
                .size(12.0)
                .color(WARNING),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    self.confirmation = false;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    end = ui
                        .button(RichText::new("End processes").color(DANGER))
                        .clicked();
                });
            });
        });
        if modal.should_close() || chosen.is_empty() {
            self.confirmation = false;
        }
        if end {
            self.start_end();
        }
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self, mode: &str) {
        use crate::leftovers::{Caution, Member};
        let finding = |pid: u32,
                       name: &str,
                       project: Option<&str>,
                       members: &[(&str, u64)],
                       reasons: &[&str],
                       cautions: Vec<Caution>| Finding {
            name: name.into(),
            exe: None,
            project: project.map(|name| std::path::PathBuf::from(format!("/work/{name}"))),
            members: members
                .iter()
                .zip(pid..)
                .map(|((name, memory), pid)| Member {
                    pid,
                    start: 1,
                    name: (*name).into(),
                    memory: memory << 20,
                })
                .collect(),
            reasons: reasons.iter().map(|reason| (*reason).into()).collect(),
            cautions,
            signature: name.into(),
        };
        self.preview = true;
        let closed = "The program that started it has closed";
        let terminal = "Its terminal session has closed";
        let mut scan = Scan {
            skipped: 18,
            used_memory: 35 << 30,
            total_memory: 64 << 30,
            findings: vec![
                finding(
                    4120,
                    "node · vite",
                    Some("my-shop"),
                    &[("node", 268), ("esbuild", 42)],
                    &[terminal, "idle", "no window", "running 6h 12m"],
                    vec![],
                ),
                finding(
                    5210,
                    "vctip",
                    None,
                    &[("vctip", 38)],
                    &[
                        closed,
                        "idle",
                        "no window",
                        "running 1h 4m",
                        "starts again when needed",
                    ],
                    vec![],
                ),
                finding(
                    6330,
                    "python · http.server",
                    Some("api"),
                    &[("python", 130)],
                    &[closed, "idle", "no window", "running 2d 3h"],
                    vec![Caution::Listening(vec![8000])],
                ),
                finding(
                    7440,
                    "cargo",
                    Some("engine"),
                    &[("cargo", 64), ("rustc", 810)],
                    &[closed, "no window", "running 3m"],
                    vec![Caution::Busy, Caution::Recent],
                ),
            ],
        };
        if mode == "cleanup-memory-empty" {
            scan.findings.clear();
        }
        self.opened = true;
        self.accept(scan);
        self.confirmation = mode == "cleanup-memory-confirm";
    }
}

fn leftover_count(count: usize) -> String {
    format!("{count} leftover{}", if count == 1 { "" } else { "s" })
}

fn members_text(finding: &Finding) -> String {
    finding
        .members
        .iter()
        .map(|member| format!("{} (PID {})", member.name, member.pid))
        .collect::<Vec<_>>()
        .join(", ")
}

fn cautions_text(finding: &Finding) -> String {
    finding
        .cautions
        .iter()
        .map(leftovers::Caution::text)
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leftovers::{Caution, Member};

    fn finding(pid: u32, cautions: Vec<Caution>) -> Finding {
        Finding {
            name: format!("node {pid}"),
            exe: None,
            project: None,
            members: vec![Member {
                pid,
                start: 1,
                name: "node".into(),
                memory: 10,
            }],
            reasons: vec![],
            cautions,
            signature: format!("node|{pid}"),
        }
    }
    fn scan(findings: Vec<Finding>) -> Scan {
        Scan {
            findings,
            ..Scan::default()
        }
    }

    #[test]
    fn only_likely_findings_are_preselected_and_choices_survive_a_rescan() {
        let mut memory = Memory::default();
        let findings = vec![
            finding(10, vec![]),
            finding(11, vec![]),
            finding(12, vec![Caution::Busy]),
        ];
        memory.accept(scan(findings.clone()));
        assert_eq!(memory.selected, HashSet::from([(10, 1), (11, 1)]));
        memory.selected.remove(&(10, 1));
        memory.selected.insert((12, 1));
        memory.accept(scan(findings));
        assert_eq!(memory.selected, HashSet::from([(11, 1), (12, 1)]));
    }

    #[test]
    fn new_cautions_and_exits_clear_a_selection() {
        let mut memory = Memory::default();
        memory.accept(scan(vec![finding(10, vec![]), finding(11, vec![])]));
        memory.accept(scan(vec![finding(10, vec![Caution::Busy])]));
        assert!(memory.selected.is_empty());
    }

    #[test]
    fn ignored_findings_are_hidden_and_never_chosen() {
        let mut memory = Memory::default();
        memory.accept(scan(vec![finding(10, vec![]), finding(11, vec![])]));
        memory.ignored.insert("node|10".into());
        let chosen: Vec<_> = memory.chosen().iter().map(Finding::id).collect();
        assert_eq!(chosen, [(11, 1)]);
        assert_eq!(memory.visible().len(), 1);
    }
}
