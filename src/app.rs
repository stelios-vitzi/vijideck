mod ports_view;
mod tool;
mod updates;

use crate::{
    ports::{self, Snapshot, SocketKey, StopRequest},
    processes::Page,
    ui::*,
};
use eframe::egui::{self, RichText, Stroke};
use std::{
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};
use tool::Tool;

enum Command {
    Scan,
    Stop(StopRequest),
}
enum Event {
    Snapshot(Snapshot),
    Stopped(Result<String, String>),
}

pub struct VijiDeck {
    background: crate::background::Background,
    storage: Option<crate::storage::Storage>,
    saved_preferences: crate::storage::Preferences,
    updates: updates::Updates,
    active_tool: Tool,
    /// This window was opened for one tool, with administrator permission.
    only: Option<Tool>,
    processes: crate::processes::Processes,
    process_page: Page,
    profiler: crate::profiler_ui::Profiler,
    overview: crate::overview::Overview,
    drivers: crate::drivers_ui::Drivers,
    #[cfg(windows)]
    apps: crate::apps_ui::Apps,
    #[cfg(windows)]
    regedit: crate::regedit_ui::Regedit,
    cleanup: Option<crate::cleanup_ui::Cleanup>,
    logs: crate::logs_ui::Logs,
    environment: crate::environment::Environment,
    docker: crate::docker::Docker,
    services: crate::services_ui::Services,
    #[cfg(windows)]
    startup: crate::startup_ui::Startup,
    tx: Sender<Command>,
    rx: Receiver<Event>,
    snapshot: Snapshot,
    selected: Option<SocketKey>,
    query: String,
    protocol: usize,
    listeners_only: bool,
    auto: bool,
    busy: bool,
    last_scan: Instant,
    scanned: bool,
    notice: Option<(String, bool)>,
    confirmation: Option<StopRequest>,
    sort: crate::table::Sort<usize>,
    inspector_tab: usize,
    host: String,
    vijitek_logo: egui::TextureHandle,
    #[cfg(feature = "ui-preview")]
    preview_started: Instant,
    #[cfg(feature = "ui-preview")]
    preview_requested: bool,
}

impl VijiDeck {
    pub fn new(cc: &eframe::CreationContext<'_>, update_error: Option<String>) -> Self {
        theme(&cc.egui_ctx);
        let logo = image::load_from_memory(include_bytes!("../assets/vijitek-logo.png"))
            .expect("embedded VijiTek logo is a valid PNG")
            .into_rgba8();
        let vijitek_logo = cc.egui_ctx.load_texture(
            "vijitek-logo",
            egui::ColorImage::from_rgba_unmultiplied(
                [logo.width() as usize, logo.height() as usize],
                logo.as_raw(),
            ),
            egui::TextureOptions::LINEAR,
        );
        let (snapshot, selected) = initial_state();
        let scanned = !snapshot.ports.is_empty();
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        let repaint = cc.egui_ctx.clone();
        std::thread::Builder::new()
            .name("port-worker".into())
            .spawn(move || {
                let mut system = sysinfo::System::new();
                while let Ok(command) = commands.recv() {
                    let event = match command {
                        Command::Scan => Event::Snapshot(ports::scan(&mut system)),
                        Command::Stop(request) => Event::Stopped(ports::stop(&request)),
                    };
                    if events.send(event).is_err() {
                        break;
                    }
                    repaint.request_repaint();
                }
            })
            .expect("start port worker");
        let mut storage = if cfg!(feature = "ui-preview")
            && std::env::var_os("VIJIDECK_SCREENSHOT_TO").is_some()
        {
            None
        } else {
            match crate::storage::Storage::open() {
                Ok(store) => Some(store),
                Err(error) => {
                    eprintln!("Could not open preferences: {error}");
                    None
                }
            }
        };
        let preferences = match storage.as_ref().map(|store| store.load_preferences()) {
            Some(Ok(prefs)) => prefs,
            Some(Err(error)) => {
                eprintln!("Could not load preferences: {error}");
                storage = None;
                Default::default()
            }
            None => Default::default(),
        };
        let mut app = Self {
            storage,
            saved_preferences: preferences,
            updates: updates::Updates::new(preferences.auto_update_checks, update_error),
            background: crate::background::Background::new(cc),
            active_tool: Tool::Overview,
            only: None,
            processes: crate::processes::Processes::new(cc.egui_ctx.clone()),
            process_page: Default::default(),
            profiler: crate::profiler_ui::Profiler::new(cc.egui_ctx.clone()),
            overview: crate::overview::Overview::new(cc.egui_ctx.clone()),
            drivers: Default::default(),
            #[cfg(windows)]
            apps: Default::default(),
            #[cfg(windows)]
            regedit: crate::regedit_ui::Regedit::new(None),
            cleanup: None,
            logs: crate::logs_ui::Logs::new(),
            environment: crate::environment::Environment::new(),
            docker: crate::docker::Docker::new(),
            services: crate::services_ui::Services::new(),
            #[cfg(windows)]
            startup: Default::default(),
            tx,
            rx,
            snapshot,
            selected,
            query: String::new(),
            protocol: preferences.protocol,
            listeners_only: preferences.listeners_only,
            auto: preferences.auto_refresh,
            busy: false,
            last_scan: Instant::now(),
            scanned,
            notice: None,
            confirmation: None,
            sort: crate::table::Sort {
                by: preferences.sort,
                descending: preferences.descending,
            },
            inspector_tab: 0,
            host: sysinfo::System::host_name().unwrap_or_else(|| "This computer".into()),
            vijitek_logo,
            #[cfg(feature = "ui-preview")]
            preview_started: Instant::now(),
            #[cfg(feature = "ui-preview")]
            preview_requested: false,
        };
        app.configure_preview();
        #[cfg(feature = "ui-preview")]
        if std::env::var("VIJIDECK_PREVIEW_VIEW").as_deref() == Ok("widget") {
            app.background
                .apply(crate::background::Action::Widget, &cc.egui_ctx);
        }
        if let Some(request) = crate::logs_access::startup_request() {
            app.active_tool = Tool::Logs;
            app.only = Some(Tool::Logs);
            app.logs.configure_startup(request);
        }
        #[cfg(windows)]
        if let Some(key) = crate::regedit::startup_request() {
            app.active_tool = Tool::Registry;
            app.only = Some(Tool::Registry);
            app.regedit = crate::regedit_ui::Regedit::new(Some(key));
        }
        app
    }

    fn configure_preview(&mut self) {
        #[cfg(feature = "ui-preview")]
        if std::env::var_os("VIJIDECK_SCREENSHOT_TO").is_some() {
            match std::env::var("VIJIDECK_PREVIEW_VIEW").as_deref() {
                Ok("overview" | "widget") => self.active_tool = Tool::Overview,
                Ok("computer") => self.active_tool = Tool::Computer,
                Ok("processes") => self.active_tool = Tool::Processes,
                Ok(view @ ("profiler" | "profiler-details" | "profiler-picker")) => {
                    self.active_tool = Tool::Profiler;
                    self.profiler
                        .preview(view == "profiler-picker", view == "profiler-details");
                }
                Ok(
                    view @ ("drivers"
                    | "drivers-first"
                    | "drivers-updates"
                    | "drivers-confirm"
                    | "drivers-confirm-one"
                    | "drivers-installed"),
                ) => {
                    self.active_tool = Tool::Drivers;
                    self.drivers.preview(view);
                }
                #[cfg(windows)]
                Ok(view @ ("apps" | "apps-list" | "apps-confirm")) => {
                    self.active_tool = Tool::Apps;
                    if view != "apps" {
                        self.apps.preview(view == "apps-confirm");
                    }
                }
                #[cfg(windows)]
                Ok(
                    view @ ("registry" | "registry-readonly" | "registry-new" | "registry-edit"
                    | "registry-delete" | "registry-undo" | "registry-search"),
                ) => {
                    self.active_tool = Tool::Registry;
                    self.regedit.preview(view);
                }
                Ok("environment") => self.active_tool = Tool::Environment,
                Ok(view @ ("environment-list" | "environment-open")) => {
                    self.active_tool = Tool::Environment;
                    self.environment.preview(view == "environment-open");
                }
                Ok("docker") => self.active_tool = Tool::Docker,
                Ok("services") => {
                    self.active_tool = Tool::Processes;
                    self.process_page = Page::Services;
                }
                #[cfg(windows)]
                Ok(view @ ("startup" | "startup-list")) => {
                    self.active_tool = Tool::Processes;
                    self.process_page = Page::Startup;
                    if view == "startup-list" {
                        self.startup.preview();
                    }
                }
                Ok(view @ ("services-list" | "services-confirm" | "services-empty")) => {
                    self.active_tool = Tool::Processes;
                    self.process_page = Page::Services;
                    self.services
                        .preview(view == "services-confirm", view == "services-empty");
                }
                Ok("logs") => self.active_tool = Tool::Logs,
                Ok("settings") => {
                    self.scanned = true;
                    self.auto = false;
                    self.host = "This computer".into();
                    self.updates.preview();
                }
                Ok("logs-list") => {
                    self.active_tool = Tool::Logs;
                    self.logs.preview();
                }
                Ok("process") => self.inspector_tab = 1,
                Ok("sockets") => self.inspector_tab = 2,
                Ok("empty") => self.selected = None,
                Ok(
                    "cleanup"
                    | "cleanup-confirm"
                    | "cleanup-disks"
                    | "cleanup-scanning"
                    | "cleanup-filters"
                    | "cleanup-details"
                    | "cleanup-memory"
                    | "cleanup-memory-confirm"
                    | "cleanup-memory-empty"
                    | "cleanup-registry"
                    | "cleanup-registry-list"
                    | "cleanup-registry-confirm"
                    | "cleanup-registry-backups"
                    | "cleanup-registry-empty",
                ) => {
                    self.active_tool = Tool::Cleanup;
                    self.cleanup
                        .get_or_insert_with(crate::cleanup_ui::Cleanup::new)
                        .preview();
                }
                Ok("confirm") => {
                    if let Some(key) = &self.selected
                        && let Some(p) = key.pid.and_then(|id| self.snapshot.processes.get(&id))
                    {
                        self.confirmation = Some(StopRequest {
                            socket: key.clone(),
                            start: p.start,
                            name: p.name.clone(),
                            force: true,
                        });
                    }
                }
                _ => {}
            }
            if !matches!(
                std::env::var("VIJIDECK_PREVIEW_VIEW").as_deref(),
                Ok("overview" | "widget")
            ) && self.active_tool == Tool::Overview
            {
                self.active_tool = Tool::Ports;
            }
        }
    }

    fn persist_preferences(&mut self) {
        if self.only.is_some() {
            return;
        }
        let prefs = crate::storage::Preferences {
            auto_refresh: self.auto,
            auto_update_checks: self.updates.auto,
            listeners_only: self.listeners_only,
            protocol: self.protocol,
            sort: self.sort.by,
            descending: self.sort.descending,
        };
        if prefs != self.saved_preferences
            && let Some(store) = &mut self.storage
        {
            match store.save_preferences(prefs) {
                Ok(()) => self.saved_preferences = prefs,
                Err(error) => {
                    eprintln!("Could not save preferences: {error}");
                    self.storage = None;
                }
            }
        }
    }

    fn refresh(&mut self) {
        if !self.busy {
            self.busy = self.tx.send(Command::Scan).is_ok();
        }
    }

    #[cfg(feature = "ui-preview")]
    fn capture_preview(&mut self, ctx: &egui::Context) {
        let Some(path) = std::env::var_os("VIJIDECK_SCREENSHOT_TO") else {
            return;
        };
        // Let layout, modal sizing, worker results, and hover state settle.
        let ready = match self.active_tool {
            Tool::Environment => self.environment.preview_ready(),
            Tool::Processes => match self.process_page {
                Page::Processes => self.processes.preview_ready(),
                Page::Services => self.services.preview_ready(),
                #[cfg(windows)]
                Page::Startup => self.startup.preview_ready(),
            },
            Tool::Profiler => self.profiler.preview_ready(),
            Tool::Overview => self.overview.preview_ready(),
            Tool::Computer => self.overview.computer_preview_ready(),
            Tool::Logs => self.logs.preview_ready(),
            #[cfg(windows)]
            Tool::Apps => self.apps.preview_ready(),
            #[cfg(windows)]
            Tool::Registry => self.regedit.preview_ready(),
            Tool::Cleanup => self.cleanup.as_ref().is_some_and(|c| c.preview_ready()),
            _ => true,
        } || self.preview_started.elapsed() > Duration::from_secs(35);
        if !self.preview_requested
            && ready
            && self.preview_started.elapsed() > Duration::from_millis(700)
            && crate::app_icons::settled(ctx)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
            self.preview_requested = true;
        }
        for event in ctx.input(|i| i.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = event {
                let rgba: Vec<_> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                image::save_buffer(
                    std::path::Path::new(&path),
                    &rgba,
                    image.size[0] as u32,
                    image.size[1] as u32,
                    image::ColorType::Rgba8,
                )
                .expect("save UI preview");
                self.background.quitting = true;
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
            }
        }
    }

    /// Icon navigation rail with host details at its foot.
    fn rail(&mut self, ctx: &egui::Context) {
        let width = if ctx.content_rect().width() < 1100.0 {
            196.0
        } else {
            224.0
        };
        egui::SidePanel::left("tool_rail")
            .exact_width(width)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(PANEL.gamma_multiply(0.85))
                    .inner_margin(egui::Margin {
                        left: 18,
                        right: 14,
                        top: 30,
                        bottom: 20,
                    }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    reactor(ui, 18.0);
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new("VijiDeck")
                            .font(medium(15.0))
                            .extra_letter_spacing(-0.3),
                    );
                });
                ui.add_space(if ctx.content_rect().height() < 660.0 {
                    12.0
                } else {
                    36.0
                });
                ui.spacing_mut().item_spacing.y = 2.0;
                if let Some(tool) = self.only {
                    let _ = nav_item(ui, tool.glyph(), tool.label(), true);
                } else {
                    for &tool in Tool::ALL {
                        if nav_item(ui, tool.glyph(), tool.label(), self.active_tool == tool)
                            .on_hover_text(tool.title())
                            .clicked()
                        {
                            self.active_tool = tool;
                        }
                    }
                }
                self.rail_footer(ui);
            });
    }

    fn rail_footer(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(10, 0))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                    ui.spacing_mut().interact_size.y = 20.0;

                    ui.horizontal(|ui| {
                        caption(ui, "by");
                        let logo = (self.vijitek_logo.id(), egui::vec2(18.0, 18.0));
                        let credit = ui
                            .add(
                                egui::Button::image_and_text(
                                    logo,
                                    RichText::new("VijiTek").size(12.0),
                                )
                                .small()
                                .frame(false)
                                .image_tint_follows_text_color(true),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("https://vijitek.com");
                        if credit.clicked() {
                            ui.ctx()
                                .open_url(egui::OpenUrl::new_tab("https://vijitek.com"));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            caption(ui, concat!("v", env!("CARGO_PKG_VERSION")));
                        });
                    });
                    ui.add_space(6.0);
                    rule(ui);
                    ui.add_space(6.0);

                    let widget = ui
                        .add_sized(
                            [ui.available_width(), 26.0],
                            egui::Button::new("Open widget").small(),
                        )
                        .on_hover_text("Keep monitoring in a floating widget");
                    if widget.clicked() {
                        self.background
                            .apply(crate::background::Action::Widget, ui.ctx());
                    }
                    if self.only.is_none() {
                        let label = if self.updates.has_update() {
                            RichText::new("Settings · Update").color(ACCENT)
                        } else {
                            RichText::new("Settings")
                        };
                        if ui
                            .add_sized(
                                [ui.available_width(), 26.0],
                                egui::Button::new(label).small(),
                            )
                            .clicked()
                        {
                            self.updates.open = true;
                        }
                    }
                    ui.add_space(10.0);

                    #[cfg(windows)]
                    if let Some(error) = &self.background.error {
                        ui.label(RichText::new("Tray unavailable").size(12.0).color(WARNING))
                            .on_hover_text(error);
                    }
                    let uptime = sysinfo::System::uptime();
                    let uptime_label = format!(
                        "Uptime {}d {}h {}m",
                        uptime / 86_400,
                        uptime / 3_600 % 24,
                        uptime / 60 % 60,
                    );
                    ui.add(
                        egui::Label::new(RichText::new(&uptime_label).size(12.0).color(MUTED))
                            .truncate(),
                    )
                    .on_hover_text(uptime_label);
                    ui.add(
                        egui::Label::new(RichText::new(&self.host).font(medium(13.0)).color(TEXT))
                            .truncate(),
                    )
                    .on_hover_text(&self.host);
                });
        });
    }
}

impl eframe::App for VijiDeck {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        egui::Color32::TRANSPARENT.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.persist_preferences();
    }

    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.persist_preferences();
        // Screenshot previews must be allowed to exit without becoming a widget.
        #[cfg(feature = "ui-preview")]
        if self.preview_requested && ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        self.background.poll(ctx);
        self.background.sync_window_shape();
        self.background.sync_window_size(ctx);
        let preview =
            cfg!(feature = "ui-preview") && std::env::var_os("VIJIDECK_SCREENSHOT_TO").is_some();
        if self.updates.poll(self.only.is_none() && !preview) {
            self.background.apply(crate::background::Action::Quit, ctx);
            return;
        }
        if self.active_tool != Tool::Docker || self.background.compact {
            self.docker.close_logs();
        }
        self.docker.poll();
        self.services.poll();
        self.drivers.poll();
        #[cfg(windows)]
        self.apps.poll();
        #[cfg(windows)]
        self.regedit.poll();
        #[cfg(windows)]
        self.startup.poll();
        self.profiler.poll();
        if let Some(cleanup) = &mut self.cleanup {
            cleanup.poll();
        }
        self.overview
            .poll(self.active_tool == Tool::Overview && !self.background.compact);
        while let Some(result) = crate::worker::receive(&self.rx) {
            let event = match result {
                Ok(event) => event,
                Err(error) => {
                    self.busy = false;
                    self.notice = Some((error, true));
                    break;
                }
            };
            self.busy = false;
            match event {
                Event::Snapshot(snapshot) => {
                    self.snapshot = snapshot;
                    self.scanned = true;
                    self.last_scan = Instant::now();
                }
                Event::Stopped(result) => {
                    self.notice = Some(match result {
                        Ok(text) => (text, false),
                        Err(text) => (text, true),
                    });
                    self.refresh();
                }
            }
        }
        if self.active_tool == Tool::Ports
            && (!self.scanned || (self.auto && self.last_scan.elapsed() >= Duration::from_secs(2)))
            && self.confirmation.is_none()
        {
            self.refresh();
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        if self.background.widget_visible {
            let can_hide = self.background.can_hide();
            let action = self.overview.widget(ctx, can_hide);
            #[cfg(feature = "ui-preview")]
            self.capture_preview(ctx);
            if let Some(action) = action {
                self.background.apply(action, ctx);
            }
        }
        if self.background.compact {
            return;
        }
        if self.active_tool == Tool::Ports
            && self.confirmation.is_none()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::R))
        {
            self.refresh();
        }
        crate::ui::backdrop(ctx);
        self.rail(ctx);
        match self.active_tool {
            Tool::Docker => self.docker.show(ctx),
            Tool::Environment => self.environment.show(ctx),
            Tool::Processes => {
                let page = &mut self.process_page;
                match *page {
                    Page::Processes => self.processes.show(ctx, page),
                    Page::Services => self.services.show(ctx, page),
                    #[cfg(windows)]
                    Page::Startup => self.startup.show(ctx, page),
                }
            }
            Tool::Profiler => self.profiler.show(ctx),
            Tool::Logs => self.logs.show(ctx),
            Tool::Computer => self.overview.show_computer(ctx),
            Tool::Drivers => self.drivers.show(ctx),
            #[cfg(windows)]
            Tool::Apps => self.apps.show(ctx),
            #[cfg(windows)]
            Tool::Registry => self.regedit.show(ctx),
            Tool::Overview => {
                if let Some(page) = self.overview.show(ctx) {
                    self.active_tool = Tool::Cleanup;
                    self.cleanup
                        .get_or_insert_with(crate::cleanup_ui::Cleanup::new)
                        .open(page);
                }
            }
            Tool::Cleanup => {
                self.cleanup
                    .get_or_insert_with(crate::cleanup_ui::Cleanup::new)
                    .show(ctx);
            }
            Tool::Ports => self.show_ports(ctx),
        }
        self.updates.show(ctx);
        #[cfg(feature = "ui-preview")]
        self.capture_preview(ctx);
    }
}

fn initial_state() -> (Snapshot, Option<SocketKey>) {
    #[cfg(feature = "ui-preview")]
    if std::env::var_os("VIJIDECK_SCREENSHOT_TO").is_some()
        && std::env::var("VIJIDECK_PREVIEW_VIEW").as_deref() != Ok("settings")
    {
        let snapshot = ports::scan(&mut sysinfo::System::new());
        let selected = snapshot
            .ports
            .iter()
            .find(|port| {
                port.state == "Listen"
                    && port.key.pid.is_some_and(|pid| {
                        pid > 4 && snapshot.processes.get(&pid).is_some_and(|p| p.start > 0)
                    })
            })
            .map(|port| port.key.clone());
        return (snapshot, selected);
    }
    (Snapshot::default(), None)
}
