use crate::{backend, design as d, model::*};

use eframe::egui::{
    self, Align, Align2, Frame, Layout, Margin, RichText, ScrollArea, Sense, Stroke, TextEdit, Vec2,
};

use fs2::FileExt;

use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    process::Command,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, SystemTime},
};

use d::{Icon, Palette, Preferences, Theme};

type Access = crate::admin::Admin;

fn access_ready() -> bool {
    crate::admin::ready()
}

fn dispatch(action: &str) -> Result<(), String> {
    if !matches!(action, "update" | "mirrors") {
        return Err("Unsupported manual operation".into());
    }
    if !crate::desktop::instance_running("daemon.lock") {
        return Err("Background service is still starting".into());
    }
    if !crate::desktop::operation_available() {
        return Err("Another operation is queued or running".into());
    }
    request(action).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Overview,
    Updates,
    Automation,
    Activity,
    Sources,
    Mirrors,
    Packages,
    Device,
    Settings,
}

const PAGES: [Page; 9] = [
    Page::Overview,
    Page::Updates,
    Page::Automation,
    Page::Activity,
    Page::Sources,
    Page::Mirrors,
    Page::Packages,
    Page::Device,
    Page::Settings,
];

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Updates => "Updates",
            Self::Automation => "Automation",
            Self::Activity => "Activity",
            Self::Sources => "Sources",
            Self::Mirrors => "Mirrors",
            Self::Packages => "Kernels & drivers",
            Self::Device => "Device",
            Self::Settings => "Settings",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Overview => Icon::Overview,
            Self::Updates => Icon::Refresh,
            Self::Automation => Icon::Clock,
            Self::Activity => Icon::History,
            Self::Sources => Icon::Layers,
            Self::Mirrors => Icon::Globe,
            Self::Packages => Icon::Cpu,
            Self::Device => Icon::Monitor,
            Self::Settings => Icon::Settings,
        }
    }
}

#[derive(Clone)]
enum ListRow {
    Group(usize, usize),
    Package(usize, usize),
}

#[derive(Clone)]
struct Selection {
    source: String,
    raw: String,
}

struct Snapshot {
    progress: Option<crate::transfer::Progress>,
    state: Option<State>,
    log: Option<String>,
}

fn signature(name: &str) -> Option<(SystemTime, u64)> {
    let meta = fs::metadata(file(name)).ok()?;

    Some((meta.modified().ok()?, meta.len()))
}

fn reader(
    ctx: egui::Context,
    log_visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Receiver<Snapshot> {
    let (tx, rx) = mpsc::sync_channel(1);

    thread::spawn(move || {
        let mut previous_state = None;
        let mut previous_log = None;
        let mut previous_progress = None;
        let mut first = true;
        let mut wake = crate::runtime::Wake::new();
        let mut tail = crate::runtime::LogTail::default();
        let mut log_was_visible = false;

        loop {
            let current_state = signature("state.json");
            let current_log = signature("updates.log");
            let current_progress = signature("transaction-progress.json");

            let state = if first || current_state != previous_state {
                Some(read::<State>("state.json"))
            } else {
                None
            };

            let visible = log_visible.load(std::sync::atomic::Ordering::Relaxed);
            let log = if visible && (!log_was_visible || first || current_log != previous_log) {
                Some(crate::transfer::clean_terminal(
                    &tail.read(&file("updates.log")),
                ))
            } else {
                None
            };
            if !visible && log_was_visible {
                tail = crate::runtime::LogTail::default();
            }
            log_was_visible = visible;

            let progress = if first || current_progress != previous_progress {
                Some(read::<crate::transfer::Progress>(
                    "transaction-progress.json",
                ))
            } else {
                None
            };

            previous_progress = current_progress;
            previous_state = current_state;
            previous_log = current_log;
            first = false;

            if state.is_some() || log.is_some() || progress.is_some() {
                if tx
                    .send(Snapshot {
                        state,
                        log,
                        progress,
                    })
                    .is_err()
                {
                    return;
                }

                ctx.request_repaint();
            }

            if crate::desktop::commands_pending() {
                ctx.request_repaint();
            }

            wake.wait(
                Duration::from_secs(5),
                &[
                    "state.json",
                    "updates.log",
                    "transaction-progress.json",
                    "tray-navigation.json",
                    "tray-close",
                    "tray-exit",
                    "auth-lifetime.json",
                ],
            );
            // Coalesce bursts of compiler output without polling at idle.
            thread::sleep(Duration::from_millis(250));
        }
    });

    rx
}

// A stable scroll ID preserves each page's position when navigating.
fn page_scroll(page: Page) -> ScrollArea {
    ScrollArea::vertical()
        .id_salt(("main-page-ui-v6", page.name()))
        .auto_shrink([false, false])
}

// Nested virtual lists must not inherit the unbounded height of a scrolling page.
fn nested_scroll_height(viewport: f32, fraction: f32) -> f32 {
    let viewport = viewport.max(1.0);
    (viewport * fraction).clamp(120.0, 720.0).min(viewport)
}

fn monitored(source: &Source) -> bool {
    source.name.to_lowercase().contains("github")
}

fn available_count(state: &State) -> usize {
    state
        .sources
        .iter()
        .filter(|s| !monitored(s) && s.error.is_empty())
        .map(|s| s.items.len())
        .sum()
}

fn package_name(entry: &str) -> &str {
    entry.split_whitespace().next().unwrap_or(entry)
}

fn source_label(source: &str) -> &str {
    if source.contains("Pacman") {
        "System"
    } else {
        source
    }
}

fn display_time(text: &str) -> &str {
    if text.trim().is_empty() {
        "Not yet"
    } else {
        text
    }
}

pub struct Aurora {
    source_editor: crate::source_editor::SourceEditor,
    update_plan: Config,
    transfer: crate::transfer::TransferCenter,
    config: Config,
    saved: String,
    prefs: Preferences,

    state: State,
    receiver: Receiver<Snapshot>,
    installed: HashSet<String>,
    log: String,
    runtime_sample: String,
    log_visible: std::sync::Arc<std::sync::atomic::AtomicBool>,
    admin: Access,

    page: Page,
    notice: String,

    query: String,
    filter: String,
    rows: Vec<ListRow>,
    selected: Option<Selection>,

    package_query: String,
    package_tab: usize,

    device_query: String,
    log_query: String,

    command_open: bool,
    command_focus: bool,
    command_query: String,

    confirm_open: bool,
    confirmed: bool,

    theme_applied: Preferences,
}

impl Aurora {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let prefs: Preferences = read("appearance.json");

        d::fonts(&cc.egui_ctx);
        d::apply(&cc.egui_ctx, &prefs);

        let config: Config = read("config.json");

        let saved = serde_json::to_string(&config).unwrap_or_default();
        let log_visible = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

        Self {
            source_editor: crate::source_editor::SourceEditor::new(),
            update_plan: config.clone(),
            transfer: crate::transfer::TransferCenter::new(),
            config,
            saved,

            prefs: prefs.clone(),
            theme_applied: prefs,

            state: State::default(),
            receiver: reader(cc.egui_ctx.clone(), log_visible.clone()),
            log_visible,
            installed: HashSet::new(),
            log: String::new(),
            runtime_sample: String::new(),

            admin: Access::new(),

            page: Page::Overview,
            notice: String::new(),

            query: String::new(),
            filter: String::new(),
            rows: Vec::new(),
            selected: None,

            package_query: String::new(),
            package_tab: 0,

            device_query: String::new(),
            log_query: String::new(),

            command_open: false,
            command_focus: false,
            command_query: String::new(),

            confirm_open: false,
            confirmed: false,
        }
    }

    fn dirty(&self) -> bool {
        serde_json::to_string(&self.config)
            .map(|s| s != self.saved)
            .unwrap_or(true)
    }

    fn save(&mut self) -> bool {
        if let Err(e) = validate(&self.config) {
            self.notice = format!("Cannot save: {e}");
            return false;
        }

        let expected = match serde_json::to_string(&self.config) {
            Ok(value) => value,
            Err(e) => {
                self.notice = format!("Cannot serialize settings: {e}");
                return false;
            }
        };

        if let Err(e) = write("config.json", &self.config) {
            self.notice = format!("Cannot write settings: {e}");
            return false;
        }

        let actual = fs::read(file("config.json"))
            .map_err(|e| e.to_string())
            .and_then(|bytes| serde_json::from_slice::<Config>(&bytes).map_err(|e| e.to_string()))
            .and_then(|cfg| serde_json::to_string(&cfg).map_err(|e| e.to_string()));

        match actual {
            Ok(value) if value == expected => {
                self.saved = value;
                self.notice = "Settings saved successfully".into();
                true
            }

            Ok(_) => {
                self.notice = "Cannot save: verification mismatch".into();
                false
            }

            Err(e) => {
                self.notice = format!("Cannot verify settings: {e}");
                false
            }
        }
    }

    fn go(&mut self, page: Page) {
        if self.page != page {
            let visible = page == Page::Activity;
            self.log_visible
                .store(visible, std::sync::atomic::Ordering::Relaxed);
            if visible {
                self.log = crate::transfer::clean_terminal(
                    &crate::runtime::LogTail::default().read(&file("updates.log")),
                );
            } else {
                self.log = String::new();
            }
        }
        self.page = page;
    }

    fn sync(&mut self) {
        while let Ok(snapshot) = self.receiver.try_recv() {
            if let Some(progress) = snapshot.progress {
                self.transfer.observe_parsed(progress);
            }

            if let Some(state) = snapshot.state {
                let packages_changed = self.state.installed != state.installed;
                let sources_changed = self.state.sources != state.sources;
                self.state = state;
                if packages_changed {
                    self.installed = self.state.installed.iter().cloned().collect();
                }
                if sources_changed {
                    self.rebuild_rows();
                }
            }

            if let Some(log) = snapshot.log {
                if self.page == Page::Activity {
                    self.log = log;
                }
            }
        }

        self.admin.poll();
        self.transfer.poll();
        self.source_editor.poll();
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();

        let query = self.query.to_lowercase();

        for (i, source) in self.state.sources.iter().enumerate() {
            if !self.filter.is_empty() && self.filter != source.name {
                continue;
            }

            let items: Vec<usize> = source
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| query.is_empty() || item.to_lowercase().contains(&query))
                .map(|(index, _)| index)
                .collect();

            if !items.is_empty() || !source.error.is_empty() {
                self.rows.push(ListRow::Group(i, items.len()));

                self.rows
                    .extend(items.into_iter().map(|j| ListRow::Package(i, j)));
            }
        }
    }

    fn send(&mut self, action: &str) {
        if crate::desktop::exit_requested() || self.state.busy {
            self.notice = "Wait for the current operation to finish".into();
            return;
        }
        if action == "check" {
            if let Err(e) = request("check") {
                self.notice = format!("Cannot queue check: {e}");
                return;
            }

            match Command::new("/usr/bin/systemctl")
                .args(["--user", "start", "--no-block", "aurora-updater.service"])
                .spawn()
            {
                Ok(mut child) => {
                    thread::spawn(move || {
                        let result = child.wait();

                        match result {
                            Ok(status) if status.success() => {}
                            Ok(status) => {
                                eprintln!("Agent startup failed: {status}");
                            }
                            Err(e) => {
                                eprintln!("Agent startup failed: {e}");
                            }
                        }
                    });

                    self.notice = "Check queued; agent startup requested".into();
                }

                Err(e) => {
                    self.notice = format!("Cannot start agent: {e}");
                }
            }

            return;
        }

        if self.source_editor.busy() {
            self.notice = "Repository configuration is in progress".into();
            return;
        }
        if self.state.busy {
            self.notice = "An operation is already running".into();
            return;
        }

        if !self.save() {
            return;
        }

        if self.admin.busy() || self.transfer.busy() || self.source_editor.busy() {
            self.notice = "Authorization is in progress".into();
            return;
        }

        let needs_root = crate::lifetime::required(&self.config, action);

        if needs_root && !access_ready() {
            self.admin.install();

            self.notice = "Complete administrator setup, then retry.".into();

            self.confirmed = false;

            return;
        }

        if needs_root && crate::lifetime::status() != "Authorized" {
            self.notice =
                "Administrator session not ready. Authorize in Settings, then retry.".into();
            self.confirmed = false;
            return;
        }
        self.notice = dispatch(action)
            .map(|_| "Operation submitted".into())
            .unwrap_or_else(|e| e);

        self.confirmed = false;
    }

    fn open_commands(&mut self) {
        self.command_open = true;
        self.command_focus = true;
        self.command_query.clear();
    }

    fn request_update(&mut self) {
        self.update_plan = self.config.clone();
        self.confirmed = false;
        self.confirm_open = true;
    }

    fn sidebar(&mut self, ctx: &egui::Context, p: Palette) {
        if !self.prefs.sidebar {
            return;
        }

        egui::SidePanel::left("aurora-sidebar")
            .exact_width(190.0)
            .resizable(false)
            .frame(Frame::new().fill(p.sidebar).inner_margin(Margin::same(9)))
            .show(ctx, |ui| {
                ui.add_space(9.0);

                ui.horizontal(|ui| {
                    d::icon(ui, Icon::Logo, p.text);

                    ui.label(RichText::new("Aurora").size(16.0).strong());

                    crate::design::right(ui, |ui| {
                        if ui.small_button("‹").clicked() {
                            self.prefs.sidebar = false;
                        }
                    });
                });

                d::caption(ui, "   Update manager");

                ScrollArea::vertical()
                    .id_salt("sidebar-navigation-v36")
                    .max_height((ui.available_height() - 70.0).max(1.0))
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add_space(16.0);

                        if d::nav(ui, Icon::Search, "Search commands", false, None) {
                            self.open_commands();
                        }

                        ui.add_space(13.0);

                        d::caption(ui, "   Workspace");

                        ui.spacing_mut().item_spacing.y = 2.0;

                        for page in [
                            Page::Overview,
                            Page::Updates,
                            Page::Automation,
                            Page::Activity,
                        ] {
                            let count = if page == Page::Updates {
                                Some(available_count(&self.state))
                            } else {
                                None
                            };

                            if d::nav(ui, page.icon(), page.name(), self.page == page, count) {
                                self.go(page);
                            }
                        }

                        ui.add_space(17.0);

                        d::caption(ui, "   System");

                        for page in [
                            Page::Sources,
                            Page::Mirrors,
                            Page::Packages,
                            Page::Device,
                            Page::Settings,
                        ] {
                            if d::nav(ui, page.icon(), page.name(), self.page == page, None) {
                                self.go(page);
                            }
                        }
                    });

                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.add_space(6.0);

                    d::caption(ui, format!("   Aurora {}", env!("CARGO_PKG_VERSION")));

                    if !self.state.busy {
                        if self.state.checked_at.is_empty() {
                            d::status(ui, "Waiting for agent", p.warning);
                        } else {
                            d::status(ui, "Ready", p.success);
                        }
                    }

                    d::divider(ui);
                });
            });
    }

    fn header(&mut self, ctx: &egui::Context, p: Palette) {
        egui::TopBottomPanel::top("aurora-header")
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(14, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if !self.prefs.sidebar {
                        if ui.button("☰").clicked() {
                            self.prefs.sidebar = true;
                        }
                    }

                    d::icon(ui, self.page.icon(), p.muted);

                    ui.label(RichText::new(self.page.name()).size(13.0).strong());

                    crate::design::right(ui, |ui| {
                        if self.state.busy && self.page != Page::Activity {
                            if ui.small_button("Activity").clicked() {
                                self.go(Page::Activity);
                            }
                            self.transfer.compact_ui(ui, &self.state);
                            return;
                        }
                        if self.state.busy {
                            return;
                        }
                        if matches!(self.page, Page::Overview | Page::Updates) {
                            if d::action(ui, "Update system", true, !self.state.busy).clicked() {
                                self.request_update();
                            }
                        }

                        if d::action(ui, "Check now", false, !self.state.busy).clicked() {
                            self.send("check");
                        }
                    });
                });
            });
    }

    fn footer(&mut self, ctx: &egui::Context, p: Palette) {
        egui::TopBottomPanel::bottom("aurora-footer-repaired")
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(12, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.dirty() {
                        d::status(ui, "Unsaved settings", p.warning);

                        if d::action(ui, "Save changes", true, true).clicked() {
                            self.save();
                        }

                        if ui.button("Discard").clicked() {
                            self.config = read("config.json");

                            self.saved = serde_json::to_string(&self.config).unwrap_or_default();

                            self.notice = "Changes discarded".into();
                        }
                    } else {
                        d::icon(ui, Icon::Check, p.muted);
                        d::caption(ui, "Settings up to date");
                    }
                });

                if self.dirty() {
                    if let Err(error) = validate(&self.config) {
                        ui.add(
                            egui::Label::new(RichText::new(error).size(12.0).color(p.warning))
                                .wrap(),
                        );
                    }
                }

                if !self.notice.is_empty() {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::Label::new(RichText::new(&self.notice).size(12.0).color(
                                if self.notice.starts_with("Cannot") {
                                    p.danger
                                } else {
                                    p.secondary
                                },
                            ))
                            .wrap(),
                        );

                        if ui.small_button("Dismiss").clicked() {
                            self.notice.clear();
                        }
                    });
                }
            });
    }

    fn transaction_result(&mut self, ui: &mut egui::Ui, p: Palette, detailed: bool) {
        let failed = self.state.result_kind == "error"
            || (!self.state.busy
                && self.state.result_kind.is_empty()
                && !self.state.last_result.is_empty()
                && self.state.last_result != "Completed successfully");
        let partial = self.state.result_kind == "partial";
        let warning = self.state.result_kind == "warning";
        let database_warning = self.state.aur_report.contains("Existing database warning:");
        let source_errors = self
            .state
            .sources
            .iter()
            .filter(|s| !s.error.is_empty())
            .count();
        if !failed
            && !partial
            && !warning
            && !database_warning
            && source_errors == 0
            && self.state.aur_report.is_empty()
        {
            return;
        }
        let color = if failed {
            p.danger
        } else if partial || warning || database_warning || source_errors > 0 {
            p.warning
        } else {
            p.muted
        };
        if !detailed {
            ui.horizontal(|ui| {
                ui.colored_label(
                    color,
                    if failed {
                        "Update failed"
                    } else if partial {
                        "Partial update"
                    } else if warning {
                        "Completed with warning"
                    } else if database_warning {
                        "Existing dependency warning"
                    } else if source_errors > 0 {
                        "Source errors"
                    } else {
                        "Last update report"
                    },
                );
                d::right(ui, |ui| {
                    if ui.small_button("Activity").clicked() {
                        self.go(Page::Activity);
                    }
                });
            });
            return;
        }
        egui::CollapsingHeader::new("Transaction report and warnings").default_open(false).show(ui, |ui| {
d::divider(ui);
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(color, if failed { "Update failed" } else if partial { "Update partially completed" } else if warning { "Completed with warning" } else if source_errors > 0 { "Source check failed" } else if database_warning { "Existing dependency warning" } else { "Last update report" });
                    if source_errors > 0 { d::caption(ui,format!("{source_errors} source errors")); }
                });
                if failed || partial || warning {
                    let message: String = self.state.last_result.chars().take(400).collect();
                    ui.add(egui::Label::new(RichText::new(message).size(12.0).color(color)).wrap());
                }
                if database_warning { d::caption(ui,"Pre-existing dependency issues detected. The projected package plan must not introduce new issues or modify affected packages without resolving them."); }
                if source_errors > 0 {
                    ScrollArea::vertical().id_salt("engine-v2-source-errors").max_height(90.0).show(ui,|ui| {
                        for source in self.state.sources.iter().filter(|s| !s.error.is_empty()) {
                            ui.add(egui::Label::new(RichText::new(format!("{}: {}",source.name,source.error.chars().take(400).collect::<String>())).size(12.0).color(p.warning)).wrap());
                        }
                    });
                }
                if !self.state.aur_report.is_empty() {
                    ui.collapsing("AUR transaction report",|ui| {
                        ScrollArea::vertical().id_salt("engine-v2-report").max_height(180.0).show(ui,|ui| { ui.add(egui::Label::new(&self.state.aur_report).wrap()); });
                    });
                }
                ui.horizontal_wrapped(|ui| {

                    if d::action(ui,"Copy report",false,true).clicked() {
                        let mut report = format!("Aurora result\n{}\n\n{}",self.state.last_result,self.state.aur_report);
                        for source in &self.state.sources { if !source.error.is_empty() { report.push_str(&format!("\n\n{}:\n{}",source.name,source.error)); } }
                        ui.ctx().copy_text(report);
                    }
                });
        });
    }

    fn transaction_result_panel(&mut self, ctx: &egui::Context, p: Palette) {
        if self.page == Page::Activity || self.state.busy {
            return;
        }
        // Avoid allocating an empty panel when there is no report.
        if self.state.aur_report.is_empty()
            && self.state.sources.iter().all(|s| s.error.is_empty())
            && self.state.result_kind != "error"
            && self.state.result_kind != "partial"
            && self.state.result_kind != "warning"
            && (self.state.busy
                || !self.state.result_kind.is_empty()
                || self.state.last_result.is_empty()
                || self.state.last_result == "Completed successfully")
        {
            return;
        }
        egui::TopBottomPanel::bottom("aurora-engine-v2-result")
            .frame(
                Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| self.transaction_result(ui, p, false));
    }

    fn overview(&mut self, ui: &mut egui::Ui) {
        let p = d::palette(ui);

        d::heading(ui, "Overview", "System update center");

        let count = available_count(&self.state);

        let has_errors = self.state.sources.iter().any(|s| !s.error.is_empty());

        let checked = !self.state.checked_at.is_empty();

        if !self.state.busy {
            d::panel(ui, |ui| {
                ui.set_max_width(d::remaining(ui));

                ui.horizontal(|ui| {
                    let (symbol, color) = if self.state.busy {
                        (Icon::Refresh, p.accent)
                    } else if has_errors {
                        (Icon::Warning, p.warning)
                    } else if checked && count == 0 && !self.state.sources.is_empty() {
                        (Icon::Check, p.success)
                    } else {
                        (Icon::Refresh, p.secondary)
                    };

                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());

                    d::draw_icon(ui.painter(), rect.shrink(8.0), symbol, color);

                    ui.vertical(|ui| {
                        let title = if self.state.busy {
                            self.state.status.clone()
                        } else if !checked {
                            "Waiting for first check".into()
                        } else if self.state.sources.is_empty() {
                            "No update sources enabled".into()
                        } else if count > 0 {
                            format!("{count} updates available")
                        } else if has_errors {
                            "Some sources could not be checked".into()
                        } else {
                            "Your system is up to date".into()
                        };

                        ui.label(RichText::new(title).size(20.0).strong());

                        d::caption(
                            ui,
                            format!("Last checked: {}", display_time(&self.state.checked_at),),
                        );
                    });
                });

                if has_errors {
                    ui.colored_label(p.warning, "Some update results may be incomplete.");
                }

                ui.add_space(7.0);

                ui.horizontal(|ui| {
                    if d::action(ui, "Review updates", true, true).clicked() {
                        self.go(Page::Updates);
                    }

                    if d::action(ui, "Check again", false, !self.state.busy).clicked() {
                        self.send("check");
                    }
                });
            });
        }

        ui.add_space(14.0);

        ui.columns(3, |cols| {
            for (i, (name, value)) in [
                ("Pending updates", count.to_string()),
                ("Installed packages", self.state.installed.len().to_string()),
                ("Active sources", self.state.sources.len().to_string()),
            ]
            .into_iter()
            .enumerate()
            {
                let ui = &mut cols[i];

                d::caption(ui, name);

                ui.label(RichText::new(value).size(25.0).strong());
            }
        });

        d::section(ui, "Update sources");

        let mut open_source = None;

        for source in &self.state.sources {
            ui.horizontal(|ui| {
                d::icon(ui, Icon::Layers, p.muted);

                ui.label(source_label(&source.name));

                crate::design::right(ui, |ui| {
                    if ui.small_button("View").clicked() {
                        open_source = Some(source.name.clone());
                    }

                    if source.error.is_empty() {
                        d::caption(
                            ui,
                            if monitored(source) {
                                format!("{} releases", source.items.len())
                            } else {
                                format!("{} updates", source.items.len())
                            },
                        );
                    } else {
                        ui.colored_label(p.warning, "Check failed");
                    }
                });
            });

            d::divider(ui);
        }

        if self.state.sources.iter().any(|s| !s.error.is_empty()) {
            d::section(ui, "Source diagnostics");

            for source in &self.state.sources {
                if source.error.is_empty() {
                    continue;
                }

                ui.collapsing(format!("{} — check failed", source.name), |ui| {
                    ui.add(egui::Label::new(RichText::new(&source.error).color(p.warning)).wrap());

                    if ui.button("Copy error").clicked() {
                        ui.ctx().copy_text(source.error.clone());
                    }
                });
            }
        }

        if let Some(source) = open_source {
            self.filter = source;
            self.query.clear();
            self.rebuild_rows();
            self.go(Page::Updates);
        }

        d::section(ui, "Automation");

        let mode = match self.config.mode {
            Mode::Manual => "Manual",
            Mode::Fixed => "Daily schedule",
            Mode::Instant => "On detection",
        };

        ui.horizontal(|ui| {
            ui.label(mode);

            crate::design::right(ui, |ui| {
                if ui.button("Configure").clicked() {
                    self.go(Page::Automation);
                }
            });
        });

        d::caption(
            ui,
            format!(
                "Last successful update: {}",
                display_time(&self.state.updated_at),
            ),
        );

        if !self.state.last_result.is_empty() {
            d::caption(ui, &self.state.last_result);
        }
    }

    fn updates(&mut self, ui: &mut egui::Ui) {
        let p = d::palette(ui);

        ui.horizontal_wrapped(|ui| {
            let mut changed = false;

            if d::chip(ui, "All", self.filter.is_empty()) {
                self.filter.clear();
                changed = true;
            }

            let sources: Vec<String> = self.state.sources.iter().map(|s| s.name.clone()).collect();

            for source in sources {
                if d::chip(ui, source_label(&source), self.filter == source) {
                    self.filter = source;
                    changed = true;
                }
            }

            if changed {
                self.rebuild_rows();
            }
        });

        d::divider(ui);

        ui.horizontal(|ui| {
            d::icon(ui, Icon::Search, p.muted);

            let response = ui.add(
                TextEdit::singleline(&mut self.query)
                    .hint_text("Filter packages...")
                    .desired_width(230.0),
            );

            if response.changed() {
                self.rebuild_rows();
            }

            if !self.query.is_empty() && ui.small_button("Clear").clicked() {
                self.query.clear();
                self.rebuild_rows();
            }

            crate::design::right(ui, |ui| {
                d::caption(
                    ui,
                    format!(
                        "{} results",
                        self.rows
                            .iter()
                            .filter(|r| matches!(r, ListRow::Package(_, _)))
                            .count(),
                    ),
                );
            });
        });

        let failed: Vec<_> = self
            .state
            .sources
            .iter()
            .filter(|s| !s.error.is_empty())
            .filter(|s| self.filter.is_empty() || self.filter == s.name)
            .collect();

        for source in failed {
            ui.collapsing(
                format!("{} — check failed", source_label(&source.name)),
                |ui| {
                    ui.colored_label(p.warning, &source.error);
                },
            );
        }

        d::divider(ui);

        if self.rows.is_empty() {
            ui.add_space(50.0);

            ui.vertical_centered(|ui| {
                ui.label(RichText::new("No matching updates").size(18.0));

                d::caption(ui, "Check sources or change your filters.");
            });

            return;
        }

        let height = if self.prefs.compact { 30.0 } else { 38.0 };

        let mut selection = None;

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;

            ScrollArea::vertical()
                .id_salt("update-list")
                .max_height(nested_scroll_height(ui.clip_rect().height(), 0.75))
                .min_scrolled_height(0.0)
                .auto_shrink([false, false])
                .show_rows(ui, height, self.rows.len(), |ui, range| {
                    for i in range {
                        match self.rows[i] {
                            ListRow::Group(source, count) => {
                                let source = &self.state.sources[source];

                                let (rect, _) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), height),
                                    Sense::hover(),
                                );

                                ui.painter().rect_filled(rect, 0, p.elevated);

                                ui.painter().text(
                                    rect.left_center() + egui::vec2(12.0, 0.0),
                                    Align2::LEFT_CENTER,
                                    format!("{}  ·  {}", source.name, count),
                                    egui::FontId::proportional(12.0),
                                    p.secondary,
                                );
                            }

                            ListRow::Package(source, item) => {
                                let source = &self.state.sources[source];
                                let raw = &source.items[item];

                                let (rect, response) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), height),
                                    Sense::click(),
                                );

                                let active = self
                                    .selected
                                    .as_ref()
                                    .map(|s| s.source == source.name && s.raw == *raw)
                                    .unwrap_or(false);

                                if active || response.hovered() {
                                    ui.painter().rect_filled(rect, 4, p.hover);
                                }

                                let icon_rect = egui::Rect::from_center_size(
                                    egui::pos2(rect.left() + 18.0, rect.center().y),
                                    Vec2::splat(14.0),
                                );

                                d::draw_icon(ui.painter(), icon_rect, Icon::Package, p.muted);

                                let split_at = raw.find(char::is_whitespace);

                                let (name, version) = match split_at {
                                    Some(index) => (&raw[..index], raw[index..].trim()),
                                    None => (raw.as_str(), ""),
                                };

                                let left = egui::Rect::from_min_max(
                                    rect.min + egui::vec2(33.0, 0.0),
                                    egui::pos2(rect.left() + rect.width() * 0.54, rect.bottom()),
                                );

                                let right = egui::Rect::from_min_max(
                                    egui::pos2(rect.left() + rect.width() * 0.55, rect.top()),
                                    rect.max - egui::vec2(10.0, 0.0),
                                );

                                ui.painter().with_clip_rect(left).text(
                                    left.left_center(),
                                    Align2::LEFT_CENTER,
                                    name,
                                    egui::FontId::proportional(13.0),
                                    p.text,
                                );

                                ui.painter().with_clip_rect(right).text(
                                    right.right_center(),
                                    Align2::RIGHT_CENTER,
                                    version,
                                    egui::FontId::monospace(11.0),
                                    p.muted,
                                );

                                ui.painter().line_segment(
                                    [rect.left_bottom(), rect.right_bottom()],
                                    Stroke::new(0.5_f32, p.border),
                                );

                                let response = response
                                    .on_hover_text(raw)
                                    .on_hover_cursor(egui::CursorIcon::PointingHand);

                                if response.clicked() {
                                    selection = Some(Selection {
                                        source: source.name.clone(),
                                        raw: raw.clone(),
                                    });
                                }
                            }
                        }
                    }
                });
        });

        if let Some(selected) = selection {
            self.selected = Some(selected);
        }
    }

    fn details(&mut self, ctx: &egui::Context, p: Palette) {
        if self.page != Page::Updates || self.selected.is_none() {
            return;
        }

        let Some(selection) = self.selected.clone() else {
            return;
        };

        egui::SidePanel::right("package-details")
            .default_width(260.0)
            .min_width(210.0)
            .max_width(350.0)
            .resizable(true)
            .frame(Frame::new().fill(p.surface).inner_margin(Margin::same(14)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Properties").strong());

                    crate::design::right(ui, |ui| {
                        if ui.small_button("×").clicked() {
                            self.selected = None;
                        }
                    });
                });

                d::divider(ui);

                ScrollArea::vertical()
                    .id_salt("package-details-v36")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(10.0);

                        d::icon(ui, Icon::Package, p.muted);

                        ui.label(
                            RichText::new(package_name(&selection.raw))
                                .size(19.0)
                                .strong(),
                        );

                        d::section(ui, "Source");

                        ui.label(&selection.source);

                        d::section(ui, "Update information");

                        ui.label(&selection.raw);

                        d::section(ui, "Actions");

                        if ui.button("Copy package information").clicked() {
                            ui.ctx().copy_text(selection.raw.clone());
                        }

                        if selection.source.contains("Pacman") || selection.source.contains("AUR") {
                            let name = package_name(&selection.raw);

                            if valid_package(name) {
                                ui.hyperlink_to(
                                    "Search Arch packages",
                                    format!("https://archlinux.org/packages/?q={name}"),
                                );

                                ui.hyperlink_to(
                                    "Search AUR",
                                    format!("https://aur.archlinux.org/packages?K={name}"),
                                );
                            }
                        }

                        if selection.source.contains("GitHub") {
                            d::caption(ui, "Release monitoring only. No automatic installation.");
                        }

                        if selection.source.contains("AUR") {
                            d::caption(
                                ui,
                                "Select AUR in the Update system dialog to install these updates.",
                            );
                        }
                    });
            });
    }

    fn automation(&mut self, ui: &mut egui::Ui) {
        d::heading(ui, "Automation", "Manage background updates.");

        d::section(ui, "Update mode");

        let mut paused = crate::desktop::paused();

        if d::switch_row(
            ui,
            "Pause automation",
            "Temporarily suspend new automatic transactions.",
            &mut paused,
        ) {
            crate::desktop::set_paused(paused);
        }

        if crate::desktop::paused() {
            d::status(ui, "Automatic updates paused", d::palette(ui).warning);
        }

        for (mode, title, description) in [
            (
                Mode::Manual,
                "Manual",
                "Install updates only when requested.",
            ),
            (
                Mode::Fixed,
                "Scheduled",
                "Run updates at selected daily times.",
            ),
            (
                Mode::Instant,
                "On detection",
                "Install supported updates when discovered.",
            ),
        ] {
            let selected = self.config.mode == mode;

            if d::setting(ui, title, description, |ui| {
                ui.radio(selected, "").clicked()
            }) {
                self.config.mode = mode;
            }
        }

        d::section(ui, "Schedule");

        if self.config.mode == Mode::Fixed {
            crate::schedule_ui::show(ui, &mut self.config.times);
        }

        d::setting(
            ui,
            "Check interval",
            "Frequency of background source checks.",
            |ui| {
                ui.add(
                    egui::DragValue::new(&mut self.config.interval)
                        .range(1..=1440)
                        .suffix(" min"),
                );
            },
        );

        d::switch_row(
            ui,
            "Automatic transactions",
            "Allow scheduled or detection-triggered updates.",
            &mut self.config.auto_authorized,
        );

        d::section(ui, "Administrator access");

        self.admin
            .show(ui, self.state.busy || self.source_editor.busy());

        d::caption(ui, "AUR manual updates run without a terminal. Scheduled AUR and firmware updates remain disabled.");
    }

    fn sources(&mut self, ui: &mut egui::Ui) {
        let p = d::palette(ui);

        d::heading(
            ui,
            "Sources",
            "Choose where Aurora obtains and installs updates.",
        );

        d::section(ui, "Update sources");

        d::switch_row(
            ui,
            "Arch / CachyOS",
            "All configured Pacman repositories",
            &mut self.config.pacman,
        );

        d::switch_row(
            ui,
            "AUR",
            "Check and install through an AUR helper",
            &mut self.config.aur,
        );

        if self.config.aur {
            d::setting(
                ui,
                "AUR helper",
                "Select the package build backend.",
                |ui| {
                    egui::ComboBox::from_id_salt("selected-aur-helper")
                        .selected_text(match self.config.aur_backend.as_str() {
                            "paru" => "Paru",
                            "yay" => "Yay",
                            _ => "Automatic",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.config.aur_backend,
                                "auto".into(),
                                "Automatic",
                            );

                            ui.add_enabled_ui(exists("paru"), |ui| {
                                ui.selectable_value(
                                    &mut self.config.aur_backend,
                                    "paru".into(),
                                    "Paru",
                                );
                            });

                            ui.add_enabled_ui(exists("yay"), |ui| {
                                ui.selectable_value(
                                    &mut self.config.aur_backend,
                                    "yay".into(),
                                    "Yay",
                                );
                            });
                        });
                },
            );

            match backend::aur_helper_for(&self.config) {
                Some(helper) => {
                    d::status(ui, &format!("{helper} available"), p.success);
                }

                None => {
                    d::status(ui, "AUR helper unavailable", p.warning);
                }
            }

            d::caption(
                ui,
                "AUR is included in manual updates. Build and installation output appears in Activity.",
            );
        }

        d::switch_row(
            ui,
            "Flatpak — user",
            "Per-user application installations",
            &mut self.config.flatpak_user,
        );

        d::switch_row(
            ui,
            "Flatpak — system",
            "System-wide application installations",
            &mut self.config.flatpak_system,
        );

        d::switch_row(
            ui,
            "Snap",
            if exists("snap") {
                "Snap-managed applications"
            } else {
                "Snap is not currently installed"
            },
            &mut self.config.snap,
        );

        ui.add_space(8.0);

        ui.horizontal_wrapped(|ui| {
            if d::action(ui, "Save & check sources", true, !self.source_editor.busy()).clicked() {
                if self.save() {
                    self.send("check");
                }
            }

            if d::action(ui, "Update selected sources", false, !self.state.busy).clicked() {
                self.request_update();
            }
        });

        self.source_editor
            .show(ui, &self.state, self.admin.busy() || self.transfer.busy());

        d::section(ui, "GitHub releases");

        d::caption(
            ui,
            "Watch repositories for new releases. \
             GitHub does not provide a universal installation format.",
        );

        ui.add(
            TextEdit::multiline(&mut self.config.github)
                .desired_rows(4)
                .desired_width(d::remaining(ui))
                .hint_text("owner/repository"),
        );

        d::caption(ui, "One repository per line.");

        self.transfer.settings_ui(
            ui,
            self.state.busy || self.source_editor.busy(),
            self.admin.busy(),
        );

        d::section(ui, "Additional package managers");

        for (title, description, program, args) in [
            (
                "Firmware",
                "Device firmware through fwupd",
                "fwupdmgr",
                &["update"][..],
            ),
            (
                "Python applications",
                "pipx-managed applications",
                "pipx",
                &["upgrade-all"][..],
            ),
            (
                "Rust applications",
                "Cargo-installed binaries",
                "cargo",
                &["install-update", "-a"][..],
            ),
        ] {
            let available = if program == "cargo" {
                exists("cargo-install-update")
            } else {
                exists(program)
            };

            if d::setting(ui, title, description, |ui| {
                d::action(
                    ui,
                    if available {
                        "Open terminal"
                    } else {
                        "Unavailable"
                    },
                    false,
                    available && !self.state.busy && !self.source_editor.busy(),
                )
                .clicked()
            }) {
                self.terminal(program, args);
            }
        }
    }

    fn terminal(&mut self, program: &str, args: &[&str]) {
        self.notice = backend::launch_terminal(program, args)
            .map(|_| "Terminal opened".into())
            .unwrap_or_else(|e| e);
    }

    fn mirrors(&mut self, ui: &mut egui::Ui) {
        d::heading(ui, "Mirrors", "Repository download preferences.");

        d::section(ui, "Automation");

        d::switch_row(
            ui,
            "Refresh mirrors before updating",
            "Rank Arch mirrors before system transactions.",
            &mut self.config.mirror_before,
        );

        d::switch_row(
            ui,
            "CachyOS mirror ranking",
            "Use the native CachyOS mirror utility.",
            &mut self.config.cachy_mirrors,
        );

        d::section(ui, "Mirror selection");

        d::setting(
            ui,
            "Ranking strategy",
            "Choose how mirrors are ordered.",
            |ui| {
                egui::ComboBox::from_id_salt("rank-strategy")
                    .selected_text(match self.config.mirror_sort.as_str() {
                        "rate" => "Download speed",
                        "age" => "Freshness",
                        "score" => "Mirror score",
                        "delay" => "Sync delay",
                        _ => "Custom",
                    })
                    .show_ui(ui, |ui| {
                        for (value, label) in [
                            ("rate", "Download speed"),
                            ("age", "Freshness"),
                            ("score", "Mirror score"),
                            ("delay", "Sync delay"),
                        ] {
                            ui.selectable_value(
                                &mut self.config.mirror_sort,
                                value.to_owned(),
                                label,
                            );
                        }
                    });
            },
        );

        d::setting(
            ui,
            "Candidate mirrors",
            "Number of recent mirrors to evaluate.",
            |ui| {
                ui.add(egui::DragValue::new(&mut self.config.mirror_latest).range(1..=100));
            },
        );

        d::setting(
            ui,
            "Final mirror count",
            "Number of mirrors in the generated list.",
            |ui| {
                ui.add(egui::DragValue::new(&mut self.config.mirror_count).range(1..=100));
            },
        );

        d::setting(
            ui,
            "Maximum mirror age",
            "Exclude mirrors that are too old.",
            |ui| {
                ui.add(
                    egui::DragValue::new(&mut self.config.mirror_age)
                        .range(1..=168)
                        .suffix(" h"),
                );
            },
        );

        self.transfer.countries_ui(ui, &mut self.config.countries);

        d::section(ui, "Run mirror ranking");
        d::caption(ui,"Automatic pre-update ranking skips lists updated within seven days. Manual ranking always runs; a known API timeout preserves an unchanged Arch list.");

        ui.horizontal(|ui| {
            if d::action(ui, "Rank mirrors now", true, !self.state.busy).clicked() {
                self.send("mirrors");
            }

            d::caption(ui, "HTTPS mirrors only");
        });
    }

    fn packages(&mut self, ui: &mut egui::Ui) {
        let p = d::palette(ui);

        d::heading(
            ui,
            "Kernels & drivers",
            "Manage system package installation.",
        );

        ui.horizontal(|ui| {
            for (index, label) in [(0, "Kernels"), (1, "Drivers"), (2, "Installation queue")] {
                if d::chip(ui, label, self.package_tab == index) {
                    self.package_tab = index;
                }
            }
        });

        d::divider(ui);

        if self.package_tab == 2 {
            d::caption(ui, "Packages to install during the next manual upgrade.");

            ui.add(
                TextEdit::multiline(&mut self.config.packages)
                    .hint_text("linux-lts linux-lts-headers mesa")
                    .desired_rows(5)
                    .desired_width(d::remaining(ui)),
            );

            match package_list(&self.config.packages) {
                Ok(packages) => {
                    d::caption(ui, format!("{} queued packages", packages.len()));
                }
                Err(e) => {
                    ui.colored_label(p.danger, e);
                }
            }

            if ui.button("Clear queue").clicked() {
                self.config.packages.clear();
            }

            return;
        }

        ui.horizontal(|ui| {
            d::icon(ui, Icon::Search, p.muted);

            ui.add(
                TextEdit::singleline(&mut self.package_query)
                    .hint_text("Search packages...")
                    .desired_width(260.0),
            );
        });

        let query = self.package_query.to_lowercase();

        let entries = if self.package_tab == 0 {
            &self.state.kernels
        } else {
            &self.state.drivers
        };

        let filtered: Vec<&String> = entries
            .iter()
            .filter(|e| e.to_lowercase().contains(&query))
            .collect();

        let queued = package_list(&self.config.packages).unwrap_or_default();

        let mut add = None;

        let height = if self.prefs.compact { 36.0 } else { 44.0 };

        ScrollArea::vertical()
            .id_salt("system-packages")
            .max_height(nested_scroll_height(ui.clip_rect().height(), 0.70))
            .min_scrolled_height(0.0)
            .show_rows(
            ui,
            height,
            filtered.len(),
            |ui, range| {
                for index in range {
                    let entry = filtered[index];
                    let name = package_name(entry);

                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), height),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            d::icon(
                                ui,
                                if self.package_tab == 0 {
                                    Icon::Cpu
                                } else {
                                    Icon::Package
                                },
                                p.muted,
                            );

                            ui.vertical(|ui| {
                                ui.label(name);

                                d::caption(
                                    ui,
                                    entry
                                        .split_once('|')
                                        .map(|(_, rest)| rest.trim())
                                        .unwrap_or(""),
                                );
                            });

                            crate::design::right(ui, |ui| {
                                let is_queued = queued.iter().any(|q| q == name);

                                if d::action(
                                    ui,
                                    if is_queued { "Queued" } else { "Add" },
                                    false,
                                    !is_queued && valid_package(name),
                                )
                                .clicked()
                                {
                                    add = Some(name.to_owned());
                                }

                                if self.installed.contains(name) {
                                    d::status(ui, "Installed", p.success);
                                }
                            });
                        },
                    );
                }
            },
        );

        if let Some(name) = add {
            let mut packages = queued;

            if !packages.contains(&name) {
                packages.push(name);
            }

            self.config.packages = packages.join(" ");

            self.notice = "Package added to installation queue".into();
        }

        d::caption(ui, "Existing kernels are never removed automatically.");
    }

    fn device(&mut self, ui: &mut egui::Ui) {
        d::heading(ui, "Device", "Hardware and system information.");

        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.device_query)
                    .desired_width(240.0)
                    .hint_text("Search system information..."),
            );

            if ui.button("Copy report").clicked() {
                ui.ctx().copy_text(self.state.hardware.clone());
            }
        });

        let query = self.device_query.to_lowercase();

        let mut title = String::new();
        let mut lines = Vec::new();

        let render = |ui: &mut egui::Ui, title: &str, lines: &[&str]| {
            if lines.is_empty() {
                return;
            }

            d::section(ui, title);

            for line in lines {
                if let Some((key, value)) = line.split_once(':') {
                    if !key.trim().is_empty() && !value.trim().is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(key.trim()).color(d::palette(ui).secondary));

                            ui.label(value.trim());
                        });

                        continue;
                    }
                }

                ui.monospace(*line);
            }
        };

        for line in self.state.hardware.lines() {
            if line.starts_with("===") {
                render(ui, &title, &lines);
                lines.clear();

                title = line.trim_matches('=').trim().to_owned();
            } else if !line.trim().is_empty()
                && (query.is_empty()
                    || line.to_lowercase().contains(&query)
                    || title.to_lowercase().contains(&query))
            {
                lines.push(line);
            }
        }

        render(ui, &title, &lines);
    }

    fn activity(&mut self, ui: &mut egui::Ui) {
        let p = d::palette(ui);

        d::heading(ui, "Activity", "Current operations and recent results.");
        d::panel(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(if self.state.busy && !self.state.active_action.is_empty() {
                        crate::activity::label(&self.state.active_action)
                    } else if self.state.busy {
                        "Checking sources"
                    } else {
                        "Aurora is ready"
                    })
                    .strong(),
                );
                d::caption(ui, crate::lifetime::status());
            });
            if self.state.busy {
                self.transfer.compact_ui(ui, &self.state);
                self.transfer.activity_ui(ui, &self.state);
            } else {
                d::caption(ui, "No operation is running");
            }
        });
        d::section(ui, "Recent activity");
        if self.state.history.is_empty() {
            if !self.state.busy && !self.state.last_result.is_empty() {
                d::panel(ui, |ui| {
                    ui.label("Previous operation");
                    ui.label(crate::activity::summary(
                        &self.state.result_kind,
                        &self.state.last_result,
                    ));
                });
            } else {
                d::caption(ui, "No recorded operations yet");
            }
        } else {
            for entry in self.state.history.iter().take(1) {
                d::panel(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(crate::activity::label(&entry.action)).strong());
                        let color = match entry.kind.as_str() {
                            "success" => p.success,
                            "warning" | "partial" => p.warning,
                            _ => p.danger,
                        };
                        ui.colored_label(color, &entry.summary);
                    });
                    if let Some(t) = chrono::DateTime::from_timestamp(entry.attempt, 0) {
                        d::caption(
                            ui,
                            t.with_timezone(&chrono::Local)
                                .format("%d %b %H:%M")
                                .to_string(),
                        );
                    }
                    if !entry.warning.is_empty() {
                        d::caption(ui, &entry.warning);
                    }
                });
            }
            if self.state.history.len() > 1 {
                ui.collapsing("Older operations", |ui| {
                    for entry in self.state.history.iter().skip(1) {
                        ui.label(format!(
                            "{} — {}",
                            crate::activity::label(&entry.action),
                            entry.summary
                        ));
                    }
                });
            }
        }
        if !self.state.busy {
            if let Some(memo) = self.state.aur_failure.as_ref() {
                d::panel(ui, |ui| {
                    ui.label(RichText::new("AUR retry protection").strong());
                    d::caption(ui,format!("{} target(s): {}. Identical failed plans are paused; resolve the cause before allowing one retry.",memo.targets.len(),memo.category));
                    if crate::activity::retry_granted(memo.attempt) {
                        d::caption(ui, "One retry permitted for up to 10 minutes");
                    } else if d::action(
                        ui,
                        "Allow one retry",
                        false,
                        crate::desktop::operation_available(),
                    )
                    .clicked()
                    {
                        if let Err(e) = crate::activity::grant_retry(memo) {
                            self.notice = e.to_string();
                        }
                    }
                });
            }
        }
        ui.collapsing("Advanced diagnostics", |ui| {
            backend::resource::activity_ui(ui, &self.state);
            if !self.state.busy {
                self.transaction_result(ui, p, true);
                if !self.state.last_result.is_empty() {
                    ui.collapsing("Last result details", |ui| {
                        ui.label(&self.state.last_result);
                    });
                }
            }
            if ui.button("Measure GUI memory").clicked() {
                self.runtime_sample = crate::runtime::own_memory();
            }
            if !self.runtime_sample.is_empty() {
                d::caption(ui, &self.runtime_sample);
            }
        });
        d::section(ui, "Transaction log");

        ui.horizontal(|ui| {
            d::icon(ui, Icon::Search, p.muted);

            ui.add(
                TextEdit::singleline(&mut self.log_query)
                    .hint_text("Filter log...")
                    .desired_width(230.0),
            );

            if ui.button("Copy log").clicked() {
                ui.ctx().copy_text(self.log.clone());
            }

            if ui.button("Open folder").clicked() {
                let directory = directory();

                match Command::new("xdg-open").arg(directory).spawn() {
                    Ok(mut child) => {
                        thread::spawn(move || {
                            let _ = child.wait();
                        });
                    }
                    Err(e) => {
                        self.notice = e.to_string();
                    }
                }
            }
        });

        d::divider(ui);

        let query = self.log_query.to_lowercase();

        let lines: Vec<&str> = self
            .log
            .lines()
            .filter(|line| query.is_empty() || line.to_lowercase().contains(&query))
            .collect();

        if lines.is_empty() {
            d::caption(ui, "No matching transaction output.");
            return;
        }

        Frame::new()
            .fill(p.sidebar)
            .corner_radius(6)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.spacing_mut().interact_size.y = 18.0;

                ScrollArea::both()
                    .id_salt("transaction-log")
                    .max_height(nested_scroll_height(ui.clip_rect().height(), 0.65))
                    .min_scrolled_height(0.0)
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show_rows(ui, 18.0, lines.len(), |ui, range| {
                        for index in range {
                            let line = lines[index];

                            let color = if line.contains("[ERROR]") {
                                p.danger
                            } else if line.contains("[OK]") {
                                p.success
                            } else {
                                p.secondary
                            };

                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{:>4}", index + 1))
                                        .monospace()
                                        .size(11.0)
                                        .color(p.muted),
                                );

                                ui.add(
                                    egui::Label::new(RichText::new(line).monospace().size(12.0).color(color))
                                        .wrap_mode(egui::TextWrapMode::Extend),
                                );
                            });
                        }
                    });
            });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        d::heading(ui, "Settings", "Personalize Aurora.");
        d::section(ui, "Administrator session");
        ui.label(crate::lifetime::status());
        d::caption(ui, "Manual update authorization lasts until Quit. AUR builds share the sudo trust model. Repository and security settings retain their own authorization.");
        if d::action(
            ui,
            "Authorize session",
            false,
            !self.state.busy
                && !matches!(
                    crate::lifetime::status(),
                    "Authorizing" | "Authorized" | "Authorized — transaction running"
                ),
        )
        .clicked()
        {
            self.notice = request("auth")
                .map(|_| "Authorization requested".into())
                .unwrap_or_else(|e| e.to_string());
        }
        if d::action(
            ui,
            "End authorization session",
            false,
            !self.state.busy && crate::lifetime::status() == "Authorized",
        )
        .clicked()
        {
            self.notice = request("auth-close")
                .map(|_| "Session closure requested".into())
                .unwrap_or_else(|e| e.to_string());
        }

        backend::resource::settings_ui(ui);

        d::section(ui, "Appearance");

        d::setting(
            ui,
            "Color theme",
            "Choose a neutral light or dark interface.",
            |ui| {
                if d::chip(ui, "Light", self.prefs.theme == Theme::Light) {
                    self.prefs.theme = Theme::Light;
                }

                if d::chip(ui, "Dark", self.prefs.theme == Theme::Dark) {
                    self.prefs.theme = Theme::Dark;
                }
            },
        );

        d::setting(
            ui,
            "Accent color",
            "Color used for primary actions and selection.",
            |ui| {
                for (index, (name, color)) in d::ACCENTS.iter().enumerate().rev() {
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::splat(23.0), Sense::click());

                    ui.painter().circle_filled(rect.center(), 8.0, *color);

                    if self.prefs.accent == index {
                        ui.painter().circle_stroke(
                            rect.center(),
                            11.0,
                            Stroke::new(1.5_f32, d::palette(ui).text),
                        );
                    }

                    if response.on_hover_text(*name).clicked() {
                        self.prefs.accent = index;
                    }
                }
            },
        );

        d::switch_row(
            ui,
            "High contrast",
            "Increase separation between surfaces and text.",
            &mut self.prefs.contrast,
        );

        d::switch_row(
            ui,
            "Compact density",
            "Display more navigation and package rows.",
            &mut self.prefs.compact,
        );

        d::switch_row(
            ui,
            "Show sidebar",
            "Keep primary navigation visible.",
            &mut self.prefs.sidebar,
        );

        if ui.button("Reset appearance").clicked() {
            self.prefs = Preferences::default();
        }

        d::section(ui, "Administrator access");

        self.admin
            .show(ui, self.state.busy || self.source_editor.busy());

        d::section(ui, "Keyboard shortcuts");

        for (name, key) in [
            ("Command menu", "Ctrl + K"),
            ("Save settings", "Ctrl + S"),
            ("Check for updates", "Ctrl + R"),
            ("Toggle sidebar", "Ctrl + B"),
            ("Toggle fullscreen", "F11"),
            ("Close dialog", "Esc"),
        ] {
            d::setting(ui, name, "", |ui| {
                ui.label(RichText::new(key).monospace());
            });
        }

        d::section(ui, "About");

        ui.horizontal(|ui| {
            d::icon(ui, Icon::Logo, d::palette(ui).text);

            ui.label(RichText::new("Aurora Update").size(16.0).strong());
        });

        d::caption(
            ui,
            format!("Version {} · Rust / egui", env!("CARGO_PKG_VERSION"),),
        );

        ui.hyperlink_to(
            "Design reference",
            "https://linear.app/now/how-we-redesigned-the-linear-ui",
        );
    }

    fn command_menu(&mut self, ctx: &egui::Context) {
        if !self.command_open {
            return;
        }

        let mut open = true;
        let mut navigate = None;
        let mut action = None;

        egui::Window::new("Command menu")
            .vscroll(true)
            .id(egui::Id::new("command-palette"))
            .anchor(Align2::CENTER_TOP, [0.0, 90.0])
            .default_width(440.0)
            .resizable(false)
            .collapsible(false)
            .open(&mut open)
            .show(ctx, |ui| {
                let response = ui.add(
                    TextEdit::singleline(&mut self.command_query)
                        .desired_width(d::remaining(ui))
                        .hint_text("Search pages and commands..."),
                );

                if self.command_focus {
                    response.request_focus();
                    self.command_focus = false;
                }

                d::divider(ui);

                let query = self.command_query.to_lowercase();

                d::caption(ui, "Navigation");

                for page in PAGES {
                    if !page.name().to_lowercase().contains(&query) {
                        continue;
                    }

                    if d::nav(ui, page.icon(), page.name(), false, None) {
                        navigate = Some(page);
                    }
                }

                d::caption(ui, "Actions");

                for (name, icon, key) in [
                    ("Check for updates", Icon::Refresh, "check"),
                    ("Update system", Icon::Package, "update"),
                    ("Rank mirrors", Icon::Globe, "mirrors"),
                    ("Save settings", Icon::Check, "save"),
                    ("Toggle sidebar", Icon::Menu, "sidebar"),
                ] {
                    if name.to_lowercase().contains(&query) {
                        if d::nav(ui, icon, name, false, None) {
                            action = Some(key);
                        }
                    }
                }
            });

        if !open {
            self.command_open = false;
        }

        if let Some(page) = navigate {
            self.go(page);
            self.command_open = false;
        }

        if let Some(action) = action {
            self.command_open = false;

            match action {
                "save" => {
                    self.save();
                }

                "sidebar" => {
                    self.prefs.sidebar = !self.prefs.sidebar;
                }

                "update" => self.request_update(),

                _ => self.send(action),
            }
        }
    }

    fn confirmation(&mut self, ctx: &egui::Context) {
        if !self.confirm_open {
            return;
        }

        let mut open = true;
        let mut accepted = false;
        let mut cancelled = false;

        egui::Window::new("Update system")
            .vscroll(true)
            .id(egui::Id::new("aurora-source-confirmation-v2"))
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(460.0)
            .resizable(false)
            .collapsible(false)
            .open(&mut open)
            .show(ctx, |ui| {
                let p = d::palette(ui);

                ui.set_max_width(d::remaining(ui).min(490.0));

                ui.label(RichText::new("Choose update sources").size(18.0).strong());

                d::caption(ui, "Select which package managers to run.");

                d::divider(ui);

                let aur_count = self
                    .state
                    .sources
                    .iter()
                    .find(|s| s.name == "AUR")
                    .filter(|s| s.error.is_empty())
                    .map(|s| s.items.len())
                    .unwrap_or(0);

                let aur_name = backend::aur_helper_for(&self.update_plan).unwrap_or("Unavailable");

                d::switch_row(
                    ui,
                    "Arch / CachyOS",
                    "Full Pacman system upgrade",
                    &mut self.update_plan.pacman,
                );

                d::switch_row(
                    ui,
                    "AUR",
                    &format!("{aur_name} · {aur_count} detected updates"),
                    &mut self.update_plan.aur,
                );

                d::switch_row(
                    ui,
                    "Flatpak — user",
                    "Applications for your account",
                    &mut self.update_plan.flatpak_user,
                );

                d::switch_row(
                    ui,
                    "Flatpak — system",
                    "System-wide applications",
                    &mut self.update_plan.flatpak_system,
                );

                if exists("snap") || self.update_plan.snap {
                    d::switch_row(
                        ui,
                        "Snap",
                        "Snap-managed applications",
                        &mut self.update_plan.snap,
                    );
                }

                if self.update_plan.pacman {
                    d::switch_row(
                        ui,
                        "Refresh mirrors first",
                        "",
                        &mut self.update_plan.mirror_before,
                    );
                }

                let selected = [
                    self.update_plan.pacman,
                    self.update_plan.aur,
                    self.update_plan.flatpak_user,
                    self.update_plan.flatpak_system,
                    self.update_plan.snap,
                ]
                .into_iter()
                .filter(|value| *value)
                .count();

                let aur_available =
                    !self.update_plan.aur || backend::aur_helper_for(&self.update_plan).is_some();

                if !aur_available {
                    ui.colored_label(p.warning, "Install or select an available AUR helper.");
                }

                if self.update_plan.aur {
                    d::caption(
                        ui,
                        "AUR packages are built automatically without a terminal. Review changed PKGBUILDs before confirming.",
                    );
                }

                if self.update_plan.aur && !self.update_plan.pacman {
                    ui.colored_label(
                        p.warning,
                        "AUR-only updates require current \
                         system packages.",
                    );
                }

                if self.update_plan.pacman {
                    if let Ok(packages) = package_list(&self.update_plan.packages) {
                        if !packages.is_empty() {
                            d::caption(
                                ui,
                                format!("{} additional packages queued", packages.len(),),
                            );
                        }
                    }
                }

                ui.horizontal_wrapped(|ui| {
                    ui.hyperlink_to("Arch news", "https://archlinux.org/news/");

                    ui.hyperlink_to("CachyOS news", "https://cachyos.org/blog/");
                });

                ui.checkbox(
                    &mut self.confirmed,
                    "I reviewed the updates, relevant news and AUR build scripts",
                );

                d::caption(
                    ui,
                    "Confirmed source selections become \
                     your saved update preferences.",
                );

                d::divider(ui);

                ui.horizontal(|ui| {
                    d::caption(ui, format!("{selected} selected"));

                    d::right(ui, |ui| {
                        accepted = d::action(
                            ui,
                            "Start update",
                            true,
                            self.confirmed
                                && selected > 0
                                && aur_available
                                && !self.state.busy
                                && !self.admin.busy()
                                && !self.source_editor.busy(),
                        )
                        .clicked();

                        cancelled = ui.button("Cancel").clicked();
                    });
                });
            });

        if !open || cancelled {
            self.confirm_open = false;
            self.confirmed = false;
        }

        if accepted {
            self.confirm_open = false;
            self.config = self.update_plan.clone();
            self.send("update");
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::K)) {
            self.open_commands();
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::S)) {
            self.save();
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::R)) {
            self.send("check");
        }

        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::CTRL, egui::Key::B)) {
            self.prefs.sidebar = !self.prefs.sidebar;
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.command_open = false;
            self.confirm_open = false;
        }
    }
}

impl eframe::App for Aurora {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.sync();
        if self.state.busy && self.notice == "Operation submitted" {
            self.notice.clear();
        }

        if let Some(page) = crate::desktop::take_navigation() {
            if let Some(page) = PAGES
                .iter()
                .copied()
                .find(|candidate| candidate.name() == page)
            {
                self.go(page);
            }

            crate::desktop::focus_window(ctx);
        }

        if self.admin.busy() || self.transfer.busy() || self.source_editor.busy() {
            if ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        } else if crate::desktop::exit_requested() || crate::desktop::take_close() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        self.shortcuts(ctx);

        if self.theme_applied != self.prefs {
            d::apply(ctx, &self.prefs);

            self.theme_applied = self.prefs.clone();

            if let Err(e) = write("appearance.json", &self.prefs) {
                self.notice = e.to_string();
            }
        }

        let p = Palette::new(&self.prefs);

        crate::desktop::titlebar(
            ctx,
            p,
            self.state.busy,
            self.admin.busy() || self.transfer.busy() || self.source_editor.busy(),
        );

        self.sidebar(ctx, p);
        self.header(ctx, p);
        self.footer(ctx, p);
        self.transaction_result_panel(ctx, p);
        self.details(ctx, p);

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.surface).inner_margin(Margin::same(14)))
            .show(ctx, |ui| {
                let page = self.page;
                let width = d::remaining(ui);
                let limit = if matches!(page, Page::Updates | Page::Packages | Page::Activity) {
                    width
                } else {
                    width.min(1000.0)
                };

                page_scroll(page).show(ui, |ui| {
                    let page_width = (d::remaining(ui).min(limit) - 8.0).max(1.0);
                    ui.set_max_width(page_width);
                    ui.set_min_width(page_width);

                    match page {
                        Page::Overview => self.overview(ui),
                        Page::Updates => self.updates(ui),
                        Page::Automation => self.automation(ui),
                        Page::Activity => self.activity(ui),
                        Page::Sources => self.sources(ui),
                        Page::Mirrors => self.mirrors(ui),
                        Page::Packages => self.packages(ui),
                        Page::Device => self.device(ui),
                        Page::Settings => self.settings(ui),
                    }
                });
            });

        crate::desktop::resize_handles(ctx);

        self.command_menu(ctx);
        self.confirmation(ctx);

        if self.admin.busy() || self.transfer.busy() || self.source_editor.busy() {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if self.state.busy {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if matches!(self.page, Page::Settings | Page::Activity) {
            // Authorization status can expire without a state.json update.
            ctx.request_repaint_after(Duration::from_secs(5));
        }
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    init()?;

    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file("gui.lock"))?;

    if FileExt::try_lock_exclusive(&lock).is_err() {
        return Ok(());
    }

    if crate::desktop::exit_requested() {
        if crate::desktop::instance_running("daemon.lock") {
            return Ok(());
        }
        let _ = std::fs::remove_file(file("tray-exit"));
    }
    let _ = std::fs::remove_file(file("tray-close"));

    if !matches!(
        crate::lifetime::status(),
        "Authorized" | "Authorized — transaction running" | "Authorizing"
    ) {
        let _ = request("auth");
    }

    if let Ok(mut child) = Command::new("systemctl")
        .args(["--user", "start", "aurora-updater.service"])
        .spawn()
    {
        thread::spawn(move || {
            let _ = child.wait();
        });
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_decorations(false)
            .with_resizable(true)
            .with_app_id("aurora-updater")
            .with_icon(crate::desktop::window_icon())
            .with_inner_size([1140.0, 760.0])
            .with_min_inner_size([880.0, 580.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Aurora Update",
        options,
        Box::new(|cc| Ok(Box::new(Aurora::new(cc)))),
    )
    .map_err(|e| std::io::Error::other(e.to_string()))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names() {
        assert_eq!(
            package_name("linux-cachyos 7.3.7 -> 7.3.8"),
            "linux-cachyos"
        );
    }

    #[test]
    fn empty_time() {
        assert_eq!(display_time(""), "Not yet");
    }

    #[test]
    fn github_not_counted_as_pending_install() {
        let state = State {
            sources: vec![
                Source {
                    name: "GitHub releases".into(),
                    items: vec!["example/project — v1.0".into()],
                    ..Default::default()
                },
                Source {
                    name: "AUR".into(),
                    items: vec!["package 1 -> 2".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(available_count(&state), 1);
    }

    #[test]
    fn unavailable_sources_not_counted() {
        let state = State {
            sources: vec![Source {
                name: "System".into(),
                items: vec!["package 1 -> 2".into()],
                error: "Network error".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        assert_eq!(available_count(&state), 0);
    }

    #[test]
    fn appearance_defaults() {
        let prefs = Preferences::default();

        assert_eq!(prefs.theme, Theme::Dark);
        assert!(prefs.compact);
        assert!(prefs.sidebar);
    }

    #[test]
    fn invalid_accent_has_fallback() {
        let prefs = Preferences {
            accent: usize::MAX,
            ..Default::default()
        };

        assert_eq!(Palette::new(&prefs).accent, d::ACCENTS[0].1,);
    }
}

#[cfg(test)]
mod scroll_regression {
    use super::*;

    #[test]
    fn v36_nested_height_is_bounded_even_in_small_windows() {
        for height in [1.0, 40.0, 180.0, 580.0, 1600.0] {
            for ratio in [0.65, 0.70, 0.75] {
                let actual = nested_scroll_height(height, ratio);
                assert!(actual > 0.0 && actual <= height && actual <= 720.0);
            }
        }
        assert_eq!(nested_scroll_height(600.0, 0.75), 450.0);
    }

    #[test]
    fn v36_all_pages_allow_content_to_exceed_viewport() {
        for page in PAGES {
            let ctx = egui::Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(880.0, 580.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let area = page_scroll(page).show(ui, |ui| {
                        for i in 0..100 {
                            ui.label(format!("Diagnostic row {i}"));
                        }
                    });
                    assert!(
                        area.content_size.y > area.inner_rect.height(),
                        "{} must have scrollable overflow",
                        page.name()
                    );
                });
            });
        }
    }

    #[test]
    fn v36_virtual_list_keeps_a_finite_row_budget() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(880.0, 580.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                page_scroll(Page::Updates).show(ui, |ui| {
                    ScrollArea::vertical()
                        .id_salt("test-virtual-list")
                        .max_height(nested_scroll_height(ui.clip_rect().height(), 0.75))
                        .min_scrolled_height(0.0)
                        .show_rows(ui, 30.0, 100_000, |ui, range| {
                            assert!(range.len() < 100);
                            for i in range {
                                ui.label(format!("Package {i}"));
                            }
                        });
                });
            });
        });
    }
}
