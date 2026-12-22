//! Opening a program's window: where and how large it was, without the blinks winit and eframe have on Windows, with
//! the native loading card on screen while the GPU starts.

use crate::splash_native;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct MainWindow {
    /// PNG of the program's icon.
    pub icon: &'static [u8],
    pub logo: egui::ImageSource<'static>,
    pub size: [f32; 2],
    pub min_size: [f32; 2],
    /// Show the native loading card.
    pub splash: bool,
    /// A check: nothing is read from the user's saved settings nor written to them.
    pub automated: bool,
}

/// The program's settings as eframe saved them; read before it starts, for what is needed earlier (the language).
pub fn saved_settings() -> HashMap<String, String> {
    eframe::storage_dir(osm::program().name).and_then(|dir| std::fs::read_to_string(dir.join("app.ron")).ok()).and_then(|text| ron::from_str(&text).ok()).unwrap_or_default()
}

/// The saved window state was maximized: `first_frame` maximizes the window.
static START_MAXIMIZED: AtomicBool = AtomicBool::new(false);

/// eframe's options for this window. `settings`: `saved_settings()`, or nothing for an automated run.
pub fn options(window: MainWindow, settings: &HashMap<String, String>) -> eframe::NativeOptions {
    let maximized_inner_position = settings.get("window").and_then(|window| saved_maximized_inner_position(window));
    // an automated run gets its own settings file, emptied first
    let persistence_path = window.automated.then(|| std::env::temp_dir().join(format!("{}-check-state.ron", osm::program().name)));
    if let Some(path) = &persistence_path {
        let _ = std::fs::remove_file(path);
    }
    let (splash, logo) = (window.splash, window.logo);
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(window.size)
            .with_min_inner_size(window.min_size)
            .with_title(osm::program().name)
            .with_icon(eframe::icon_data::from_png_bytes(window.icon).expect("embedded icon")),
        persist_window: !window.automated,
        persistence_path,
        // On Windows, winit shows a hidden window when it creates it maximized, then eframe hides it again until
        // the first frame: a blink at every start. Create it unmaximized and maximize it at the first frame.
        window_builder: Some(Box::new(move |mut builder| {
            let maximized = builder.maximized.take() == Some(true);
            if let (true, Some(inner_position)) = (maximized, maximized_inner_position) {
                builder.position = Some(logical_position(inner_position));
            }
            START_MAXIMIZED.store(maximized, Ordering::Relaxed);
            // the first thing on screen: eframe builds the window here, then spends ~0.6 s setting up the GPU
            if splash {
                splash_native::show(splash_native::MainWindow { position: builder.position, inner_size: builder.inner_size, maximized }, logo.clone());
            }
            builder
        })),
        ..Default::default()
    }
}

/// Call it at the start of every frame.
pub fn begin_frame(ctx: &egui::Context) {
    if START_MAXIMIZED.swap(false, Ordering::Relaxed) {
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Maximized(true));
    }
    // the window is on screen from its second frame: the program's own card, if any, replaces the native one
    if ctx.cumulative_frame_nr() >= 1 {
        splash_native::close();
    }
}

/// eframe restores a window from its outer position, which for a maximized window is a few pixels off its
/// screen ((-8, -8) on Windows); its check against each screen then accepts a neighbouring screen too and moves
/// the window there. The inner position lies inside the right screen: (x, y) in pixels, when saved maximized.
fn saved_maximized_inner_position(window_ron: &str) -> Option<[f32; 2]> {
    let field = |map: &ron::Map, name: &str| map.get(&ron::Value::String(name.to_string())).cloned();
    let ron::Value::Map(window) = ron::from_str::<ron::Value>(window_ron).ok()? else { return None };
    if field(&window, "maximized") != Some(ron::Value::Bool(true)) {
        return None;
    }
    let Some(ron::Value::Option(Some(position))) = field(&window, "inner_position_pixels") else { return None };
    let ron::Value::Map(position) = *position else { return None };
    let coordinate = |name: &str| match field(&position, name) {
        Some(ron::Value::Number(number)) => Some(number.into_f64() as f32),
        _ => None,
    };
    Some([coordinate("x")?, coordinate("y")?])
}

/// Pixels to the points a window position is given in, at the scale of the screen under them.
fn logical_position(pixels: [f32; 2]) -> egui::Pos2 {
    #[cfg(windows)]
    // SAFETY: plain Win32 queries with valid arguments
    let scale = unsafe {
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let monitor = MonitorFromPoint(windows_sys::Win32::Foundation::POINT { x: pixels[0] as i32, y: pixels[1] as i32 }, MONITOR_DEFAULTTONEAREST);
        let (mut dpi_x, mut dpi_y) = (96, 96);
        GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        dpi_x as f32 / 96.0
    };
    #[cfg(not(windows))]
    let scale = 1.0;
    egui::pos2(pixels[0] / scale, pixels[1] / scale)
}

#[cfg(test)]
mod tests {
    #[test]
    fn maximized_window_position() {
        let saved = "(inner_position_pixels:Some((x:0.0,y:23.0)),outer_position_pixels:Some((x:-8.0,y:-8.0)),fullscreen:false,maximized:true,inner_size_points:Some((x:2560.0,y:1369.0)))";
        assert_eq!(super::saved_maximized_inner_position(saved), Some([0.0, 23.0]));
        assert_eq!(super::saved_maximized_inner_position(&saved.replace("maximized:true", "maximized:false")), None);
    }
}
