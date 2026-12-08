use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Frame, Layout,
    Margin, Painter, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, TextStyle, Ui,
    Vec2,
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    Dark,
    Light,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub theme: Theme,
    pub contrast: bool,
    pub compact: bool,
    pub sidebar: bool,
    pub accent: usize,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            contrast: false,
            compact: true,
            sidebar: true,
            accent: 0,
        }
    }
}

pub const ACCENTS: [(&str, Color32); 5] = [
    ("Violet", Color32::from_rgb(112, 105, 207)),
    ("Blue", Color32::from_rgb(65, 118, 213)),
    ("Teal", Color32::from_rgb(34, 137, 130)),
    ("Graphite", Color32::from_rgb(103, 107, 120)),
    ("Rose", Color32::from_rgb(178, 78, 123)),
];

#[derive(Clone, Copy)]
pub struct Palette {
    pub sidebar: Color32,
    pub surface: Color32,
    pub elevated: Color32,
    pub hover: Color32,
    pub border: Color32,
    pub text: Color32,
    pub secondary: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
}

fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

impl Palette {
    pub fn new(prefs: &Preferences) -> Self {
        let accent = ACCENTS.get(prefs.accent).unwrap_or(&ACCENTS[0]).1;

        match prefs.theme {
            Theme::Dark => Self {
                sidebar: rgb(17, 17, 19),
                surface: rgb(24, 24, 27),
                elevated: rgb(32, 32, 36),
                hover: rgb(41, 41, 47),
                border: if prefs.contrast {
                    rgb(91, 91, 103)
                } else {
                    rgb(48, 48, 54)
                },
                text: rgb(237, 237, 241),
                secondary: if prefs.contrast {
                    rgb(222, 222, 230)
                } else {
                    rgb(183, 183, 194)
                },
                muted: if prefs.contrast {
                    rgb(191, 191, 205)
                } else {
                    rgb(145, 145, 158)
                },
                accent,
                success: rgb(105, 192, 146),
                warning: rgb(225, 180, 95),
                danger: rgb(237, 119, 130),
            },

            Theme::Light => Self {
                sidebar: rgb(240, 240, 243),
                surface: rgb(251, 251, 252),
                elevated: rgb(245, 245, 247),
                hover: rgb(232, 232, 238),
                border: if prefs.contrast {
                    rgb(137, 137, 148)
                } else {
                    rgb(218, 218, 225)
                },
                text: rgb(30, 30, 36),
                secondary: rgb(71, 71, 82),
                muted: if prefs.contrast {
                    rgb(71, 71, 82)
                } else {
                    rgb(103, 103, 115)
                },
                accent,
                success: rgb(30, 125, 75),
                warning: rgb(153, 99, 15),
                danger: rgb(174, 47, 68),
            },
        }
    }
}

pub fn palette(ui: &Ui) -> Palette {
    let v = ui.visuals();

    let mut p = Palette::new(&Preferences {
        theme: if v.dark_mode {
            Theme::Dark
        } else {
            Theme::Light
        },
        contrast: v.widgets.noninteractive.bg_stroke.width > 1.0,
        ..Default::default()
    });

    p.accent = v.selection.stroke.color;

    p
}

pub fn fonts(ctx: &egui::Context) {
    let candidates = [
        "/usr/share/fonts/TTF/Inter-Regular.ttf",
        "/usr/share/fonts/OTF/Inter-Regular.otf",
        "/usr/share/fonts/inter/Inter-Regular.ttf",
        "/usr/share/fonts/TTF/NotoSans-Regular.ttf",
        "/usr/share/fonts/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
    ];

    let mut definitions = egui::FontDefinitions::default();

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            definitions
                .font_data
                .insert("aurora-ui".into(), egui::FontData::from_owned(bytes).into());

            definitions
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "aurora-ui".into());

            break;
        }
    }

    ctx.set_fonts(definitions);
}

pub fn apply(ctx: &egui::Context, prefs: &Preferences) {
    let p = Palette::new(prefs);

    let mut style = (*ctx.style()).clone();

    let mut visuals = match prefs.theme {
        Theme::Dark => egui::Visuals::dark(),
        Theme::Light => egui::Visuals::light(),
    };

    let border_width = if prefs.contrast { 1.5 } else { 1.0 };

    visuals.panel_fill = p.surface;
    visuals.window_fill = p.elevated;
    visuals.faint_bg_color = p.elevated;
    visuals.extreme_bg_color = p.sidebar;
    visuals.code_bg_color = p.sidebar;
    visuals.hyperlink_color = p.accent;
    visuals.warn_fg_color = p.warning;
    visuals.error_fg_color = p.danger;

    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.menu_corner_radius = CornerRadius::same(7);
    visuals.window_stroke = Stroke::new(border_width, p.border);

    visuals.window_shadow = Default::default();
    visuals.popup_shadow = Default::default();

    visuals.selection.bg_fill = p.hover;
    visuals.selection.stroke = Stroke::new(1.0, p.accent);

    let mut neutral = visuals.widgets.noninteractive;

    neutral.bg_fill = p.elevated;
    neutral.weak_bg_fill = p.elevated;
    neutral.bg_stroke = Stroke::new(border_width, p.border);
    neutral.fg_stroke = Stroke::new(1.0, p.text);
    neutral.corner_radius = CornerRadius::same(6);
    neutral.expansion = 0.0;

    visuals.widgets.noninteractive = neutral;

    let mut inactive = neutral;
    inactive.bg_fill = p.elevated;
    inactive.weak_bg_fill = p.elevated;
    inactive.fg_stroke = Stroke::new(1.0, p.secondary);

    visuals.widgets.inactive = inactive;

    let mut hovered = inactive;
    hovered.bg_fill = p.hover;
    hovered.weak_bg_fill = p.hover;
    hovered.fg_stroke = Stroke::new(1.0, p.text);

    visuals.widgets.hovered = hovered;

    let mut active = hovered;
    active.bg_stroke = Stroke::new(1.0, p.accent);

    visuals.widgets.active = active;
    visuals.widgets.open = active;

    style.visuals = visuals;

    style.spacing.item_spacing = vec2(8.0, 7.0);
    style.spacing.button_padding = vec2(10.0, 5.0);

    style.spacing.interact_size = vec2(36.0, if prefs.compact { 28.0 } else { 34.0 });

    style.spacing.window_margin = Margin::same(16);
    style.spacing.menu_margin = Margin::same(6);

    style.spacing.slider_width = 150.0;
    style.spacing.combo_width = 175.0;
    style.spacing.text_edit_width = 230.0;
    style.spacing.indent = 15.0;
    style.spacing.icon_width = 14.0;

    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(24.0));

    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(13.0));

    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(12.5));

    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(11.5));

    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::monospace(12.0));

    style.animation_time = 0.12;

    ctx.set_style(style);
}

#[derive(Clone, Copy)]
pub enum Icon {
    Logo,
    Overview,
    Refresh,
    Clock,
    Layers,
    Globe,
    Cpu,
    Monitor,
    History,
    Settings,
    Search,
    Shield,
    Check,
    Warning,
    Package,
    Chevron,
    Plus,
    Close,
    Arrow,
    Terminal,
    Menu,
}

pub fn draw_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = Stroke::new(1.4, color);

    let point = |x: f32, y: f32| -> Pos2 {
        pos2(
            rect.left() + rect.width() * x / 24.0,
            rect.top() + rect.height() * y / 24.0,
        )
    };

    let line = |x1, y1, x2, y2| {
        painter.line_segment([point(x1, y1), point(x2, y2)], s);
    };

    let circle = |x, y, radius| {
        painter.circle_stroke(point(x, y), rect.width() * radius / 24.0, s);
    };

    let square = |x1, y1, x2, y2, rounding| {
        painter.rect_stroke(
            Rect::from_min_max(point(x1, y1), point(x2, y2)),
            CornerRadius::same(rounding),
            s,
            StrokeKind::Inside,
        );
    };

    match icon {
        Icon::Logo => {
            circle(12.0, 12.0, 9.0);
            line(5.0, 17.0, 17.0, 5.0);
            line(7.0, 20.0, 20.0, 7.0);
            line(4.0, 13.0, 13.0, 4.0);
        }

        Icon::Overview => {
            square(3.0, 3.0, 10.0, 10.0, 1);
            square(14.0, 3.0, 21.0, 10.0, 1);
            square(3.0, 14.0, 10.0, 21.0, 1);
            square(14.0, 14.0, 21.0, 21.0, 1);
        }

        Icon::Refresh => {
            let points = [
                (20.0, 8.0),
                (17.0, 4.0),
                (11.0, 3.0),
                (5.0, 6.0),
                (3.0, 12.0),
            ];

            for pair in points.windows(2) {
                line(pair[0].0, pair[0].1, pair[1].0, pair[1].1);
            }

            line(20.0, 3.0, 20.0, 8.0);
            line(15.0, 8.0, 20.0, 8.0);

            let points = [
                (4.0, 16.0),
                (7.0, 20.0),
                (13.0, 21.0),
                (19.0, 18.0),
                (21.0, 12.0),
            ];

            for pair in points.windows(2) {
                line(pair[0].0, pair[0].1, pair[1].0, pair[1].1);
            }

            line(4.0, 16.0, 4.0, 21.0);
            line(4.0, 16.0, 9.0, 16.0);
        }

        Icon::Clock => {
            circle(12.0, 12.0, 9.0);
            line(12.0, 6.0, 12.0, 12.0);
            line(12.0, 12.0, 16.0, 14.0);
        }

        Icon::History => {
            square(4.0, 3.0, 20.0, 21.0, 2);

            line(8.0, 8.0, 16.0, 8.0);
            line(8.0, 12.0, 16.0, 12.0);
            line(8.0, 16.0, 13.0, 16.0);
        }

        Icon::Layers => {
            line(12.0, 3.0, 22.0, 8.0);
            line(22.0, 8.0, 12.0, 13.0);
            line(12.0, 13.0, 2.0, 8.0);
            line(2.0, 8.0, 12.0, 3.0);
            line(2.0, 12.0, 12.0, 17.0);
            line(12.0, 17.0, 22.0, 12.0);
            line(2.0, 16.0, 12.0, 21.0);
            line(12.0, 21.0, 22.0, 16.0);
        }

        Icon::Globe => {
            circle(12.0, 12.0, 9.0);
            line(3.0, 12.0, 21.0, 12.0);
            line(12.0, 3.0, 12.0, 21.0);
            line(6.0, 6.0, 6.0, 18.0);
            line(18.0, 6.0, 18.0, 18.0);
        }

        Icon::Cpu => {
            square(5.0, 5.0, 19.0, 19.0, 2);
            square(9.0, 9.0, 15.0, 15.0, 1);

            for x in [8.0, 12.0, 16.0] {
                line(x, 2.0, x, 5.0);
                line(x, 19.0, x, 22.0);
                line(2.0, x, 5.0, x);
                line(19.0, x, 22.0, x);
            }
        }

        Icon::Monitor => {
            square(2.0, 3.0, 22.0, 17.0, 2);
            line(12.0, 17.0, 12.0, 21.0);
            line(7.0, 21.0, 17.0, 21.0);
        }

        Icon::Settings => {
            circle(12.0, 12.0, 7.0);
            circle(12.0, 12.0, 3.0);

            for i in 0..8 {
                let angle = i as f32 * std::f32::consts::TAU / 8.0;
                let x = angle.cos();
                let y = angle.sin();

                line(
                    12.0 + x * 7.0,
                    12.0 + y * 7.0,
                    12.0 + x * 10.0,
                    12.0 + y * 10.0,
                );
            }
        }

        Icon::Search => {
            circle(10.0, 10.0, 6.5);
            line(15.0, 15.0, 21.0, 21.0);
        }

        Icon::Shield => {
            let pts = [
                (12.0, 2.0),
                (21.0, 6.0),
                (20.0, 15.0),
                (16.0, 20.0),
                (12.0, 22.0),
                (8.0, 20.0),
                (4.0, 15.0),
                (3.0, 6.0),
                (12.0, 2.0),
            ];

            for pair in pts.windows(2) {
                line(pair[0].0, pair[0].1, pair[1].0, pair[1].1);
            }

            line(8.0, 12.0, 11.0, 15.0);
            line(11.0, 15.0, 16.0, 9.0);
        }

        Icon::Check => {
            circle(12.0, 12.0, 9.0);
            line(7.0, 12.0, 10.0, 15.0);
            line(10.0, 15.0, 17.0, 8.0);
        }

        Icon::Warning => {
            circle(12.0, 12.0, 9.0);
            line(12.0, 6.0, 12.0, 13.0);
            line(12.0, 16.0, 12.0, 17.0);
        }

        Icon::Package => {
            square(3.0, 5.0, 21.0, 21.0, 2);
            line(3.0, 10.0, 21.0, 10.0);
            line(9.0, 5.0, 9.0, 10.0);
            line(15.0, 5.0, 15.0, 10.0);
        }

        Icon::Chevron => {
            line(9.0, 6.0, 15.0, 12.0);
            line(15.0, 12.0, 9.0, 18.0);
        }

        Icon::Plus => {
            line(12.0, 5.0, 12.0, 19.0);
            line(5.0, 12.0, 19.0, 12.0);
        }

        Icon::Close => {
            line(6.0, 6.0, 18.0, 18.0);
            line(18.0, 6.0, 6.0, 18.0);
        }

        Icon::Arrow => {
            line(5.0, 12.0, 19.0, 12.0);
            line(13.0, 6.0, 19.0, 12.0);
            line(13.0, 18.0, 19.0, 12.0);
        }

        Icon::Terminal => {
            square(2.0, 4.0, 22.0, 20.0, 2);
            line(6.0, 8.0, 10.0, 12.0);
            line(10.0, 12.0, 6.0, 16.0);
            line(13.0, 16.0, 18.0, 16.0);
        }

        Icon::Menu => {
            line(4.0, 6.0, 20.0, 6.0);
            line(4.0, 12.0, 20.0, 12.0);
            line(4.0, 18.0, 20.0, 18.0);
        }
    }
}

pub fn icon(ui: &mut Ui, kind: Icon, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());

    draw_icon(ui.painter(), rect, kind, color);
}

pub fn nav(ui: &mut Ui, kind: Icon, text: &str, selected: bool, count: Option<usize>) -> bool {
    let p = palette(ui);

    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), ui.spacing().interact_size.y),
        Sense::click(),
    );

    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);

    let painter = ui.painter().with_clip_rect(rect);

    if selected || response.hovered() {
        painter.rect_filled(rect, 5, p.hover);
    }

    if response.has_focus() {
        painter.rect_stroke(rect, 5, Stroke::new(1.0, p.accent), StrokeKind::Inside);
    }

    let icon_rect =
        Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), Vec2::splat(15.0));

    draw_icon(
        &painter,
        icon_rect,
        kind,
        if selected { p.text } else { p.muted },
    );

    painter.text(
        pos2(rect.left() + 32.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(12.5),
        if selected { p.text } else { p.secondary },
    );

    if let Some(count) = count {
        if count > 0 {
            painter.text(
                pos2(rect.right() - 9.0, rect.center().y),
                Align2::RIGHT_CENTER,
                count.to_string(),
                FontId::proportional(11.0),
                p.muted,
            );
        }
    }

    response.clicked()
}

pub fn action(ui: &mut Ui, text: &str, primary: bool, enabled: bool) -> Response {
    let p = palette(ui);

    ui.scope(|ui| {
        if primary && enabled {
            let widgets = &mut ui.style_mut().visuals.widgets;

            for visual in [
                &mut widgets.inactive,
                &mut widgets.hovered,
                &mut widgets.active,
            ] {
                visual.bg_fill = p.accent;
                visual.weak_bg_fill = p.accent;
                visual.fg_stroke = Stroke::new(1.0, Color32::WHITE);
                visual.bg_stroke = Stroke::NONE;
            }
        }

        let button = egui::Button::new(text)
            .corner_radius(6)
            .min_size(vec2(0.0, 27.0));

        ui.add_enabled(enabled, button)
    })
    .inner
}

pub fn toggle(ui: &mut Ui, value: &mut bool) -> Response {
    let p = palette(ui);

    let (rect, mut response) = ui.allocate_exact_size(vec2(34.0, 21.0), Sense::click());

    if response.clicked() {
        *value = !*value;
        response.mark_changed();
    }

    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);

    let t = ui.ctx().animate_bool(response.id, *value);

    let track = Rect::from_center_size(rect.center(), vec2(32.0, 18.0));

    let color = if *value { p.accent } else { p.hover };

    ui.painter().rect_filled(track, 9, color);

    ui.painter().rect_stroke(
        track,
        9,
        Stroke::new(
            1.0,
            if response.has_focus() {
                p.accent
            } else {
                p.border
            },
        ),
        StrokeKind::Inside,
    );

    let x = egui::lerp((track.left() + 9.0)..=(track.right() - 9.0), t);

    ui.painter().circle_filled(
        pos2(x, track.center().y),
        6.0,
        if *value { Color32::WHITE } else { p.secondary },
    );

    response
}

pub fn divider(ui: &mut Ui) {
    let color = palette(ui).border;

    let width = (remaining(ui) - 1.0).max(1.0);

    let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());

    ui.painter().line_segment(
        [rect.left_center(), rect.right_center()],
        Stroke::new(1.0, color),
    );
}

pub fn caption(ui: &mut Ui, text: impl Into<String>) {
    ui.add(
        egui::Label::new(
            RichText::new(text.into())
                .size(11.5)
                .color(palette(ui).muted),
        )
        .wrap(),
    );
}

pub fn section(ui: &mut Ui, title: &str) {
    ui.add_space(10.0);

    ui.label(RichText::new(title).size(14.0).strong());

    ui.add_space(2.0);

    divider(ui);
}

pub fn heading(ui: &mut Ui, title: &str, description: &str) {
    ui.add_space(9.0);

    ui.label(RichText::new(title).size(24.0).strong());

    if !description.is_empty() {
        caption(ui, description);
    }

    ui.add_space(10.0);
}

// Explicitly bounded right-aligned controls.
//
// Unlike an unrestricted with_layout(), this does not
// consume the remaining height of a scroll area.
pub fn remaining(ui: &Ui) -> f32 {
    let area = ui.available_rect_before_wrap();

    let left = area.left().max(ui.clip_rect().left());
    let right = area.right().min(ui.clip_rect().right());

    (right - left).min(ui.available_width()).max(1.0)
}

pub fn right<R>(ui: &mut Ui, control: impl FnOnce(&mut Ui) -> R) -> R {
    let width = (remaining(ui) - 2.0).max(1.0);

    let height = ui.spacing().interact_size.y.max(26.0);

    ui.allocate_ui_with_layout(
        vec2(width, height),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.set_max_width(width);

            control(ui)
        },
    )
    .inner
}

pub fn setting<R>(
    ui: &mut Ui,
    title: &str,
    description: &str,
    control: impl FnOnce(&mut Ui) -> R,
) -> R {
    ui.scope(|ui| {
        let width = (remaining(ui) - 3.0).max(1.0);

        ui.spacing_mut().item_spacing.y = 2.0;

        ui.add_space(3.0);

        let result = if width < 500.0 {
            ui.vertical(|ui| {
                ui.set_max_width(width);

                ui.add(egui::Label::new(RichText::new(title).size(13.0)).wrap());

                if !description.is_empty() {
                    caption(ui, description);
                }

                ui.add_space(2.0);

                right(ui, control)
            })
            .inner
        } else {
            // Fixed columns, independent of text length.
            let gap = 12.0;

            let control_width = (width * 0.36).clamp(190.0, 300.0);

            let label_width = (width - control_width - gap).max(1.0);

            let height = if description.is_empty() { 26.0 } else { 32.0 };

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;

                ui.allocate_ui_with_layout(
                    vec2(label_width, height),
                    Layout::top_down(Align::Min),
                    |ui| {
                        // set_max_width alone does not reserve
                        // a fixed column in egui.
                        ui.set_min_width(label_width);
                        ui.set_max_width(label_width);

                        ui.spacing_mut().item_spacing.y = 2.0;

                        ui.add(egui::Label::new(RichText::new(title).size(13.0)).wrap());

                        if !description.is_empty() {
                            caption(ui, description);
                        }
                    },
                );

                ui.allocate_ui_with_layout(
                    vec2(control_width, height),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.set_max_width(control_width);

                        control(ui)
                    },
                )
                .inner
            })
            .inner
        };

        ui.add_space(3.0);

        divider(ui);

        result
    })
    .inner
}

pub fn switch_row(ui: &mut Ui, title: &str, description: &str, value: &mut bool) -> bool {
    setting(ui, title, description, |ui| {
        toggle(ui, value).on_hover_text(title).changed()
    })
}

pub fn panel<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    let p = palette(ui);

    Frame::new()
        .fill(p.elevated)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(8)
        .inner_margin(Margin::same(14))
        .show(ui, contents)
        .inner
}

pub fn chip(ui: &mut Ui, text: &str, selected: bool) -> bool {
    let p = palette(ui);

    ui.add(
        egui::Button::new(RichText::new(text).size(12.0).color(if selected {
            p.text
        } else {
            p.muted
        }))
        .frame(selected)
        .fill(if selected {
            p.hover
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::NONE)
        .corner_radius(5),
    )
    .clicked()
}

pub fn status(ui: &mut Ui, text: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());

        ui.painter().circle_filled(r.center(), 3.0, color);

        ui.label(RichText::new(text).size(12.0).color(color));
    });
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn settings_row_does_not_consume_viewport_height() {
        let ctx = egui::Context::default();

        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
            ..Default::default()
        };

        let _ = ctx.run(input, |ctx| {
            apply(ctx, &Preferences::default());

            egui::CentralPanel::default().show(ctx, |ui| {
                let before = ui.cursor().min.y;

                setting(ui, "Test preference", "Compact setting description", |ui| {
                    let mut value = false;
                    toggle(ui, &mut value);
                });

                let height = ui.cursor().min.y - before;

                assert!(
                    height < 110.0,
                    "Setting row unexpectedly expanded: {height}"
                );
            });
        });
    }
}

#[cfg(test)]
mod responsive_regression {
    use super::*;

    fn test_width(width: f32) {
        let ctx = egui::Context::default();

        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 600.0))),
            ..Default::default()
        };

        let _ = ctx.run(input, |ctx| {
            apply(ctx, &Preferences::default());

            egui::CentralPanel::default().show(ctx, |ui| {
                let right_edge = ui.max_rect().right();

                let start_y = ui.cursor().min.y;
                let mut enabled = false;

                setting(
                    ui,
                    "Automatic updates",
                    "Allow scheduled operations.",
                    |ui| {
                        toggle(ui, &mut enabled);
                    },
                );

                let height = ui.cursor().min.y - start_y;

                assert!(height < 150.0, "Excessive row height: {height}");

                assert!(
                    ui.min_rect().right() <= right_edge + 3.0,
                    "Horizontal overflow at width {width}"
                );
            });
        });
    }

    #[test]
    fn narrow_window() {
        test_width(380.0);
    }

    #[test]
    fn standard_window() {
        test_width(720.0);
    }

    #[test]
    fn wide_window() {
        test_width(1100.0);
    }
}

#[cfg(test)]
mod aligned_controls_tests {
    use super::*;

    fn check_width(width: f32) {
        let ctx = egui::Context::default();

        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 800.0))),
            ..Default::default()
        };

        let _ = ctx.run(input, |ctx| {
            apply(ctx, &Preferences::default());

            egui::CentralPanel::default().show(ctx, |ui| {
                let mut a = false;
                let mut b = true;

                let first = setting(ui, "Theme", "Short description", |ui| toggle(ui, &mut a));

                let second = setting(
                    ui,
                    "Refresh mirrors before updating",
                    "A longer description of this preference.",
                    |ui| toggle(ui, &mut b),
                );

                assert!(
                    (first.rect.right() - second.rect.right()).abs() < 5.0,
                    "Controls are not aligned at width {width}: \
                     {:?} vs {:?}",
                    first.rect,
                    second.rect,
                );

                assert!(
                    second.rect.right() <= ui.clip_rect().right() + 2.0,
                    "Control exceeds visible window"
                );
            });
        });
    }

    #[test]
    fn aligned_controls_standard() {
        check_width(850.0);
    }

    #[test]
    fn aligned_controls_wide() {
        check_width(1200.0);
    }

    #[test]
    fn aligned_controls_narrow() {
        check_width(420.0);
    }
}
