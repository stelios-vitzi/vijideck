use crate::environment_facts::{facts, recorded_version};
use crate::environment_installs::{Entry, is_unrelated, overview, version_number};
use crate::environment_origin::OriginDetector;
use crate::environment_view::{self as view, Request};
use crate::ui::*;
use eframe::egui::{self, RichText};
use eframe::emath::GuiRounding;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

use crate::environment_catalog::{Spec, TOOLS};

const GROUPS: [&str; 15] = [
    "Python",
    "Node.js",
    ".NET",
    "Java",
    "Rust",
    "Go",
    "Ruby",
    "PHP",
    "Deno",
    "Bun",
    "Containers",
    "Git",
    "Build tools",
    "System package managers",
    "Other tools",
];
/// Shown for executables found outside trusted install locations that the user
/// has not approved. They are listed but never run automatically.
pub const UNCHECKED: &str = "Version unavailable (not run: found outside trusted locations)";
/// Result of a user-approved version check: (path, version output).
type Check = (PathBuf, String);
enum ScanEvent {
    Directory(PathBuf),
    Restored(Vec<Entry>),
    Finished(Vec<Entry>),
}

pub struct Environment {
    tab: usize,
    variables: crate::environment_variables::Variables,
    entries: Vec<Entry>,
    rx: Option<Receiver<ScanEvent>>,
    current_dir: Option<PathBuf>,
    query: String,
    scanned: bool,
    path_confirmation: Option<(PathBuf, bool)>,
    path_notice: Option<String>,
    path_pending: Option<Receiver<Result<String, String>>>,
    run_confirmation: Option<PathBuf>,
    /// Opening a folder or a settings page.
    opening: Option<Receiver<Result<(), String>>>,
    /// Opens every card, for screenshots.
    expand: bool,
    checks: (mpsc::Sender<Check>, Receiver<Check>),
    icons: std::collections::HashMap<(&'static str, u32), Option<egui::TextureHandle>>,
}
impl Environment {
    pub fn new() -> Self {
        Self {
            tab: if cfg!(feature = "ui-preview")
                && std::env::var_os("VIJIDECK_PREVIEW_VARIABLES").is_some()
            {
                1
            } else {
                0
            },
            variables: Default::default(),
            entries: Vec::new(),
            rx: None,
            current_dir: None,
            query: String::new(),
            scanned: false,
            path_confirmation: None,
            path_notice: None,
            path_pending: None,
            run_confirmation: None,
            opening: None,
            expand: false,
            checks: mpsc::channel(),
            icons: std::collections::HashMap::new(),
        }
    }
    pub fn scan(&mut self, ctx: &egui::Context) {
        if self.rx.is_some() {
            return;
        }
        self.scanned = true;
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.current_dir = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let detector = OriginDetector::new();
            let store = crate::storage::Storage::open_cache();
            let mut approvals = std::collections::HashSet::new();
            if let Some(value) = store
                .as_ref()
                .and_then(|s| s.load_cache("environment").ok().flatten())
            {
                let mut restored = Vec::new();
                let path_dirs = path_dirs();
                let trust = Trust::new();
                if let Some(items) = value.as_array() {
                    for item in items {
                        let Some(spec) = item
                            .get("name")
                            .and_then(|v| v.as_str())
                            .and_then(|name| TOOLS.iter().find(|s| s.name == name))
                        else {
                            continue;
                        };
                        let Some(path) = item
                            .get("path")
                            .and_then(|v| serde_json::from_value::<PathBuf>(v.clone()).ok())
                        else {
                            continue;
                        };
                        let Some(parent) = path.parent() else {
                            continue;
                        };
                        if !candidates(parent, spec.exe).contains(&path)
                            || is_unrelated(spec.exe, &path)
                        {
                            continue;
                        }
                        let on_path = path_dirs.iter().any(|dir| {
                            std::fs::canonicalize(dir).ok() == std::fs::canonicalize(parent).ok()
                                && dir.is_dir()
                        });
                        let approved = item
                            .get("approved")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        if approved {
                            approvals.insert(canonical(&path));
                        }
                        let runnable = approved || trust.allows(&path);
                        restored.push(inspect(&detector, spec, path, on_path, approved, runnable));
                    }
                }
                let _ = tx.send(ScanEvent::Restored(restored));
                ctx.request_repaint();
            }
            let mut last_update = Instant::now() - Duration::from_millis(100);
            let mut progress = |path: &Path| {
                if last_update.elapsed() >= Duration::from_millis(100) {
                    let _ = tx.send(ScanEvent::Directory(path.to_owned()));
                    ctx.request_repaint();
                    last_update = Instant::now();
                }
            };
            let result = collect(&detector, &approvals, &mut progress);
            save_cache(store.as_ref(), &result);
            let _ = tx.send(ScanEvent::Finished(result));
            ctx.request_repaint();
        });
    }
    fn finish_checks(&mut self) {
        let mut changed = false;
        while let Ok((path, version)) = self.checks.1.try_recv() {
            for entry in self.entries.iter_mut().filter(|e| e.path == path) {
                entry.version = version.clone();
                entry.approved = true;
                changed = true;
            }
        }
        // While a scan is running, its Finished handler merges and saves approvals.
        if changed && self.rx.is_none() {
            save_cache(
                crate::storage::Storage::open_cache().as_ref(),
                &self.entries,
            );
        }
    }
    fn approve(&mut self, path: PathBuf) {
        let Some(spec) = self
            .entries
            .iter()
            .find(|e| e.path == path)
            .and_then(|e| TOOLS.iter().find(|s| s.name == e.name))
        else {
            return;
        };
        let arg = spec.arg;
        let tx = self.checks.0.clone();
        std::thread::spawn(move || {
            let result = version(&path, arg);
            let _ = tx.send((path, result));
        });
    }
    /// Opens every card, and fills them with synthetic data unless `real`.
    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self, real: bool) {
        use crate::{environment_facts::Facts, environment_origin::Origin};
        self.expand = true;
        if real {
            return;
        }
        self.scanned = true;
        let home = "C:/Users/example";
        let entry = |name, path: String, version: &str, on_path, origin| Entry {
            name,
            path: path.into(),
            on_path,
            version: version.into(),
            origin,
            approved: false,
            facts: Facts::default(),
        };
        let python = format!("{home}/AppData/Local/Programs/Python/Python313");
        let installed = || Origin::Standalone("Python (PythonCore registry registration)".into());
        let alias = format!("{home}/AppData/Local/Microsoft/WindowsApps/python.exe");
        let editor = "C:/Program Files/Example Editor".to_owned();
        self.entries = vec![
            entry(
                "Python",
                alias,
                "Python was not found",
                true,
                Origin::Unknown,
            ),
            entry(
                "Python",
                format!("{python}/python.exe"),
                "Python 3.13.1",
                true,
                installed(),
            ),
            entry(
                "pip",
                format!("{python}/Scripts/pip.exe"),
                "pip 25.3",
                true,
                installed(),
            ),
            entry(
                "Python",
                "C:/tools/python.exe".into(),
                UNCHECKED,
                false,
                Origin::Unknown,
            ),
            entry(
                "Python",
                format!("{editor}/python/python.exe"),
                "3.11.9",
                false,
                Origin::Unknown,
            ),
            entry(
                "Python",
                format!("{home}/.example/python.exe"),
                "3.12.4",
                false,
                Origin::Unknown,
            ),
            entry(
                ".NET",
                "C:/Program Files/dotnet/dotnet.exe".into(),
                "10.0.201",
                true,
                Origin::Unknown,
            ),
        ];
        self.entries[6].facts = Facts {
            sdks: vec!["10.0.201".into(), "9.0.203".into()],
            runtimes: vec!["10.0.5".into(), "8.0.22".into()],
            virtual_env: false,
        };
    }
    #[cfg(feature = "ui-preview")]
    pub fn preview_ready(&self) -> bool {
        (self.tab == 1 && self.variables.preview_ready())
            || (self.tab == 0 && self.scanned && self.rx.is_none())
    }
    pub fn show(&mut self, ctx: &egui::Context) {
        if self.tab == 0 && !self.scanned && self.rx.is_none() {
            self.scanned = true;
            self.scan(ctx);
        }
        if let Some(result) = self.path_pending.as_ref().and_then(crate::worker::poll) {
            self.path_pending = None;
            self.path_notice = Some(result.unwrap_or_else(|e| format!("PATH change failed: {e}")));
        }
        if let Some(result) = self.opening.as_ref().and_then(crate::worker::poll) {
            self.opening = None;
            self.path_notice = result.err();
        }
        let mut finished = false;
        let mut scan_error = None;
        if let Some(rx) = &self.rx {
            while let Some(result) = crate::worker::receive(rx) {
                let event = match result {
                    Ok(event) => event,
                    Err(e) => {
                        scan_error = Some(e);
                        break;
                    }
                };
                match event {
                    ScanEvent::Directory(path) => self.current_dir = Some(path),
                    ScanEvent::Restored(entries) => self.entries = entries,
                    ScanEvent::Finished(mut entries) => {
                        // Keep approvals granted while the scan was running.
                        for entry in entries.iter_mut().filter(|e| !e.approved) {
                            if let Some(old) = self
                                .entries
                                .iter()
                                .find(|old| old.approved && old.path == entry.path)
                            {
                                entry.version = old.version.clone();
                                entry.approved = true;
                            }
                        }
                        self.entries = entries;
                        finished = true;
                        break;
                    }
                }
            }
        }
        if finished {
            self.rx = None;
            self.current_dir = None;
            save_cache(
                crate::storage::Storage::open_cache().as_ref(),
                &self.entries,
            );
        }
        if let Some(error) = scan_error {
            self.rx = None;
            self.current_dir = None;
            self.path_notice = Some(error);
        }
        self.finish_checks();
        let mut request = None;
        egui::CentralPanel::default().frame(crate::ui::canvas(28)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.heading("Developer environment");
                    ui.label(RichText::new("Installed tools and operating system settings").color(MUTED));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.tab == 0 && ui.add_enabled(self.rx.is_none(), egui::Button::new("Refresh")).clicked() { self.scan(ctx); }
                });
            });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.tab, 0, "Runtimes & tools");
                ui.selectable_value(&mut self.tab, 1, "Environment variables");
            });
            ui.add_space(12.0);
            if self.tab == 1 { self.variables.show(ui); return; }
            ui.add_space(18.0);
            let overviews: Vec<_> = GROUPS.iter().map(|group| (*group, overview(group, &self.entries))).collect();
            let focus_search = ui.ctx().input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F));
            ui.horizontal(|ui| {
                let width = (ui.available_width() - 250.0).clamp(200.0, 520.0);
                let input = text_input(ui, &mut self.query, "Search tools, versions or paths…", width);
                if focus_search { input.request_focus(); }
                if !self.query.is_empty() && ui.add(egui::Button::new("x").frame(false)).on_hover_text("Clear search").clicked() { self.query.clear(); }
                ui.label(RichText::new(view::totals(&overviews)).size(12.0).color(MUTED));
            });
            ui.add_space(8.0);
            ui.label(RichText::new("PATH is read when VijiDeck starts. Restart it to see changes made since then.").size(11.0).color(MUTED));
            ui.add_space(12.0);
            rule(ui);
            if self.rx.is_some() {
                ui.add_space(12.0);
                ui.horizontal(|ui| { ui.spinner(); ui.label("Syncing installed tools..."); });
                if let Some(path) = &self.current_dir {
                    ui.add(egui::Label::new(RichText::new(path.to_string_lossy()).monospace().size(11.0).color(MUTED)).wrap().selectable(true));
                }
            } else if self.entries.is_empty() {
                ui.add_space(18.0);
                ui.label("No supported tools found. Refresh after changing your environment.");
            }
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let query = self.query.trim().to_lowercase();
                let mut visible = 0;
                for (group, mut overview) in overviews {
                    if !group.to_lowercase().contains(&query) {
                        overview.installs.retain(|install| install.matches(&query));
                        for app in &mut overview.apps { app.installs.retain(|install| install.matches(&query)); }
                        overview.apps.retain(|app| !app.installs.is_empty());
                    }
                    if overview.installs.is_empty() && overview.apps.is_empty() { continue; }
                    let summary = view::summary(&overview);
                    visible += 1;
                    ui.add_space(8.0);
                    egui::Frame::new().fill(SURFACE).corner_radius(4).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let pixels = crate::environment_icons::pixel_size(ui.ctx());
                        let icon = self.icons.entry((group, pixels)).or_insert_with(|| {
                            crate::environment_icons::load(ui.ctx(), group, pixels).map_err(|error| {
                                eprintln!("Could not render developer logo for {group}: {error}");
                            }).ok()
                        });
                        let id = ui.make_persistent_id(("environment-group", group));
                        let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, self.expand);
                        if !query.is_empty() { state.set_open(true); }
                        let mut title_clicked = false;
                        let mut header = state.show_header(ui, |ui| {
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
                            if matches!(group, "Rust" | "Deno") {
                                // Preserve upstream monochrome artwork with a light backing.
                                ui.painter().rect_filled(rect, 5.0, egui::Color32::from_rgb(235, 240, 244));
                            }
                            if let Some(icon) = icon {
                                let scale = ui.ctx().pixels_per_point();
                                let size = icon.size_vec2() / scale;
                                let min = (rect.center() - size / 2.0).round_to_pixels(scale);
                                ui.painter().image(icon.id(), egui::Rect::from_min_size(min, size), egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
                            } else {
                                ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(16.0), ACCENT);
                            }
                            ui.add_space(5.0);
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    let response = ui.add(egui::Label::new(RichText::new(group).size(15.0).strong()).sense(egui::Sense::click()));
                                    ui.label(RichText::new(&summary).size(12.0).color(MUTED));
                                    title_clicked = response.clicked();
                                });
                                ui.horizontal_wrapped(|ui| view::versions(ui, group, &overview));
                            });
                        });
                        if title_clicked { header.toggle(); }
                        header.body(|ui| {
                            if let Some(chosen) = view::body(ui, group, &overview, !query.is_empty() || self.expand) {
                                request = Some(chosen);
                            }
                        });
                    });
                }
                if visible == 0 && !query.is_empty() && self.rx.is_none() {
                    ui.add_space(18.0);
                    ui.label("No tools match your search.");
                }
            });
        });
        match request {
            Some(Request::ChangePath { dir, add }) => self.path_confirmation = Some((dir, add)),
            Some(Request::CheckVersion(path)) => self.run_confirmation = Some(path),
            Some(Request::Show(path)) => {
                self.opening = Some(crate::worker::spawn(move || {
                    crate::file_manager::show(&path)
                }));
            }
            #[cfg(windows)]
            Some(Request::AliasSettings) => {
                self.opening = Some(crate::worker::spawn(|| {
                    Command::new("explorer.exe")
                        .arg("ms-settings:advanced-apps")
                        .spawn()
                        .map(|_| ())
                        .map_err(|error| format!("Could not open Windows settings: {error}"))
                }));
            }
            None => {}
        }
        if let Some((dir, add)) = self.path_confirmation.clone() {
            egui::Window::new(if add { "Add directory to PATH" } else { "Remove directory from PATH" }).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label("This changes PATH for the whole directory, including any other tools it contains:");
                ui.add(egui::Label::new(dir.to_string_lossy()).selectable(true).wrap());
                if cfg!(windows) { ui.label("Changes the current user's Windows PATH. System PATH entries cannot be removed here."); }
                else { ui.label("Changes VijiDeck-managed entries in ~/.profile for login shells. Other shell and graphical environments may use different settings."); }
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() { self.path_confirmation = None; }
                    if ui.add_enabled(self.path_pending.is_none(), egui::Button::new(if add { "Add to user PATH" } else { "Remove from user PATH" })).clicked() {
                        let dir = dir.clone();
                        self.path_pending = Some(crate::worker::spawn(move || crate::environment_settings::change_path(&dir, add)));
                        self.path_confirmation = None;
                    }
                });
            });
        }
        if let Some(path) = self.run_confirmation.clone() {
            egui::Window::new("Run unverified file?").collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label("This file was found outside trusted install locations, so VijiDeck has not run it. Checking its version runs it:");
                ui.add(egui::Label::new(path.to_string_lossy()).selectable(true).wrap());
                ui.label(RichText::new("Only continue if you know where this file came from. Files inside downloaded projects can run any code.").color(WARNING));
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() { self.run_confirmation = None; }
                    if ui.button("Run and remember").clicked() {
                        self.run_confirmation = None;
                        self.approve(path);
                    }
                });
            });
        }
        if let Some(message) = self.path_notice.clone() {
            egui::Window::new("Developer environment")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(message);
                    if ui.button("OK").clicked() {
                        self.path_notice = None;
                    }
                });
        }
    }
}
/// Reads an executable's details, and runs it for its version when allowed.
fn inspect(
    detector: &OriginDetector,
    spec: &Spec,
    path: PathBuf,
    on_path: bool,
    approved: bool,
    runnable: bool,
) -> Entry {
    let mut text = if runnable {
        version(&path, spec.arg)
    } else {
        UNCHECKED.into()
    };
    if version_number(&text).is_none()
        && let Some(recorded) = recorded_version(spec.name, &path)
    {
        text = recorded;
    }
    Entry {
        name: spec.name,
        version: text,
        origin: detector.classify(spec.name, &path),
        facts: facts(spec.name, &path),
        path,
        on_path,
        approved,
    }
}
fn candidates(dir: &Path, exe: &str) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        ["exe", "cmd", "bat"]
            .iter()
            .map(|ext| dir.join(format!("{exe}.{ext}")))
            .filter(|p| p.is_file())
            .collect()
    }
    #[cfg(not(windows))]
    {
        let p = dir.join(exe);
        if p.is_file() { vec![p] } else { vec![] }
    }
}
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}
fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|v| {
            std::env::split_paths(&v)
                .filter(|p| p.is_absolute())
                .collect()
        })
        .unwrap_or_default()
}
fn save_cache(store: Option<&crate::storage::Storage>, entries: &[Entry]) {
    let value = serde_json::json!(
        entries
            .iter()
            .map(|entry| serde_json::json!({"name": entry.name, "path": entry.path, "version": entry.version, "on_path": entry.on_path, "approved": entry.approved}))
            .collect::<Vec<_>>()
    );
    if let Some(store) = store
        && let Err(error) = store.save_cache("environment", &value)
    {
        eprintln!("Could not save environment cache: {error}");
    }
}
/// Locations whose executables may be run automatically to read a version:
/// PATH entries, well-known install directories, and administrator-owned trees.
/// Anything else (for example a project folder under the home directory) needs
/// explicit approval, because it may come from untrusted downloads.
struct Trust {
    dirs: Vec<PathBuf>,
    trees: Vec<PathBuf>,
}
impl Trust {
    fn new() -> Self {
        Self {
            dirs: path_dirs()
                .iter()
                .chain(common_dirs().iter())
                .map(|d| canonical(d))
                .collect(),
            trees: trusted_roots().iter().map(|d| canonical(d)).collect(),
        }
    }
    fn allows(&self, path: &Path) -> bool {
        let path = canonical(path);
        path.parent()
            .is_some_and(|parent| self.dirs.iter().any(|d| d == parent))
            || self.trees.iter().any(|tree| path.starts_with(tree))
            || admin_only(&path)
    }
}
/// On macOS and Linux, the equivalent of Program Files: the file and every
/// directory above it are owned by root and not writable by group or others,
/// so only an administrator could have placed it there. Checks the resolved
/// path, so a symlink cannot borrow a trusted location.
#[cfg(unix)]
fn admin_only(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.is_absolute()
        && path
            .ancestors()
            .all(|p| std::fs::metadata(p).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0))
}
#[cfg(not(unix))]
fn admin_only(_path: &Path) -> bool {
    false
}
/// Deep-search roots that only administrators can write to.
fn trusted_roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        ["ProgramFiles", "ProgramFiles(x86)"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect()
    } else {
        Vec::new()
    }
}
/// Deep-search roots that users or other software may be able to write to.
/// On macOS and Linux, files found here still run automatically when
/// `admin_only` shows that only root could have written them.
fn untrusted_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        roots.push(PathBuf::from(home));
    }
    if cfg!(windows) {
        for var in ["LOCALAPPDATA", "ProgramData"] {
            if let Some(value) = std::env::var_os(var) {
                roots.push(PathBuf::from(value));
            }
        }
    } else {
        for root in ["/opt", "/usr/local", "/Library/Frameworks", "/Applications"] {
            roots.push(PathBuf::from(root));
        }
    }
    roots
}
fn collect(
    detector: &OriginDetector,
    approvals: &std::collections::HashSet<PathBuf>,
    progress: &mut impl FnMut(&Path),
) -> Vec<Entry> {
    let paths = path_dirs();
    let common = common_dirs();

    // Traverse each tree once and match filenames during enumeration, rather than
    // probing every tool name in every directory.
    let trusted = discover_candidates(&trusted_roots(), progress);
    let untrusted = discover_candidates(&untrusted_roots(), progress);
    let mut result = Vec::new();
    for (index, spec) in TOOLS.iter().enumerate() {
        let mut seen = std::collections::HashSet::new();
        for (on_path, dirs) in [(true, &paths), (false, &common)] {
            for dir in dirs {
                progress(dir);
                for path in candidates(dir, spec.exe) {
                    if !is_unrelated(spec.exe, &path) && seen.insert(canonical(&path)) {
                        result.push(inspect(detector, spec, path, on_path, false, true));
                    }
                }
            }
        }
        for (runnable, found) in [(true, &trusted), (false, &untrusted)] {
            for path in &found[index] {
                if is_unrelated(spec.exe, path) {
                    continue;
                }
                let key = canonical(path);
                let runnable = runnable || admin_only(&key);
                let approved = !runnable && approvals.contains(&key);
                if seen.insert(key) {
                    progress(path.parent().unwrap_or(path));
                    let runnable = runnable || approved;
                    result.push(inspect(
                        detector,
                        spec,
                        path.clone(),
                        false,
                        approved,
                        runnable,
                    ));
                }
            }
        }
    }
    result
}
fn common_dirs() -> Vec<PathBuf> {
    let mut common = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        let h = PathBuf::from(home);
        for p in [
            ".cargo/bin",
            ".local/bin",
            ".dotnet",
            ".deno/bin",
            ".bun/bin",
            "go/bin",
            "scoop/shims",
        ] {
            common.push(h.join(p));
        }
    }
    if cfg!(windows) {
        for v in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(v) {
                let b = PathBuf::from(base);
                for p in [
                    "nodejs",
                    "dotnet",
                    "Git/cmd",
                    "Programs/Python/Python313",
                    "Programs/Python/Python312",
                    "Programs/Python/Python311",
                    "Microsoft/WinGet/Links",
                ] {
                    common.push(b.join(p));
                }
            }
        }
    } else {
        for p in [
            "/usr/local/bin",
            "/usr/bin",
            "/opt/homebrew/bin",
            "/snap/bin",
            "/usr/local/go/bin",
            "/usr/local/share/dotnet",
        ] {
            common.push(PathBuf::from(p));
        }
    }
    // Rebuilding from components gives one kind of separator on Windows.
    common
        .iter()
        .map(|dir| dir.components().collect())
        .collect()
}

// Enumerate each directory once and retain only matching executable names.
fn discover_candidates(roots: &[PathBuf], progress: &mut impl FnMut(&Path)) -> Vec<Vec<PathBuf>> {
    use std::collections::{HashMap, HashSet, VecDeque};
    let mut names: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, spec) in TOOLS.iter().enumerate() {
        if cfg!(windows) {
            for ext in ["exe", "cmd", "bat"] {
                names
                    .entry(format!("{}.{}", spec.exe, ext))
                    .or_default()
                    .push(index);
            }
        } else {
            names.entry(spec.exe.to_owned()).or_default().push(index);
        }
    }
    let mut found = vec![Vec::new(); TOOLS.len()];
    for root in roots {
        let mut seen = HashSet::new();
        let mut queue = VecDeque::from([(root.clone(), 0usize)]);
        let mut visited = 0;
        while let Some((dir, depth)) = queue.pop_front() {
            if visited >= 50_000 {
                break;
            }
            let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if !seen.insert(key) {
                continue;
            }
            visited += 1;
            progress(&dir);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let filename = entry.file_name();
                let name = filename.to_string_lossy();
                let lookup = if cfg!(windows) {
                    name.to_ascii_lowercase()
                } else {
                    name.to_string()
                };
                if let Some(indices) = names.get(&lookup) {
                    let path = entry.path();
                    if path.is_file() {
                        for &index in indices {
                            found[index].push(path.clone());
                        }
                    }
                }
                if depth >= 7 || !kind.is_dir() || kind.is_symlink() || is_link(&entry.path()) {
                    continue;
                }
                let name = name.to_ascii_lowercase();
                if matches!(
                    name.as_str(),
                    ".git"
                        | "node_modules"
                        | "target"
                        | "__pycache__"
                        | ".cache"
                        | "cache"
                        | "caches"
                        | "temp"
                        | "tmp"
                        | "windows"
                        | "$recycle.bin"
                ) {
                    continue;
                }
                queue.push_back((entry.path(), depth + 1));
            }
        }
    }
    found
}
fn is_link(path: &Path) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return true;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn version(path: &Path, args: &str) -> String {
    // Batch wrappers require a command interpreter. Avoid executing them implicitly.
    if matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("cmd" | "bat")
    ) {
        return "Version unavailable (script wrapper)".into();
    }
    let mut cmd = Command::new(path);
    cmd.args(args.split_whitespace());
    match crate::command::capture(
        cmd,
        crate::command::Limits {
            timeout: Duration::from_secs(2),
            output_bytes: 1024 * 1024,
        },
    ) {
        Ok(out) => {
            let text = if out.stdout.is_empty() {
                out.stderr
            } else {
                out.stdout
            };
            String::from_utf8_lossy(&text)
                .lines()
                .find(|line| !line.trim().is_empty())
                .map(|line| line.trim().chars().take(200).collect())
                .unwrap_or_else(|| "Version unavailable".into())
        }
        Err(crate::command::Error::Timeout) => "Version unavailable (timed out)".into(),
        Err(_) => "Version unavailable".into(),
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    /// Lists what the page shows for this computer. Runs trusted tools for their version.
    #[test]
    #[ignore]
    fn print_real_environment() {
        let entries = collect(&OriginDetector::new(), &Default::default(), &mut |_| {});
        for group in GROUPS {
            let overview = overview(group, &entries);
            if overview.installs.is_empty() && overview.apps.is_empty() {
                continue;
            }
            println!("\n{group}: {}", view::summary(&overview));
            if let Some(text) = &overview.placeholder {
                println!("  ! {text}");
            }
            for install in &overview.installs {
                println!(
                    "  {} | {:?} | {:?} | {:?} | {}",
                    install.label(),
                    install.status,
                    install.source,
                    install.includes,
                    install.main().path.display()
                );
            }
            for app in &overview.apps {
                for install in &app.installs {
                    let path = install.main().path.display();
                    println!("    {} | {} | {path}", app.owner, install.label());
                }
            }
        }
    }
    #[test]
    fn discovers_nested_installations_and_skips_project_dependencies() {
        let root = std::env::temp_dir().join(format!("vijideck-env-test-{}", std::process::id()));
        let nested = root.join("versions").join("python").join("bin");
        let skipped = root.join("project").join("node_modules").join("bin");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&skipped).unwrap();
        let filename = if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        };
        std::fs::write(nested.join(filename), "test").unwrap();
        std::fs::write(skipped.join(filename), "test").unwrap();
        let found = discover_candidates(std::slice::from_ref(&root), &mut |_| {});
        let python = TOOLS.iter().position(|s| s.exe == "python").unwrap();
        assert!(found[python].contains(&nested.join(filename)));
        assert!(!found[python].contains(&skipped.join(filename)));
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod trust_tests {
    use super::*;
    #[test]
    fn project_folders_are_not_trusted_for_automatic_execution() {
        let root = std::env::temp_dir().join(format!("vijideck-trust-test-{}", std::process::id()));
        let project = root.join("downloads").join("project").join("bin");
        std::fs::create_dir_all(&project).unwrap();
        let file = project.join(if cfg!(windows) { "git.exe" } else { "git" });
        std::fs::write(&file, "test").unwrap();
        assert!(!Trust::new().allows(&file));
        assert!(!admin_only(&canonical(&file)));
        std::fs::remove_dir_all(root).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn root_owned_system_files_are_admin_only() {
        assert!(admin_only(&canonical(Path::new("/bin/sh"))));
    }
}
