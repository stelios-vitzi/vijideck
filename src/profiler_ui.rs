//! Profiler view: target picker, live time series, session members, and saved
//! sessions. Sampling runs in `profiler::sampler`; storage runs in finite jobs.
use crate::{
    app_icons,
    profiler::{
        Sample, Saved, Session, Target,
        sampler::{self, Candidates, Command, Docker, Event, Request, Tick},
    },
    table::{Col, Sort, Table, compare_text, scroll_beside},
    ui::*,
};
use eframe::egui::{self, Color32, RichText, Stroke};
use egui_extras::Column;
use std::{
    sync::mpsc::{Receiver, Sender},
    time::{Duration, Instant},
};

const WINDOWS: [(&str, Option<f64>); 4] = [
    ("1 min", Some(60.0)),
    ("5 min", Some(300.0)),
    ("15 min", Some(900.0)),
    ("All", None),
];
const SCAN_INTERVAL: Duration = Duration::from_secs(3);
const MAX_PICKER_ROWS: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Project,
    Process,
}

#[derive(Clone, PartialEq)]
enum Status {
    Recording,
    Stopped,
    Ended(String),
}

/// Order of each table, by column position.
struct Sorts {
    candidates: Sort<usize>,
    saved: Sort<usize>,
    members: Sort<usize>,
    containers: Sort<usize>,
}

struct Current {
    session: Session,
    status: Status,
    /// Storage ID once saved or when opened from the saved list.
    saved: Option<i64>,
    /// Latest live details; saved sessions keep only their time series.
    tick: Option<Box<Tick>>,
    excluded: Vec<(u32, String)>,
}

enum Stored {
    List(Vec<Saved>),
    Saved(i64, Vec<Saved>),
    Loaded(i64, Session),
    Deleted(Vec<Saved>),
}

enum Confirm {
    Discard,
    Delete(i64, String),
}

enum Action {
    Start(Request),
    Stop,
    Save,
    Close,
    Exclude(u32, String),
    Include(u32),
    Open(i64),
    Delete(i64, String),
}

pub struct Profiler {
    tx: Sender<Command>,
    rx: Receiver<Event>,
    picker: Picker,
    folder: String,
    query: String,
    candidates: Candidates,
    scanned: bool,
    scanning: bool,
    last_scan: Instant,
    starting: bool,
    notice: Option<Result<String, String>>,
    current: Option<Current>,
    window: usize,
    sorts: Sorts,
    saved: Vec<Saved>,
    saved_loaded: bool,
    job: Option<Receiver<Result<Stored, String>>>,
    confirm: Option<Confirm>,
    preview: bool,
    /// Fixed scroll position for screenshots of lower sections.
    preview_scroll: Option<f32>,
}

impl Profiler {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = sampler::spawn(ctx);
        Self {
            tx,
            rx,
            picker: Picker::Project,
            folder: String::new(),
            query: String::new(),
            candidates: Candidates::default(),
            scanned: false,
            scanning: false,
            last_scan: Instant::now(),
            starting: false,
            notice: None,
            current: None,
            window: 1,
            sorts: Sorts {
                candidates: Sort::descending(2),
                saved: Sort::descending(1),
                members: Sort::descending(3),
                containers: Sort::ascending(0),
            },
            saved: Vec::new(),
            saved_loaded: false,
            job: None,
            confirm: None,
            preview: false,
            preview_scroll: None,
        }
    }

    /// Drains sampler and storage results. Called every frame so recording
    /// continues while another tool is visible.
    pub fn poll(&mut self) {
        while let Some(result) = crate::worker::receive(&self.rx) {
            let event = match result {
                Ok(event) => event,
                Err(error) => {
                    self.starting = false;
                    self.scanning = false;
                    if let Some(current) = &mut self.current
                        && current.status == Status::Recording
                    {
                        current.status = Status::Ended("Sampling stopped.".into());
                    }
                    self.notice = Some(Err(error));
                    break;
                }
            };
            match event {
                Event::Candidates(candidates) => {
                    self.candidates = candidates;
                    self.scanned = true;
                    self.scanning = false;
                    self.last_scan = Instant::now();
                }
                Event::Started(target) => {
                    self.starting = false;
                    self.notice = None;
                    self.current = Some(Current {
                        session: Session::new(target, chrono::Utc::now().timestamp()),
                        status: Status::Recording,
                        saved: None,
                        tick: None,
                        excluded: Vec::new(),
                    });
                }
                Event::Rejected(error) => {
                    self.starting = false;
                    self.notice = Some(Err(error));
                }
                Event::Tick(tick) => {
                    if let Some(current) = &mut self.current
                        && current.status == Status::Recording
                    {
                        current.session.push(tick.sample);
                        current.tick = Some(tick);
                    }
                }
                Event::Ended(reason) => {
                    if let Some(current) = &mut self.current
                        && current.status == Status::Recording
                    {
                        current.status = Status::Ended(reason);
                    }
                }
            }
        }
        if let Some(job) = &self.job
            && let Some(result) = crate::worker::poll(job)
        {
            self.job = None;
            self.saved_loaded = true;
            match result {
                Ok(Stored::List(saved)) => self.saved = saved,
                Ok(Stored::Saved(id, saved)) => {
                    self.saved = saved;
                    if let Some(current) = &mut self.current {
                        current.saved = Some(id);
                    }
                    self.notice = Some(Ok("Session saved.".into()));
                }
                Ok(Stored::Loaded(id, session)) => {
                    self.current = Some(Current {
                        session,
                        status: Status::Stopped,
                        saved: Some(id),
                        tick: None,
                        excluded: Vec::new(),
                    });
                    self.notice = None;
                }
                Ok(Stored::Deleted(saved)) => {
                    self.saved = saved;
                    self.notice = Some(Ok("Saved session deleted.".into()));
                }
                Err(error) => self.notice = Some(Err(error)),
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        self.poll();
        if !self.preview && !self.saved_loaded && self.job.is_none() {
            self.job = Some(crate::worker::spawn(|| {
                let store = open_store()?;
                list(&store).map(Stored::List)
            }));
        }
        if !self.preview
            && self.current.is_none()
            && !self.scanning
            && !self.starting
            && (!self.scanned || self.last_scan.elapsed() >= SCAN_INTERVAL)
        {
            self.scanning = self.tx.send(Command::Scan).is_ok();
        }
        let mut actions = Vec::new();
        egui::CentralPanel::default()
            .frame(crate::ui::canvas(28))
            .show(ctx, |ui| {
                ui.heading("Profiler");
                ui.label(
                    RichText::new("Resource use over time for a process tree or a project folder")
                        .color(MUTED),
                );
                ui.add_space(10.0);
                if let Some(notice) = &self.notice {
                    let (text, color) = match notice {
                        Ok(text) => (text, ACCENT),
                        Err(text) => (text, DANGER),
                    };
                    ui.label(RichText::new(text).color(color));
                }
                ui.add_space(8.0);
                scroll_beside(ui);
                let mut scroll = egui::ScrollArea::vertical()
                    .id_salt("profiler_scroll")
                    .auto_shrink([false, false]);
                if let Some(offset) = self.preview_scroll {
                    scroll = scroll.vertical_scroll_offset(offset);
                }
                scroll.show(ui, |ui| {
                    if let Some(current) = &self.current {
                        let idle = self.job.is_none() && !self.preview;
                        Self::session_view(
                            ui,
                            current,
                            (&mut self.window, &mut self.sorts),
                            idle,
                            &mut actions,
                        );
                    } else {
                        self.picker_view(ui, &mut actions);
                        ui.add_space(36.0);
                        self.saved_view(ui, &mut actions);
                    }
                    ui.add_space(24.0);
                });
            });
        self.confirmation(ctx, &mut actions);
        for action in actions {
            self.apply(action);
        }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::Start(request) => {
                if !self.starting && self.current.is_none() {
                    self.notice = None;
                    self.starting = self.tx.send(Command::Start(request)).is_ok();
                }
            }
            Action::Stop => {
                self.tx.send(Command::Stop).ok();
                if let Some(current) = &mut self.current
                    && current.status == Status::Recording
                {
                    current.status = Status::Stopped;
                }
            }
            Action::Save => {
                let Some(current) = &self.current else { return };
                if self.job.is_some() || current.saved.is_some() || self.preview {
                    return;
                }
                let started = current.session.started;
                let (target, summary, samples) = current.session.encode();
                self.job = Some(crate::worker::spawn(move || {
                    let mut store = open_store()?;
                    let id = store
                        .save_profile(started, &target, &summary, &samples)
                        .map_err(|error| format!("Could not save the session: {error}"))?;
                    list(&store).map(|saved| Stored::Saved(id, saved))
                }));
            }
            Action::Close => {
                let unsaved = self.current.as_ref().is_some_and(|current| {
                    current.saved.is_none() && !current.session.samples.is_empty()
                });
                if unsaved && !matches!(self.confirm, Some(Confirm::Discard)) {
                    self.confirm = Some(Confirm::Discard);
                    return;
                }
                self.tx.send(Command::Stop).ok();
                self.current = None;
                self.confirm = None;
                self.notice = None;
                self.scanned = false;
            }
            Action::Exclude(pid, name) => {
                if let Some(current) = &mut self.current
                    && !current.excluded.iter().any(|(id, _)| *id == pid)
                {
                    self.tx.send(Command::Exclude(pid)).ok();
                    current.excluded.push((pid, name));
                }
            }
            Action::Include(pid) => {
                if let Some(current) = &mut self.current {
                    self.tx.send(Command::Include(pid)).ok();
                    current.excluded.retain(|(id, _)| *id != pid);
                }
            }
            Action::Open(id) => {
                if self.job.is_none() {
                    self.job = Some(crate::worker::spawn(move || {
                        let store = open_store()?;
                        let (started, target, summary, samples) = store
                            .load_profile(id)
                            .map_err(|error| format!("Could not open the session: {error}"))?
                            .ok_or("That saved session no longer exists.")?;
                        Session::decode(started, &target, &summary, &samples)
                            .map(|session| Stored::Loaded(id, session))
                            .ok_or_else(|| "That saved session is unreadable.".into())
                    }));
                }
            }
            Action::Delete(id, name) => {
                if !matches!(self.confirm, Some(Confirm::Delete(..))) {
                    self.confirm = Some(Confirm::Delete(id, name));
                    return;
                }
                self.confirm = None;
                if self.job.is_none() {
                    self.job = Some(crate::worker::spawn(move || {
                        let store = open_store()?;
                        store
                            .delete_profile(id)
                            .map_err(|error| format!("Could not delete the session: {error}"))?;
                        list(&store).map(Stored::Deleted)
                    }));
                }
            }
        }
    }

    fn confirmation(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(confirm) = &self.confirm else { return };
        let (title, body, button, action) = match confirm {
            Confirm::Discard => (
                "Discard this session?".to_owned(),
                "The recording has not been saved. Its samples will be lost.".to_owned(),
                "Discard",
                Action::Close,
            ),
            Confirm::Delete(id, name) => (
                "Delete saved session?".to_owned(),
                format!("{name} will be permanently removed from saved sessions."),
                "Delete",
                Action::Delete(*id, name.clone()),
            ),
        };
        let mut cancel = false;
        let mut accept = false;
        egui::Modal::new(egui::Id::new("profiler_confirm")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            ui.label(RichText::new(title).size(20.0));
            ui.add_space(6.0);
            ui.label(RichText::new(body).color(TEXT_2));
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                accept = ui.button(RichText::new(button).color(DANGER)).clicked();
            });
        });
        if cancel {
            self.confirm = None;
        } else if accept {
            actions.push(action);
        }
    }

    fn picker_view(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            if tab(ui, self.picker == Picker::Project, "Project folder").clicked() {
                self.picker = Picker::Project;
            }
            if tab(ui, self.picker == Picker::Process, "Process").clicked() {
                self.picker = Picker::Process;
            }
        });
        ui.add_space(16.0);
        match self.picker {
            Picker::Project => self.project_picker(ui, actions),
            Picker::Process => self.process_picker(ui, actions),
        }
    }

    fn project_picker(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        caption(
            ui,
            "Includes processes whose working directory, executable or arguments are inside the folder, their child processes, and Compose containers started from it.",
        );
        ui.add_space(8.0);
        let starting = self.starting;
        let folder = &mut self.folder;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 160.0).clamp(240.0, 640.0);
            let response = text_input(ui, folder, project_hint(), width);
            let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let start = ui
                .add_enabled(!starting, egui::Button::new("Start profiling"))
                .clicked();
            if (start || enter) && !folder.trim().is_empty() {
                actions.push(Action::Start(Request::Folder(folder.clone())));
            }
        });
        ui.add_space(28.0);
        eyebrow(ui, "Running projects");
        ui.add_space(6.0);
        let projects = &self.candidates.projects;
        if projects.is_empty() {
            caption(
                ui,
                if self.scanned {
                    "No running process has a working directory inside a recognized project. Enter a folder above."
                } else {
                    "Looking for running projects…"
                },
            );
            return;
        }
        for (i, project) in projects.iter().take(12).enumerate() {
            if i > 0 {
                rule(ui);
            }
            ui.add_space(8.0);
            let row = egui::vec2(ui.available_width(), 38.0);
            let layout = egui::Layout::right_to_left(egui::Align::Center);
            ui.allocate_ui_with_layout(row, layout, |ui| {
                if ui
                    .add_enabled(!self.starting, egui::Button::new("Profile").small())
                    .clicked()
                {
                    actions.push(Action::Start(Request::Folder(
                        project.root.to_string_lossy().into_owned(),
                    )));
                }
                ui.label(
                    RichText::new(format!(
                        "{} process{}",
                        project.processes,
                        if project.processes == 1 { "" } else { "es" }
                    ))
                    .size(12.0)
                    .color(TEXT_2),
                )
                .on_hover_text(project.names.join(", "));
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    let name = project
                        .root
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    ui.label(RichText::new(name).font(medium(14.0)));
                    ui.add(
                        egui::Label::new(
                            RichText::new(project.root.display().to_string())
                                .size(12.0)
                                .color(MUTED),
                        )
                        .truncate(),
                    );
                });
            });
            ui.add_space(8.0);
        }
    }

    fn process_picker(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        ui.horizontal(|ui| {
            text_input(
                ui,
                &mut self.query,
                "Search name, PID or executable path",
                320.0,
            );
            caption(ui, "Includes the process and every process it starts.");
        });
        ui.add_space(8.0);
        let terms = self.query.trim().to_lowercase();
        let mut rows: Vec<_> = self
            .candidates
            .processes
            .iter()
            .filter(|p| {
                terms.is_empty()
                    || p.name.to_lowercase().contains(&terms)
                    || p.pid.to_string() == terms
                    || p.exe
                        .as_ref()
                        .is_some_and(|exe| exe.to_string_lossy().to_lowercase().contains(&terms))
            })
            .collect();
        let sort = &mut self.sorts.candidates;
        // Candidates are read busiest first, which ties keep.
        rows.sort_by(|a, b| {
            sort.apply(match sort.by {
                0 => compare_text(&a.name, &b.name),
                1 => a.pid.cmp(&b.pid),
                3 => a.memory.cmp(&b.memory),
                4 => a.descendants.cmp(&b.descendants),
                _ => a.cpu.total_cmp(&b.cpu),
            })
        });
        rows.truncate(MAX_PICKER_ROWS);
        if rows.is_empty() {
            caption(
                ui,
                if self.scanned {
                    "No matching processes."
                } else {
                    "Loading processes…"
                },
            );
            return;
        }
        let columns = [
            Col::new("Name", Column::remainder().at_least(160.0)).sort(0),
            Col::new("PID", Column::exact(70.0)).sort(1),
            Col::new("CPU", Column::exact(70.0)).sort_desc(2),
            Col::new("Memory", Column::exact(90.0)).sort_desc(3),
            Col::new("Children", Column::exact(80.0)).sort_desc(4),
            Col::new("", Column::exact(80.0)),
        ];
        let table = Table::new("profiler_process_picker", columns).embedded();
        table.show(ui, sort, 34.0, rows.len(), |mut row| {
            let p = rows[row.index()];
            row.col(|ui| {
                app_icons::program(ui, p.exe.as_deref(), &p.name, app_icons::SMALL);
                ui.add(egui::Label::new(&p.name).truncate()).on_hover_text(
                    p.exe.as_ref().map_or_else(
                        || "Executable path unavailable".into(),
                        |exe| exe.display().to_string(),
                    ),
                );
            });
            row.col(|ui| {
                ui.label(p.pid.to_string());
            });
            row.col(|ui| {
                ui.label(percent(f64::from(p.cpu)));
            });
            row.col(|ui| {
                ui.label(bytes(p.memory as f64));
            });
            row.col(|ui| {
                ui.label(p.descendants.to_string());
            });
            row.col(|ui| {
                if ui
                    .add_enabled(!self.starting, egui::Button::new("Profile").small())
                    .clicked()
                {
                    actions.push(Action::Start(Request::Process {
                        pid: p.pid,
                        start: p.start,
                        name: p.name.clone(),
                    }));
                }
            });
        });
    }

    fn saved_view(&mut self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        eyebrow(ui, "Saved sessions");
        ui.add_space(6.0);
        if self.saved.is_empty() {
            caption(
                ui,
                if self.saved_loaded || self.preview {
                    "Stop a recording and save it to compare runs here."
                } else {
                    "Loading saved sessions…"
                },
            );
            return;
        }
        // Narrow windows keep the comparison columns and move the rest to hover.
        let wide = ui.available_width() >= 940.0;
        let columns = [
            Col::new("Session", Column::remainder().at_least(140.0)).sort(0),
            Col::new("Started", Column::exact(130.0))
                .sort_desc(1)
                .show_if(wide),
            Col::new("Duration", Column::exact(72.0)).sort_desc(2),
            Col::new("Avg CPU", Column::exact(72.0)).sort_desc(3),
            Col::new("Peak CPU", Column::exact(72.0)).sort_desc(4),
            Col::new("Peak memory", Column::exact(90.0)).sort_desc(5),
            Col::new("Read", Column::exact(90.0))
                .sort_desc(6)
                .show_if(wide),
            Col::new("Written", Column::exact(90.0))
                .sort_desc(7)
                .show_if(wide),
            Col::new("", Column::exact(150.0)),
        ];
        let sort = &mut self.sorts.saved;
        let mut rows: Vec<_> = self.saved.iter().collect();
        rows.sort_by(|a, b| {
            let (x, y) = (&a.summary, &b.summary);
            sort.apply(match sort.by {
                0 => compare_text(&a.target.label(), &b.target.label()),
                2 => x.duration.total_cmp(&y.duration),
                3 => x.average_cpu().total_cmp(&y.average_cpu()),
                4 => x.peak_cpu.total_cmp(&y.peak_cpu),
                5 => x.peak_memory.cmp(&y.peak_memory),
                6 => x.read_bytes.cmp(&y.read_bytes),
                7 => x.write_bytes.cmp(&y.write_bytes),
                _ => a.started.cmp(&b.started),
            })
        });
        let table = Table::new("profiler_saved", columns).embedded();
        table.show(ui, sort, 36.0, rows.len(), |mut row| {
            let saved = rows[row.index()];
            let s = &saved.summary;
            row.col(|ui| {
                ui.add(egui::Label::new(saved.target.label()).truncate())
                    .on_hover_text(format!(
                        "{}\nStarted {}\nRead {} · Written {}",
                        saved.target.detail(),
                        started(saved.started),
                        bytes(s.read_bytes as f64),
                        bytes(s.write_bytes as f64)
                    ));
            });
            if wide {
                row.col(|ui| {
                    ui.label(started(saved.started));
                });
            }
            row.col(|ui| {
                ui.label(duration(s.duration));
            });
            row.col(|ui| {
                ui.label(percent(f64::from(s.average_cpu())));
            });
            row.col(|ui| {
                ui.label(percent(f64::from(s.peak_cpu)));
            });
            row.col(|ui| {
                ui.label(bytes(s.peak_memory as f64));
            });
            if wide {
                row.col(|ui| {
                    ui.label(bytes(s.read_bytes as f64));
                });
                row.col(|ui| {
                    ui.label(bytes(s.write_bytes as f64));
                });
            }
            row.col(|ui| {
                let idle = self.job.is_none();
                if ui
                    .add_enabled(idle, egui::Button::new("Open").small())
                    .clicked()
                {
                    actions.push(Action::Open(saved.id));
                }
                if ui
                    .add_enabled(
                        idle,
                        egui::Button::new(RichText::new("Delete").color(DANGER)).small(),
                    )
                    .clicked()
                {
                    actions.push(Action::Delete(
                        saved.id,
                        format!("{} ({})", saved.target.label(), started(saved.started)),
                    ));
                }
            });
        });
    }

    fn session_view(
        ui: &mut egui::Ui,
        current: &Current,
        (window, sorts): (&mut usize, &mut Sorts),
        idle: bool,
        actions: &mut Vec<Action>,
    ) {
        let session = &current.session;
        let project = matches!(session.target, Target::Project { .. });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            match (&current.status, current.saved) {
                (Status::Recording, _) => {
                    if ui.button(RichText::new("Stop").color(DANGER)).clicked() {
                        actions.push(Action::Stop);
                    }
                }
                (_, Some(_)) => {
                    if ui.button("Close").clicked() {
                        actions.push(Action::Close);
                    }
                }
                (_, None) => {
                    if ui.button("New session").clicked() {
                        actions.push(Action::Close);
                    }
                    let can_save = idle && !session.samples.is_empty();
                    if ui
                        .add_enabled(can_save, egui::Button::new("Save session"))
                        .clicked()
                    {
                        actions.push(Action::Save);
                    }
                }
            }
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                eyebrow(ui, if project { "Project" } else { "Process tree" });
                ui.add(
                    egui::Label::new(
                        RichText::new(session.target.label())
                            .font(light(30.0))
                            .color(TEXT),
                    )
                    .truncate(),
                );
                ui.horizontal(|ui| {
                    let (text, color) = match (&current.status, current.saved) {
                        (Status::Recording, _) => (
                            format!("Recording · {}", duration(session.summary.duration)),
                            ACCENT,
                        ),
                        (_, Some(_)) => (format!("Saved · {}", started(session.started)), MUTED),
                        (Status::Ended(reason), _) => (reason.clone(), WARNING),
                        (Status::Stopped, None) => ("Stopped · not saved".into(), MUTED),
                    };
                    badge(ui, &text, color);
                    ui.add(
                        egui::Label::new(
                            RichText::new(session.target.detail())
                                .size(12.0)
                                .color(MUTED),
                        )
                        .truncate(),
                    );
                });
            });
        });
        ui.add_space(22.0);
        Self::metrics(ui, current);
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            for (i, (label, _)) in WINDOWS.iter().enumerate() {
                if tab(ui, *window == i, label).clicked() {
                    *window = i;
                }
            }
            caption(ui, "Sampled once per second");
        });
        ui.add_space(12.0);
        let span = WINDOWS[*window].1;
        let samples = session.window(span);
        let containers = samples
            .iter()
            .any(|s| s.container_memory > 0 || s.container_cpu > 0.0);
        let mut cpu = vec![Series {
            label: "Processes",
            color: G_CPU,
            value: |s| f64::from(s.cpu),
        }];
        let mut memory = vec![Series {
            label: "Processes",
            color: G_MEM,
            value: |s| s.memory as f64,
        }];
        if containers {
            cpu.push(Series {
                label: "Containers",
                color: G_GPU,
                value: |s| f64::from(s.container_cpu),
            });
            memory.push(Series {
                label: "Containers",
                color: G_GPU,
                value: |s| s.container_memory as f64,
            });
        }
        chart(ui, "cpu", "CPU", &samples, span, &cpu, Axis::Percent);
        ui.add_space(22.0);
        chart(ui, "memory", "Memory", &samples, span, &memory, Axis::Bytes);
        ui.add_space(22.0);
        let disk = [
            Series {
                label: "Read",
                color: ACCENT,
                value: Sample::read_rate,
            },
            Series {
                label: "Write",
                color: WARNING,
                value: Sample::write_rate,
            },
        ];
        chart(ui, "disk", "Disk I/O", &samples, span, &disk, Axis::Rate);
        ui.add_space(32.0);
        match &current.tick {
            Some(tick) => Self::live_details(ui, current, tick, project, sorts, actions),
            None if current.saved.is_some() => caption(
                ui,
                "Saved sessions keep their time series and totals. Process, port and container lists are available while recording.",
            ),
            None => caption(ui, "Waiting for the first sample…"),
        }
    }

    fn metrics(ui: &mut egui::Ui, current: &Current) {
        let session = &current.session;
        let s = &session.summary;
        let latest = session.latest().copied().unwrap_or_default();
        let live = current.status == Status::Recording;
        let now = if live { "now" } else { "at end" };
        let items = [
            (format!("CPU {now}"), percent(f64::from(latest.total_cpu()))),
            ("Average CPU".into(), percent(f64::from(s.average_cpu()))),
            ("Peak CPU".into(), percent(f64::from(s.peak_cpu))),
            (format!("Memory {now}"), bytes(latest.total_memory() as f64)),
            ("Peak memory".into(), bytes(s.peak_memory as f64)),
            ("Disk read".into(), bytes(s.read_bytes as f64)),
            ("Disk written".into(), bytes(s.write_bytes as f64)),
            (
                format!("Processes {now}"),
                format!("{} / {} peak", latest.processes, s.peak_processes),
            ),
        ];
        // Eight readouts in one row when they fit, otherwise two even rows.
        let columns = if ui.available_width() >= 8.0 * 150.0 {
            8
        } else {
            4
        };
        let width = (ui.available_width() - 24.0 * (columns - 1) as f32) / columns as f32;
        egui::Grid::new("profiler_metrics")
            .num_columns(columns)
            .spacing([24.0, 18.0])
            .min_col_width(width)
            .max_col_width(width)
            .show(ui, |ui| {
                for (i, (label, value)) in items.iter().enumerate() {
                    ui.vertical(|ui| {
                        caption(ui, label);
                        ui.label(RichText::new(value).font(light(24.0)).color(TEXT));
                    });
                    if (i + 1) % columns == 0 {
                        ui.end_row();
                    }
                }
            });
        ui.add_space(4.0);
        caption(
            ui,
            "CPU is the sum across processes in percent of one logical processor, so it may exceed 100%. Totals cover the whole session.",
        );
    }

    fn live_details(
        ui: &mut egui::Ui,
        current: &Current,
        tick: &Tick,
        project: bool,
        sorts: &mut Sorts,
        actions: &mut Vec<Action>,
    ) {
        let live = current.status == Status::Recording;
        eyebrow(ui, &format!("Processes · {}", tick.members.len()));
        ui.add_space(6.0);
        if !current.excluded.is_empty() {
            ui.horizontal_wrapped(|ui| {
                caption(ui, "Excluded:");
                for (pid, name) in &current.excluded {
                    let response = ui
                        .add_enabled(
                            live,
                            egui::Button::new(
                                RichText::new(format!("{name} ({pid})  ×")).size(12.0),
                            )
                            .small(),
                        )
                        .on_hover_text("Include this process and its children again");
                    if response.clicked() {
                        actions.push(Action::Include(*pid));
                    }
                }
            });
            ui.add_space(6.0);
        }
        if tick.members.is_empty() {
            caption(
                ui,
                if project {
                    "No processes are running from this folder yet. Start your app and it will appear here."
                } else {
                    "No processes are being sampled."
                },
            );
        } else {
            let mut members: Vec<_> = tick.members.iter().collect();
            let sort = &mut sorts.members;
            members.sort_by(|a, b| {
                let order = sort.apply(match sort.by {
                    0 => compare_text(&a.name, &b.name),
                    1 => a.pid.cmp(&b.pid),
                    2 => a.reason.label().cmp(b.reason.label()),
                    4 => a.memory.cmp(&b.memory),
                    5 => a.read_rate.total_cmp(&b.read_rate),
                    6 => a.write_rate.total_cmp(&b.write_rate),
                    _ => a.cpu.total_cmp(&b.cpu),
                });
                order.then(b.memory.cmp(&a.memory))
            });
            members.truncate(MAX_PICKER_ROWS);
            // Disk rates move to the name tooltip in narrow windows.
            let wide = ui.available_width() >= 800.0;
            let columns = [
                Col::new("Name", Column::remainder().at_least(120.0)).sort(0),
                Col::new("PID", Column::exact(70.0)).sort(1),
                Col::new("Matched by", Column::exact(140.0)).sort(2),
                Col::new("CPU", Column::exact(70.0)).sort_desc(3),
                Col::new("Memory", Column::exact(90.0)).sort_desc(4),
                Col::new("Read", Column::exact(90.0))
                    .sort_desc(5)
                    .show_if(wide),
                Col::new("Write", Column::exact(90.0))
                    .sort_desc(6)
                    .show_if(wide),
                Col::new("", Column::exact(80.0)),
            ];
            let table = Table::new("profiler_members", columns).embedded();
            table.show(ui, sort, 32.0, members.len(), |mut row| {
                let m = members[row.index()];
                row.col(|ui| {
                    app_icons::program(ui, m.exe.as_deref(), &m.name, app_icons::SMALL);
                    ui.add(egui::Label::new(&m.name).truncate())
                        .on_hover_text(format!(
                            "Disk read {} · write {}",
                            rate(m.read_rate),
                            rate(m.write_rate)
                        ));
                });
                row.col(|ui| {
                    ui.label(m.pid.to_string());
                });
                row.col(|ui| {
                    ui.label(RichText::new(m.reason.label()).size(12.0).color(TEXT_2));
                });
                row.col(|ui| {
                    ui.label(percent(f64::from(m.cpu)));
                });
                row.col(|ui| {
                    ui.label(bytes(m.memory as f64));
                });
                if wide {
                    row.col(|ui| {
                        ui.label(rate(m.read_rate));
                    });
                    row.col(|ui| {
                        ui.label(rate(m.write_rate));
                    });
                }
                row.col(|ui| {
                    if ui
                        .add_enabled(live, egui::Button::new("Exclude").small())
                        .on_hover_text("Stop sampling this process and its children")
                        .clicked()
                    {
                        actions.push(Action::Exclude(m.pid, m.name.clone()));
                    }
                });
            });
        }
        ui.add_space(28.0);
        eyebrow(ui, "Listening ports");
        ui.add_space(6.0);
        if tick.listeners.is_empty() {
            caption(ui, "No listening sockets.");
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                for listener in &tick.listeners {
                    badge(
                        ui,
                        &format!(
                            "{} {}  ·  {} ({})",
                            listener.protocol,
                            listener.address.port(),
                            listener.name,
                            listener.pid
                        ),
                        ACCENT,
                    );
                }
            });
        }
        if !project {
            return;
        }
        ui.add_space(28.0);
        eyebrow(ui, "Compose containers");
        ui.add_space(6.0);
        match &tick.docker {
            Docker::NotApplicable => {}
            Docker::Pending => caption(ui, "Checking Docker…"),
            Docker::Unavailable(error) => {
                ui.label(
                    RichText::new(format!(
                        "Docker is unavailable: {}",
                        error.lines().next().unwrap_or_default()
                    ))
                    .size(12.0)
                    .color(MUTED),
                )
                .on_hover_text(error);
            }
            Docker::Ready if tick.containers.is_empty() => {
                caption(ui, "No Compose containers were started from this folder.")
            }
            Docker::Ready => {
                let columns = [
                    Col::new("Container", Column::remainder().at_least(160.0)).sort(0),
                    Col::new("Service", Column::exact(140.0)).sort(1),
                    Col::new("State", Column::exact(90.0)).sort(2),
                    Col::new("CPU", Column::exact(70.0)).sort_desc(3),
                    Col::new("Memory", Column::exact(90.0)).sort_desc(4),
                ];
                let sort = &mut sorts.containers;
                let mut containers: Vec<_> = tick.containers.iter().collect();
                containers.sort_by(|a, b| {
                    sort.apply(match sort.by {
                        1 => compare_text(&a.service, &b.service),
                        2 => a.state.cmp(&b.state),
                        3 => a.cpu.unwrap_or(-1.0).total_cmp(&b.cpu.unwrap_or(-1.0)),
                        4 => a.memory.cmp(&b.memory),
                        _ => compare_text(&a.name, &b.name),
                    })
                });
                let table = Table::new("profiler_containers", columns).embedded();
                table.show(ui, sort, 32.0, containers.len(), |mut row| {
                    let c = containers[row.index()];
                    row.col(|ui| {
                        ui.add(egui::Label::new(&c.name).truncate());
                    });
                    row.col(|ui| {
                        ui.label(&c.service);
                    });
                    row.col(|ui| {
                        ui.label(&c.state);
                    });
                    row.col(|ui| {
                        ui.label(c.cpu.map_or("—".into(), |v| percent(f64::from(v))));
                    });
                    row.col(|ui| {
                        ui.label(c.memory.map_or("—".into(), |v| bytes(v as f64)));
                    });
                });
                ui.add_space(4.0);
                caption(ui, "Container statistics refresh every 5 seconds.");
            }
        }
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview_ready(&self) -> bool {
        self.preview
    }

    /// Synthetic data for screenshots. Nothing is sampled, saved or excluded.
    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self, picker: bool, details: bool) {
        if details {
            self.preview_scroll = Some(820.0);
        }
        use crate::profiler::{
            Container, Reason,
            sampler::{Candidate, Listener, Member, Project},
        };
        self.preview = true;
        self.scanned = true;
        self.saved_loaded = true;
        let root = std::env::temp_dir()
            .join("vijideck-preview")
            .join("storefront");
        let summary = |seconds: f64, cpu: f32| crate::profiler::Summary {
            duration: seconds,
            samples: seconds as u64,
            cpu_sum: f64::from(cpu) * seconds,
            peak_cpu: cpu * 2.6,
            memory_sum: 420.0 * MIB * seconds,
            peak_memory: (610.0 * MIB) as u64,
            read_bytes: (38.0 * MIB) as u64,
            write_bytes: (12.0 * MIB) as u64,
            peak_processes: 9,
        };
        self.saved = vec![
            Saved {
                id: 2,
                target: Target::Project { root: root.clone() },
                started: chrono::Utc::now().timestamp() - 3_600,
                summary: summary(612.0, 31.0),
            },
            Saved {
                id: 1,
                target: Target::Process {
                    pid: 4120,
                    start: 1,
                    name: "cargo".into(),
                },
                started: chrono::Utc::now().timestamp() - 86_400,
                summary: summary(245.0, 74.0),
            },
        ];
        if picker {
            self.candidates = Candidates {
                processes: (0..8)
                    .map(|i| Candidate {
                        pid: 3100 + i,
                        start: 1,
                        name: ["node", "cargo", "python", "code", "postgres", "dotnet"]
                            [i as usize % 6]
                            .into(),
                        exe: None,
                        cpu: 22.0 / (i as f32 + 1.0),
                        memory: (180 + i as u64 * 37) * 1024 * 1024,
                        descendants: (8 - i as usize) % 4,
                    })
                    .collect(),
                projects: vec![
                    Project {
                        root: root.clone(),
                        processes: 6,
                        names: vec!["node".into(), "esbuild".into()],
                    },
                    Project {
                        root: root.with_file_name("billing-api"),
                        processes: 2,
                        names: vec!["cargo".into(), "billing-api".into()],
                    },
                ],
            };
            return;
        }
        let mut session = Session::new(
            Target::Project { root },
            chrono::Utc::now().timestamp() - 300,
        );
        for i in 1..=300 {
            let t = f64::from(i);
            let wave = (t / 23.0).sin().abs() as f32;
            let burst = if (180..215).contains(&i) { 85.0 } else { 0.0 };
            session.push(Sample {
                at: t,
                interval: 1.0,
                cpu: 14.0 + wave * 26.0 + burst,
                memory: ((380.0 + t * 0.4 + f64::from(wave) * 40.0) * MIB) as u64,
                read_bytes: if i % 17 < 3 {
                    (6.0 * MIB) as u64
                } else {
                    40_000
                },
                write_bytes: if i % 29 < 2 {
                    (3.0 * MIB) as u64
                } else {
                    12_000
                },
                processes: 7 + u32::from(burst > 0.0) * 2,
                container_cpu: 3.0 + wave * 4.0,
                container_memory: (160.0 * MIB) as u64,
            });
        }
        let member = |pid, name: &str, reason, cpu, memory: f64| Member {
            pid,
            name: name.into(),
            exe: None,
            reason,
            cpu,
            memory: (memory * MIB) as u64,
            read_rate: 0.0,
            write_rate: 2048.0,
        };
        let tick = Tick {
            sample: *session.latest().unwrap(),
            members: vec![
                member(5120, "node", Reason::WorkingDirectory, 21.4, 212.0),
                member(5134, "esbuild", Reason::Child, 9.8, 48.0),
                member(5201, "node", Reason::Argument, 4.1, 96.0),
                member(5188, "pwsh", Reason::WorkingDirectory, 0.0, 74.0),
            ],
            listeners: vec![
                Listener {
                    protocol: "TCP",
                    address: "127.0.0.1:3000".parse().unwrap(),
                    pid: 5120,
                    name: "node".into(),
                },
                Listener {
                    protocol: "TCP",
                    address: "127.0.0.1:5173".parse().unwrap(),
                    pid: 5201,
                    name: "node".into(),
                },
            ],
            containers: vec![Container {
                id: "a".repeat(64),
                name: "storefront-db-1".into(),
                service: "db".into(),
                state: "running".into(),
                cpu: Some(4.2),
                memory: Some((160.0 * MIB) as u64),
            }],
            docker: Docker::Ready,
        };
        self.current = Some(Current {
            session,
            status: Status::Recording,
            saved: None,
            tick: Some(Box::new(tick)),
            excluded: vec![(5099, "code".into())],
        });
    }
}

fn project_hint() -> &'static str {
    if cfg!(windows) {
        r"Project folder, for example C:\Work\app"
    } else {
        "Project folder, for example ~/work/app (absolute path)"
    }
}

fn open_store() -> Result<crate::storage::Storage, String> {
    crate::storage::Storage::open()
        .map_err(|error| format!("Could not open saved sessions: {error}"))
}

fn list(store: &crate::storage::Storage) -> Result<Vec<Saved>, String> {
    Ok(store
        .list_profiles()
        .map_err(|error| format!("Could not read saved sessions: {error}"))?
        .into_iter()
        .filter_map(|(id, started, target, summary)| Saved::decode(id, started, &target, &summary))
        .collect())
}

const MIB: f64 = 1024.0 * 1024.0;

struct Series {
    label: &'static str,
    color: Color32,
    value: fn(&Sample) -> f64,
}

/// Time-series line chart with a hover readout. The y axis starts at zero and
/// rounds up to a readable maximum.
fn chart(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    samples: &[&Sample],
    span: Option<f64>,
    series: &[Series],
    axis: Axis,
) {
    ui.horizontal(|ui| {
        eyebrow(ui, title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for s in series.iter().rev() {
                let value = samples.last().map_or(0.0, |sample| (s.value)(sample));
                ui.label(
                    RichText::new(axis.format(value))
                        .font(mono_light(13.0))
                        .color(TEXT),
                );
                ui.label(RichText::new(s.label).size(12.0).color(MUTED));
                let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 3.0, s.color);
                ui.add_space(10.0);
            }
        });
    });
    ui.add_space(6.0);
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 116.0),
        egui::Sense::hover(),
    );
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter();
    let end = samples.last().map_or(0.0, |s| s.at);
    let start = match span {
        Some(span) => end - span,
        None => samples.first().map_or(0.0, |s| s.at - s.interval),
    }
    .min(end - 10.0);
    let peak = samples
        .iter()
        .flat_map(|sample| series.iter().map(|s| (s.value)(sample)))
        .fold(0.0_f64, f64::max);
    let top = axis.top(peak);
    for fraction in [0.0_f32, 0.5, 1.0] {
        let y = rect.bottom() - rect.height() * fraction;
        painter.hline(rect.x_range(), y, Stroke::new(1.0_f32, LINE));
        if fraction > 0.0 {
            painter.text(
                egui::pos2(rect.left() + 2.0, y + 3.0),
                egui::Align2::LEFT_TOP,
                axis.format(top * f64::from(fraction)),
                egui::FontId::proportional(11.0),
                MUTED,
            );
        }
    }
    let x = |at: f64| rect.left() + ((at - start) / (end - start)) as f32 * rect.width();
    let y = |value: f64| rect.bottom() - (value / top).clamp(0.0, 1.0) as f32 * rect.height();
    for s in series {
        let points: Vec<_> = samples
            .iter()
            .map(|sample| egui::pos2(x(sample.at), y((s.value)(sample))))
            .collect();
        if points.len() > 1 {
            painter.add(egui::Shape::line(
                points.clone(),
                Stroke::new(5.0_f32, s.color.gamma_multiply(0.1)),
            ));
            painter.add(egui::Shape::line(points, Stroke::new(1.5_f32, s.color)));
        }
    }
    if samples.is_empty() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Collecting samples…",
            egui::FontId::proportional(12.0),
            MUTED,
        );
    }
    let hovered = response.hover_pos().and_then(|pos| {
        samples
            .iter()
            .min_by(|a, b| (x(a.at) - pos.x).abs().total_cmp(&(x(b.at) - pos.x).abs()))
            .copied()
    });
    if let Some(sample) = hovered {
        let px = x(sample.at);
        painter.vline(
            px,
            rect.y_range(),
            Stroke::new(1.0_f32, TEXT_2.gamma_multiply(0.5)),
        );
        for s in series {
            let point = egui::pos2(px, y((s.value)(sample)));
            painter.circle_filled(point, 3.5, BG);
            painter.circle_stroke(point, 3.5, Stroke::new(1.5_f32, s.color));
        }
        response.on_hover_ui_at_pointer(|ui| {
            ui.label(RichText::new(duration(sample.at)).size(12.0).color(MUTED));
            for s in series {
                ui.label(format!("{}  {}", s.label, axis.format((s.value)(sample))));
            }
        });
    }
    ui.add_space(4.0);
    ui.push_id(id, |ui| {
        caption(
            ui,
            &format!(
                "{} · peak {}",
                match span {
                    Some(span) => format!("Last {}", duration(span)),
                    None => "Whole session".into(),
                },
                axis.format(peak)
            ),
        );
    });
}

/// Value scale of a chart: readout format and minimum axis maximum.
#[derive(Clone, Copy)]
enum Axis {
    Percent,
    Bytes,
    Rate,
}

impl Axis {
    fn format(self, value: f64) -> String {
        match self {
            Self::Percent => percent(value),
            Self::Bytes => bytes(value),
            Self::Rate => rate(value),
        }
    }

    fn top(self, peak: f64) -> f64 {
        match self {
            Self::Percent => nice_ceiling(peak.max(10.0)),
            Self::Bytes => binary_ceiling(peak.max(64.0 * MIB)),
            Self::Rate => binary_ceiling(peak.max(MIB)),
        }
    }
}

/// Rounds within the binary unit the value is displayed in, so axis labels
/// read 500 MB rather than 476.8 MB.
fn binary_ceiling(value: f64) -> f64 {
    let mut unit = 1.0;
    while value / unit >= 1024.0 {
        unit *= 1024.0;
    }
    nice_ceiling(value / unit) * unit
}

fn nice_ceiling(value: f64) -> f64 {
    if !value.is_finite() || value <= 0.0 {
        return 1.0;
    }
    let scale = 10_f64.powf(value.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .find(|step| value <= step * scale * (1.0 + 1e-9))
        .unwrap_or(10.0);
    step * scale
}

fn percent(value: f64) -> String {
    if value < 10.0 {
        format!("{value:.1}%")
    } else {
        format!("{value:.0}%")
    }
}

fn bytes(value: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = value.max(0.0);
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn rate(value: f64) -> String {
    format!("{}/s", bytes(value))
}

fn duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn started(unix: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(unix, 0).single().map_or_else(
        || "Unknown".into(),
        |time| time.format("%b %d, %H:%M").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_maximum_rounds_up_to_readable_steps() {
        assert_eq!(nice_ceiling(0.0), 1.0);
        assert_eq!(nice_ceiling(7.0), 10.0);
        assert_eq!(nice_ceiling(10.0), 10.0);
        assert_eq!(nice_ceiling(11.0), 20.0);
        assert_eq!(nice_ceiling(230.0), 250.0);
        assert_eq!(nice_ceiling(260.0), 500.0);
        assert_eq!(binary_ceiling(470.0 * MIB), 500.0 * MIB);
        assert_eq!(Axis::Bytes.top(1.0), 100.0 * MIB);
    }

    #[test]
    fn readouts_format_units() {
        assert_eq!(bytes(512.0), "512 B");
        assert_eq!(bytes(1536.0), "1.5 KB");
        assert_eq!(bytes(3.0 * MIB), "3.0 MB");
        assert_eq!(rate(2048.0), "2.0 KB/s");
        assert_eq!(percent(4.25), "4.2%");
        assert_eq!(percent(132.4), "132%");
        assert_eq!(duration(65.0), "1:05");
        assert_eq!(duration(3_725.0), "1:02:05");
    }
}
