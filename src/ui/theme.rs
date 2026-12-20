use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Id,
    Painter, Rect, Sense, Stroke, StrokeKind, TextStyle, Ui, Vec2, Visuals, pos2, vec2,
};

use crate::cloud::CloudProvider;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
    System,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
            ThemeMode::System => "Follow system",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
            ThemeMode::System => "system",
        }
    }

    pub fn from_key(key: Option<&str>) -> Self {
        match key {
            Some("light") => ThemeMode::Light,
            Some("system") => ThemeMode::System,
            _ => ThemeMode::Dark,
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    bg: Color32,
    bg_sidebar: Color32,
    bg_tile: Color32,
    bg_tile_hover: Color32,
    bg_elevated: Color32,
    bg_elevated_hover: Color32,
    bg_chip: Color32,
    text: Color32,
    text_dim: Color32,
    accent: Color32,
    status_ok: Color32,
    status_warning: Color32,
    status_error: Color32,
    viewer_bg: Color32,
    separator: Color32,
    panel: Color32,
}

const DARK: Palette = Palette {
    bg: Color32::from_rgb(18, 18, 18),
    bg_sidebar: Color32::from_rgb(16, 16, 16),
    bg_tile: Color32::from_rgb(40, 40, 40),
    bg_tile_hover: Color32::from_rgb(54, 54, 54),
    bg_elevated: Color32::from_rgb(34, 34, 34),
    bg_elevated_hover: Color32::from_rgb(48, 48, 48),
    bg_chip: Color32::from_rgb(36, 36, 36),
    text: Color32::from_rgb(245, 245, 245),
    text_dim: Color32::from_rgb(156, 156, 156),
    accent: Color32::from_rgb(96, 205, 255),
    status_ok: Color32::from_rgb(108, 203, 95),
    status_warning: Color32::from_rgb(255, 185, 71),
    status_error: Color32::from_rgb(239, 83, 80),
    viewer_bg: Color32::from_rgb(12, 12, 12),
    separator: Color32::from_rgb(56, 56, 56),
    panel: Color32::from_rgb(20, 20, 20),
};

const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(243, 243, 243),
    bg_sidebar: Color32::from_rgb(235, 235, 235),
    bg_tile: Color32::from_rgb(224, 224, 224),
    bg_tile_hover: Color32::from_rgb(208, 208, 208),
    bg_elevated: Color32::from_rgb(255, 255, 255),
    bg_elevated_hover: Color32::from_rgb(232, 232, 232),
    bg_chip: Color32::from_rgb(232, 232, 232),
    text: Color32::from_rgb(24, 24, 24),
    text_dim: Color32::from_rgb(82, 82, 82),
    accent: Color32::from_rgb(0, 120, 212),
    status_ok: Color32::from_rgb(16, 124, 16),
    status_warning: Color32::from_rgb(157, 93, 0),
    status_error: Color32::from_rgb(196, 43, 28),
    viewer_bg: Color32::from_rgb(228, 228, 228),
    separator: Color32::from_rgb(200, 200, 200),
    panel: Color32::from_rgb(250, 250, 250),
};

static ACTIVE_LIGHT: AtomicBool = AtomicBool::new(false);

fn palette() -> Palette {
    if ACTIVE_LIGHT.load(Ordering::Relaxed) {
        LIGHT
    } else {
        DARK
    }
}

pub fn is_light() -> bool {
    ACTIVE_LIGHT.load(Ordering::Relaxed)
}

pub fn bg() -> Color32 {
    palette().bg
}

pub fn bg_sidebar() -> Color32 {
    palette().bg_sidebar
}

pub fn bg_tile() -> Color32 {
    palette().bg_tile
}

pub fn bg_tile_hover() -> Color32 {
    palette().bg_tile_hover
}

pub fn bg_elevated() -> Color32 {
    palette().bg_elevated
}

pub fn bg_elevated_hover() -> Color32 {
    palette().bg_elevated_hover
}

pub fn bg_chip() -> Color32 {
    palette().bg_chip
}

pub fn text() -> Color32 {
    palette().text
}

pub fn text_dim() -> Color32 {
    palette().text_dim
}

pub fn accent() -> Color32 {
    palette().accent
}

pub fn status_ok() -> Color32 {
    palette().status_ok
}

pub fn status_warning() -> Color32 {
    palette().status_warning
}

pub fn status_error() -> Color32 {
    palette().status_error
}

/// Filled star color for favorite controls.
pub fn favorite_color() -> Color32 {
    if is_light() {
        Color32::from_rgb(168, 100, 0)
    } else {
        Color32::from_rgb(255, 205, 92)
    }
}

/// Filled broken-star color for disliked controls.
pub fn dislike_color() -> Color32 {
    if is_light() {
        Color32::from_rgb(196, 43, 28)
    } else {
        Color32::from_rgb(255, 120, 110)
    }
}

/// Background behind map tiles before they load.
pub fn map_background() -> Color32 {
    if is_light() {
        Color32::from_rgb(226, 232, 238)
    } else {
        Color32::from_rgb(26, 33, 44)
    }
}

/// Give sliders a visible track on light panels.
pub fn style_slider(ui: &mut Ui) {
    let colors = palette();
    let visuals = ui.visuals_mut();
    visuals.widgets.inactive.bg_fill = colors.separator;
    visuals.widgets.hovered.bg_fill = colors.text_dim;
    visuals.widgets.active.bg_fill = colors.text;
    visuals.selection.bg_fill = colors.accent;
}

pub fn viewer_bg() -> Color32 {
    palette().viewer_bg
}

pub fn separator() -> Color32 {
    palette().separator
}

pub fn panel() -> Color32 {
    palette().panel
}

/// Text that sits on a translucent black badge or caption over a photo.
pub fn overlay_text() -> Color32 {
    Color32::from_rgb(245, 245, 245)
}

pub fn overlay_text_dim() -> Color32 {
    Color32::from_rgb(210, 210, 210)
}

/// Brand color for the cloud-service badge and cloud placeholder.
pub fn cloud_color(provider: CloudProvider) -> Color32 {
    match provider {
        CloudProvider::OneDrive => Color32::from_rgb(74, 158, 255),
        CloudProvider::ICloud => Color32::from_rgb(184, 202, 228),
        CloudProvider::Dropbox => Color32::from_rgb(52, 120, 246),
        CloudProvider::GoogleDrive => Color32::from_rgb(255, 196, 57),
        CloudProvider::Other => Color32::from_rgb(186, 186, 186),
    }
}

/// Font for headings and titles. Uses the Segoe UI bold face when present.
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Bold".into()))
}

/// One corner radius for every floating surface (sidebar, map list, settings).
pub const PANEL_RADIUS: u8 = 16;

pub fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    let a = (color.a() as f32 * alpha.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Fill for floating surfaces. Light panels are nearly opaque so content
/// behind them does not show through and reduce contrast.
pub fn floating_fill() -> Color32 {
    with_alpha(bg_sidebar(), if is_light() { 0.99 } else { 0.95 })
}

/// Shared floating-panel surface: soft shadow, sidebar tint and a thin
/// separator border. Used by the expanded sidebar, map item list and Settings.
pub fn floating_panel(painter: &Painter, rect: Rect) {
    let radius = CornerRadius::same(PANEL_RADIUS);
    painter.rect_filled(
        rect.translate(vec2(0.0, 5.0)),
        CornerRadius::same(PANEL_RADIUS + 2),
        Color32::from_black_alpha(60),
    );
    painter.rect_filled(rect, radius, floating_fill());
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, with_alpha(separator(), 0.9)),
        StrokeKind::Inside,
    );
}

/// Draw the standard 66 px floating-panel header and return the close-button rect.
pub fn panel_header(
    painter: &Painter,
    rect: Rect,
    clip: Rect,
    title: &str,
    subtitle: &str,
) -> Rect {
    let clipped = painter.with_clip_rect(clip);
    clipped.text(
        pos2(rect.left() + 18.0, rect.top() + 24.0),
        Align2::LEFT_CENTER,
        title,
        bold(16.0),
        text(),
    );
    if !subtitle.is_empty() {
        clipped.text(
            pos2(rect.left() + 18.0, rect.top() + 46.0),
            Align2::LEFT_CENTER,
            subtitle,
            FontId::proportional(11.5),
            text_dim(),
        );
    }
    clipped.line_segment(
        [
            pos2(rect.left() + 14.0, rect.top() + 66.0),
            pos2(rect.right() - 14.0, rect.top() + 66.0),
        ],
        Stroke::new(1.0, separator()),
    );
    Rect::from_center_size(
        pos2(rect.right() - 24.0, rect.top() + 25.0),
        Vec2::splat(30.0),
    )
}

/// Shared circular close button for floating panels.
pub fn close_button(ui: &mut Ui, rect: Rect, id: Id, hover_text: &str) -> bool {
    let response = ui.interact(rect, id, Sense::click());
    if response.hovered() {
        ui.painter().circle_filled(
            rect.center(),
            rect.width().min(rect.height()) * 0.5,
            if is_light() {
                Color32::from_black_alpha(18)
            } else {
                Color32::from_white_alpha(24)
            },
        );
    }
    let center = rect.center();
    let color = if response.hovered() {
        text()
    } else {
        text_dim()
    };
    let stroke = Stroke::new(1.8, color);
    let painter = ui.painter();
    painter.line_segment([center + vec2(-5.0, -5.0), center + vec2(5.0, 5.0)], stroke);
    painter.line_segment([center + vec2(5.0, -5.0), center + vec2(-5.0, 5.0)], stroke);
    response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(hover_text)
        .clicked()
}

fn visuals_for(palette: Palette, dark: bool) -> Visuals {
    let mut visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.override_text_color = Some(palette.text);
    visuals.panel_fill = palette.bg;
    visuals.window_fill = palette.bg;
    visuals.extreme_bg_color = palette.bg_elevated;
    visuals.faint_bg_color = palette.bg_elevated;
    visuals.hyperlink_color = palette.accent;
    visuals.selection.bg_fill = palette.accent.gamma_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0, palette.accent);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, palette.text_dim);
    visuals.widgets.inactive.bg_fill = palette.bg_elevated;
    visuals.widgets.inactive.weak_bg_fill = palette.bg_elevated;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, palette.text);
    visuals.widgets.hovered.bg_fill = palette.bg_elevated_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.bg_elevated_hover;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, palette.text);
    visuals.widgets.active.bg_fill = palette.bg_elevated_hover;
    visuals.widgets.active.weak_bg_fill = palette.bg_elevated_hover;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, palette.text);
    if !dark {
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, palette.separator);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(148, 148, 148));
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, palette.accent);
    }
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals
}

fn install_style(ctx: &egui::Context, theme: egui::Theme) {
    let mut style = (*ctx.style_of(theme)).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 6.0);
    style.text_styles.insert(TextStyle::Heading, bold(22.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(12.0));
    ctx.set_style_of(theme, style);
}

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);

    ctx.set_visuals_of(egui::Theme::Dark, visuals_for(DARK, true));
    ctx.set_visuals_of(egui::Theme::Light, visuals_for(LIGHT, false));
    install_style(ctx, egui::Theme::Dark);
    install_style(ctx, egui::Theme::Light);
    ACTIVE_LIGHT.store(false, Ordering::Relaxed);
    ctx.set_theme(egui::ThemePreference::Dark);
}

/// Apply the saved theme choice.
pub fn apply(ctx: &egui::Context, mode: ThemeMode) {
    let preference = match mode {
        ThemeMode::Dark => egui::ThemePreference::Dark,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::System => egui::ThemePreference::System,
    };
    ctx.set_theme(preference);
    sync(ctx);
    ctx.request_repaint();
}

/// Pick up a Windows theme change while "Follow system" is active.
pub fn sync(ctx: &egui::Context) {
    let light = ctx.theme() == egui::Theme::Light;
    if light != ACTIVE_LIGHT.load(Ordering::Relaxed) {
        ACTIVE_LIGHT.store(light, Ordering::Relaxed);
        ctx.request_repaint();
    }
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let regular = std::fs::read("C:/Windows/Fonts/segoeui.ttf").ok();
    let bold_face = std::fs::read("C:/Windows/Fonts/segoeuib.ttf")
        .or_else(|_| std::fs::read("C:/Windows/Fonts/seguisb.ttf"))
        .ok();

    if let Some(bytes) = regular {
        fonts
            .font_data
            .insert("segoe".to_owned(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe".to_owned());
    }

    let mut bold_family: Vec<String> = Vec::new();
    if let Some(bytes) = bold_face {
        fonts.font_data.insert(
            "segoe-bold".to_owned(),
            Arc::new(FontData::from_owned(bytes)),
        );
        bold_family.push("segoe-bold".to_owned());
    }
    // Fall back to the regular fonts for any glyph the bold face lacks.
    if let Some(proportional) = fonts.families.get(&FontFamily::Proportional).cloned() {
        bold_family.extend(proportional);
    }
    fonts
        .families
        .insert(FontFamily::Name("Bold".into()), bold_family);

    ctx.set_fonts(fonts);
}
