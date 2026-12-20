#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cache;
mod cloud;
mod duplicates;
mod exif_info;
mod file_ops;
mod icloud;
mod image_edit;
mod import;
mod index;
mod library;
mod location;
mod logging;
mod map;
mod model;
mod psd;
mod rating;
mod raw_develop;
mod screenshot;
mod thumbs;
mod ui;
mod util;
mod video;
mod winimage;
mod xcf;

use std::sync::Arc;

fn main() -> eframe::Result {
    logging::init();
    logging::mark_start();
    logging::info("Bunnery starting");

    loop {
        let result = run_once();
        if app::take_restart_requested() {
            logging::info("restarting with the saved renderer");
            continue;
        }
        return result;
    }
}

fn run_once() -> eframe::Result {
    let preferred = app::saved_graphics_backend();
    logging::info(format!("renderer setting: {}", preferred.label()));
    let fallback = match preferred {
        app::GraphicsBackend::Vulkan => app::GraphicsBackend::OpenGl,
        app::GraphicsBackend::OpenGl => app::GraphicsBackend::Vulkan,
    };
    match run_app(preferred, false) {
        Ok(()) => Ok(()),
        Err(err) => {
            logging::warn(format!(
                "{} renderer failed: {err}. Trying {}.",
                preferred.label(),
                fallback.label()
            ));
            match run_app(fallback, true) {
                Ok(()) => Ok(()),
                Err(fallback_err) => {
                    logging::warn(format!(
                        "{} renderer failed: {fallback_err}",
                        fallback.label()
                    ));
                    Err(fallback_err)
                }
            }
        }
    }
}

fn run_app(backend: app::GraphicsBackend, renderer_fallback: bool) -> eframe::Result {
    let [width, height] = default_window_size();
    let mut options = eframe::NativeOptions {
        centered: true,
        // File clipboard shortcuts are handled by the app. Text fields get
        // translated Copy/Cut/Paste events from app.rs.
        clipboard_shortcuts: false,
        viewport: egui::ViewportBuilder::default()
            .with_title("Bunnery")
            .with_inner_size([width, height])
            .with_min_inner_size([720.0, 520.0])
            .with_drag_and_drop(true)
            .with_icon(Arc::new(app_icon())),
        ..Default::default()
    };
    match backend {
        app::GraphicsBackend::Vulkan => {
            let mut wgpu_setup = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
            wgpu_setup.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN;
            let wgpu_setup = eframe::egui_wgpu::WgpuSetup::CreateNew(wgpu_setup);
            options.renderer = eframe::Renderer::Wgpu;
            // Keep the same low-latency vsync behavior as the OpenGL renderer.
            options.wgpu_options.wgpu_setup = wgpu_setup;
        }
        app::GraphicsBackend::OpenGl => {
            options.renderer = eframe::Renderer::Glow;
        }
    }
    eframe::run_native(
        "Bunnery",
        options,
        Box::new(move |cc| Ok(Box::new(app::BunneryApp::new(cc, renderer_fallback)))),
    )
}

/// Default inner window size, reduced when needed so the whole window fits
/// inside the desktop work area and the task bar stays visible.
fn default_window_size() -> [f32; 2] {
    let mut inner = [1240.0f32, 820.0];
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::HiDpi::GetDpiForSystem;
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };
        let mut work = RECT::default();
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut RECT as *mut core::ffi::c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
            .is_ok()
        };
        if ok && work.right > work.left && work.bottom > work.top {
            let dpi = unsafe { GetDpiForSystem() };
            let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
            let work_width = (work.right - work.left) as f32 / scale;
            let work_height = (work.bottom - work.top) as f32 / scale;
            // Space for the title bar and a margin above the task bar, since
            // the window is centered on the monitor.
            inner[0] = inner[0].min((work_width - 80.0).max(720.0));
            inner[1] = inner[1].min((work_height - 130.0).max(520.0));
        }
    }
    inner
}

/// A simple 64x64 app icon: white mountains and sun on a blue rounded square.
fn app_icon() -> egui::IconData {
    const SIZE: usize = 64;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let in_triangle = |px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)| -> bool {
        let d1 = (px - b.0) * (a.1 - b.1) - (a.0 - b.0) * (py - b.1);
        let d2 = (px - c.0) * (b.1 - c.1) - (b.0 - c.0) * (py - c.1);
        let d3 = (px - a.0) * (c.1 - a.1) - (c.0 - a.0) * (py - a.1);
        let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
        let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
        !(has_neg && has_pos)
    };

    for y in 0..SIZE {
        for x in 0..SIZE {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            // Rounded square mask.
            let radius = 14.0f32;
            let cx = fx.clamp(radius, SIZE as f32 - radius);
            let cy = fy.clamp(radius, SIZE as f32 - radius);
            let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let alpha = (radius - dist + 0.5).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            let t = fy / SIZE as f32;
            let mut rgb = [
                56.0 + (28.0 - 56.0) * t,
                140.0 + (96.0 - 140.0) * t,
                255.0 + (200.0 - 255.0) * t,
            ];
            // Sun
            if ((fx - 45.0).powi(2) + (fy - 20.0).powi(2)).sqrt() < 6.5 {
                rgb = [255.0, 255.0, 255.0];
            }
            // Mountains
            if in_triangle(fx, fy, (6.0, 52.0), (25.0, 23.0), (44.0, 52.0))
                || in_triangle(fx, fy, (28.0, 52.0), (43.0, 31.0), (58.0, 52.0))
            {
                rgb = [255.0, 255.0, 255.0];
            }
            let index = (y * SIZE + x) * 4;
            rgba[index] = rgb[0] as u8;
            rgba[index + 1] = rgb[1] as u8;
            rgba[index + 2] = rgb[2] as u8;
            rgba[index + 3] = (alpha * 255.0) as u8;
        }
    }

    egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    }
}
