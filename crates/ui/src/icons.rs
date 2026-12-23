//! Line icons from `assets/icons` (16 × 16 grid, white strokes, tinted when drawn) and the icon button
//! of the mock-up: transparent at rest, hover and pressed states with a 1 px border.

use crate::theme;
use egui::{ImageSource, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2};

/// The icon of a file in `assets/icons`, by its name; an unknown name does not compile. The caller needs `egui`.
#[macro_export]
macro_rules! icon {
    ($name:literal) => {
        egui::ImageSource::Bytes {
            uri: std::borrow::Cow::Borrowed(concat!("bytes://icons/", $name, ".svg")),
            bytes: egui::load::Bytes::Static(const { $crate::icons::svg($name) }),
        }
    };
}
pub use crate::icon;

include!(concat!(env!("OUT_DIR"), "/icons.rs"));

/// Paints an icon tinted with `color`, `size` points square, centred on `at`.
pub fn paint(ui: &Ui, icon: ImageSource<'static>, at: egui::Pos2, size: f32, color: egui::Color32) {
    egui::Image::new(icon).tint(color).paint_at(ui, Rect::from_center_size(at, Vec2::splat(size)));
}

/// Paints an icon with a painter (clipped to its area, unlike `paint`), once its texture is loaded.
pub fn paint_with(painter: &egui::Painter, icon: ImageSource<'static>, rect: Rect, color: egui::Color32) {
    if let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(icon).load_for_size(painter.ctx(), rect.size()) {
        painter.image(texture.id, rect, Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)), color);
    }
}

/// Icon button in a given rect. `pressed`: a tool that is on (mode palette). `tooltip` is also its accessible name.
pub fn button_at(ui: &mut Ui, rect: Rect, id: egui::Id, icon: ImageSource<'static>, tooltip: &str, enabled: bool, pressed: bool) -> Response {
    let response = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let (background, icon_color) = if !enabled {
        (None, theme::DISABLED)
    } else if pressed {
        (Some((theme::SEL_BG, theme::SEL_BORDER)), theme::SEL_TEXT)
    } else if response.is_pointer_button_down_on() {
        (Some((theme::PRESSED, theme::HOVER_BORDER)), theme::ICON)
    } else if response.hovered() {
        (Some((theme::HOVER, theme::HOVER_BORDER)), theme::ICON)
    } else {
        (None, theme::ICON)
    };
    let painter = ui.painter();
    if let Some((fill, border)) = background {
        painter.rect(rect, 3.0, fill, Stroke::new(1.0_f32, border), StrokeKind::Inside);
    }
    if response.has_focus() {
        painter.rect_stroke(rect, 3.0, Stroke::new(1.0_f32, theme::FOCUS), StrokeKind::Inside);
    }
    let icon_size = if rect.width() >= 24.0 { 16.0 } else { 10.0 };
    paint(ui, icon, rect.center(), icon_size, icon_color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tooltip));
    if enabled { response.on_hover_text(tooltip) } else { response.on_disabled_hover_text(tooltip) }
}

/// Icon button laid out in the current ui, `size` points square (28 toolbar, 24 panel bars, 20 title strips).
pub fn button(ui: &mut Ui, size: f32, icon: ImageSource<'static>, tooltip: &str, enabled: bool, pressed: bool) -> Response {
    // its own place gives its identity: the tooltip would be shared by the same button on each row of a list
    let (rect, place) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    button_at(ui, rect, place.id.with("icon_button"), icon, tooltip, enabled, pressed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_button_on_two_rows_is_two_buttons() {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        let mut ids = Vec::new();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ids = (0..2).map(|_| ui.horizontal(|ui| button(ui, 24.0, icon!("copy"), "Copy", true, false).id).inner).collect();
        });
        assert_ne!(ids[0], ids[1]);
    }
}
