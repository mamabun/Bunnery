//! Settings window: version info and gallery settings, maintenance for
//! Bunnery's own databases, and a small help and about tab.

use egui::{CornerRadius, CursorIcon, FontId, Id, RichText, Sense, Ui, pos2, vec2};
use std::path::Path;

use crate::app::{BunneryApp, DEFAULT_TILE_SIZE, GraphicsBackend, ViewMode};
use crate::ui::gallery;
use crate::ui::theme::{self, ThemeMode};
use crate::util;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Maintenance,
    About,
}

impl SettingsTab {
    fn label(self) -> &'static str {
        match self {
            SettingsTab::General => "General",
            SettingsTab::Maintenance => "Maintenance",
            SettingsTab::About => "Help & About",
        }
    }
}

/// Maintenance actions that change Bunnery's own data and need a second click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaintenanceAction {
    Index,
    Thumbnails,
    Locations,
}

impl MaintenanceAction {
    fn title(self) -> &'static str {
        match self {
            MaintenanceAction::Index => "Regenerate photo index database",
            MaintenanceAction::Thumbnails => "Regenerate thumbnail database",
            MaintenanceAction::Locations => "Regenerate location database",
        }
    }

    fn button_label(self) -> &'static str {
        match self {
            MaintenanceAction::Index => "Regenerate index…",
            MaintenanceAction::Thumbnails => "Regenerate thumbnails…",
            MaintenanceAction::Locations => "Regenerate locations…",
        }
    }

    fn description(self) -> &'static str {
        match self {
            MaintenanceAction::Index => {
                "Clears the cached photo and video list, stored ratings and cleared favorites, then scans all library folders again. Ratings saved in photo files are kept."
            }
            MaintenanceAction::Thumbnails => {
                "Deletes all cached thumbnails. New ones are made as you view them."
            }
            MaintenanceAction::Locations => {
                "Clears the location database, then quickly reads location data from EXIF in the indexed local files. Network library files are skipped here."
            }
        }
    }

    fn done(self) -> &'static str {
        match self {
            MaintenanceAction::Index => "Photo index cleared. The index is being built again.",
            MaintenanceAction::Thumbnails => {
                "Thumbnail database cleared. Thumbnails are made again as you view them."
            }
            MaintenanceAction::Locations => {
                "Location database cleared. Scanning local files for EXIF location data…"
            }
        }
    }
}

const PANEL_WIDTH: f32 = 560.0;
const PANEL_PAD: f32 = 18.0;
const HEADER_HEIGHT: f32 = 66.0;

/// Show the Settings floating panel beside the sidebar while `app.settings_open` is true.
pub fn show(app: &mut BunneryApp, ctx: &egui::Context) {
    let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.05);
    let target = if app.settings_open { 1.0 } else { 0.0 };
    let factor = 1.0 - (-dt * 14.0).exp();
    app.settings_progress += (target - app.settings_progress) * factor;
    if (target - app.settings_progress).abs() < 0.002 {
        app.settings_progress = target;
    } else {
        ctx.request_repaint();
    }
    let progress = app.settings_progress.clamp(0.0, 1.0);
    if progress <= 0.001 {
        app.settings_progress = 0.0;
        return;
    }
    let ease = progress * progress * (3.0 - 2.0 * progress);

    if app.settings_open && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        if app.settings_confirm.is_some() {
            app.settings_confirm = None;
        } else {
            app.settings_open = false;
        }
    }

    let screen = ctx.content_rect();
    let left = screen.left() + gallery::sidebar_width(app.sidebar_progress) + 12.0;
    let max_width = (screen.width() - (left - screen.left()) - 24.0).max(320.0);
    let width = PANEL_WIDTH.min(max_width);
    let height = (screen.height() - 24.0).max(280.0);
    let slide = (1.0 - ease) * -28.0;
    let rect =
        egui::Rect::from_min_size(pos2(left + slide, screen.top() + 12.0), vec2(width, height));
    let visible = rect.intersect(screen);
    let interactive = app.settings_open;

    egui::Area::new(Id::unique("settings_panel"))
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .show(ctx, |ui| {
            ui.set_opacity(ease);
            // Cover only the panel, so the sidebar settings icon stays clickable.
            // The click sense also stops photo tiles behind the panel from opening.
            let _ = ui.allocate_exact_size(rect.size(), Sense::click());
            let panel_painter = ui.painter().with_clip_rect(visible);
            theme::floating_panel(&panel_painter, rect);
            let close_rect = theme::panel_header(
                &panel_painter,
                rect,
                visible,
                "Settings",
                "Bunnery preferences",
            );
            let close_clicked =
                theme::close_button(ui, close_rect, Id::unique("settings_close"), "Close");
            if interactive && close_clicked {
                app.settings_open = false;
                app.settings_confirm = None;
            }

            let content_x = rect.left() + PANEL_PAD;
            let content_width = (rect.width() - PANEL_PAD * 2.0).max(120.0);
            let tabs_top = rect.top() + HEADER_HEIGHT + 12.0;
            let mut tab_x = content_x;
            for tab in [
                SettingsTab::General,
                SettingsTab::Maintenance,
                SettingsTab::About,
            ] {
                let galley = panel_painter.layout_no_wrap(
                    tab.label().to_string(),
                    FontId::proportional(14.0),
                    theme::text(),
                );
                let tab_width = galley.size().x + 30.0;
                let tab_rect =
                    egui::Rect::from_min_size(pos2(tab_x, tabs_top), vec2(tab_width, 34.0));
                let response = ui.interact(
                    tab_rect,
                    Id::unique(("settings_tab", tab.label())),
                    Sense::click(),
                );
                let active = app.settings_tab == tab;
                if active || response.hovered() {
                    panel_painter.rect_filled(
                        tab_rect,
                        CornerRadius::same(10),
                        if active {
                            theme::bg_elevated()
                        } else {
                            theme::bg_tile_hover()
                        },
                    );
                }
                if active {
                    let bar = egui::Rect::from_min_size(
                        pos2(tab_rect.left() + 4.0, tab_rect.center().y - 8.0),
                        vec2(3.0, 16.0),
                    );
                    panel_painter.rect_filled(bar, CornerRadius::same(2), theme::accent());
                }
                let color = if active || response.hovered() {
                    theme::text()
                } else {
                    theme::text_dim()
                };
                panel_painter.galley(
                    pos2(
                        tab_rect.left() + 16.0,
                        tab_rect.center().y - galley.size().y * 0.5,
                    ),
                    galley,
                    color,
                );
                let clicked = response.on_hover_cursor(CursorIcon::PointingHand).clicked();
                if interactive && clicked {
                    app.settings_tab = tab;
                    app.settings_confirm = None;
                }
                tab_x += tab_width + 6.0;
            }

            let body_rect = egui::Rect::from_min_max(
                pos2(content_x, tabs_top + 34.0 + 12.0),
                pos2(rect.right() - PANEL_PAD, rect.bottom() - 14.0),
            );
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(body_rect)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            child.set_clip_rect(body_rect.intersect(visible));
            // Block interaction while the panel fades out, without dimming it
            // further than the closing fade.
            child.visuals_mut().disabled_alpha = 1.0;
            if !interactive {
                child.disable();
            }
            egui::ScrollArea::vertical()
                .id_salt(app.settings_tab.label())
                .auto_shrink([false, false])
                .max_height(body_rect.height())
                .show(&mut child, |ui| {
                    ui.set_width(content_width);
                    match app.settings_tab {
                        SettingsTab::General => general_tab(app, ctx, ui),
                        SettingsTab::Maintenance => maintenance_tab(app, ctx, ui),
                        SettingsTab::About => about_tab(app, ui),
                    }
                });
        });
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(
        RichText::new(title)
            .font(theme::bold(13.0))
            .color(theme::text()),
    );
    ui.add_space(2.0);
}

fn dim(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(theme::text_dim()).size(12.5));
}

fn dim_wrapped(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(theme::text_dim()).size(12.5)).wrap());
}

fn action_card(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(theme::bg_chip())
        .stroke(egui::Stroke::new(1.0, theme::separator()))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            add_contents(ui);
        });
}

fn general_tab(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui) {
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("Bunnery")
                .font(theme::bold(18.0))
                .color(theme::text()),
        );
        ui.label(
            RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                .color(theme::text_dim()),
        );
    });

    section(ui, "Appearance");
    let mut theme_mode = app.theme_mode;
    ui.horizontal(|ui| {
        ui.label("Theme");
        ui.add_space(8.0);
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            ui.selectable_value(&mut theme_mode, mode, mode.label());
        }
    });
    if theme_mode != app.theme_mode {
        app.set_theme_mode(ctx, theme_mode);
    }
    dim(
        ui,
        "Follow system uses the Windows app mode. Dark is the default.",
    );
    ui.add_space(6.0);
    let mut backend = app.renderer_preference;
    ui.horizontal(|ui| {
        ui.label("Renderer");
        ui.add_space(8.0);
        for choice in [GraphicsBackend::Vulkan, GraphicsBackend::OpenGl] {
            ui.selectable_value(&mut backend, choice, choice.label());
        }
    });
    if backend != app.renderer_preference {
        app.set_renderer_preference(backend);
    }
    if app.renderer_fallback && backend == GraphicsBackend::Vulkan {
        dim(ui, "Vulkan could not start. Bunnery is using OpenGL now.");
    } else if app.renderer_fallback && backend == GraphicsBackend::OpenGl {
        dim(ui, "OpenGL could not start. Bunnery is using Vulkan now.");
    }
    if backend != app.active_renderer {
        ui.horizontal(|ui| {
            dim(
                ui,
                &format!(
                    "Active renderer: {}. Restart to use {}.",
                    app.active_renderer.label(),
                    backend.label()
                ),
            );
            if ui
                .button("Restart now")
                .on_hover_text(format!("Restart Bunnery with {}.", backend.label()))
                .clicked()
            {
                app.settings_open = false;
                crate::app::request_restart();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    } else {
        dim(
            ui,
            "Vulkan is the default. OpenGL is the fallback. Restart Bunnery after a change.",
        );
    }

    section(ui, "Gallery");
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("Layout");
        ui.add_space(8.0);
        if ui
            .selectable_value(&mut app.view_mode, ViewMode::Square, "Square")
            .changed()
        {
            changed = true;
        }
        if ui
            .selectable_value(&mut app.view_mode, ViewMode::River, "River")
            .changed()
        {
            changed = true;
        }
        if ui
            .selectable_value(&mut app.view_mode, ViewMode::Fill, "Fill")
            .changed()
        {
            changed = true;
        }
    });
    ui.horizontal(|ui| {
        ui.label("Zoom");
        let slider_changed = ui
            .scope(|ui| {
                let visuals = ui.visuals_mut();
                visuals.widgets.inactive.bg_fill = theme::separator();
                visuals.widgets.hovered.bg_fill = theme::text_dim();
                visuals.widgets.active.bg_fill = theme::text();
                visuals.selection.bg_fill = theme::accent();
                let slider = egui::Slider::new(&mut app.tile_size, 96.0..=320.0).show_value(false);
                ui.add_sized([220.0, 20.0], slider).changed()
            })
            .inner;
        if slider_changed {
            changed = true;
        }
        ui.label(
            RichText::new(format!("{:.0} px", app.tile_size))
                .color(theme::text_dim())
                .size(12.0),
        );
        if ui
            .small_button("Reset to default")
            .on_hover_text("Reset zoom to default (192 px)")
            .clicked()
        {
            app.tile_size = DEFAULT_TILE_SIZE;
            changed = true;
        }
    });
    ui.add_space(4.0);
    let mut group = app.group_duplicates;
    if ui
        .checkbox(&mut group, "Group identical cloud and local files")
        .on_hover_text(
            "Show a local file and cloud copies with the same bytes as one item. Actions use the local file.",
        )
        .changed()
    {
        app.set_group_duplicates(ctx, group);
    }
    if changed {
        app.view_changed(ctx);
    }
    dim(
        ui,
        "These options are the same as View options. Bunnery saves them for the next session.",
    );

    section(ui, "Libraries");
    ui.label(format!(
        "{} photos and {} videos",
        util::format_count(app.photos.len()),
        util::format_count(app.videos.len())
    ));
    dim(ui, "Pictures folders:");
    for root in util::picture_roots() {
        ui.horizontal(|ui| {
            dim(ui, &root.to_string_lossy());
            if ui.small_button("Open").clicked()
                && let Err(e) = util::open_with_default_app(&root)
            {
                app.settings_notice = Some(format!("Could not open the folder: {e}"));
            }
        });
    }
    if !app.libraries.is_empty() {
        ui.add_space(6.0);
        dim(ui, "Added libraries:");
        let libraries = app.libraries.clone();
        for library in libraries {
            let connected = library.path.is_dir();
            let path_text = library.path.to_string_lossy().into_owned();
            let reserve = if connected { 132.0 } else { 78.0 };
            let label_width = (ui.available_width() - reserve).max(120.0);
            ui.horizontal(|ui| {
                // Keep the buttons visible for long paths; the full path is
                // shown in a tooltip and the type stays on the second line.
                let label = egui::Label::new(
                    RichText::new(&path_text)
                        .color(theme::text_dim())
                        .size(12.5),
                )
                .truncate();
                ui.add_sized([label_width, 18.0], label)
                    .on_hover_text(&path_text);
                if connected
                    && ui.small_button("Open").clicked()
                    && let Err(e) = util::open_with_default_app(&library.path)
                {
                    app.settings_notice = Some(format!("Could not open the folder: {e}"));
                }
                if ui.small_button("Remove").clicked() {
                    match app.remove_library(&library.path, ctx) {
                        Ok(()) => {
                            app.settings_notice = Some(format!(
                                "Removed {}. The index is updating.",
                                library.path.to_string_lossy()
                            ));
                        }
                        Err(e) => {
                            app.settings_notice =
                                Some(format!("Could not remove the library: {e}"));
                        }
                    }
                }
            });
            let kind_text = if connected {
                library.kind.label().to_string()
            } else {
                format!("{} — not connected", library.kind.label())
            };
            ui.label(
                RichText::new(kind_text)
                    .color(if connected {
                        theme::text_dim()
                    } else {
                        theme::accent()
                    })
                    .size(12.0),
            );
        }
    }
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        if ui
            .add_sized([190.0, 30.0], egui::Button::new("Add library folder…"))
            .on_hover_text("Add a folder on a local drive, external drive or network share")
            .clicked()
        {
            app.add_libraries_from_dialog(ctx);
        }
    });
    dim(
        ui,
        "Added libraries are included in the gallery. Files on external drives and network shares get a small marker on their tiles.",
    );
    if let Some(notice) = &app.settings_notice {
        ui.add_space(8.0);
        ui.label(RichText::new(notice).color(theme::accent()).size(12.5));
    }
}

fn maintenance_tab(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui) {
    ui.add_space(8.0);
    dim_wrapped(
        ui,
        "These actions change only Bunnery's own data. Your photo and video files are never changed.",
    );

    section(ui, "Bunnery data");
    let data_dir = util::app_data_dir();
    let files = [
        ("index.db", "Photo list, ratings and settings"),
        ("thumbnails.db", "Thumbnail cache"),
        ("locations.db", "Location cache"),
        ("bunnery.log", "Log file"),
    ];
    egui::Grid::new("settings_data_sizes")
        .num_columns(3)
        .spacing([24.0, 7.0])
        .show(ui, |ui| {
            for (name, description) in files {
                let size = database_size(&data_dir.join(name));
                ui.label(RichText::new(name).color(theme::text()));
                ui.label(
                    RichText::new(description)
                        .color(theme::text_dim())
                        .size(12.5),
                );
                ui.label(
                    RichText::new(util::format_bytes(size))
                        .color(theme::text_dim())
                        .size(12.5),
                );
                ui.end_row();
            }
        });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui
            .add(egui::Button::new("Open data folder").min_size(egui::vec2(150.0, 30.0)))
            .clicked()
            && let Err(e) = util::open_with_default_app(&data_dir)
        {
            app.settings_notice = Some(format!("Could not open the folder: {e}"));
        }
        if ui
            .add(egui::Button::new("Open log file").min_size(egui::vec2(130.0, 30.0)))
            .clicked()
        {
            let log = data_dir.join("bunnery.log");
            if !log.is_file() {
                app.settings_notice = Some("There is no log file yet.".to_string());
            } else if let Err(e) = util::open_with_default_app(&log) {
                app.settings_notice = Some(format!("Could not open the log file: {e}"));
            }
        }
    });

    section(ui, "Regenerate databases");
    for (index, action) in [
        MaintenanceAction::Index,
        MaintenanceAction::Thumbnails,
        MaintenanceAction::Locations,
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            ui.add_space(10.0);
        }
        let confirming = app.settings_confirm == Some(action);
        let blocked = action == MaintenanceAction::Locations && app.location_scanning;
        action_card(ui, |ui| {
            ui.horizontal(|ui| {
                let button_width = 190.0;
                let text_width = (ui.available_width() - button_width - 26.0).max(190.0);
                ui.vertical(|ui| {
                    ui.set_width(text_width);
                    ui.label(RichText::new(action.title()).color(theme::text()));
                    ui.add_space(2.0);
                    dim_wrapped(ui, action.description());
                    if confirming {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Click the button again to continue.")
                                .color(theme::accent())
                                .size(12.0),
                        );
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                    let label = if confirming {
                        "Click again to confirm"
                    } else {
                        action.button_label()
                    };
                    let button = ui.add_enabled(
                        !blocked,
                        egui::Button::new(label).min_size(egui::vec2(button_width, 32.0)),
                    );
                    if button.clicked() {
                        if confirming {
                            app.settings_confirm = None;
                            perform_action(app, ctx, action);
                        } else {
                            app.settings_confirm = Some(action);
                            app.settings_notice = None;
                        }
                    }
                });
            });
        });
    }

    section(ui, "Location scan");
    action_card(ui, |ui| {
        ui.horizontal(|ui| {
            let button_width = 190.0;
            let text_width = (ui.available_width() - button_width - 26.0).max(190.0);
            ui.vertical(|ui| {
                ui.set_width(text_width);
                ui.label(
                    RichText::new("Scan library folders for locations")
                        .color(theme::text()),
                );
                ui.add_space(2.0);
                dim_wrapped(
                    ui,
                    "Reads location data from EXIF in all library folders, including local folders, external drives and network shares. Found locations are added to the location database.",
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                let button = ui.add_enabled(
                    !app.location_scanning,
                    egui::Button::new(if app.location_scanning {
                        "Scanning…"
                    } else {
                        "Scan libraries for locations"
                    })
                    .min_size(egui::vec2(button_width, 32.0)),
                );
                if button.clicked() {
                    app.settings_confirm = None;
                    if let Err(e) = app.scan_libraries_for_locations(ctx) {
                        app.settings_notice = Some(e);
                    }
                }
            });
        });
    });

    if let Some(notice) = &app.settings_notice {
        ui.add_space(12.0);
        ui.add(egui::Label::new(RichText::new(notice).color(theme::accent()).size(12.5)).wrap());
    }
}

fn perform_action(app: &mut BunneryApp, ctx: &egui::Context, action: MaintenanceAction) {
    let result = match action {
        MaintenanceAction::Index => app.reset_index_database(ctx),
        MaintenanceAction::Thumbnails => app.clear_thumbnail_cache(),
        MaintenanceAction::Locations => app.reset_location_database(ctx),
    };
    app.settings_notice = Some(match result {
        Ok(()) => action.done().to_string(),
        Err(e) => format!("Could not complete the action: {e}"),
    });
}

/// Size of a SQLite file and its write-ahead files, or of the log file.
fn database_size(path: &Path) -> u64 {
    let mut total = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    for suffix in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_os_string();
        side.push(suffix);
        total += std::fs::metadata(std::path::PathBuf::from(side))
            .map(|meta| meta.len())
            .unwrap_or(0);
    }
    total
}

fn about_tab(app: &mut BunneryApp, ui: &mut Ui) {
    ui.add_space(8.0);
    ui.label(
        RichText::new("Bunnery")
            .font(theme::bold(18.0))
            .color(theme::text()),
    );
    ui.label(
        RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(theme::text_dim()),
    );
    section(ui, "About");
    dim(
        ui,
        "Bunnery is a photo and video gallery for Windows. It lists files in your Pictures folders and OneDrive\\Pictures, shows previews, locations and ratings, and opens photos for viewing, RAW develop and simple edits.",
    );
    section(ui, "Help");
    let shortcuts = [
        ("F5", "Refresh the photo index"),
        ("Ctrl+F", "Go to the search box"),
        ("Left / Right", "Previous or next photo in the viewer"),
        ("+ / −", "Zoom in or out in the viewer"),
        ("0", "Fit the photo to the window"),
        ("F", "Add or remove a favorite in the viewer"),
        ("D", "Mark a photo as disliked in the viewer"),
        ("Esc", "Close the viewer or leave a panel"),
        ("Click tab twice", "Show or hide sidebar labels"),
    ];
    egui::Grid::new("settings_shortcuts")
        .num_columns(2)
        .spacing([18.0, 5.0])
        .show(ui, |ui| {
            for (keys, action) in shortcuts {
                ui.label(
                    RichText::new(keys)
                        .font(theme::bold(12.5))
                        .color(theme::text()),
                );
                ui.label(RichText::new(action).color(theme::text_dim()).size(12.5));
                ui.end_row();
            }
        });
    ui.add_space(6.0);
    dim(
        ui,
        "Ratings are saved in local JPEG and TIFF files when possible. iCloud favorites are read from iCloud Photos; changes to them stay in Bunnery.",
    );
    if let Some(notice) = &app.settings_notice {
        ui.add_space(8.0);
        ui.label(RichText::new(notice).color(theme::accent()).size(12.5));
    }
}
