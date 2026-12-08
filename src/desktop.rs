use crate::{design as d, model::*};

use eframe::egui::{
    self, Align2, Color32, CursorIcon, Frame, Margin, Rect, ResizeDirection, Sense, Stroke,
    StrokeKind, Ui, Vec2, ViewportCommand,
};

use fs2::FileExt;

use std::{
    fs::{self, OpenOptions},
    process::Command,
    thread,
    time::{Duration, SystemTime},
};

// ========================================
// DESKTOP COMMANDS
// ========================================

pub fn paused() -> bool {
    file("automation-paused").exists()
}

pub fn exit_requested() -> bool {
    file("tray-exit").exists()
}

pub fn automation_allowed() -> bool {
    !paused() && !exit_requested()
}

pub fn set_paused(value: bool) {
    if value {
        if let Err(e) = fs::write(file("automation-paused"), []) {
            eprintln!("Cannot pause automation: {e}");
        }
    } else {
        let _ = fs::remove_file(file("automation-paused"));
    }
}

pub fn request_exit() {
    if let Err(e) = fs::write(file("tray-exit"), []) {
        eprintln!("Cannot request exit: {e}");
    } else {
        println!("Aurora: Quit requested");
        let _ = fs::write(file("tray-close"), []);
        request_quick_close();
    }
}

// Fail closed if a lock cannot be inspected. Never unlink a held lock file.
pub fn instance_running(name: &str) -> bool {
    lock_is_held(&file(name))
}

fn lock_is_held(path: &std::path::Path) -> bool {
    match OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
    {
        Ok(lock) => FileExt::try_lock_exclusive(&lock).is_err(),
        Err(_) => true,
    }
}

pub fn quick_close_requested() -> bool {
    file("tray-panel-close").exists()
}
pub fn request_quick_close() {
    let _ = fs::write(file("tray-panel-close"), []);
}

pub fn operation_available() -> bool {
    !exit_requested()
        && !read::<State>("state.json").busy
        && !file("request-update").exists()
        && !file("request-mirrors").exists()
        && !instance_running("manual.lock")
        && !instance_running("operation.lock")
        && !std::path::Path::new("/var/lib/pacman/db.lck").exists()
}

pub fn commands_pending() -> bool {
    file("tray-navigation.json").exists() || file("tray-close").exists() || exit_requested()
}

pub fn take_navigation() -> Option<String> {
    let source = file("tray-navigation.json");
    let destination = file("tray-navigation.reading");

    fs::rename(source, &destination).ok()?;

    let result = fs::read(&destination)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());

    let _ = fs::remove_file(destination);

    result
}

pub fn take_close() -> bool {
    fs::remove_file(file("tray-close")).is_ok()
}

pub fn open_page(page: &str) {
    if exit_requested() {
        return;
    }
    if let Err(e) = write("tray-navigation.json", &page) {
        eprintln!("Navigation request failed: {e}");
        return;
    }

    let Ok(executable) = std::env::current_exe() else {
        return;
    };

    match Command::new(executable).arg("gui").spawn() {
        Ok(mut child) => {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => {
            eprintln!("Cannot open Aurora: {e}");
        }
    }
}

pub fn focus_window(ctx: &egui::Context) {
    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(ViewportCommand::Focus);
    ctx.request_repaint();
}

fn exit_can_signal(requested: bool, busy: bool, queued: bool, pacman_locked: bool) -> bool {
    requested && !busy && !queued && !pacman_locked
}

// Must be called while holding operation.lock.
pub fn exit_if_idle(state: &State) -> bool {
    if !exit_can_signal(
        exit_requested(),
        state.busy,
        file("request-update").exists() || file("request-mirrors").exists(),
        std::path::Path::new("/var/lib/pacman/db.lck").exists(),
    ) {
        return false;
    }

    // A manual worker may already be waiting for operation.lock.
    // Never block on this lock while holding operation.lock.
    let Ok(manual) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(file("manual.lock"))
    else {
        return false;
    };

    if FileExt::try_lock_exclusive(&manual).is_err() {
        return false;
    }

    // Retain the exit marker until all desktop processes acknowledge by releasing their locks.
    let gui_running = instance_running("gui.lock");
    let panel_running = instance_running("tray-panel.lock");
    if gui_running {
        if let Err(e) = fs::write(file("tray-close"), []) {
            eprintln!("Cannot close GUI: {e}");
            return false;
        }
    }
    if panel_running {
        request_quick_close();
    }
    if gui_running || panel_running {
        return false;
    }
    // Leave the exit marker in place until an explicit new session starts.
    let _ = fs::remove_file(file("request-check"));
    let _ = fs::remove_file(file("tray-navigation.json"));

    println!("Aurora: graceful exit requested");

    true
}

// ========================================
// PROCEDURAL APPLICATION ICON
// ========================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    Normal,
    Updates,
    Busy,
    Warning,
    Paused,
}

impl Mark {
    fn color(self) -> [u8; 3] {
        match self {
            Self::Normal => [128, 132, 145],
            Self::Updates => [119, 111, 230],
            Self::Busy => [85, 162, 240],
            Self::Warning => [235, 173, 83],
            Self::Paused => [154, 154, 166],
        }
    }
}

fn icon_rgba(size: u32, mark: Mark) -> Vec<u8> {
    let mut result = Vec::with_capacity((size * size * 4) as usize);

    let accent = mark.color();

    // Supersampling produces smooth icons at small tray sizes.
    const SAMPLES: u32 = 3;

    for y in 0..size {
        for x in 0..size {
            let mut rgb = [0u32; 3];
            let mut alpha = 0u32;

            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / size as f32 * 24.0;

                    let py = (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / size as f32 * 24.0;

                    let radius = ((px - 11.0).powi(2) + (py - 11.0).powi(2)).sqrt();

                    let dot = ((px - 19.0).powi(2) + (py - 19.0).powi(2)).sqrt();

                    let diagonal = px + py;

                    let ring = radius >= 7.2 && radius <= 9.0;

                    let stripes = radius < 6.7
                        && ((diagonal - 17.0).abs() < 0.95
                            || (diagonal - 22.0).abs() < 0.95
                            || (diagonal - 27.0).abs() < 0.95);

                    let color = if dot < 3.8 {
                        if dot < 2.8 {
                            Some(accent)
                        } else {
                            None
                        }
                    } else if ring || stripes {
                        Some([185, 184, 197])
                    } else {
                        None
                    };

                    if let Some(color) = color {
                        alpha += 1;

                        for channel in 0..3 {
                            rgb[channel] += color[channel] as u32;
                        }
                    }
                }
            }

            if alpha == 0 {
                result.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                result.extend_from_slice(&[
                    (rgb[0] / alpha) as u8,
                    (rgb[1] / alpha) as u8,
                    (rgb[2] / alpha) as u8,
                    (alpha * 255 / (SAMPLES * SAMPLES)) as u8,
                ]);
            }
        }
    }

    result
}

pub fn window_icon() -> egui::IconData {
    egui::IconData {
        rgba: icon_rgba(64, Mark::Updates),
        width: 64,
        height: 64,
    }
}

fn tray_icon(size: u32, mark: Mark) -> ksni::Icon {
    let mut data = icon_rgba(size, mark);

    for pixel in data.chunks_exact_mut(4) {
        // RGBA -> ARGB32 network byte order.
        pixel.rotate_right(1);
    }

    ksni::Icon {
        width: size as i32,
        height: size as i32,
        data,
    }
}

// ========================================
// TRAY STATE
// ========================================

#[derive(Clone, Debug, PartialEq, Eq)]
struct AuroraTray {
    busy: bool,
    updates: usize,
    errors: usize,
    checked: bool,
    paused: bool,
    exiting: bool,
    phase: String,
}

impl AuroraTray {
    fn from_state(state: &State) -> Self {
        Self {
            busy: state.busy,
            updates: state
                .sources
                .iter()
                .filter(|s| s.error.is_empty() && !s.name.to_lowercase().contains("github"))
                .map(|s| s.items.len())
                .sum(),

            errors: state.sources.iter().filter(|s| !s.error.is_empty()).count(),

            checked: !state.checked_at.is_empty(),
            paused: paused(),
            exiting: exit_requested(),
            phase: crate::transfer::Progress::label_for(state),
        }
    }

    fn mark(&self) -> Mark {
        if self.busy || self.exiting {
            Mark::Busy
        } else if self.errors > 0 {
            Mark::Warning
        } else if self.paused {
            Mark::Paused
        } else if self.updates > 0 {
            Mark::Updates
        } else {
            Mark::Normal
        }
    }

    fn description(&self) -> String {
        if self.exiting {
            "Waiting for safe exit".into()
        } else if self.busy {
            self.phase.clone()
        } else if !self.checked {
            "Waiting for first check".into()
        } else if self.errors > 0 {
            format!("{} updates · {} source errors", self.updates, self.errors,)
        } else if self.updates > 0 {
            format!("{} updates available", self.updates)
        } else {
            "System is up to date".into()
        }
    }
}

fn menu_item(
    label: &str,
    icon: &str,
    enabled: bool,
    action: impl Fn(&mut AuroraTray) + Send + 'static,
) -> ksni::MenuItem<AuroraTray> {
    ksni::menu::StandardItem {
        label: label.to_owned(),
        icon_name: icon.to_owned(),
        enabled,
        activate: Box::new(action),
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for AuroraTray {
    fn id(&self) -> String {
        "aurora-updater".into()
    }

    fn title(&self) -> String {
        "Aurora Update".into()
    }

    fn activate(&mut self, x: i32, y: i32) {
        if !self.exiting {
            crate::quick::launch(Some((x, y)));
        }
    }

    fn secondary_activate(&mut self, _: i32, _: i32) {
        if !self.exiting {
            open_page("Overview");
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [22, 32, 48, 64]
            .into_iter()
            .map(|size| tray_icon(size, self.mark()))
            .collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let mut description = self.description();

        if self.paused {
            description.push_str("\nAutomatic updates paused");
        }

        ksni::ToolTip {
            title: "Aurora Update".into(),
            description,
            icon_pixmap: vec![tray_icon(32, self.mark())],
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::MenuItem::Separator;

        let allowed = !self.exiting;

        vec![
            menu_item(&self.description(), "system-software-update", false, |_| {}),
            Separator,
            menu_item("Open Aurora", "window-new", allowed, |_| {
                open_page("Overview")
            }),
            menu_item("Quick panel", "view-list-details", allowed, |_| {
                crate::quick::launch(None)
            }),
            menu_item(
                "Check for updates",
                "view-refresh",
                !self.busy && allowed,
                |_| {
                    if operation_available() {
                        let _ = request("check");
                    }
                },
            ),
            menu_item("Review updates", "system-software-update", allowed, |_| {
                open_page("Updates")
            }),
            menu_item("Activity", "view-history", allowed, |_| {
                open_page("Activity")
            }),
            Separator,
            menu_item("Settings", "preferences-system", allowed, |_| {
                open_page("Settings")
            }),
            menu_item(
                if self.paused {
                    "Resume automatic updates"
                } else {
                    "Pause automatic updates"
                },
                if self.paused {
                    "media-playback-start"
                } else {
                    "media-playback-pause"
                },
                allowed,
                |tray| {
                    set_paused(!paused());
                    tray.paused = paused();
                },
            ),
            Separator,
            menu_item(
                if self.exiting {
                    "Waiting for safe exit..."
                } else if self.busy {
                    "Exit after current operation"
                } else {
                    "Exit Aurora"
                },
                "application-exit",
                allowed,
                |tray| {
                    request_exit();
                    tray.exiting = exit_requested();
                },
            ),
        ]
    }
}

fn state_signature() -> Option<(SystemTime, u64)> {
    let metadata = fs::metadata(file("state.json")).ok()?;

    Some((metadata.modified().ok()?, metadata.len()))
}

pub fn start_tray() {
    thread::spawn(|| {
        use ksni::TrayMethods;

        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(e) => {
                eprintln!("Tray runtime: {e}");
                return;
            }
        };

        runtime.block_on(async {
            let mut wake = crate::runtime::Wake::new();
            loop {
                let mut state: State = read("state.json");
                let mut signature = state_signature();
                let mut previous = AuroraTray::from_state(&state);

                match previous.clone().spawn().await {
                    Ok(handle) => loop {
                        wake = match tokio::task::spawn_blocking(move || {
                            wake.wait(
                                Duration::from_secs(10),
                                &[
                                    "state.json",
                                    "transaction-progress.json",
                                    "automation-paused",
                                    "tray-exit",
                                ],
                            );
                            wake
                        })
                        .await
                        {
                            Ok(w) => w,
                            Err(_) => crate::runtime::Wake::new(),
                        };
                        tokio::time::sleep(Duration::from_millis(250)).await;

                        let current = state_signature();

                        let changed = current != signature;
                        if changed {
                            state = read("state.json");
                            signature = current;
                        }
                        if !changed
                            && !state.busy
                            && previous.paused == paused()
                            && previous.exiting == exit_requested()
                        {
                            continue;
                        }
                        let next = AuroraTray::from_state(&state);

                        if next != previous {
                            previous = next.clone();

                            let _ = handle
                                .update(move |tray| {
                                    *tray = next;
                                })
                                .await;
                        }
                    },

                    Err(e) => {
                        eprintln!("Tray unavailable: {e}");

                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            }
        });
    });
}

// ========================================
// CUSTOM WINDOW CHROME
// ========================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Fullscreen,
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn window_control(ui: &mut Ui, kind: Control, tooltip: &str) -> bool {
    let p = d::palette(ui);

    let (rect, response) = ui.allocate_exact_size(egui::vec2(34.0, 30.0), Sense::click());

    let painter = ui.painter();

    if response.hovered() {
        painter.rect_filled(
            rect,
            5,
            if kind == Control::Close {
                Color32::from_rgb(180, 51, 65)
            } else {
                p.hover
            },
        );
    }

    if response.has_focus() {
        painter.rect_stroke(rect, 5, Stroke::new(1.0_f32, p.accent), StrokeKind::Inside);
    }

    let color = if response.hovered() && kind == Control::Close {
        Color32::WHITE
    } else if response.hovered() {
        p.text
    } else {
        p.secondary
    };

    let stroke = Stroke::new(1.2_f32, color);

    let center = rect.center();

    let line = |x1, y1, x2, y2| {
        painter.line_segment(
            [center + egui::vec2(x1, y1), center + egui::vec2(x2, y2)],
            stroke,
        );
    };

    match kind {
        Control::Close => {
            line(-4.5, -4.5, 4.5, 4.5);
            line(-4.5, 4.5, 4.5, -4.5);
        }

        Control::Minimize => {
            line(-5.0, 3.0, 5.0, 3.0);
        }

        Control::Maximize => {
            painter.rect_stroke(
                Rect::from_center_size(center, Vec2::splat(10.0)),
                1,
                stroke,
                StrokeKind::Inside,
            );
        }

        Control::Restore => {
            painter.rect_stroke(
                Rect::from_center_size(center + egui::vec2(-1.5, 1.5), Vec2::splat(8.0)),
                1,
                stroke,
                StrokeKind::Inside,
            );

            line(-1.5, -5.5, 5.5, -5.5);
            line(5.5, -5.5, 5.5, 1.5);
        }

        Control::Fullscreen => {
            for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                line(x * 2.0, y * 5.0, x * 5.0, y * 5.0);
                line(x * 5.0, y * 5.0, x * 5.0, y * 2.0);
            }
        }
    }

    response
        .on_hover_text(tooltip)
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
}

pub fn titlebar(ctx: &egui::Context, p: d::Palette, busy: bool, administrator_busy: bool) {
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

    let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));

    egui::TopBottomPanel::top("aurora-window-chrome")
        .exact_height(39.0)
        .frame(
            Frame::new()
                .fill(p.sidebar)
                .inner_margin(Margin::symmetric(8, 4)),
        )
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;

            crate::design::right(ui, |ui| {
                if window_control(
                    ui,
                    Control::Close,
                    if administrator_busy {
                        "Finish administrator authorization first"
                    } else {
                        "Close window — keep running in tray"
                    },
                ) && !administrator_busy
                {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }

                if window_control(
                    ui,
                    if maximized {
                        Control::Restore
                    } else {
                        Control::Maximize
                    },
                    if maximized {
                        "Restore window"
                    } else {
                        "Maximize window"
                    },
                ) {
                    if fullscreen {
                        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                    }

                    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }

                if window_control(ui, Control::Minimize, "Minimize window") {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }

                if window_control(ui, Control::Fullscreen, "Toggle fullscreen — F11") {
                    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
                }

                // All remaining space is the titlebar drag region.
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width().max(0.0), 30.0),
                    Sense::click_and_drag(),
                );

                let logo = Rect::from_center_size(
                    egui::pos2(rect.left() + 14.0, rect.center().y),
                    Vec2::splat(17.0),
                );

                d::draw_icon(ui.painter(), logo, d::Icon::Logo, p.text);

                ui.painter().text(
                    egui::pos2(rect.left() + 30.0, rect.center().y),
                    Align2::LEFT_CENTER,
                    "Aurora",
                    egui::FontId::proportional(13.0),
                    p.text,
                );

                if busy {
                    ui.painter().circle_filled(
                        egui::pos2(rect.left() + 90.0, rect.center().y),
                        3.0,
                        p.accent,
                    );
                }

                if response.double_clicked() {
                    if !fullscreen {
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                    }
                } else if response.is_pointer_button_down_on()
                    && ctx.input(|i| i.pointer.primary_pressed())
                    && !fullscreen
                {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            });
        });

    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F11)) {
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!fullscreen));
    }
}

// ========================================
// RESIZE HANDLES
// ========================================

pub fn resize_handles(ctx: &egui::Context) {
    let unavailable = ctx.input(|i| {
        i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)
    });

    if unavailable {
        return;
    }

    let rect = ctx.screen_rect();

    let edge = 5.0;
    let corner = 10.0;

    if rect.width() < 2.0 * corner || rect.height() < 2.0 * corner {
        return;
    }

    let l = rect.left();
    let r = rect.right();
    let t = rect.top();
    let b = rect.bottom();

    let p = egui::pos2;

    let areas = [
        (
            "north",
            Rect::from_min_max(p(l + corner, t), p(r - corner, t + edge)),
            ResizeDirection::North,
            CursorIcon::ResizeVertical,
        ),
        (
            "south",
            Rect::from_min_max(p(l + corner, b - edge), p(r - corner, b)),
            ResizeDirection::South,
            CursorIcon::ResizeVertical,
        ),
        (
            "west",
            Rect::from_min_max(p(l, t + corner), p(l + edge, b - corner)),
            ResizeDirection::West,
            CursorIcon::ResizeHorizontal,
        ),
        (
            "east",
            Rect::from_min_max(p(r - edge, t + corner), p(r, b - corner)),
            ResizeDirection::East,
            CursorIcon::ResizeHorizontal,
        ),
        (
            "northwest",
            Rect::from_min_max(p(l, t), p(l + corner, t + corner)),
            ResizeDirection::NorthWest,
            CursorIcon::ResizeNwSe,
        ),
        (
            "northeast",
            Rect::from_min_max(p(r - corner, t), p(r, t + corner)),
            ResizeDirection::NorthEast,
            CursorIcon::ResizeNeSw,
        ),
        (
            "southwest",
            Rect::from_min_max(p(l, b - corner), p(l + corner, b)),
            ResizeDirection::SouthWest,
            CursorIcon::ResizeNeSw,
        ),
        (
            "southeast",
            Rect::from_min_max(p(r - corner, b - corner), p(r, b)),
            ResizeDirection::SouthEast,
            CursorIcon::ResizeNwSe,
        ),
    ];

    for (name, area, direction, cursor) in areas {
        egui::Area::new(egui::Id::new(("aurora-resize", name)))
            .fixed_pos(area.min)
            .movable(false)
            .constrain(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (_, response) = ui.allocate_exact_size(area.size(), Sense::click_and_drag());

                let response = response.on_hover_cursor(cursor);

                if response.is_pointer_button_down_on()
                    && ctx.input(|i| i.pointer.primary_pressed())
                {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_policy_never_interrupts_active_work() {
        assert!(!exit_can_signal(false, false, false, false));
        assert!(!exit_can_signal(true, true, false, false));
        assert!(!exit_can_signal(true, false, true, false));
        assert!(!exit_can_signal(true, false, false, true));
        assert!(exit_can_signal(true, false, false, false));
    }

    #[test]
    fn lock_acknowledgement_uses_actual_lock_not_file_existence() {
        let path = std::env::temp_dir().join(format!(
            "aurora-lock-regression-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let lock = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(!lock_is_held(&path));
        FileExt::lock_exclusive(&lock).unwrap();
        assert!(lock_is_held(&path));
        FileExt::unlock(&lock).unwrap();
        assert!(!lock_is_held(&path));
        drop(lock);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn icon_buffer_dimensions() {
        assert_eq!(icon_rgba(32, Mark::Normal).len(), 32 * 32 * 4);
    }

    #[test]
    fn icon_contains_visible_pixels() {
        let data = icon_rgba(22, Mark::Updates);

        assert!(data.chunks_exact(4).any(|p| p[3] > 0));
    }

    #[test]
    fn icon_contains_transparency() {
        let data = icon_rgba(22, Mark::Normal);

        assert!(data.chunks_exact(4).any(|p| p[3] == 0));
    }

    #[test]
    fn argb_conversion() {
        let rgba = icon_rgba(22, Mark::Updates);
        let argb = tray_icon(22, Mark::Updates).data;

        for (a, b) in rgba.chunks_exact(4).zip(argb.chunks_exact(4)) {
            assert_eq!(b, &[a[3], a[0], a[1], a[2]]);
        }
    }

    #[test]
    fn different_status_icons() {
        assert_ne!(icon_rgba(32, Mark::Updates), icon_rgba(32, Mark::Warning),);
    }

    #[test]
    fn no_false_update_count_for_github() {
        let state = State {
            sources: vec![
                Source {
                    name: "GitHub releases".into(),
                    items: vec!["owner/repo v1".into()],
                    ..Default::default()
                },
                Source {
                    name: "Pacman".into(),
                    items: vec!["linux 1 -> 2".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        assert_eq!(AuroraTray::from_state(&state).updates, 1);
    }
}
