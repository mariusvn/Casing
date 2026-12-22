//! Docked panels: 24 px title strips (caret, semibold title, a short note, detach and close), a body and an optional
//! bar of buttons. Each panel can be collapsed, resized, closed, or moved: a column on the right or the left, a band
//! at the bottom (side by side), a window inside the main one or a window of its own. Drag the title strip, or
//! right-click it.
//!
//! The program numbers its panels from 0 and answers for them through `PanelHost`.

use crate::icons::{self, icon};
use crate::theme;
use egui::{Align2, FontId, ImageSource, Rect, Sense, Shape, Stroke, Ui, UiBuilder, Vec2};
use i18n::tr;

/// Index of a panel in `Panels`.
pub type PanelId = usize;

const TITLE_HEIGHT: f32 = 24.0;
const HANDLE_HEIGHT: f32 = 4.0;
/// The bar of a detached panel, and the usual height of a `button_bar`.
pub const BAR_HEIGHT: f32 = 34.0;

pub trait PanelHost {
    fn panels(&mut self) -> &mut Panels;
    fn panel_title(&self, panel: PanelId) -> &'static str;
    /// Short note after the title (a count, a name).
    fn panel_note(&self, _panel: PanelId) -> String {
        String::new()
    }
    fn panel_body(&mut self, ui: &mut Ui, panel: PanelId);
    /// Drawn under the body, which scrolls without it. `panel_footer_height` must tell its height.
    fn panel_footer(&mut self, _ui: &mut Ui, _panel: PanelId) {}
    fn panel_footer_height(&self, _panel: PanelId) -> f32 {
        0.0
    }
    fn panel_fit(&self, _panel: PanelId) -> Fit {
        Fit::Scroll
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fit {
    /// As tall as its content, up to the height the user gave it; scrolls beyond.
    Scroll,
    /// Takes what the other panels of its column leave (at least the height the user gave it).
    Stretch,
    /// Draws into all the space it is given and never scrolls (a 3D view).
    Fill,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dock {
    Right,
    Left,
    Bottom,
    /// A window inside the main window.
    Float,
    /// A window of its own, which can go to another screen.
    Separate,
}

impl Dock {
    /// Position in this array is the dock's code in the saved settings.
    const ALL: [Dock; 5] = [Dock::Right, Dock::Left, Dock::Bottom, Dock::Float, Dock::Separate];

    fn label(self) -> &'static str {
        match self {
            Dock::Right => tr!("Right column"),
            Dock::Left => tr!("Left column"),
            Dock::Bottom => tr!("Bottom"),
            Dock::Float => tr!("Window"),
            Dock::Separate => tr!("Separate window"),
        }
    }

    fn is_window(self) -> bool {
        matches!(self, Dock::Float | Dock::Separate)
    }

    fn code(self) -> usize {
        Dock::ALL.iter().position(|&dock| dock == self).unwrap()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PanelState {
    pub open: bool,
    pub collapsed: bool,
    pub dock: Dock,
    /// Where "Reattach" puts a window back.
    back: Dock,
    /// In a column.
    pub height: f32,
    /// In the bottom band.
    pub width: f32,
    /// Place in its dock.
    order: u8,
}

impl PanelState {
    pub fn new(open: bool, dock: Dock, height: f32) -> PanelState {
        PanelState { open, collapsed: false, dock, back: if dock.is_window() { Dock::Right } else { dock }, height, width: 360.0, order: 0 }
    }
}

/// Which panels are open, where, and their sizes: one arrangement of the window.
#[derive(Clone)]
pub struct Panels {
    states: Vec<PanelState>,
    /// First widths of the right and left columns, first height of the bottom band.
    pub first_sizes: [f32; 3],
    /// Panel whose title strip is being dragged to another place.
    dragged_panel: Option<PanelId>,
    /// Title strips drawn this frame, for the drop position.
    title_strips: Vec<(Dock, PanelId, Rect)>,
    /// A panel just made a window, and where.
    new_window_position: Option<(PanelId, egui::Pos2)>,
}

impl Panels {
    /// The panels in their display order; their index is their `PanelId`.
    pub fn new(mut states: Vec<PanelState>, first_sizes: [f32; 3]) -> Panels {
        for (order, state) in states.iter_mut().enumerate() {
            state.order = order as u8;
        }
        Panels { states, first_sizes, dragged_panel: None, title_strips: Vec::new(), new_window_position: None }
    }

    pub fn state(&self, panel: PanelId) -> &PanelState {
        &self.states[panel]
    }

    pub fn state_mut(&mut self, panel: PanelId) -> &mut PanelState {
        &mut self.states[panel]
    }

    /// Opens a panel and unfolds it.
    pub fn show(&mut self, panel: PanelId) {
        self.states[panel].open = true;
        self.states[panel].collapsed = false;
    }

    /// Opens a closed panel, closes an open one.
    pub fn toggle(&mut self, panel: PanelId) {
        self.states[panel].open = !self.states[panel].open;
        self.states[panel].collapsed = false;
    }

    pub fn any(&self, dock: Dock) -> bool {
        self.states.iter().any(|state| state.open && state.dock == dock)
    }

    pub fn to_setting(&self) -> String {
        let panel_text = |state: &PanelState| {
            format!("{},{},{},{},{},{},{}", state.open as u8, state.collapsed as u8, state.dock.code(), state.height, state.width, state.order, state.back.code())
        };
        self.states.iter().map(panel_text).collect::<Vec<_>>().join(";")
    }

    /// Takes back what `to_setting` gave; panels it does not know keep their state.
    pub fn restore(&mut self, setting: &str) {
        let dock = |code: &str| code.parse::<usize>().ok().and_then(|code| Dock::ALL.get(code).copied());
        for (state, panel_text) in self.states.iter_mut().zip(setting.split(';')) {
            let fields: Vec<&str> = panel_text.split(',').collect();
            let [open, collapsed, dock_code, height, width, order, back] = fields[..] else { continue };
            let (Some(dock_read), Some(back), Ok(height), Ok(width), Ok(order)) = (dock(dock_code), dock(back), height.parse::<f32>(), width.parse::<f32>(), order.parse()) else { continue };
            *state = PanelState { open: open == "1", collapsed: collapsed == "1", dock: dock_read, back, height: height.clamp(40.0, 1200.0), width: width.max(160.0), order };
        }
    }

    /// Open panels of a dock, in order.
    fn open_panels_in(&self, dock: Dock) -> Vec<PanelId> {
        let mut panels: Vec<PanelId> = (0..self.states.len()).filter(|&panel| self.states[panel].open && self.states[panel].dock == dock).collect();
        panels.sort_by_key(|&panel| self.states[panel].order);
        panels
    }

    /// Puts a panel in a dock, before the `index`-th open panel there.
    fn move_to(&mut self, panel: PanelId, dock: Dock, index: usize) {
        let open_others: Vec<PanelId> = self.open_panels_in(dock).into_iter().filter(|&other| other != panel).collect();
        let mut all_in_dock: Vec<PanelId> = (0..self.states.len()).filter(|&other| other != panel && self.states[other].dock == dock).collect();
        all_in_dock.sort_by_key(|&other| self.states[other].order);
        let insert_at = open_others.get(index).and_then(|before| all_in_dock.iter().position(|other| other == before)).unwrap_or(all_in_dock.len());
        all_in_dock.insert(insert_at, panel);
        for (order, other) in all_in_dock.into_iter().enumerate() {
            self.states[other].order = order as u8;
        }
        let state = &mut self.states[panel];
        state.dock = dock;
        state.open = true;
        if !dock.is_window() {
            state.back = dock;
        }
    }
}

// ---------------- pieces for panel bodies ----------------

pub fn body_font() -> FontId {
    FontId::proportional(12.0)
}

/// One line of text cut to `width`, centred vertically on `pos`; returns where it was drawn.
pub fn fit_text(ui: &Ui, pos: egui::Pos2, text: &str, font: FontId, color: egui::Color32, width: f32) -> Rect {
    let job = egui::text::LayoutJob { wrap: egui::text::TextWrapping::truncate_at_width(width.max(10.0)), ..egui::text::LayoutJob::simple_singleline(text.to_string(), font, color) };
    let galley = ui.painter().layout_job(job);
    let text_rect = Rect::from_min_size(egui::pos2(pos.x, pos.y - galley.size().y / 2.0), galley.size());
    ui.painter().galley(text_rect.min, galley, color);
    text_rect
}

/// One full-width 24 px list row: icon, label, a note aligned right.
pub fn list_row(ui: &mut Ui, selected: bool, icon: Option<ImageSource<'static>>, label: &str, note: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::click());
    let background = if selected { theme::SEL_BG } else if response.hovered() { theme::HOVER } else { egui::Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, 0.0, background);
    if let Some(icon) = icon {
        icons::paint(ui, icon, egui::pos2(rect.left() + 15.0, rect.center().y), 14.0, if selected { theme::SEL_ICON } else { theme::ICON });
    }
    let mut label_right = rect.right() - 8.0;
    if !note.is_empty() {
        let note_color = if selected { theme::SEL_NOTE } else { theme::WEAK };
        let note_galley = ui.painter().layout_no_wrap(note.to_string(), body_font(), note_color);
        label_right -= note_galley.size().x;
        ui.painter().galley(egui::pos2(label_right, rect.center().y - note_galley.size().y / 2.0), note_galley, note_color);
        label_right -= 8.0;
    }
    let label_left = rect.left() + 30.0;
    fit_text(ui, egui::pos2(label_left, rect.center().y), label, body_font(), if selected { theme::SEL_TEXT } else { theme::TEXT }, label_right - label_left);
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label));
    response
}

/// Weak one-line message inside a panel ("Nothing selected").
pub fn message(ui: &mut Ui, text: &str) {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
    fit_text(ui, egui::pos2(rect.left() + 8.0, rect.center().y), text, body_font(), theme::WEAK, rect.width() - 16.0);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
}

/// Bar of buttons under a panel, with a hairline on top.
pub fn button_bar(ui: &mut Ui, add_buttons: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), BAR_HEIGHT), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0_f32, theme::BORDER));
    let inner = rect.shrink2(Vec2::new(6.0, 5.0));
    let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
    child.spacing_mut().item_spacing.x = 4.0;
    add_buttons(&mut child);
}

// ---------------- docks ----------------

/// The columns, the bottom band and the detached windows, around what is still free in `ui`. `arrangement` tells apart
/// the sizes of several arrangements (egui remembers them by name). Draw the centre next, then `drop_overlay`.
pub fn docks(host: &mut impl PanelHost, ui: &mut Ui, arrangement: &str) {
    let ctx = ui.ctx().clone();
    let frame = egui::Frame::NONE.fill(theme::PANEL);
    let [right_width, left_width, bottom_height] = host.panels().first_sizes;
    let name = |dock: &str| egui::Id::new(("dock", arrangement.to_string(), dock.to_string()));
    if host.panels().any(Dock::Left) {
        egui::Panel::left(name("left")).resizable(true).default_size(left_width).size_range(220.0..=600.0).frame(frame).show_inside(ui, |ui| column(host, ui, Dock::Left));
    }
    if host.panels().any(Dock::Right) {
        egui::Panel::right(name("right")).resizable(true).default_size(right_width).size_range(220.0..=600.0).frame(frame).show_inside(ui, |ui| column(host, ui, Dock::Right));
    }
    if host.panels().any(Dock::Bottom) {
        egui::Panel::bottom(name("bottom")).resizable(true).default_size(bottom_height).size_range(100.0..=900.0).frame(frame).show_inside(ui, |ui| bottom_band(host, ui));
    }
    detached(host, &ctx);
}

fn title_strip(host: &mut impl PanelHost, ui: &mut Ui, panel: PanelId) {
    let state = *host.panels().state(panel);
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), TITLE_HEIGHT), Sense::click_and_drag());
    host.panels().title_strips.push((state.dock, panel, rect));
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, theme::HEADER);
    painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0_f32, theme::BORDER));
    // caret: down when open, right when collapsed
    let caret_center = egui::pos2(rect.left() + 10.5, rect.center().y);
    let caret_points = if state.collapsed {
        vec![caret_center + Vec2::new(-2.0, -3.5), caret_center + Vec2::new(2.5, 0.0), caret_center + Vec2::new(-2.0, 3.5)]
    } else {
        vec![caret_center + Vec2::new(-3.5, -2.0), caret_center + Vec2::new(3.5, -2.0), caret_center + Vec2::new(0.0, 2.5)]
    };
    painter.add(Shape::convex_polygon(caret_points, theme::WEAK, Stroke::NONE));
    let buttons_left = rect.right() - 6.0 - 42.0;
    let title = host.panel_title(panel);
    let title_rect = fit_text(ui, egui::pos2(rect.left() + 21.0, rect.center().y), title, theme::semibold(12.0), theme::MENU_TEXT, buttons_left - rect.left() - 27.0);
    let note = host.panel_note(panel);
    if !note.is_empty() {
        fit_text(ui, egui::pos2(title_rect.right() + 6.0, rect.center().y), &note, body_font(), theme::WEAK, buttons_left - title_rect.right() - 10.0);
    }
    // i-th 20 px button from the right edge
    let button_rect = |i: f32| Rect::from_min_size(egui::pos2(rect.right() - 6.0 - 20.0 * (i + 1.0) - 2.0 * i, rect.top() + 2.0), Vec2::splat(20.0));
    let close_clicked = icons::button_at(ui, button_rect(0.0), ui.id().with(("close", panel)), icon!("close"), tr!("Close panel"), true, false).clicked();
    let detach_clicked = icons::button_at(ui, button_rect(1.0), ui.id().with(("detach", panel)), icon!("detach"), tr!("Detach panel"), true, false).clicked();
    let panels = host.panels();
    if close_clicked {
        panels.states[panel].open = false;
    }
    if response.clicked() {
        panels.states[panel].collapsed = !state.collapsed;
    }
    if detach_clicked {
        // beside where it was, towards the middle of the window
        let inwards = if state.dock == Dock::Left { 30.0 } else { -30.0 };
        panels.new_window_position = Some((panel, rect.min + Vec2::new(inwards, 30.0)));
        panels.move_to(panel, Dock::Float, usize::MAX);
    }
    if response.drag_started() {
        panels.dragged_panel = Some(panel);
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::CollapsingHeader, true, title));
    response.on_hover_text(tr!("Click: collapse · drag: move the panel (column, bottom, window) · right-click: dock")).context_menu(|ui| {
        for dock in Dock::ALL {
            if ui.add_enabled(dock != state.dock, egui::Button::new(dock.label())).clicked() {
                panels.move_to(panel, dock, usize::MAX);
                ui.close();
            }
        }
    });
}

fn column(host: &mut impl PanelHost, ui: &mut Ui, dock: Dock) {
    // the panels live in a child that does not report its size to the side panel: whatever they hold (a long
    // value, a wide form), the column keeps the width the user gave it and the overflow is cut
    let rect = ui.available_rect_before_wrap();
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    column_inner(host, &mut child, dock, rect.height());
    ui.allocate_rect(rect, Sense::hover());
}

/// What each `Fit::Stretch` body gets above the height the user asked for: an equal part of what is left. It does not depend
/// on the heights the stretched panels had, or two of them would chase each other from frame to frame.
fn stretch(column_height: f32, taken: f32, stretched_panels: usize) -> f32 {
    ((column_height - taken) / stretched_panels.max(1) as f32).max(0.0)
}

fn column_inner(host: &mut impl PanelHost, ui: &mut Ui, dock: Dock, column_height: f32) {
    let width = ui.available_width();
    // heights as they were drawn in the last frame: a panel shorter than its maximum leaves the rest to the stretched one
    let heights_id = ui.id().with(("column-heights", dock.code()));
    let last_heights: Vec<(PanelId, f32)> = ui.data(|data| data.get_temp(heights_id)).unwrap_or_default();
    let mut heights = Vec::new();
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        // content never widens the column: long texts get cut
        ui.set_max_width(width);
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        let panels = host.panels().open_panels_in(dock);
        let (mut taken, mut stretched_panels) = (0.0, 0);
        for &panel in &panels {
            let state = *host.panels().state(panel);
            if host.panel_fit(panel) == Fit::Stretch && !state.collapsed {
                taken += TITLE_HEIGHT + state.height + host.panel_footer_height(panel) + HANDLE_HEIGHT;
                stretched_panels += 1;
            } else {
                taken += last_heights.iter().find(|last| last.0 == panel).map_or(0.0, |last| last.1);
            }
        }
        for panel in panels {
            let state = *host.panels().state(panel);
            let top = ui.cursor().top();
            title_strip(host, ui, panel);
            if state.collapsed {
                heights.push((panel, ui.cursor().top() - top));
                continue;
            }
            let is_stretched = host.panel_fit(panel) == Fit::Stretch;
            let body_height = if is_stretched { state.height + stretch(column_height, taken, stretched_panels) } else { state.height };
            let area = egui::ScrollArea::vertical().id_salt(panel).auto_shrink([false, !is_stretched]).max_height(body_height).min_scrolled_height(body_height);
            area.show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                host.panel_body(ui, panel);
            });
            host.panel_footer(ui, panel);
            // the section's bottom border doubles as a handle to resize it
            let (handle_rect, handle) = ui.allocate_exact_size(Vec2::new(ui.available_width(), HANDLE_HEIGHT), Sense::drag());
            let handle_hot = handle.hovered() || handle.dragged();
            ui.painter().hline(handle_rect.x_range(), handle_rect.top() + 0.5, Stroke::new(1.0_f32, if handle_hot { theme::SEL_BORDER } else { theme::BORDER }));
            if handle_hot {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if handle.dragged() {
                let height = &mut host.panels().state_mut(panel).height;
                *height = (*height + handle.drag_delta().y).clamp(40.0, 1200.0);
            }
            heights.push((panel, ui.cursor().top() - top));
        }
    });
    if heights != last_heights {
        ui.data_mut(|data| data.insert_temp(heights_id, heights));
        ui.ctx().request_repaint();
    }
}

/// The bottom band: its panels side by side, each as wide as the user made it (the last takes the rest).
fn bottom_band(host: &mut impl PanelHost, ui: &mut Ui) {
    let rect = ui.available_rect_before_wrap();
    let open_panels = host.panels().open_panels_in(Dock::Bottom);
    let panel_count = open_panels.len();
    let mut x = rect.left();
    for (k, panel) in open_panels.into_iter().enumerate() {
        let is_last = k + 1 == panel_count;
        let width_reserved_for_rest = (panel_count - k - 1) as f32 * 164.0;
        let width = if is_last { rect.right() - x } else { host.panels().state(panel).width.clamp(160.0, (rect.right() - x - width_reserved_for_rest).max(160.0)) };
        let panel_rect = Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(x + width, rect.bottom()));
        let mut child = ui.new_child(UiBuilder::new().max_rect(panel_rect).layout(egui::Layout::top_down(egui::Align::Min)));
        child.set_clip_rect(panel_rect.intersect(ui.clip_rect()));
        child.spacing_mut().item_spacing = Vec2::ZERO;
        child.set_max_width(width);
        title_strip(host, &mut child, panel);
        if !host.panels().state(panel).collapsed {
            if host.panel_fit(panel) == Fit::Fill {
                host.panel_body(&mut child, panel);
            } else {
                let body_height = child.available_height() - host.panel_footer_height(panel);
                egui::ScrollArea::vertical().id_salt(("bottom", panel)).auto_shrink([false, false]).max_height(body_height).show(&mut child, |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    host.panel_body(ui, panel);
                });
            }
            host.panel_footer(&mut child, panel);
        }
        x += width;
        if !is_last {
            // the gap between two panels resizes the left one
            let handle_rect = Rect::from_min_max(egui::pos2(x, rect.top()), egui::pos2(x + 4.0, rect.bottom()));
            let handle = ui.interact(handle_rect, ui.id().with(("bottom-split", panel)), Sense::drag());
            let handle_hot = handle.hovered() || handle.dragged();
            ui.painter().vline(x + 2.0, rect.y_range(), Stroke::new(1.0_f32, if handle_hot { theme::SEL_BORDER } else { theme::BORDER }));
            if handle_hot {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            if handle.dragged() {
                host.panels().state_mut(panel).width = (width + handle.drag_delta().x).max(160.0);
            }
            x += 4.0;
        }
    }
    ui.allocate_rect(rect, Sense::hover());
}

/// While a title strip is dragged: the drop zones, the place it would go, and the move on release.
pub fn drop_overlay(host: &mut impl PanelHost, ctx: &egui::Context) {
    let title_strips = std::mem::take(&mut host.panels().title_strips);
    let Some(panel) = host.panels().dragged_panel else { return };
    let Some(pointer) = ctx.pointer_latest_pos() else { return };
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        host.panels().dragged_panel = None;
        return;
    }
    let window = ctx.content_rect();
    let (top, bottom) = (window.top() + 60.0, window.bottom() - 24.0);
    let side_zone_width = (window.width() * 0.18).clamp(160.0, 360.0);
    let zones = [
        (Dock::Left, Rect::from_min_max(egui::pos2(window.left(), top), egui::pos2(window.left() + side_zone_width, bottom))),
        (Dock::Right, Rect::from_min_max(egui::pos2(window.right() - side_zone_width, top), egui::pos2(window.right(), bottom))),
        (Dock::Bottom, Rect::from_min_max(egui::pos2(window.left() + side_zone_width, bottom - (bottom - top) * 0.28), egui::pos2(window.right() - side_zone_width, bottom))),
    ];
    let target_dock = zones.iter().find(|zone| zone.1.contains(pointer)).map_or(Dock::Float, |zone| zone.0);
    // place in the dock: before the first title strip past the pointer
    let horizontal = target_dock == Dock::Bottom;
    let mut other_strips: Vec<Rect> = title_strips.iter().filter(|strip| strip.0 == target_dock && strip.1 != panel).map(|strip| strip.2).collect();
    other_strips.sort_by(|a, b| if horizontal { a.left().total_cmp(&b.left()) } else { a.top().total_cmp(&b.top()) });
    let index = other_strips.iter().filter(|strip| if horizontal { strip.center().x < pointer.x } else { strip.center().y < pointer.y }).count();
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("dock-overlay")));
    for (dock, zone) in zones {
        let is_target = dock == target_dock;
        painter.rect(
            zone.shrink(4.0),
            4.0,
            if is_target { theme::ACCENT.gamma_multiply(0.22) } else { egui::Color32::from_black_alpha(40) },
            Stroke::new(if is_target { 2.0 } else { 1.0_f32 }, if is_target { theme::ACCENT } else { theme::BORDER }),
            egui::StrokeKind::Inside,
        );
        painter.text(zone.center(), Align2::CENTER_CENTER, dock.label(), theme::semibold(13.0), if is_target { theme::SEL_TEXT } else { theme::WEAK });
    }
    if target_dock != Dock::Float {
        if let Some(strip) = other_strips.get(index).or(other_strips.last()) {
            let after = index >= other_strips.len();
            let insertion_line = if horizontal {
                let x = if after { strip.right() } else { strip.left() };
                [egui::pos2(x, strip.top()), egui::pos2(x, bottom)]
            } else {
                let y = if after { strip.bottom() } else { strip.top() };
                [egui::pos2(strip.left(), y), egui::pos2(strip.right(), y)]
            };
            painter.line_segment(insertion_line, Stroke::new(3.0_f32, theme::ACCENT));
        }
    } else {
        painter.rect_stroke(Rect::from_min_size(pointer - Vec2::new(40.0, 10.0), Vec2::new(320.0, 240.0)), 4.0, Stroke::new(1.5_f32, theme::ACCENT), egui::StrokeKind::Inside);
    }
    let ghost = Rect::from_min_size(pointer + Vec2::new(12.0, 8.0), Vec2::new(180.0, 22.0));
    painter.rect(ghost, 3.0, theme::HEADER, Stroke::new(1.0_f32, theme::ACCENT), egui::StrokeKind::Inside);
    painter.text(ghost.left_center() + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, host.panel_title(panel), theme::semibold(12.0), theme::MENU_TEXT);
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    if ctx.input(|input| input.pointer.primary_released()) {
        let panels = host.panels();
        panels.dragged_panel = None;
        if target_dock == Dock::Float {
            panels.new_window_position = Some((panel, pointer - Vec2::new(40.0, 10.0)));
        }
        panels.move_to(panel, target_dock, index);
    }
    ctx.request_repaint();
}

fn detached(host: &mut impl PanelHost, ctx: &egui::Context) {
    let new_window_position = host.panels().new_window_position.take();
    for panel in host.panels().open_panels_in(Dock::Float) {
        let state = *host.panels().state(panel);
        let mut open = true;
        let mut dock_requested: Option<Dock> = None;
        let mut window = egui::Window::new(host.panel_title(panel))
            .id(egui::Id::new(("panel", panel)))
            .open(&mut open)
            .default_size([320.0, state.height + host.panel_footer_height(panel) + BAR_HEIGHT])
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(0));
        if let Some((_, position)) = new_window_position.filter(|placed| placed.0 == panel) {
            window = window.current_pos(position);
        }
        window.show(ctx, |ui| dock_requested = window_contents(host, ui, panel));
        // `&=`: the body may have closed the panel itself
        host.panels().state_mut(panel).open &= open;
        if let Some(dock) = dock_requested {
            host.panels().move_to(panel, dock, usize::MAX);
        }
    }
    for panel in host.panels().open_panels_in(Dock::Separate) {
        let state = *host.panels().state(panel);
        let viewport_id = egui::ViewportId::from_hash_of(("panel", panel));
        // hidden until painted once, as eframe does for the main window: Windows shows a new window at a
        // default size for a moment otherwise
        let painted_id = egui::Id::new(("painted", viewport_id));
        let painted = ctx.data(|data| data.get_temp::<bool>(painted_id)).unwrap_or(false);
        if !painted {
            ctx.data_mut(|data| data.insert_temp(painted_id, true));
            ctx.request_repaint();
        }
        let viewport = egui::ViewportBuilder::default().with_title(host.panel_title(panel)).with_inner_size([360.0, state.height.max(300.0)]).with_visible(painted);
        let (dock_requested, closed) = ctx.show_viewport_immediate(viewport_id, viewport, |ui, _| {
            let mut dock_requested = None;
            egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::PANEL)).show_inside(ui, |ui| dock_requested = window_contents(host, ui, panel));
            (dock_requested, ui.input(|input| input.viewport().close_requested()))
        });
        if closed {
            host.panels().state_mut(panel).open = false;
        }
        if let Some(dock) = dock_requested {
            host.panels().move_to(panel, dock, usize::MAX);
        }
    }
}

/// A detached panel and its button bar; returns where the user asked to put it.
fn window_contents(host: &mut impl PanelHost, ui: &mut Ui, panel: PanelId) -> Option<Dock> {
    let state = *host.panels().state(panel);
    let mut dock_requested = None;
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    if host.panel_fit(panel) == Fit::Fill {
        // fills the window as the user sized it: inside a scroll area it would grow without end
        host.panel_body(ui, panel);
    } else {
        // the bars below get their height first, and content that is too wide is cut: the window would grow to fit
        // both, at every frame
        let available = ui.available_rect_before_wrap();
        let mut body = ui.new_child(UiBuilder::new().max_rect(available).layout(egui::Layout::top_down(egui::Align::Min)));
        body.set_clip_rect(ui.clip_rect().intersect(Rect::everything_left_of(available.right())));
        egui::ScrollArea::vertical().max_height((available.height() - host.panel_footer_height(panel) - BAR_HEIGHT).max(40.0)).show(&mut body, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            host.panel_body(ui, panel);
        });
        ui.allocate_space(Vec2::new(available.width(), body.min_rect().height()));
    }
    host.panel_footer(ui, panel);
    button_bar(ui, |ui| {
        if ui.button(tr!("Reattach")).on_hover_text(state.back.label()).clicked() {
            dock_requested = Some(state.back);
        }
        ui.menu_button(tr!("Dock…"), |ui| {
            for dock in [Dock::Right, Dock::Left, Dock::Bottom] {
                if ui.button(dock.label()).clicked() {
                    dock_requested = Some(dock);
                }
            }
        });
        if state.dock == Dock::Separate {
            if ui.button(tr!("Into the main window")).on_hover_text(tr!("Floating window inside the main window")).clicked() {
                dock_requested = Some(Dock::Float);
            }
        } else if ui.button(tr!("Separate window")).on_hover_text(tr!("Window of its own, for another screen")).clicked() {
            dock_requested = Some(Dock::Separate);
        }
    });
    dock_requested
}

#[cfg(test)]
mod tests {
    use super::*;

    /// And its stretched panels.
    struct Host(Panels, &'static [PanelId]);
    impl PanelHost for Host {
        fn panels(&mut self) -> &mut Panels {
            &mut self.0
        }
        fn panel_title(&self, panel: PanelId) -> &'static str {
            ["A", "B", "C"][panel]
        }
        fn panel_body(&mut self, ui: &mut Ui, panel: PanelId) {
            message(ui, self.panel_title(panel));
        }
        fn panel_fit(&self, panel: PanelId) -> Fit {
            if self.1.contains(&panel) { Fit::Stretch } else { Fit::Scroll }
        }
    }

    fn three_panels() -> Panels {
        Panels::new((0..3).map(|_| PanelState::new(true, Dock::Right, 100.0)).collect(), [320.0, 320.0, 200.0])
    }

    #[test]
    fn moving_keeps_the_order_and_the_way_back() {
        let mut panels = three_panels();
        panels.move_to(2, Dock::Right, 0);
        assert_eq!(panels.open_panels_in(Dock::Right), [2, 0, 1]);
        panels.move_to(0, Dock::Bottom, 0);
        panels.move_to(0, Dock::Float, usize::MAX);
        assert_eq!((panels.open_panels_in(Dock::Right), panels.open_panels_in(Dock::Float)), (vec![2, 1], vec![0]));
        assert_eq!(panels.state(0).back, Dock::Bottom);
        // a closed panel keeps its place
        panels.toggle(2);
        panels.move_to(0, Dock::Right, 0);
        panels.toggle(2);
        assert_eq!(panels.open_panels_in(Dock::Right), [2, 0, 1]);
    }

    #[test]
    fn settings_round_trip_and_ignore_nonsense() {
        let mut panels = three_panels();
        panels.move_to(1, Dock::Left, 0);
        panels.state_mut(2).collapsed = true;
        let mut restored = three_panels();
        restored.restore(&panels.to_setting());
        assert_eq!(restored.states, panels.states);
        let mut untouched = three_panels();
        untouched.restore("1,0,9,x;;what");
        assert_eq!(untouched.states, three_panels().states);
    }

    /// Runs real frames: every dock draws, and the stretched panel fills its column.
    #[test]
    fn draws_in_every_dock() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        egui_extras::install_image_loaders(&ctx);
        let mut host = Host(three_panels(), &[1]);
        let frame = |host: &mut Host| {
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0))), ..Default::default() };
            let mut strips = Vec::new();
            let _ = ctx.run_ui(input, |ui| {
                docks(host, ui, "test");
                strips = host.0.title_strips.clone();
                drop_overlay(host, ui.ctx());
            });
            strips
        };
        let strips = (0..4).map(|_| frame(&mut host)).last().unwrap();
        let top = |panel: PanelId| strips.iter().find(|strip| strip.1 == panel).unwrap().2.top();
        assert!(top(2) > 700.0 - 24.0 - 24.0 - HANDLE_HEIGHT - 2.0, "the last panel sits at the bottom: {}", top(2));
        for dock in Dock::ALL {
            host.0.move_to(1, dock, 0);
            frame(&mut host);
            assert!(host.0.state(1).open && host.0.state(1).dock == dock, "{dock:?}");
        }
        // two of them share what is left, the same at each frame
        let mut host = Host(three_panels(), &[1, 2]);
        host.0.state_mut(2).height = 160.0;
        let frames: Vec<_> = (0..5).map(|_| frame(&mut host)).collect();
        assert!(frames[1..].iter().all(|strips| *strips == frames[1]));
        let tops: Vec<f32> = frames[4].iter().map(|strip| strip.2.top()).collect();
        assert!((tops[2] - tops[1] + 60.0 - (700.0 - tops[2])).abs() < 2.0, "{tops:?}");
    }
}
