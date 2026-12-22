//! Pieces of the menu bar, the toolbar and the status bar.

use crate::{icons, theme};
use egui::{Atom, ImageSource, Rect, Response, Stroke, Ui};

/// First cell of a menu line: the icon, or the same width left blank so that the names line up.
pub fn menu_icon(icon: Option<ImageSource<'static>>) -> Atom<'static> {
    use egui::AtomExt as _;
    let size = egui::Vec2::splat(14.0);
    match icon {
        Some(icon) => egui::Image::new(icon).tint(theme::ICON).atom_size(size),
        None => Atom::default().atom_size(size),
    }
}

pub fn menu_line(ui: &mut Ui, icon: Option<ImageSource<'static>>, label: &str, shortcut: String, enabled: bool, selected: bool) -> Response {
    ui.add_enabled(enabled, egui::Button::new((menu_icon(icon), label)).shortcut_text(shortcut).selected(selected))
}

/// As in Windows menu bars: while one menu is open, hovering another title opens that one instead.
pub fn open_menus_on_hover(ui: &Ui, titles: &[Response]) {
    let menu_ids: Vec<egui::Id> = titles.iter().map(egui::Popup::default_response_id).collect();
    if !menu_ids.iter().any(|&menu_id| egui::Popup::is_id_open(ui.ctx(), menu_id)) {
        return;
    }
    for (title, &menu_id) in titles.iter().zip(&menu_ids) {
        if title.hovered() && !egui::Popup::is_id_open(ui.ctx(), menu_id) {
            egui::Popup::open_id(ui.ctx(), menu_id);
            ui.ctx().request_repaint();
        }
    }
}

/// Vertical line between two groups of a toolbar.
pub fn group_separator(ui: &mut Ui) {
    ui.add_space(6.0);
    let x = ui.cursor().left();
    let y = ui.max_rect().center().y;
    ui.painter().vline(x, (y - 14.0)..=(y + 14.0), Stroke::new(1.0_f32, theme::GROUP_SEP));
    ui.add_space(7.0);
}

/// Fixed cells like JOSM's status bar, so nothing jumps when a text changes.
pub struct StatusCells {
    left: f32,
}

impl StatusCells {
    pub fn new(ui: &Ui) -> StatusCells {
        StatusCells { left: ui.max_rect().left() }
    }

    /// A cell and the line on its right; clickable if `on_click` says what a click does (its tooltip).
    pub fn cell(&mut self, ui: &mut Ui, width: f32, icon: Option<ImageSource<'static>>, text: &str, color: egui::Color32, on_click: Option<&str>) -> Response {
        let bar = ui.max_rect();
        let rect = Rect::from_x_y_ranges(self.left..=(self.left + width).min(bar.right()), bar.y_range());
        self.left += width;
        let sense = if on_click.is_some() { egui::Sense::click() } else { egui::Sense::hover() };
        let response = ui.interact(rect, ui.id().with(("status-cell", self.left as i32)), sense);
        if on_click.is_some() && response.hovered() {
            ui.painter().rect_filled(rect, 0.0, theme::HOVER);
        }
        let mut text_left = rect.left() + 10.0;
        if let Some(icon) = icon {
            icons::paint(ui, icon, egui::pos2(text_left + 6.0, rect.center().y), 12.0, color);
            text_left += 18.0;
        }
        crate::panels::fit_text(ui, egui::pos2(text_left, rect.center().y), text, egui::FontId::proportional(11.0), color, rect.right() - text_left - 4.0);
        ui.painter().vline(rect.right() - 0.5, bar.y_range(), Stroke::new(1.0_f32, theme::BORDER));
        response.widget_info(|| egui::WidgetInfo::labeled(if on_click.is_some() { egui::WidgetType::Button } else { egui::WidgetType::Label }, true, text));
        match on_click {
            Some(tooltip) => response.on_hover_text(tooltip),
            None => response,
        }
    }

    /// What is left of the bar: the last message.
    pub fn rest(self, ui: &mut Ui, text: &str, color: egui::Color32) {
        let bar = ui.max_rect();
        crate::panels::fit_text(ui, egui::pos2(self.left + 10.0, bar.center().y), text, egui::FontId::proportional(11.0), color, bar.right() - self.left - 20.0);
        let rect = Rect::from_x_y_ranges(self.left..=bar.right().max(self.left), bar.y_range());
        ui.interact(rect, ui.id().with("status-message"), egui::Sense::hover()).on_hover_text(text);
    }
}
