//! The loading card in a native window, on screen a few milliseconds after start: the program's own window only
//! appears once the GPU is set up (~0.6 s). The card is drawn by the same egui code as in the program
//! (`splash::loading_card`), rasterized on the CPU, at the place where the program will show its own card, so
//! the hand-over looks like one window changing its content.
//!
//! Only Windows has the native window for now; elsewhere the card appears with the program's window.

use egui::{Color32, ColorImage, ImageSource, Pos2, Rect, TextureId, Vec2};
use std::collections::HashMap;
use std::sync::Mutex;

/// Where the program's window will open (logical points, as eframe restores it).
pub struct MainWindow {
    pub position: Option<Pos2>,
    pub inner_size: Option<Vec2>,
    pub maximized: bool,
}

struct State {
    /// The native window (an HWND), 0 until it exists.
    window: isize,
    closed: bool,
    /// Where the card is on screen, in physical pixels: the program puts its own card there.
    screen_rect: Option<Rect>,
}

static STATE: Mutex<State> = Mutex::new(State { window: 0, closed: false, screen_rect: None });

/// Where the native card is (or was), in physical pixels.
pub fn screen_rect() -> Option<Rect> {
    STATE.lock().ok()?.screen_rect
}

/// Closes the native window (the program's card took over); call it from the program's second frame; also cancels it if it is not open yet.
pub fn close() {
    let Ok(mut state) = STATE.lock() else { return };
    if !state.closed {
        state.closed = true;
        platform::close(state.window);
    }
}

/// Call it while the program's window is being created.
pub fn show(main_window: MainWindow, logo: ImageSource<'static>) {
    platform::show(main_window, logo);
}

/// The loading card at `scale` physical pixels per point, drawn by egui and rasterized on the CPU.
pub fn render_loading_card(scale: f32, logo: &ImageSource<'static>, status: &str) -> ColorImage {
    let ctx = egui::Context::default();
    crate::theme::apply(&ctx);
    egui_extras::install_image_loaders(&ctx);
    let card = Rect::from_min_size(Pos2::ZERO, crate::splash::SIZE);
    let mut textures: HashMap<TextureId, ColorImage> = HashMap::new();
    let mut last_output = None;
    // the logo is decoded during the first pass and drawn from the second
    for _ in 0..3 {
        let mut input = egui::RawInput { screen_rect: Some(card), ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
        let output = ctx.run_ui(input, |ui| crate::splash::loading_card(ui, card, logo, status, None));
        for (id, delta) in &output.textures_delta.set {
            let egui::ImageData::Color(image) = &delta.image;
            match (delta.pos, textures.get_mut(id)) {
                (Some([left, top]), Some(target)) => {
                    for y in 0..image.size[1] {
                        let row = (top + y) * target.size[0] + left;
                        target.pixels[row..row + image.size[0]].copy_from_slice(&image.pixels[y * image.size[0]..(y + 1) * image.size[0]]);
                    }
                }
                _ => {
                    textures.insert(*id, (**image).clone());
                }
            }
        }
        last_output = Some(output);
    }
    let output = last_output.unwrap();
    let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
    let size = [(card.width() * scale).round() as usize, (card.height() * scale).round() as usize];
    rasterize(&primitives, &textures, output.pixels_per_point, size)
}

/// Draws egui's triangles into an image: vertex colours times bilinear texels, blended over in gamma space as
/// egui's GPU renderer does. Anti-aliasing comes from egui's feathered edges, so one sample per pixel is enough.
fn rasterize(primitives: &[egui::ClippedPrimitive], textures: &HashMap<TextureId, ColorImage>, pixels_per_point: f32, size: [usize; 2]) -> ColorImage {
    let [width, height] = size;
    let mut pixels = vec![[0.0_f32; 4]; width * height];
    let edge = |a: [f32; 2], b: [f32; 2], p: [f32; 2]| (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]);
    for primitive in primitives {
        let egui::epaint::Primitive::Mesh(mesh) = &primitive.primitive else { continue };
        let Some(texture) = textures.get(&mesh.texture_id) else { continue };
        let clip = primitive.clip_rect;
        let clip_x = ((clip.min.x * pixels_per_point).floor().max(0.0) as usize, ((clip.max.x * pixels_per_point).ceil().max(0.0) as usize).min(width));
        let clip_y = ((clip.min.y * pixels_per_point).floor().max(0.0) as usize, ((clip.max.y * pixels_per_point).ceil().max(0.0) as usize).min(height));
        for triangle in mesh.indices.chunks_exact(3) {
            let corners = [0, 1, 2].map(|i| &mesh.vertices[triangle[i] as usize]);
            let points = corners.map(|vertex| [vertex.pos.x * pixels_per_point, vertex.pos.y * pixels_per_point]);
            let area = edge(points[0], points[1], points[2]);
            if area.abs() < 1e-6 {
                continue;
            }
            let min_x = (points.iter().map(|p| p[0]).fold(f32::MAX, f32::min).floor().max(0.0) as usize).max(clip_x.0);
            let max_x = (points.iter().map(|p| p[0]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(clip_x.1);
            let min_y = (points.iter().map(|p| p[1]).fold(f32::MAX, f32::min).floor().max(0.0) as usize).max(clip_y.0);
            let max_y = (points.iter().map(|p| p[1]).fold(f32::MIN, f32::max).ceil().max(0.0) as usize).min(clip_y.1);
            let colors = corners.map(|vertex| vertex.color.to_array().map(|channel| channel as f32 / 255.0));
            for y in min_y..max_y {
                for x in min_x..max_x {
                    let center = [x as f32 + 0.5, y as f32 + 0.5];
                    let weight_0 = edge(points[1], points[2], center) / area;
                    let weight_1 = edge(points[2], points[0], center) / area;
                    let weight_2 = 1.0 - weight_0 - weight_1;
                    if weight_0 < 0.0 || weight_1 < 0.0 || weight_2 < 0.0 {
                        continue;
                    }
                    let weights = [weight_0, weight_1, weight_2];
                    let interpolate = |value: &dyn Fn(usize) -> f32| (0..3).map(|i| weights[i] * value(i)).sum::<f32>();
                    let u = interpolate(&|i| corners[i].uv.x);
                    let v = interpolate(&|i| corners[i].uv.y);
                    let texel = sample(texture, u, v);
                    let source: [f32; 4] = std::array::from_fn(|channel| interpolate(&|i| colors[i][channel]) * texel[channel]);
                    let destination = &mut pixels[y * width + x];
                    for channel in 0..4 {
                        destination[channel] = source[channel] + destination[channel] * (1.0 - source[3]);
                    }
                }
            }
        }
    }
    let to_byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    ColorImage::new(size, pixels.iter().map(|p| Color32::from_rgba_premultiplied(to_byte(p[0]), to_byte(p[1]), to_byte(p[2]), to_byte(p[3]))).collect())
}

/// Bilinear texel at (u, v) in 0..1, premultiplied, channels in 0..1.
fn sample(texture: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let [width, height] = texture.size;
    let x = (u * width as f32 - 0.5).clamp(0.0, width as f32 - 1.0);
    let y = (v * height as f32 - 0.5).clamp(0.0, height as f32 - 1.0);
    let (left, top) = (x.floor() as usize, y.floor() as usize);
    let (right, bottom) = ((left + 1).min(width - 1), (top + 1).min(height - 1));
    let (fraction_x, fraction_y) = (x - left as f32, y - top as f32);
    let texel = |column: usize, row: usize| texture.pixels[row * width + column].to_array().map(|channel| channel as f32 / 255.0);
    let (top_left, top_right, bottom_left, bottom_right) = (texel(left, top), texel(right, top), texel(left, bottom), texel(right, bottom));
    std::array::from_fn(|channel| {
        let upper = top_left[channel] + (top_right[channel] - top_left[channel]) * fraction_x;
        let lower = bottom_left[channel] + (bottom_right[channel] - bottom_left[channel]) * fraction_x;
        upper + (lower - upper) * fraction_y
    })
}

#[cfg(windows)]
mod platform {
    use super::{MainWindow, STATE};
    use egui::{pos2, Rect};
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, UpdateWindow, GetMonitorInfoW, MonitorFromPoint, SetDIBitsToDevice, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, MONITORINFO,
        MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, ShowWindow,
        TranslateMessage, IDC_APPSTARTING, MSG, SW_SHOWNOACTIVATE, WM_CLOSE, WM_DESTROY, WM_PAINT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_POPUP,
    };

    /// The card's pixels, BGRA, top row first.
    static IMAGE: OnceLock<(i32, i32, Vec<u8>)> = OnceLock::new();

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    pub fn show(main_window: MainWindow, logo: egui::ImageSource<'static>) {
        // SAFETY: plain Win32 calls with valid arguments; winit asks for the same awareness later (and ignores the
        // refusal once it is set), the card must be sized in physical pixels before that
        let (screen_rect, scale) = unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let anchor = main_window.position.map_or(POINT { x: 0, y: 0 }, |position| POINT { x: position.x as i32, y: position.y as i32 });
            let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTOPRIMARY);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            GetMonitorInfoW(monitor, &mut info);
            let (mut dpi_x, mut dpi_y) = (96, 96);
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let scale = dpi_x as f32 / 96.0;
            let work_area = Rect::from_min_max(pos2(info.rcWork.left as f32, info.rcWork.top as f32), pos2(info.rcWork.right as f32, info.rcWork.bottom as f32));
            // centred on the program's window as it will open
            let target = match (main_window.maximized, main_window.position, main_window.inner_size) {
                (false, Some(position), Some(size)) => Rect::from_min_size(position, size * scale),
                _ => work_area,
            };
            let size = crate::splash::SIZE * scale;
            let centered = Rect::from_center_size(target.center(), size).min;
            // kept on the screen, on whole pixels
            let left = centered.x.min(work_area.right() - size.x).max(work_area.left()).round();
            let top = centered.y.min(work_area.bottom() - size.y).max(work_area.top()).round();
            (Rect::from_min_size(pos2(left, top), size.round()), scale)
        };
        if let Ok(mut state) = STATE.lock() {
            state.screen_rect = Some(screen_rect);
        }
        let status = i18n::tr!("Starting…").to_string();
        std::thread::spawn(move || {
            let image = super::render_loading_card(scale, &logo, &status);
            let bgra = image.pixels.iter().flat_map(|color| [color.b(), color.g(), color.r(), 255]).collect();
            let _ = IMAGE.set((image.size[0] as i32, image.size[1] as i32, bgra));
            // SAFETY: the window is created, used and destroyed on this thread only; `window_proc` reads `IMAGE`,
            // set above and never changed
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class_name = wide("casing-splash");
                let class = WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    hCursor: LoadCursorW(0, IDC_APPSTARTING),
                    lpszClassName: class_name.as_ptr(),
                    ..std::mem::zeroed()
                };
                RegisterClassW(&class);
                let title = wide(osm::program().name);
                let window = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    class_name.as_ptr(),
                    title.as_ptr(),
                    WS_POPUP,
                    screen_rect.left() as i32,
                    screen_rect.top() as i32,
                    screen_rect.width() as i32,
                    screen_rect.height() as i32,
                    0,
                    0,
                    instance,
                    std::ptr::null(),
                );
                if window == 0 {
                    return;
                }
                let closed = STATE.lock().map(|mut state| {
                    state.window = window;
                    state.closed
                });
                if closed.unwrap_or(true) {
                    // the program was faster than the card
                    DestroyWindow(window);
                    return;
                }
                ShowWindow(window, SW_SHOWNOACTIVATE);
                UpdateWindow(window);
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, 0, 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        });
    }

    pub fn close(window: isize) {
        if window != 0 {
            // SAFETY: posting to a window of this process; harmless if it is already gone
            unsafe {
                PostMessageW(window, WM_CLOSE, 0, 0);
            }
        }
    }

    unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: called by Windows on the splash thread with a valid window
        unsafe {
            match message {
                WM_PAINT => {
                    let mut paint: PAINTSTRUCT = std::mem::zeroed();
                    let device = BeginPaint(window, &mut paint);
                    if let Some((width, height, bgra)) = IMAGE.get() {
                        let mut info: BITMAPINFO = std::mem::zeroed();
                        info.bmiHeader = BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: *width,
                            biHeight: -height, // top row first
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB,
                            ..std::mem::zeroed()
                        };
                        SetDIBitsToDevice(device, 0, 0, *width as u32, *height as u32, 0, 0, 0, *height as u32, bgra.as_ptr().cast(), &info, DIB_RGB_COLORS);
                    }
                    EndPaint(window, &paint);
                    0
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::MainWindow;

    pub fn show(_main_window: MainWindow, _logo: egui::ImageSource<'static>) {}

    pub fn close(_window: isize) {}
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_card_is_drawn_on_the_cpu() {
        let red_disc = b"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 8 8'><circle cx='4' cy='4' r='4' fill='#f00'/></svg>";
        let logo = egui::ImageSource::Bytes { uri: "bytes://test-logo.svg".into(), bytes: egui::load::Bytes::Static(red_disc) };
        let image = super::render_loading_card(1.0, &logo, "Starting…");
        assert_eq!(image.size, [720, 420]);
        let pixel = |x: usize, y: usize| image.pixels[y * 720 + x];
        // the backdrop's colour on the left, where the drawing fades out
        assert_eq!(pixel(10, 60), Color32::from_rgb(0x13, 0x15, 0x18));
        // the logo, left of the program's name
        let logo = (32..80).flat_map(|x| (116..170).map(move |y| (x, y))).any(|(x, y)| pixel(x, y).r() > 200 && pixel(x, y).g() < 120);
        assert!(logo, "no logo drawn");
    }

    use egui::Color32;
}
