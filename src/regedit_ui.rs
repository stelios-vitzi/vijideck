//! The Registry page: the keys as a tree, with the values of the selected one.
use crate::{
    regedit::{
        self, Change, Children, Contents, Done, Location, Pick, Reveal, Root,
        data::{self, Draft},
        search::{self, Match, Scope, Search},
        title,
    },
    registry::native::Value,
    table::{Col, Sort, Table},
    ui::*,
    worker,
};
use dialogs::{Dialog, Form};
use eframe::egui::{self, RichText};
use egui_extras::Column;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::mpsc::Receiver,
    time::Duration,
};

mod dialogs;

const ROW: f32 = 26.0;
const RESULT_ROW: f32 = 46.0;
const INDENT: f32 = 16.0;

type Job<T> = Option<Receiver<Result<T, String>>>;

/// A key being looked up, to show it in the tree.
struct Going {
    job: Receiver<Result<Reveal, String>>,
    wanted: Location,
    value: Option<String>,
    /// The other open keys may have changed too.
    reload: bool,
}

enum Task {
    Changed(Box<Done>),
    Imported,
    Exported(PathBuf, usize),
    Picked(PathBuf),
    Cancelled,
    WindowOpened,
}

#[derive(Default)]
struct Found {
    text: String,
    below: String,
    matches: Vec<Match>,
    keys: usize,
    denied: usize,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Pane {
    #[default]
    Keys,
    Values,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum By {
    #[default]
    Name,
    Kind,
    Data,
}

#[derive(Debug, PartialEq)]
struct Row {
    key: Location,
    depth: usize,
    kind: RowKind,
}

#[derive(Debug, PartialEq)]
enum RowKind {
    Key {
        has_children: bool,
        open: bool,
    },
    /// The keys below could not be read, or are still being read.
    Note(String),
}

enum Request {
    Toggle(Location, bool),
    Select(Location),
    Go(Location, Option<String>),
    SelectValue(String),
    Sort(Sort<By>),
    Ask(Form),
    Export(Location),
    SearchBelow(Location),
    Copy(String),
    TooLarge,
    AdministratorWindow,
}

pub struct Regedit {
    /// Keys read so far, by the key they are in.
    children: HashMap<Location, Children>,
    loading: Vec<(Location, Receiver<Children>)>,
    open: HashSet<Location>,
    selected: Location,
    contents: Option<Result<Contents, String>>,
    reading: Job<Contents>,
    /// Name of the selected value.
    value: Option<String>,
    /// Order of the values.
    sort: Sort<By>,
    pane: Pane,
    address: String,
    going: Option<Going>,
    task: Job<Task>,
    dialog: Option<Dialog>,
    /// Text and whether it reports a problem.
    notice: Option<(String, bool)>,
    undo: Option<Change>,
    query: String,
    scope: Scope,
    search: Option<Search>,
    found: Option<Found>,
    results_open: bool,
    focus_search: bool,
    /// Brings the selected key into view.
    scroll: bool,
    /// Offset and height of the tree in the last frame.
    view: (f32, f32),
    administrator: bool,
    opened: bool,
    #[cfg(feature = "ui-preview")]
    preview: Option<String>,
}

impl Regedit {
    pub fn new(start: Option<Location>) -> Self {
        Self {
            children: HashMap::new(),
            loading: Vec::new(),
            open: HashSet::new(),
            selected: start.unwrap_or(Root::User.into()),
            contents: None,
            reading: None,
            value: None,
            sort: Sort::default(),
            pane: Pane::default(),
            address: String::new(),
            going: None,
            task: None,
            dialog: None,
            notice: None,
            undo: None,
            query: String::new(),
            scope: Scope::default(),
            search: None,
            found: None,
            results_open: false,
            focus_search: false,
            scroll: false,
            view: (0.0, 0.0),
            administrator: false,
            opened: false,
            #[cfg(feature = "ui-preview")]
            preview: None,
        }
    }

    /// Shows a key and opens everything above it.
    fn go(&mut self, key: Location, value: Option<String>, reload: bool) {
        self.reading = None;
        let wanted = key.clone();
        self.going = Some(Going {
            job: worker::spawn(move || Ok(regedit::reveal(&key))),
            wanted,
            value,
            reload,
        });
    }

    fn refresh(&mut self) {
        self.go(self.selected.clone(), self.value.clone(), true);
    }

    fn select(&mut self, key: Location) {
        self.going = None;
        self.address = key.to_string();
        if key != self.selected {
            self.contents = None;
        }
        self.selected = key.clone();
        self.value = None;
        self.pane = Pane::Keys;
        self.reading = Some(worker::spawn(move || regedit::contents(&key)));
    }

    fn start(&mut self, task: impl FnOnce() -> Result<Task, String> + Send + 'static) {
        if self.task.is_none() {
            self.task = Some(worker::spawn(task));
        }
    }

    fn change(&mut self, change: Change) {
        self.start(move || regedit::apply(change).map(|done| Task::Changed(Box::new(done))));
    }

    fn start_search(&mut self, below: Location) {
        let text = self.query.trim().to_owned();
        if text.is_empty() {
            self.focus_search = true;
            return;
        }
        self.search = Some(Search::start(below.clone(), &text, self.scope));
        self.found = Some(Found {
            text,
            below: below.to_string(),
            ..Default::default()
        });
        self.results_open = true;
    }

    /// A problem, or news without anything to undo.
    fn notify(&mut self, text: impl Into<String>, problem: bool) {
        self.notice = Some((text.into(), problem));
        self.undo = None;
    }

    pub fn poll(&mut self) {
        let children = &mut self.children;
        self.loading.retain(|(key, job)| {
            let Some(result) = worker::poll(job) else {
                return true;
            };
            children.insert(key.clone(), result);
            false
        });
        if let Some(result) = self.reading.as_ref().and_then(worker::poll) {
            self.reading = None;
            self.contents = Some(result);
        }
        if let Some(result) = self.going.as_ref().and_then(|g| worker::poll(&g.job))
            && let Some(going) = self.going.take()
        {
            match result {
                Ok(reveal) => self.arrive(going, reveal),
                Err(error) => self.notify(error, true),
            }
        }
        match self.search.as_ref().and_then(Search::poll) {
            Some(Ok(update)) => {
                let found = self.found.get_or_insert_default();
                found.matches.extend(update.matches);
                (found.keys, found.denied) = (update.keys, update.denied);
                if update.finished {
                    self.search = None;
                }
            }
            Some(Err(error)) => {
                self.search = None;
                self.notify(error, true);
            }
            None => {}
        }
        if let Some(result) = self.task.as_ref().and_then(worker::poll) {
            self.task = None;
            self.finish(result);
        }
    }

    fn arrive(&mut self, going: Going, reveal: Reveal) {
        if going.reload {
            self.children.clear();
            self.loading.clear();
        }
        for (key, children) in reveal.levels {
            if key != reveal.key {
                self.open.insert(key.clone());
            }
            self.children.insert(key, children);
        }
        if reveal.missing {
            let text = format!("{} does not exist. This is the nearest key.", going.wanted);
            self.notify(text, true);
        }
        self.value = going.value.filter(|_| !reveal.missing);
        self.pane = if self.value.is_some() {
            Pane::Values
        } else {
            Pane::Keys
        };
        self.address = reveal.key.to_string();
        self.selected = reveal.key;
        self.contents = Some(reveal.contents);
        self.scroll = true;
    }

    fn finish(&mut self, result: Result<Task, String>) {
        match result {
            Ok(Task::Changed(done)) => {
                self.notify(done.text, false);
                self.undo = done.undo;
                self.dialog = None;
                self.go(done.key, done.value, true);
            }
            Ok(Task::Imported) => {
                self.notify("Imported the file.", false);
                self.dialog = None;
                self.refresh();
            }
            Ok(Task::Exported(file, skipped)) => {
                let saved = format!("Saved {}", file.display());
                match skipped {
                    0 => self.notify(saved, false),
                    count => self.notify(
                        format!("{saved}. Entries that could not be read: {count}."),
                        true,
                    ),
                }
            }
            Ok(Task::Picked(file)) => self.dialog = Some(Dialog::new(Form::Import(file))),
            Ok(Task::WindowOpened) => self.notify(
                "The registry opened in a separate window with administrator permission.",
                false,
            ),
            Ok(Task::Cancelled) => {}
            Err(error) => match &mut self.dialog {
                Some(dialog) => dialog.error = Some(error),
                None => self.notify(error, true),
            },
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.opened {
            self.opened = true;
            self.administrator = crate::elevation::is_elevated();
            self.refresh();
        }
        let rows = rows(&self.children, &self.open);
        self.load_missing(&rows);
        let mut request = self.keyboard(ctx, &rows);
        egui::CentralPanel::default()
            .frame(canvas(28))
            .show(ctx, |ui| {
                self.header(ui);
                ui.add_space(12.0);
                self.address_bar(ui);
                ui.add_space(4.0);
                request = request.take().or(self.toolbar(ui));
                ui.add_space(8.0);
                self.status(ui);
                let width = ui.available_width();
                let margin = |left, right| {
                    egui::Frame::new().inner_margin(egui::Margin {
                        left,
                        right,
                        ..Default::default()
                    })
                };
                egui::SidePanel::left("registry_keys")
                    .default_width((width * 0.38).clamp(200.0, 360.0))
                    .width_range(160.0..=(width - 280.0).max(200.0))
                    .frame(margin(0, 10))
                    .show_inside(ui, |ui| {
                        request = request.take().or(self.tree(ui, &rows));
                    });
                egui::CentralPanel::default()
                    .frame(margin(14, 0))
                    .show_inside(ui, |ui| {
                        request = request.take().or(self.details(ui));
                    });
            });
        if let Some(request) = request {
            self.handle(ctx, request);
        }
        self.show_dialog(ctx);
        let waiting = !self.loading.is_empty()
            || self.reading.is_some()
            || self.going.is_some()
            || self.task.is_some();
        if waiting {
            ctx.request_repaint_after(Duration::from_millis(15));
        }
    }

    /// Reads what open keys contain, unless that is known or on its way.
    fn load_missing(&mut self, rows: &[Row]) {
        for row in rows {
            if matches!(row.kind, RowKind::Key { open: true, .. })
                && !self.children.contains_key(&row.key)
                && !self.loading.iter().any(|(key, _)| *key == row.key)
            {
                let key = row.key.clone();
                let job = worker::spawn(move || regedit::children(&key));
                self.loading.push((row.key.clone(), job));
            }
        }
    }

    fn handle(&mut self, ctx: &egui::Context, request: Request) {
        match request {
            Request::Toggle(key, true) => drop(self.open.insert(key)),
            Request::Toggle(key, false) => {
                self.open.remove(&key);
                // The selection must not disappear.
                let inside = match key.path.as_str() {
                    "" => String::new(),
                    path => format!(r"{path}\"),
                };
                let hidden = self.selected.root == key.root
                    && self.selected != key
                    && self.selected.path.starts_with(&inside);
                if hidden {
                    self.select(key);
                }
            }
            Request::Select(key) => self.select(key),
            Request::Go(key, value) => self.go(key, value, false),
            Request::SelectValue(name) => {
                self.value = Some(name);
                self.pane = Pane::Values;
            }
            Request::Sort(sort) => self.sort = sort,
            Request::Ask(form) => {
                if self.task.is_none() {
                    self.dialog = Some(Dialog::new(form));
                }
            }
            Request::Export(key) => self.start(move || {
                let Some(file) = regedit::pick_file(Pick::Save, key.name()) else {
                    return Ok(Task::Cancelled);
                };
                regedit::export(&key, &file).map(|skipped| Task::Exported(file, skipped))
            }),
            Request::SearchBelow(key) => self.start_search(key),
            Request::Copy(text) => ctx.copy_text(text),
            Request::TooLarge => self.notify(
                "This value is too large to edit here. You can export its key instead.",
                true,
            ),
            Request::AdministratorWindow => {
                let key = self.selected.clone();
                self.start(move || {
                    regedit::open_administrator_window(&key).map(|()| Task::WindowOpened)
                });
            }
        }
    }

    /// The values of the selected key as shown. They always include the default
    /// value, as `None` when it is not set.
    fn values(&self) -> Vec<Option<&Value>> {
        let Some(Ok(contents)) = &self.contents else {
            return Vec::new();
        };
        let unset = contents.values.first().is_none_or(|v| !v.name.is_empty());
        let values = contents.values.iter().map(Some);
        let mut values: Vec<_> = unset.then_some(None).into_iter().chain(values).collect();
        match self.sort.by {
            // Read in this order, with the default value first.
            By::Name => {}
            By::Kind => values.sort_by_key(|value| data::kind_name(kind(*value))),
            // Values can be large, so each preview is made once.
            By::Data => values.sort_by_cached_key(|v| v.map(|v| data::preview(v).to_lowercase())),
        }
        if self.sort.descending {
            values.reverse();
        }
        values
    }

    fn writable(&self) -> bool {
        matches!(&self.contents, Some(Ok(contents)) if contents.writable)
    }

    fn selected_value(&self) -> Option<&Value> {
        let name = self.value.as_ref()?;
        let mut values = self.values().into_iter().flatten();
        values.find(|value| value.name == *name)
    }

    fn edit(&self, value: Option<&Value>) -> Request {
        let key = self.selected.clone();
        let Some(value) = value else {
            return Request::Ask(Form::new_value(key, data::KINDS[0], true));
        };
        let Some(draft) = Draft::new(value) else {
            return Request::TooLarge;
        };
        Request::Ask(Form::Value {
            key,
            name: value.name.clone(),
            kind: value.kind,
            draft,
            before: Some(value.clone()),
            default: value.name.is_empty(),
        })
    }

    fn rename(&self, value: &Value) -> Request {
        Request::Ask(Form::RenameValue {
            key: self.selected.clone(),
            name: value.name.clone(),
            value: value.clone(),
        })
    }

    fn delete(&self, value: &Value) -> Request {
        Request::Ask(Form::DeleteValue {
            key: self.selected.clone(),
            value: value.clone(),
        })
    }

    fn keyboard(&mut self, ctx: &egui::Context, rows: &[Row]) -> Option<Request> {
        use egui::{Key, Modifiers};
        if self.dialog.is_some()
            || ctx.memory(|memory| memory.top_modal_layer().is_some())
            || egui::Popup::is_any_open(ctx)
        {
            return None;
        }
        let pressed = |modifiers, key| ctx.input_mut(|input| input.consume_key(modifiers, key));
        if pressed(Modifiers::NONE, Key::F5) || pressed(Modifiers::COMMAND, Key::R) {
            self.refresh();
        }
        if pressed(Modifiers::COMMAND, Key::F) {
            self.focus_search = true;
        }
        if ctx.wants_keyboard_input() {
            return None;
        }
        let press = |key| pressed(Modifiers::NONE, key);
        let step = isize::from(press(Key::ArrowDown)) - isize::from(press(Key::ArrowUp));
        if self.pane == Pane::Values && !self.results_open {
            let values = self.values();
            let name = |value: &Option<&Value>| value.map_or("", |v| &v.name).to_owned();
            let at = values
                .iter()
                .position(|value| Some(name(value)) == self.value)?;
            if step != 0 {
                let next = at.saturating_add_signed(step).min(values.len() - 1);
                return Some(Request::SelectValue(name(&values[next])));
            }
            if !self.writable() {
                return None;
            }
            if press(Key::Enter) {
                return Some(self.edit(values[at]));
            }
            let value = values[at]?;
            if press(Key::F2) && !value.name.is_empty() {
                return Some(self.rename(value));
            }
            return press(Key::Delete).then(|| self.delete(value));
        }
        let keys: Vec<_> = rows
            .iter()
            .filter_map(|row| match row.kind {
                RowKind::Key { has_children, open } => Some((&row.key, has_children, open)),
                RowKind::Note(_) => None,
            })
            .collect();
        let at = keys.iter().position(|(key, ..)| **key == self.selected)?;
        if step != 0 {
            let next = at.saturating_add_signed(step).min(keys.len() - 1);
            self.scroll = true;
            return (next != at).then(|| Request::Select(keys[next].0.clone()));
        }
        let (key, has_children, open) = (keys[at].0.clone(), keys[at].1, keys[at].2);
        if press(Key::ArrowRight) && has_children && !open {
            return Some(Request::Toggle(key, true));
        }
        if press(Key::ArrowLeft) {
            if open {
                return Some(Request::Toggle(key, false));
            }
            self.scroll = true;
            return key.parent().map(Request::Select);
        }
        if key.is_fixed() {
            return None;
        }
        if press(Key::F2) {
            return Some(Request::Ask(Form::rename_key(key)));
        }
        press(Key::Delete).then_some(Request::Ask(Form::DeleteKey(key)))
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.heading("Registry");
                let about = if self.administrator {
                    "With administrator permission"
                } else {
                    "Settings of Windows and its apps"
                };
                ui.label(RichText::new(about).color(MUTED));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let refresh = egui::Button::new(RichText::new("Refresh").color(ACCENT));
                if ui.add(refresh).on_hover_text("F5").clicked() {
                    self.refresh();
                }
                let idle = self.task.is_none();
                let export = ui
                    .add_enabled(idle, egui::Button::new("Export…"))
                    .on_hover_text("Save the selected key to a .reg file");
                if export.clicked() {
                    self.handle(ui.ctx(), Request::Export(self.selected.clone()));
                }
                let import = ui
                    .add_enabled(idle, egui::Button::new("Import…"))
                    .on_hover_text("Add the contents of a .reg file");
                if import.clicked() {
                    self.start(|| {
                        let file = regedit::pick_file(Pick::Open, "");
                        Ok(file.map_or(Task::Cancelled, Task::Picked))
                    });
                }
                if self.task.is_some() {
                    ui.spinner();
                }
            });
        });
    }

    fn address_bar(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        let hint = r"Paste a path, for example HKCU\Software";
        let input = text_input(ui, &mut self.address, hint, width);
        if !input.lost_focus() {
            return;
        }
        if !ui.input(|input| input.key_pressed(egui::Key::Enter)) {
            self.address = self.selected.to_string();
            return;
        }
        match Location::parse(&self.address) {
            Some(key) => {
                self.results_open = false;
                self.go(key, None, false);
            }
            None => self.notify(
                "A path starts with a main key, such as HKEY_CURRENT_USER or HKCU.",
                true,
            ),
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) -> Option<Request> {
        let mut request = None;
        ui.horizontal_wrapped(|ui| {
            let idle = self.task.is_none();
            let can_edit = idle && self.writable();
            ui.add_enabled_ui(can_edit, |ui| {
                ui.menu_button("New", |ui| request = new_menu(ui, &self.selected));
            });
            let (what, rename, delete) = if self.value.is_some() {
                let value = self.selected_value().filter(|_| can_edit);
                let named = value.filter(|value| !value.name.is_empty());
                let rename = named.map(|value| self.rename(value));
                ("value", rename, value.map(|value| self.delete(value)))
            } else {
                let key = Some(self.selected.clone()).filter(|key| idle && !key.is_fixed());
                let rename = key.clone().map(|key| Request::Ask(Form::rename_key(key)));
                let delete = key.map(|key| Request::Ask(Form::DeleteKey(key)));
                ("key", rename, delete)
            };
            for (action, wanted) in [("Rename", rename), ("Delete", delete)] {
                let button = egui::Button::new(format!("{action} {what}"));
                if ui.add_enabled(wanted.is_some(), button).clicked() {
                    request = wanted;
                }
            }
            // Leaves room for the two controls that follow.
            let width = (ui.available_size_before_wrap().x - 205.0).clamp(130.0, 260.0);
            let input = text_input(ui, &mut self.query, "Search this key…", width);
            if std::mem::take(&mut self.focus_search) {
                input.request_focus();
            }
            let entered = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            egui::ComboBox::from_id_salt("registry_scope")
                .width(104.0)
                .selected_text(self.scope.label())
                .show_ui(ui, |ui| {
                    for scope in Scope::ALL {
                        ui.selectable_value(&mut self.scope, scope, scope.label());
                    }
                });
            if ui.button("Search").clicked() || entered {
                request = Some(Request::SearchBelow(self.selected.clone()));
            }
        });
        request
    }

    fn status(&mut self, ui: &mut egui::Ui) {
        let Some((text, problem)) = &self.notice else {
            return;
        };
        let (mut dismissed, mut undo) = (false, false);
        ui.horizontal(|ui| {
            dismissed = ui.small_button("Dismiss").clicked();
            if self.undo.is_some() {
                let button = egui::Button::new(RichText::new("Undo").color(ACCENT)).small();
                undo = ui.add_enabled(self.task.is_none(), button).clicked();
            }
            let color = if *problem { WARNING } else { ACCENT };
            ui.add(egui::Label::new(RichText::new(text).color(color)).wrap());
        });
        ui.add_space(8.0);
        if undo && let Some(change) = self.undo.take() {
            self.change(change);
        } else if dismissed {
            self.notice = None;
            self.undo = None;
        }
    }

    fn tree(&mut self, ui: &mut egui::Ui, rows: &[Row]) -> Option<Request> {
        let mut request = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = egui::ScrollArea::vertical()
            .id_salt("registry_tree")
            .auto_shrink([false, false]);
        if self.scroll
            && let Some(at) = rows.iter().position(|row| row.key == self.selected)
        {
            self.scroll = false;
            let top = at as f32 * ROW;
            let (offset, height) = self.view;
            if top < offset || top + ROW > offset + height {
                area = area.vertical_scroll_offset((top - height / 2.0).max(0.0));
            }
        }
        let output = area.show_rows(ui, ROW, rows.len(), |ui, range| {
            for row in &rows[range] {
                request = request.take().or(self.tree_row(ui, row));
            }
        });
        self.view = (output.state.offset.y, output.inner_rect.height());
        request
    }

    fn tree_row(&self, ui: &mut egui::Ui, row: &Row) -> Option<Request> {
        let size = egui::vec2(ui.available_width(), ROW);
        let left = row.depth as f32 * INDENT;
        let font = egui::FontId::proportional(13.0);
        let (has_children, open) = match &row.kind {
            RowKind::Key { has_children, open } => (*has_children, *open),
            RowKind::Note(text) => {
                let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
                let at = rect.left_center() + egui::vec2(left + 20.0, 0.0);
                let painter = ui.painter_at(rect);
                painter.text(at, egui::Align2::LEFT_CENTER, text, font, MUTED);
                response.on_hover_text(text);
                return None;
            }
        };
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        let name = row.key.name();
        let selected = row.key == self.selected;
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, name)
        });
        let painter = ui.painter_at(rect);
        if selected {
            let active = self.pane == Pane::Keys;
            painter.rect_filled(rect, 6, if active { SELECTED_FILL } else { SURFACE });
        } else if response.hovered() {
            painter.rect_filled(rect, 6, SURFACE);
        }
        let arrow = rect.left_center() + egui::vec2(left + 10.0, 0.0);
        if has_children {
            let points = if open {
                [(-3.5, -1.5), (0.0, 2.0), (3.5, -1.5)]
            } else {
                [(-1.5, -3.5), (2.0, 0.0), (-1.5, 3.5)]
            };
            painter.add(egui::Shape::line(
                points.map(|(x, y)| arrow + egui::vec2(x, y)).into(),
                egui::Stroke::new(1.3_f32, MUTED),
            ));
        }
        let color = if selected { TEXT } else { TEXT_2 };
        let start = rect.left_center() + egui::vec2(left + 20.0, 0.0);
        let text = painter.text(start, egui::Align2::LEFT_CENTER, name, font, color);
        let response = if row.key.path.is_empty() {
            response.on_hover_text(row.key.root.hint())
        } else if text.right() > rect.right() {
            response.on_hover_text(name)
        } else {
            response
        };
        let mut request = None;
        response.context_menu(|ui| request = key_menu(ui, &row.key, has_children.then_some(open)));
        if request.is_some() {
            return request;
        }
        let on_arrow = response
            .interact_pointer_pos()
            .is_some_and(|pointer| (pointer.x - arrow.x).abs() < 9.0);
        if has_children && (response.double_clicked() || response.clicked() && on_arrow) {
            return Some(Request::Toggle(row.key.clone(), !open));
        }
        (response.clicked() || response.secondary_clicked())
            .then(|| Request::Select(row.key.clone()))
    }

    fn details(&mut self, ui: &mut egui::Ui) -> Option<Request> {
        if let Some(found) = &self.found {
            let results = format!("Results ({})", found.matches.len());
            let mut close = false;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if tab(ui, !self.results_open, "Values").clicked() {
                    self.results_open = false;
                }
                if tab(ui, self.results_open, &results).clicked() {
                    self.results_open = true;
                }
                ui.add_space(6.0);
                if self.search.is_some() {
                    ui.spinner();
                    if ui.small_button("Stop").clicked() {
                        self.search = None;
                    }
                } else {
                    close = ui.small_button("Close results").clicked();
                }
            });
            ui.add_space(8.0);
            if close {
                self.found = None;
                self.results_open = false;
            } else if self.results_open {
                return self.results(ui);
            }
        }
        self.value_table(ui)
    }

    fn results(&self, ui: &mut egui::Ui) -> Option<Request> {
        let found = self.found.as_ref()?;
        let mut about = format!(
            "“{}” below {} · {} keys searched",
            found.text, found.below, found.keys
        );
        if found.denied > 0 {
            about += &format!(" · {} could not be read", found.denied);
        }
        if found.matches.len() >= search::LIMIT {
            about += &format!(" · only the first {} results", search::LIMIT);
        }
        let label = RichText::new(&about).size(12.0).color(MUTED);
        ui.add(egui::Label::new(label).wrap());
        ui.add_space(6.0);
        if found.matches.is_empty() {
            if self.search.is_none() {
                ui.label("Nothing found.");
            }
            return None;
        }
        let mut request = None;
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical()
            .id_salt("registry_results")
            .auto_shrink([false, false])
            .show_rows(ui, RESULT_ROW, found.matches.len(), |ui, range| {
                for hit in &found.matches[range] {
                    if self.result_row(ui, hit) {
                        let name = hit.value.as_ref().map(|(name, _)| name.clone());
                        request = Some(Request::Go(hit.key.clone(), name));
                    }
                }
            });
        request
    }

    fn result_row(&self, ui: &mut egui::Ui, hit: &Match) -> bool {
        let (first, name) = match &hit.value {
            Some((name, data)) => (format!("{} = {data}", title(name)), Some(name)),
            None => (hit.key.name().to_owned(), None),
        };
        let current = hit.key == self.selected && name == self.value.as_ref();
        let size = egui::vec2(ui.available_width(), RESULT_ROW);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, current, &first)
        });
        if current || response.hovered() {
            let fill = if current { SELECTED_FILL } else { SURFACE };
            ui.painter().rect_filled(rect, 6, fill);
        }
        let inner = rect.shrink2(egui::vec2(8.0, 5.0));
        let path = hit.key.to_string();
        // A child does not move the cursor, which is already below the row.
        let mut lines = ui.new_child(egui::UiBuilder::new().max_rect(inner));
        lines.spacing_mut().item_spacing.y = 2.0;
        for text in [
            RichText::new(&first).color(TEXT),
            RichText::new(&path).size(12.0).color(MUTED),
        ] {
            lines.add(egui::Label::new(text).truncate().selectable(false));
        }
        response.on_hover_text(path).clicked()
    }

    fn value_table(&self, ui: &mut egui::Ui) -> Option<Request> {
        let mut request = None;
        let contents = match &self.contents {
            Some(Ok(contents)) => contents,
            Some(Err(error)) => {
                ui.label(RichText::new(error).color(WARNING));
                ui.add_space(6.0);
                return self.administrator_button(ui);
            }
            None => {
                caption(ui, "Reading…");
                return None;
            }
        };
        if !contents.writable {
            ui.horizontal(|ui| {
                request = self.administrator_button(ui);
                let text = if self.administrator {
                    "Read only. Windows protects this key even from administrators."
                } else {
                    "Read only"
                };
                let text = RichText::new(text).size(12.0).color(MUTED);
                ui.add(egui::Label::new(text).truncate());
            });
            ui.add_space(4.0);
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let values = self.values();
        let name_width = (ui.available_width() * 0.34).clamp(110.0, 260.0);
        let column = |width: f32, least: f32| {
            let column = Column::initial(width).at_least(least);
            column.clip(true).resizable(true)
        };
        let columns = [
            Col::new("Name", column(name_width, 80.0)).sort(By::Name),
            Col::new("Type", column(124.0, 60.0)).sort(By::Kind),
            Col::new("Data", Column::remainder().at_least(80.0).clip(true)).sort(By::Data),
        ];
        let mut sort = self.sort;
        let table = Table::new("registry_values", columns).clickable();
        table.show(ui, &mut sort, 30.0, values.len(), |mut row| {
            let value = values[row.index()];
            let name = value.map_or("", |value| &value.name);
            row.set_selected(self.value.as_deref() == Some(name));
            let cell = |ui: &mut egui::Ui, text: RichText| {
                ui.add(egui::Label::new(text).truncate().selectable(false));
            };
            row.col(|ui| cell(ui, RichText::new(title(name)).color(TEXT)));
            row.col(|ui| {
                let kind = RichText::new(data::kind_name(kind(value)));
                cell(ui, kind.size(12.0).color(MUTED));
            });
            row.col(|ui| match value {
                Some(value) => {
                    cell(ui, RichText::new(data::preview(value)).color(TEXT_2));
                }
                None => cell(ui, RichText::new("(not set)").color(MUTED)),
            });
            let response = row.response();
            response.context_menu(|ui| {
                request = request.take().or(self.value_menu(ui, value));
            });
            if response.double_clicked() && contents.writable {
                request = Some(self.edit(value));
            } else if response.clicked() || response.secondary_clicked() {
                request = Some(Request::SelectValue(name.to_owned()));
            }
        });
        if sort != self.sort {
            request = Some(Request::Sort(sort));
        }
        request
    }

    fn administrator_button(&self, ui: &mut egui::Ui) -> Option<Request> {
        if self.administrator {
            return None;
        }
        let button = egui::Button::new("Open as administrator").small();
        ui.add_enabled(self.task.is_none(), button)
            .on_hover_text("Opens this key in a separate window, after Windows asks for permission")
            .clicked()
            .then_some(Request::AdministratorWindow)
    }

    fn value_menu(&self, ui: &mut egui::Ui, value: Option<&Value>) -> Option<Request> {
        let mut request = None;
        ui.set_min_width(150.0);
        ui.add_enabled_ui(self.writable(), |ui| {
            if ui.button("Edit…").clicked() {
                request = Some(self.edit(value));
            }
            let named = value.filter(|value| !value.name.is_empty());
            let rename = ui.add_enabled(named.is_some(), egui::Button::new("Rename…"));
            if rename.clicked() {
                request = named.map(|value| self.rename(value));
            }
            let delete = ui.add_enabled(value.is_some(), egui::Button::new("Delete…"));
            if delete.clicked() {
                request = value.map(|value| self.delete(value));
            }
        });
        ui.separator();
        if let Some(value) = value {
            if ui.button("Copy name").clicked() {
                request = Some(Request::Copy(value.name.clone()));
            }
            if ui.button("Copy data").clicked() {
                request = Some(Request::Copy(data::full_text(value)));
            }
        }
        if ui.button("Copy key path").clicked() {
            request = Some(Request::Copy(self.selected.to_string()));
        }
        request
    }

    #[cfg(feature = "ui-preview")]
    pub fn preview(&mut self, mode: &str) {
        let key = if mode == "registry-readonly" {
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"
        } else {
            r"HKCU\Control Panel\Mouse"
        };
        self.selected = Location::parse(key).expect("valid preview key");
        self.preview = Some(mode.into());
    }

    /// Opens the wanted state once the key was read. It never changes anything.
    #[cfg(feature = "ui-preview")]
    pub fn preview_ready(&mut self) -> bool {
        let idle = self.going.is_none() && self.loading.is_empty() && self.search.is_none();
        if !idle || self.contents.is_none() {
            return false;
        }
        let key = self.selected.clone();
        let number = Value {
            name: "ExampleNumber".into(),
            kind: data::KINDS[3],
            data: vec![42, 0, 0, 0],
        };
        let form = match self.preview.take().as_deref() {
            Some("registry-search") => {
                self.query = "mouse".into();
                self.start_search(key.parent().expect("nested preview key"));
                return false;
            }
            Some("registry-undo") => {
                self.notify("Deleted ExampleNumber.", false);
                self.undo = Some(Change::SetValue {
                    key,
                    before: None,
                    after: number,
                });
                return false;
            }
            Some("registry-new") => Form::new_value(key, data::KINDS[2], false),
            Some("registry-edit") => Form::Value {
                key,
                name: number.name.clone(),
                kind: number.kind,
                draft: Draft::new(&number).expect("small value"),
                before: Some(number),
                default: false,
            },
            Some("registry-delete") => Form::DeleteKey(key),
            _ => return true,
        };
        self.dialog = Some(Dialog::new(form));
        false
    }
}

/// An unset default value counts as text.
fn kind(value: Option<&Value>) -> u32 {
    value.map_or(data::KINDS[0], |value| value.kind)
}

fn new_menu(ui: &mut egui::Ui, key: &Location) -> Option<Request> {
    let mut request = None;
    ui.set_min_width(170.0);
    if ui.button("Key").clicked() {
        request = Some(Request::Ask(Form::new_key(key.clone())));
    }
    ui.separator();
    for kind in data::KINDS {
        let button = ui.button(data::kind_label(kind));
        if button.on_hover_text(data::kind_name(kind)).clicked() {
            request = Some(Request::Ask(Form::new_value(key.clone(), kind, false)));
        }
    }
    request
}

/// `open` is `None` for a key without subkeys.
fn key_menu(ui: &mut egui::Ui, key: &Location, open: Option<bool>) -> Option<Request> {
    let mut request = None;
    ui.set_min_width(170.0);
    if let Some(open) = open
        && ui
            .button(if open { "Collapse" } else { "Expand" })
            .clicked()
    {
        request = Some(Request::Toggle(key.clone(), !open));
    }
    if ui.button("New key…").clicked() {
        request = Some(Request::Ask(Form::new_key(key.clone())));
    }
    ui.add_enabled_ui(!key.is_fixed(), |ui| {
        if ui.button("Rename…").clicked() {
            request = Some(Request::Ask(Form::rename_key(key.clone())));
        }
        if ui.button("Delete…").clicked() {
            request = Some(Request::Ask(Form::DeleteKey(key.clone())));
        }
    });
    ui.separator();
    if ui.button("Export…").clicked() {
        request = Some(Request::Export(key.clone()));
    }
    if ui.button("Search below").clicked() {
        request = Some(Request::SearchBelow(key.clone()));
    }
    if ui.button("Copy path").clicked() {
        request = Some(Request::Copy(key.to_string()));
    }
    request
}

/// The visible part of the tree, from top to bottom.
fn rows(children: &HashMap<Location, Children>, open: &HashSet<Location>) -> Vec<Row> {
    fn add(
        key: Location,
        has_children: bool,
        depth: usize,
        (children, open): (&HashMap<Location, Children>, &HashSet<Location>),
        rows: &mut Vec<Row>,
    ) {
        let known = children.get(&key);
        // A key that was empty a moment ago may have something in it now.
        let has_children = match known {
            Some(Ok(known)) => !known.is_empty(),
            _ => has_children,
        };
        let is_open = has_children && open.contains(&key);
        rows.push(Row {
            key: key.clone(),
            depth,
            kind: RowKind::Key {
                has_children,
                open: is_open,
            },
        });
        if !is_open {
            return;
        }
        let note = match known {
            Some(Ok(known)) => {
                for child in known {
                    let key = key.child(&child.name);
                    add(key, child.has_children, depth + 1, (children, open), rows);
                }
                return;
            }
            Some(Err(error)) => error.clone(),
            None => "Reading…".into(),
        };
        rows.push(Row {
            key,
            depth: depth + 1,
            kind: RowKind::Note(note),
        });
    }
    let mut rows = Vec::new();
    for root in Root::ALL {
        add(root.into(), true, 0, (children, open), &mut rows);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regedit::Child;

    fn key(path: &str) -> Location {
        Location::parse(path).unwrap()
    }

    fn child(name: &str, has_children: bool) -> Child {
        Child {
            name: name.into(),
            has_children,
        }
    }

    #[test]
    fn tree_shows_only_what_is_open() {
        let children = HashMap::from([
            (key("HKCU"), Ok(vec![child("a", true), child("b", false)])),
            (key(r"HKCU\a"), Err("denied".into())),
        ]);
        let names = |open: &[&str]| {
            let open = open.iter().map(|path| key(path)).collect();
            let rows = rows(&children, &open).into_iter();
            rows.filter(|row| row.key.root == Root::User)
                .map(|row| match row.kind {
                    RowKind::Key { .. } => (row.depth, row.key.name().to_owned()),
                    RowKind::Note(text) => (row.depth, text),
                })
                .collect::<Vec<_>>()
        };
        let row = |depth, name: &str| (depth, name.to_owned());
        let user = row(0, "HKEY_CURRENT_USER");
        // Open keys inside a closed one stay hidden.
        assert_eq!(names(&[r"HKCU\a"]), std::slice::from_ref(&user));
        let opened = [user, row(1, "a"), row(2, "denied"), row(1, "b")];
        assert_eq!(names(&["HKCU", r"HKCU\a"]), opened);
    }

    #[test]
    fn arriving_at_a_key_opens_the_way_to_it() {
        let mut regedit = Regedit::new(None);
        let target = key(r"HKCU\a\b");
        regedit.go(target.clone(), Some("value".into()), false);
        let going = regedit.going.take().unwrap();
        let reveal = Reveal {
            levels: vec![
                (key("HKCU"), Ok(vec![child("a", true)])),
                (key(r"HKCU\a"), Ok(vec![child("b", false)])),
                (target.clone(), Ok(Vec::new())),
            ],
            key: target.clone(),
            contents: Ok(Contents::default()),
            missing: false,
        };
        regedit.arrive(going, reveal);
        assert_eq!(regedit.selected, target);
        assert_eq!(regedit.value.as_deref(), Some("value"));
        assert_eq!(regedit.address, r"HKEY_CURRENT_USER\a\b");
        let rows = rows(&regedit.children, &regedit.open);
        assert!(rows.iter().any(|row| row.key == target));
        assert!(regedit.notice.is_none());
        // The default value is listed although it is not set.
        assert_eq!(regedit.values(), [None]);
    }

    #[test]
    fn closing_a_key_keeps_the_selection_visible() {
        let ctx = egui::Context::default();
        let mut regedit = Regedit::new(Some(key(r"HKCU\ab\c")));
        regedit.handle(&ctx, Request::Toggle(key(r"HKCU\a"), false));
        assert_eq!(regedit.selected, key(r"HKCU\ab\c"));
        regedit.handle(&ctx, Request::Toggle(key("HKLM"), false));
        assert_eq!(regedit.selected, key(r"HKCU\ab\c"));
        regedit.handle(&ctx, Request::Toggle(key(r"HKCU\ab"), false));
        assert_eq!(regedit.selected, key(r"HKCU\ab"));
        regedit.handle(&ctx, Request::Toggle(key("HKCU"), false));
        assert_eq!(regedit.selected, key("HKCU"));
    }

    /// Runs the page without a window, and finds what to click by its text.
    struct Page {
        ctx: egui::Context,
        regedit: Regedit,
        time: f64,
        texts: Vec<(String, egui::Rect)>,
    }

    impl Page {
        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 800.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.regedit.poll();
            let output = self.ctx.run(input, |ctx| self.regedit.show(ctx));
            self.texts.clear();
            for shape in output.shapes {
                if let egui::Shape::Text(text) = shape.shape {
                    let rect = text.visual_bounding_rect();
                    self.texts.push((text.galley.text().to_owned(), rect));
                }
            }
        }

        fn settle(&mut self) {
            let started = std::time::Instant::now();
            for _ in 0..6 {
                self.frame(Vec::new());
            }
            while self.regedit.task.is_some()
                || self.regedit.going.is_some()
                || self.regedit.reading.is_some()
                || self.regedit.search.is_some()
            {
                assert!(started.elapsed() < Duration::from_secs(20), "still busy");
                std::thread::sleep(Duration::from_millis(5));
                self.frame(Vec::new());
            }
            for _ in 0..6 {
                self.frame(Vec::new());
            }
        }

        /// The last one is on top, because dialogs and menus are drawn later.
        fn find(&self, text: &str) -> Option<egui::Pos2> {
            let mut texts = self.texts.iter().rev();
            let (_, rect) = texts.find(|(shown, _)| shown == text)?;
            Some(rect.center())
        }

        fn press(&mut self, text: &str, button: egui::PointerButton, times: usize) {
            let pos = self
                .find(text)
                .unwrap_or_else(|| panic!("{text} is not shown: {:?}", self.texts));
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            for _ in 0..times {
                for pressed in [true, false] {
                    self.frame(vec![egui::Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        modifiers: Default::default(),
                    }]);
                }
            }
            self.settle();
            // The next click must not count as a double click.
            self.time += 1.0;
        }

        fn click(&mut self, text: &str) {
            self.press(text, egui::PointerButton::Primary, 1);
        }

        fn key(&mut self, key: egui::Key) {
            for pressed in [true, false] {
                self.frame(vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: Default::default(),
                }]);
            }
            self.settle();
        }

        fn write(&mut self, text: &str) {
            self.frame(vec![egui::Event::Text(text.into())]);
        }
    }

    /// Deletes the fixture even when the test fails.
    struct Fixture(String);

    impl Drop for Fixture {
        fn drop(&mut self) {
            use crate::registry::native::{Hive, delete_key};
            delete_key(Hive::User, &format!(r"Software\{}", self.0));
        }
    }

    #[test]
    fn edits_the_registry_with_mouse_and_keyboard() {
        let fixture = Fixture(format!("VijiDeck page fixture {}", std::process::id()));
        let parent = key(r"HKCU\Software");
        let home = parent.child(&fixture.0);
        let create = Change::CreateKey {
            parent,
            name: fixture.0.clone(),
        };
        regedit::apply(create).unwrap();
        let ctx = egui::Context::default();
        theme(&ctx);
        let mut page = Page {
            ctx,
            regedit: Regedit::new(Some(home.clone())),
            time: 0.0,
            texts: Vec::new(),
        };
        page.settle();
        let values = || {
            let values = regedit::contents(&home).unwrap().values.into_iter();
            let shown = values.map(|value| format!("{}={}", value.name, data::preview(&value)));
            shown.collect::<Vec<_>>()
        };

        // Create a value from the menu, and confirm with the keyboard.
        page.click("New");
        page.click("Text");
        page.write("Greeting");
        page.click("Create");
        assert_eq!(values(), ["Greeting="]);
        assert!(page.regedit.dialog.is_none());
        assert_eq!(page.regedit.value.as_deref(), Some("Greeting"));

        // A double click edits, and Enter saves.
        page.press("Greeting", egui::PointerButton::Primary, 2);
        assert!(page.regedit.dialog.is_some());
        page.write("hello");
        page.key(egui::Key::Enter);
        assert_eq!(values(), ["Greeting=hello"]);
        page.click("Undo");
        assert_eq!(values(), ["Greeting="]);

        // Context menu, and a name that is refused first.
        page.press("Greeting", egui::PointerButton::Secondary, 1);
        page.click("Delete…");
        page.click("Delete");
        assert!(values().is_empty());
        page.click("Undo");
        assert_eq!(values(), ["Greeting="]);

        page.click("New");
        page.click("Key");
        page.write(r"a\b");
        page.click("Create");
        assert!(page.regedit.dialog.as_ref().unwrap().error.is_some());
        page.click("Cancel");
        page.click("New");
        page.click("Key");
        page.write("inner");
        page.key(egui::Key::Enter);
        assert_eq!(page.regedit.selected, home.child("inner"));
        assert!(page.find("inner").is_some());

        // The arrow keys walk the tree.
        page.key(egui::Key::ArrowLeft);
        assert_eq!(page.regedit.selected, home);
        page.key(egui::Key::ArrowLeft);
        assert!(page.find("inner").is_none());
        page.key(egui::Key::ArrowRight);
        page.key(egui::Key::ArrowDown);
        assert_eq!(page.regedit.selected, home.child("inner"));
        page.key(egui::Key::ArrowUp);

        // Search, and open a result.
        page.click("Search this key…");
        page.write("greet");
        page.key(egui::Key::Enter);
        page.click("Results (1)");
        page.click("Greeting = ");
        assert_eq!(page.regedit.value.as_deref(), Some("Greeting"));
    }

    #[test]
    fn a_failed_change_stays_in_its_dialog() {
        let mut regedit = Regedit::new(None);
        regedit.dialog = Some(Dialog::new(Form::DeleteKey(key(r"HKCU\a"))));
        regedit.finish(Err("no".into()));
        let dialog = regedit.dialog.as_ref().unwrap();
        assert_eq!(dialog.error.as_deref(), Some("no"));
        assert!(regedit.notice.is_none());
    }
}
