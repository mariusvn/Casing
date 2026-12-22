//! Dialog chrome from the mock-up ("dark OSM editor — dialogs"): a title strip with an optional
//! icon and close button, a padded body, a darker footer strip holding the buttons, and the three
//! button kinds (plain, primary blue, danger red text). Every popup of the app uses it.

use crate::icons;
use crate::theme;
use egui::{Color32, CornerRadius, Frame, ImageSource, Margin, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};

const fn hex_color(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const BG: Color32 = hex_color(0x1d1f23);
const OUTLINE: Color32 = hex_color(0x383c43);
const HEAD: Color32 = hex_color(0x23262b);
const HEAD_LINE: Color32 = hex_color(0x2e3137);
const FOOT: Color32 = hex_color(0x1a1c20);
pub const TITLE: Color32 = hex_color(0xe4e7eb);
/// Field labels.
pub const LABEL: Color32 = hex_color(0xc3c8cf);
/// Help lines under fields.
pub const HINT: Color32 = hex_color(0x80868f);
/// Names quoted in a sentence (layer, object).
pub const STRONG: Color32 = hex_color(0xe6e9ec);
pub const BOX_LINE: Color32 = hex_color(0x2e3137);
pub const OK: Color32 = hex_color(0x8fd19a);
pub const DANGER: Color32 = hex_color(0xf0a39d);
pub const ICON_BLUE: Color32 = theme::SEL_ICON;
pub const ICON_RED: Color32 = hex_color(0xf08a84);
const ROW_LINE: Color32 = hex_color(0x2b2e34);

pub struct DialogHeader<'a> {
    pub title: &'a str,
    pub icon: Option<(ImageSource<'static>, Color32)>,
    /// Draw the × button (the recovery question has none: it must be answered).
    pub close: bool,
}

impl<'a> DialogHeader<'a> {
    pub fn new(title: &'a str) -> Self {
        DialogHeader { title, icon: None, close: true }
    }
    pub fn icon(mut self, icon: ImageSource<'static>, color: Color32) -> Self {
        self.icon = Some((icon, color));
        self
    }
    pub fn no_close(mut self) -> Self {
        self.close = false;
        self
    }
}

pub fn frame() -> Frame {
    Frame::new()
        .fill(BG)
        .stroke(Stroke::new(1.0_f32, OUTLINE))
        .corner_radius(4)
        .shadow(egui::epaint::Shadow { offset: [0, 12], blur: 32, spread: 0, color: Color32::from_black_alpha(140) })
}

/// Modal dialog. `add` lays out `body` and `footer`. Returns its result and whether × was clicked.
pub fn modal<R>(ctx: &egui::Context, id: &str, width: f32, head: DialogHeader, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    egui::Modal::new(egui::Id::new(id)).frame(frame()).show(ctx, |ui| inside(ui, width, &head, add)).inner
}

/// Non-modal window (imagery offset, shortcuts) in the same frame; × or Escape clear `open`.
pub fn window(ctx: &egui::Context, id: &str, width: f32, head: DialogHeader, open: &mut bool, add: impl FnOnce(&mut Ui)) {
    let window_response = egui::Window::new(id)
        .title_bar(false)
        .resizable(false)
        .frame(frame())
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| inside(ui, width, &head, add).1);
    if window_response.and_then(|response| response.inner).unwrap_or(false) {
        *open = false;
    }
}

fn inside<R>(ui: &mut Ui, width: f32, head: &DialogHeader, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    ui.set_width(width);
    ui.spacing_mut().item_spacing.y = 0.0;
    let close_clicked = header(ui, head);
    (add(ui), close_clicked)
}

fn header(ui: &mut Ui, head: &DialogHeader) -> bool {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, HEAD);
    painter.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0_f32, HEAD_LINE));
    let mut title_x = rect.left() + 12.0;
    if let Some((icon, color)) = &head.icon {
        icons::paint(ui, icon.clone(), egui::pos2(title_x + 8.0, rect.center().y), 16.0, *color);
        title_x += 24.0;
    }
    // a long title (a relation's name) stops before the ×
    let title_painter = ui.painter().with_clip_rect(Rect::everything_left_of(rect.right() - 32.0).intersect(ui.clip_rect()));
    title_painter.text(egui::pos2(title_x, rect.center().y), egui::Align2::LEFT_CENTER, head.title, theme::semibold(12.0), TITLE);
    head.close && {
        let close_rect = Rect::from_center_size(egui::pos2(rect.right() - 16.0, rect.center().y), Vec2::splat(24.0));
        icons::button_at(ui, close_rect, ui.id().with("dialog_close"), icons::icon!("close"), i18n::tr!("Close"), true, false).clicked()
    }
}

/// The padded content area.
pub fn body<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .inner_margin(Margin { left: 14, right: 14, top: 12, bottom: 14 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 6.0;
            add(ui)
        })
        .inner
}

/// The button strip. Laid out right to left: add the rightmost button (Cancel) first; `left` items
/// added after `spacer` sit at the left edge.
pub fn footer<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let footer_response = Frame::new()
        .fill(FOOT)
        .corner_radius(CornerRadius { nw: 0, ne: 0, sw: 4, se: 4 })
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.x = 6.0;
            // the buttons' own height: a centred row would take all the height the window offers
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 24.0), egui::Layout::right_to_left(egui::Align::Center), add).inner
        });
    let rect = footer_response.response.rect;
    ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0_f32, ROW_LINE));
    footer_response.inner
}

/// Pushes what follows to the left edge of a footer.
pub fn spacer(ui: &mut Ui, left_width: f32) {
    ui.add_space((ui.available_width() - left_width).max(0.0));
}

#[derive(Clone, Copy, PartialEq)]
pub enum ButtonKind {
    Plain,
    Primary,
    Danger,
}

pub fn button(ui: &mut Ui, text: &str, kind: ButtonKind, enabled: bool) -> Response {
    button_key(ui, text, None, kind, enabled)
}

/// A button with its keyboard shortcut written in it ("Upload  Ctrl+Enter").
pub fn button_key(ui: &mut Ui, text: &str, shortcut: Option<&str>, kind: ButtonKind, enabled: bool) -> Response {
    ui.scope(|ui| {
        let kind = if enabled { kind } else { ButtonKind::Plain };
        let widgets = &mut ui.visuals_mut().widgets;
        // (fill, border) per state, then the text colour
        let (rest, hover, down, text_color) = match kind {
            ButtonKind::Primary => ((hex_color(0x2d5b94), hex_color(0x3f74b6)), (hex_color(0x3467a7), hex_color(0x3f74b6)), (hex_color(0x284f80), hex_color(0x3f74b6)), Color32::WHITE),
            ButtonKind::Danger => ((hex_color(0x2a2d33), hex_color(0x3b4047)), (hex_color(0x3a2a2b), hex_color(0x5a3b3c)), (hex_color(0x2f2223), hex_color(0x5a3b3c)), DANGER),
            ButtonKind::Plain => ((hex_color(0x2a2d33), hex_color(0x3b4047)), (hex_color(0x32363d), hex_color(0x454a52)), (hex_color(0x25282d), hex_color(0x454a52)), hex_color(0xdfe3e8)),
        };
        for (state, (fill, border)) in [(&mut widgets.inactive, rest), (&mut widgets.hovered, hover), (&mut widgets.active, down)] {
            state.weak_bg_fill = fill;
            state.bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0_f32, border);
            state.fg_stroke = Stroke::new(1.0_f32, text_color);
            state.corner_radius = CornerRadius::same(3);
        }
        ui.spacing_mut().button_padding = egui::vec2(12.0, 2.0);
        let mut button = egui::Button::new(if enabled { RichText::new(text) } else { RichText::new(text).color(theme::DISABLED) }).min_size(Vec2::new(0.0, 24.0));
        if let Some(shortcut) = shortcut {
            let shortcut_color = if kind == ButtonKind::Primary { hex_color(0xb5cdea) } else { theme::WEAK };
            button = button.shortcut_text(RichText::new(shortcut).size(11.0).color(shortcut_color));
        }
        ui.add_enabled(enabled, button)
    })
    .inner
}

pub fn label(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.label(RichText::new(text).color(LABEL))
}

pub fn hint(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.label(RichText::new(text).color(HINT))
}

/// Field label with a note on the right ("Comment ... required").
pub fn label_note(ui: &mut Ui, text: &str, note: &str) {
    ui.horizontal(|ui| {
        label(ui, text);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(RichText::new(note).size(11.0).color(hex_color(0x7d838c))));
    });
}

/// A bordered list (unsaved layers, autosave files); `add` draws `row`s.
pub fn list_box<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::new()
        .stroke(Stroke::new(1.0_f32, BOX_LINE))
        .corner_radius(2)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui)
        })
        .inner
}

/// One 24 px row of a `list_box`: optional icon, text, weak note on the right.
pub fn row(ui: &mut Ui, first: bool, icon: Option<ImageSource<'static>>, text: &str, monospace: bool, note: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
    if !first {
        ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0_f32, ROW_LINE));
    }
    let mut text_x = rect.left() + 8.0;
    if let Some(icon) = icon {
        icons::paint(ui, icon, egui::pos2(text_x + 7.0, rect.center().y), 14.0, ICON_BLUE);
        text_x += 22.0;
    }
    let font = if monospace { egui::FontId::monospace(11.5) } else { egui::FontId::proportional(12.0) };
    let painter = ui.painter();
    painter.text(egui::pos2(text_x, rect.center().y), egui::Align2::LEFT_CENTER, text, font, theme::TEXT);
    painter.text(rect.right_center() - Vec2::new(8.0, 0.0), egui::Align2::RIGHT_CENTER, note, egui::FontId::proportional(12.0), HINT);
}

/// Coloured box for warnings and errors (border, tinted fill), with a title line and its icon.
pub fn alert<R>(ui: &mut Ui, error: bool, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (border, fill, text_color, icon) = if error {
        (hex_color(0x6a3433), hex_color(0x2a1b1c), hex_color(0xf08a84), icons::icon!("error"))
    } else {
        (hex_color(0x5a4a2a), hex_color(0x262118), theme::WARN, icons::icon!("warning"))
    };
    Frame::new()
        .stroke(Stroke::new(1.0_f32, border))
        .fill(fill)
        .corner_radius(2)
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;
                let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                icons::paint(ui, icon, icon_rect.center(), 14.0, text_color);
                ui.label(RichText::new(title).font(theme::semibold(12.0)).color(text_color));
            });
            ui.indent("alert", add).inner
        })
        .inner
}

/// Error line under a form (icon + red text).
pub fn error_line(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        icons::paint(ui, icons::icon!("error"), icon_rect.center(), 14.0, ICON_RED);
        ui.label(RichText::new(text).color(ICON_RED));
    });
}

/// Red outline on a field whose value is refused.
pub fn mark_invalid(ui: &Ui, field: &Response) {
    ui.painter().rect_stroke(field.rect, 2.0, Stroke::new(1.0_f32, hex_color(0xc0504d)), StrokeKind::Inside);
}

pub struct Cell {
    pub text: String,
    /// Differs between the two versions: amber.
    pub diff: bool,
    /// The tag is not there: weak italic.
    pub absent: bool,
    pub mono: bool,
}

impl Cell {
    pub fn plain(text: &str) -> Cell {
        Cell { text: text.into(), diff: false, absent: false, mono: false }
    }
    pub fn mono(text: &str) -> Cell {
        Cell { mono: true, ..Cell::plain(text) }
    }
}

/// Bordered table with an optional header row; `column_fractions` are width fractions.
pub fn table<const N: usize>(ui: &mut Ui, column_fractions: &[f32; N], head: Option<&[String; N]>, rows: &[[Cell; N]]) {
    let table_width = ui.available_width();
    let row_height = 21.0;
    let header_rows = usize::from(head.is_some());
    let (rect, _) = ui.allocate_exact_size(Vec2::new(table_width, row_height * (rows.len() + header_rows) as f32), Sense::hover());
    let painter = ui.painter();
    let line = Stroke::new(1.0_f32, ROW_LINE);
    let column_lefts: Vec<f32> = column_fractions
        .iter()
        .scan(rect.left(), |next_left, fraction| {
            let left = *next_left;
            *next_left += fraction * table_width;
            Some(left)
        })
        .collect();
    let font = egui::FontId::proportional(12.0);
    if let Some(head) = head {
        let head_rect = Rect::from_min_size(rect.min, Vec2::new(table_width, row_height));
        painter.rect_filled(head_rect, CornerRadius { nw: 2, ne: 2, sw: 0, se: 0 }, theme::TABLE_HEAD);
        for (i, text) in head.iter().enumerate() {
            painter.text(egui::pos2(column_lefts[i] + 8.0, head_rect.center().y), egui::Align2::LEFT_CENTER, text, font.clone(), theme::WEAK);
        }
        painter.hline(rect.x_range(), head_rect.bottom() - 0.5, Stroke::new(1.0_f32, theme::TABLE_HEAD_LINE));
    }
    for (row_index, cells) in rows.iter().enumerate() {
        let top = rect.top() + row_height * (row_index + header_rows) as f32;
        if row_index > 0 {
            painter.hline(rect.x_range(), top + 0.5, line);
        }
        for (i, cell) in cells.iter().enumerate() {
            let right = column_lefts.get(i + 1).copied().unwrap_or(rect.right());
            let cell_rect = Rect::from_x_y_ranges(column_lefts[i]..=right, top..=top + row_height);
            if cell.diff {
                painter.rect_filled(cell_rect.shrink(0.5), 0.0, hex_color(0x3a3020));
            }
            let (text_color, cell_font) = match (cell.absent, cell.diff) {
                (true, _) => (HINT, egui::FontId::new(12.0, egui::FontFamily::Proportional)),
                (false, true) => (hex_color(0xf0cf95), font.clone()),
                _ if cell.mono => (theme::MENU_TEXT, egui::FontId::monospace(11.5)),
                _ => (theme::TEXT, font.clone()),
            };
            let text = if cell.absent { RichText::new(&cell.text).italics() } else { RichText::new(&cell.text) };
            let galley = egui::WidgetText::from(text.font(cell_font).color(text_color)).into_galley(ui, Some(egui::TextWrapMode::Truncate), cell_rect.width() - 14.0, egui::TextStyle::Body);
            painter.galley(egui::pos2(cell_rect.left() + 8.0, cell_rect.center().y - galley.size().y / 2.0), galley, text_color);
        }
    }
    for &column_left in &column_lefts[1..] {
        painter.vline(column_left, rect.y_range(), line);
    }
    painter.rect_stroke(rect, 2.0, Stroke::new(1.0_f32, BOX_LINE), StrokeKind::Inside);
}

/// Two-way segmented switch ("Map | Coordinates"); returns true when `second` changed.
pub fn segmented_switch(ui: &mut Ui, second: &mut bool, labels: [&str; 2]) -> bool {
    let mut chosen = *second as usize;
    let changed = segmented(ui, &mut chosen, &labels);
    *second = chosen == 1;
    changed
}

/// Segmented choice of one label among a few; returns true when `chosen` changed.
pub fn segmented(ui: &mut Ui, chosen: &mut usize, labels: &[&str]) -> bool {
    let mut changed = false;
    let font = egui::FontId::proportional(12.0);
    let widths: Vec<f32> = labels.iter().map(|label| ui.fonts_mut(|fonts| fonts.layout_no_wrap(label.to_string(), font.clone(), theme::TEXT).size().x) + 24.0).collect();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(widths.iter().sum(), 22.0), Sense::hover());
    let separator = Stroke::new(1.0_f32, hex_color(0x34383f));
    let mut segment_left = rect.left();
    for (i, label) in labels.iter().enumerate() {
        let segment_rect = Rect::from_x_y_ranges(segment_left..=segment_left + widths[i], rect.y_range());
        let response = ui.interact(segment_rect, ui.id().with(("seg", labels[0], i)), Sense::click());
        let selected = *chosen == i;
        let fill = if selected { theme::SEL_BG } else if response.hovered() { theme::HOVER } else { hex_color(0x1a1c20) };
        ui.painter().rect_filled(segment_rect, 0.0, fill);
        if i > 0 {
            ui.painter().vline(segment_left, rect.y_range(), separator);
        }
        ui.painter().text(segment_rect.center(), egui::Align2::CENTER_CENTER, *label, font.clone(), if selected { theme::SEL_TEXT } else { hex_color(0xaeb3ba) });
        response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, *label));
        if response.clicked() && !selected {
            *chosen = i;
            changed = true;
        }
        segment_left += widths[i];
    }
    ui.painter().rect_stroke(rect, 3.0, separator, StrokeKind::Inside);
    changed
}
