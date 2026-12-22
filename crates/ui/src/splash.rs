//! Start-up splash (mock-up "démarrage 1" and "2"): a loading card while the files given at start are read,
//! then a welcome card (start actions, recent files). Like Blender's, it goes away at the first interaction
//! that is not on one of its buttons. The program says what the cards hold and does what the user chose.

use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, ImageSource, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui};
use i18n::tr;
use std::path::{Path, PathBuf};

pub const SIZE: egui::Vec2 = vec2(720.0, 420.0);
const HEADER_HEIGHT: f32 = 190.0;
const FOOTER_HEIGHT: f32 = 34.0;
const RECENT_FILES_KEPT: usize = 10;

const CARD_BG: Color32 = Color32::from_rgb(0x17, 0x19, 0x1c);
const CARD_BORDER: Color32 = Color32::from_rgb(0x2e, 0x31, 0x37);
const BACKDROP_BG: Color32 = Color32::from_rgb(0x13, 0x15, 0x18);
const FOOTER_BG: Color32 = Color32::from_rgb(0x1a, 0x1c, 0x20);
const TITLE: Color32 = Color32::from_rgb(0xe8, 0xeb, 0xee);
const VERSION: Color32 = Color32::from_rgb(0x7d, 0x83, 0x8c);
const ITEM_ICON: Color32 = Color32::from_rgb(0x9a, 0xa0, 0xa8);
const PATH_TEXT: Color32 = Color32::from_rgb(0x86, 0x8c, 0x95);
const LOADING_TEXT: Color32 = Color32::from_rgb(0xae, 0xb3, 0xba);
const PROGRESS_TRACK: Color32 = Color32::from_rgb(0x22, 0x25, 0x2a);

pub enum Card<'a, C> {
    /// `progress` is (files done, files in total).
    Loading { status: &'a str, progress: (usize, usize) },
    Welcome(Welcome<'a, C>),
}

/// What the welcome card holds. `C` is the program's own type for its start actions.
pub struct Welcome<'a, C> {
    pub starts: Vec<StartItem<'a, C>>,
    /// Picture behind the title, cut to the header's shape (720 × 190 points); None: the drawing of the loading card.
    pub backdrop: Option<egui::TextureId>,
    /// Title of the right-hand column ("Recent files") and its text when it is empty.
    pub recent_heading: &'a str,
    pub no_recent: &'a str,
    pub recent_files: &'a [RecentFile],
    pub recent_icon: ImageSource<'static>,
    /// Recent files are named without their extension (they all have the same).
    pub hide_extension: bool,
    /// (label, address)
    pub links: &'a [(&'a str, &'a str)],
    pub show_at_startup: &'a mut bool,
}

/// A line of the "Start" column.
pub struct StartItem<'a, C> {
    pub icon: ImageSource<'static>,
    pub label: &'a str,
    pub shortcut: String,
    pub choice: C,
    /// Greyed out, with the reason shown on hover.
    pub unavailable: Option<&'a str>,
}

pub enum Choice<C> {
    Start(C),
    OpenRecent(PathBuf),
    Dismiss,
}

/// A file opened or saved recently, with when (unix seconds).
#[derive(Clone)]
pub struct RecentFile {
    pub path: PathBuf,
    pub when: u64,
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
}

/// Puts `path` first in `recent_files`.
pub fn remember(recent_files: &mut Vec<RecentFile>, path: &Path, when: u64) {
    recent_files.retain(|recent| recent.path != path);
    recent_files.insert(0, RecentFile { path: path.to_path_buf(), when });
    recent_files.truncate(RECENT_FILES_KEPT);
}

/// One "when<TAB>path" line per file, newest first.
pub fn recent_files_to_string(recent_files: &[RecentFile]) -> String {
    recent_files.iter().map(|recent| format!("{}\t{}", recent.when, recent.path.display())).collect::<Vec<_>>().join("\n")
}

pub fn recent_files_from_string(text: &str) -> Vec<RecentFile> {
    text.lines()
        .filter_map(|line| {
            let (when, path) = line.split_once('\t')?;
            Some(RecentFile { path: PathBuf::from(path), when: when.parse().ok()? })
        })
        .take(RECENT_FILES_KEPT)
        .collect()
}

/// "Today", "Yesterday", "3 days ago".
// shortcut: counts 24-hour periods, not calendar days (no time zone crate), so it can be off around midnight
fn age_label(when: u64, now: u64) -> String {
    match now.saturating_sub(when) / 86_400 {
        0 => tr!("Today").to_string(),
        1 => tr!("Yesterday").to_string(),
        days => tr!("{days} days ago", days = days),
    }
}

/// "C:\Users\…\maps\data": the folder, first and last parts kept.
fn short_folder(path: &Path) -> String {
    let Some(folder) = path.parent() else { return String::new() };
    // the root ("\\" after "C:") would add an empty part
    let parts: Vec<String> = folder.components().map(|part| part.as_os_str().to_string_lossy().trim_end_matches(['\\', '/']).to_string()).filter(|part| !part.is_empty()).collect();
    let separator = std::path::MAIN_SEPARATOR_STR;
    if parts.len() <= 4 {
        return parts.join(separator);
    }
    [&parts[..2], &["…".to_string()], &parts[parts.len() - 2..]].concat().join(separator)
}

/// Where the card goes in the window: over the native start-up window if there was one, so that the card seems to
/// stay put while the program appears around it; otherwise in the middle.
fn card_rect(ctx: &egui::Context) -> Rect {
    let content = ctx.content_rect();
    let centered = Rect::from_center_size(content.center(), SIZE);
    let (Some(native), Some(inner)) = (crate::splash_native::screen_rect(), ctx.input(|input| input.viewport().inner_rect)) else { return centered };
    let min = native.min / ctx.pixels_per_point() - inner.min.to_vec2();
    if !content.contains_rect(Rect::from_min_size(min, SIZE)) {
        return centered;
    }
    Rect::from_min_size(min, SIZE)
}

/// Shows the splash over the whole window; it goes away once this returns a choice.
pub fn show<C>(ctx: &egui::Context, logo: &ImageSource<'static>, content: Card<C>) -> Option<Choice<C>> {
    let card = card_rect(ctx);
    let mut choice = None;

    // under the card, over everything else: a click elsewhere closes the splash and goes no further
    let catcher = egui::Area::new(egui::Id::new("splash-catcher")).order(egui::Order::Foreground).fixed_pos(Pos2::ZERO).show(ctx, |ui| {
        ui.allocate_rect(ctx.content_rect(), Sense::click_and_drag())
    });
    let catcher = catcher.inner;
    if catcher.clicked() || catcher.secondary_clicked() || catcher.drag_started() {
        choice = Some(Choice::Dismiss);
    }
    let card_area = egui::Area::new(egui::Id::new("splash")).order(egui::Order::Foreground).fixed_pos(card.min).show(ctx, |ui| {
        ui.set_min_size(SIZE);
        // the card's own background: clicking it is not a button either
        let background = ui.interact(card, ui.id().with("background"), Sense::click());
        if background.clicked() {
            choice = Some(Choice::Dismiss);
        }
        match content {
            Card::Loading { status, progress } => loading_card(ui, card, logo, status, Some(progress)),
            Card::Welcome(welcome) => {
                if let Some(welcome_choice) = welcome_card(ui, card, logo, welcome) {
                    choice = Some(welcome_choice);
                }
            }
        }
        ui.painter().rect_stroke(card, CornerRadius::ZERO, Stroke::new(1.0_f32, CARD_BORDER), StrokeKind::Inside);
    });
    ctx.move_to_top(card_area.response.layer_id);
    let key_or_wheel = ctx.input(|input| {
        input.events.iter().any(|event| match event {
            egui::Event::MouseWheel { .. } => true,
            // Tab, Enter and Space move through and press the splash's own buttons
            egui::Event::Key { pressed: true, key, .. } => !matches!(key, egui::Key::Tab | egui::Key::Enter | egui::Key::Space),
            _ => false,
        })
    });
    if key_or_wheel {
        // the key still reaches the program: Ctrl+O from the welcome card opens a file
        choice.get_or_insert(Choice::Dismiss);
    }
    choice
}

/// The loading card; `progress` is (done, total), the bar stays empty without it. Also drawn on the CPU for the
/// native start-up window (splash_native.rs), so the two look the same.
pub fn loading_card(ui: &mut Ui, card: Rect, logo: &ImageSource<'static>, status: &str, progress: Option<(usize, usize)>) {
    let painter = ui.painter_at(card);
    painter.rect_filled(card, CornerRadius::ZERO, BACKDROP_BG);
    backdrop(&painter, card.shrink(1.0), [-68.0, 60.0, 480.0, 280.0]);
    title_block(ui, logo, pos2(card.left() + 32.0, card.top() + 116.0));
    let status_y = card.bottom() - 24.0;
    let status_rect = painter.text(pos2(card.left() + 32.0, status_y), Align2::LEFT_BOTTOM, status, FontId::proportional(12.0), LOADING_TEXT);
    let track = Rect::from_min_max(pos2(card.left(), card.bottom() - 2.0), card.right_bottom());
    painter.rect_filled(track, CornerRadius::ZERO, PROGRESS_TRACK);
    if let Some((done, total)) = progress {
        if total > 1 {
            painter.text(pos2(status_rect.right() + 12.0, status_y), Align2::LEFT_BOTTOM, format!("{done} / {total}"), FontId::proportional(12.0), VERSION);
        }
        let filled = track.left() + track.width() * done as f32 / total.max(1) as f32;
        painter.rect_filled(Rect::from_min_max(track.min, pos2(filled, track.bottom())), CornerRadius::ZERO, crate::theme::LINK);
    }
    painter.rect_stroke(card, CornerRadius::ZERO, Stroke::new(1.0_f32, CARD_BORDER), StrokeKind::Inside);
}

fn welcome_card<C>(ui: &mut Ui, card: Rect, logo: &ImageSource<'static>, welcome: Welcome<C>) -> Option<Choice<C>> {
    let mut choice = None;
    let painter = ui.painter_at(card);
    painter.rect_filled(card, CornerRadius::ZERO, CARD_BG);
    let header = Rect::from_min_size(card.min, vec2(card.width(), HEADER_HEIGHT));
    painter.rect_filled(header, CornerRadius::ZERO, BACKDROP_BG);
    match welcome.backdrop {
        Some(picture) => {
            painter.image(picture, header, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => backdrop(&painter, header, [-68.0, 60.0, 480.0, 127.0]),
    }
    painter.hline(header.x_range(), header.bottom() - 0.5, Stroke::new(1.0_f32, crate::theme::BORDER));
    title_block(ui, logo, pos2(card.left() + 32.0, header.bottom() - 26.0 - 54.0));

    // start actions on the left, recent files on the right
    let body_top = header.bottom() + 18.0;
    let start_column = Rect::from_min_size(pos2(card.left() + 20.0, body_top), vec2(250.0, 200.0));
    let recent_column = Rect::from_min_max(pos2(start_column.right() + 24.0, body_top), pos2(card.right() - 20.0, card.bottom() - FOOTER_HEIGHT));
    column_heading(&painter, start_column.min, tr!("Start"));
    let mut row = Rect::from_min_size(start_column.min + vec2(0.0, 22.0), vec2(start_column.width(), 26.0));
    for start in welcome.starts {
        let response = item(ui, row, start.icon, ITEM_ICON, start.label, None, &start.shortcut, start.unavailable.is_none());
        if response.clicked() {
            choice = Some(Choice::Start(start.choice));
        }
        if let Some(reason) = start.unavailable {
            response.on_hover_text(reason);
        }
        row = row.translate(vec2(0.0, 26.0));
    }

    column_heading(&painter, recent_column.min, welcome.recent_heading);
    let mut row = Rect::from_min_size(recent_column.min + vec2(0.0, 22.0), vec2(recent_column.width(), 26.0));
    if welcome.recent_files.is_empty() {
        painter.text(row.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, welcome.no_recent, FontId::proportional(12.0), crate::theme::DISABLED);
    }
    let now = unix_now();
    for recent in welcome.recent_files {
        if row.bottom() > recent_column.bottom() - 4.0 {
            break;
        }
        let name = if welcome.hide_extension { recent.path.file_stem().unwrap_or_default().to_string_lossy().into_owned() } else { file_name(&recent.path) };
        let response = item(ui, row, welcome.recent_icon.clone(), crate::theme::SEL_ICON, name, Some(short_folder(&recent.path)), &age_label(recent.when, now), true);
        if response.clicked() {
            choice = Some(Choice::OpenRecent(recent.path.clone()));
        }
        response.on_hover_text(recent.path.display().to_string());
        row = row.translate(vec2(0.0, 26.0));
    }

    // footer: links and the start-up switch
    let footer = Rect::from_min_max(pos2(card.left(), card.bottom() - FOOTER_HEIGHT), card.max);
    painter.rect_filled(footer, CornerRadius::ZERO, FOOTER_BG);
    painter.hline(footer.x_range(), footer.top() + 0.5, Stroke::new(1.0_f32, crate::theme::BORDER));
    let mut link_x = footer.left() + 28.0;
    for &(label, url) in welcome.links {
        let galley = painter.layout_no_wrap(label.to_string(), FontId::proportional(11.0), crate::theme::LINK);
        let rect = Rect::from_min_size(pos2(link_x, footer.center().y - galley.size().y / 2.0), galley.size());
        let response = ui.interact(rect, ui.id().with(url), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        if response.hovered() {
            painter.hline(rect.x_range(), rect.bottom() - 1.0, Stroke::new(1.0_f32, crate::theme::LINK));
        }
        if response.clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(url));
        }
        painter.galley(rect.min, galley, crate::theme::LINK);
        link_x = rect.right() + 18.0;
    }
    let switch_rect = Rect::from_min_max(pos2(footer.right() - 160.0, footer.top()), pos2(footer.right() - 28.0, footer.bottom()));
    ui.scope_builder(egui::UiBuilder::new().max_rect(switch_rect).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
        ui.checkbox(welcome.show_at_startup, egui::RichText::new(tr!("Show at startup")).size(11.0).color(crate::theme::WEAK));
    });
    choice
}

fn column_heading(painter: &egui::Painter, at: Pos2, text: &str) {
    painter.text(at + vec2(8.0, 0.0), Align2::LEFT_TOP, text, crate::theme::semibold(12.0), crate::theme::WEAK);
}

/// One clickable line: icon, label, an optional grey path that gives way first, a right-aligned note.
#[allow(clippy::too_many_arguments)]
fn item(ui: &mut Ui, rect: Rect, icon_source: ImageSource<'static>, icon_color: Color32, label: impl Into<String>, path: Option<String>, note: &str, enabled: bool) -> egui::Response {
    let label = label.into();
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let response = ui.interact(rect, ui.id().with(("splash-item", &label, &path)), sense);
    let painter = ui.painter_at(rect);
    let highlighted = enabled && (response.hovered() || response.has_focus());
    if highlighted {
        painter.rect(rect, CornerRadius::same(3), crate::theme::SEL_BG, Stroke::new(1.0_f32, crate::theme::SEL_BORDER), StrokeKind::Inside);
    }
    let text_color = match (enabled, highlighted) {
        (false, _) => crate::theme::DISABLED,
        (true, true) => crate::theme::SEL_TEXT,
        (true, false) => crate::theme::TEXT,
    };
    let icon_rect = Rect::from_min_size(pos2(rect.left() + 8.0, rect.center().y - 8.0), vec2(16.0, 16.0));
    egui::Image::new(icon_source).tint(if enabled { icon_color } else { crate::theme::DISABLED }).paint_at(ui, icon_rect);
    let mut x = icon_rect.right() + 9.0;
    let label_galley = painter.layout_no_wrap(label, FontId::proportional(12.0), text_color);
    painter.galley(pos2(x, rect.center().y - label_galley.size().y / 2.0), label_galley.clone(), text_color);
    x += label_galley.size().x + 9.0;
    let note_color = if enabled { VERSION } else { crate::theme::DISABLED };
    let note_galley = painter.layout_no_wrap(note.to_string(), FontId::proportional(11.0), note_color);
    let note_left = rect.right() - 8.0 - note_galley.size().x;
    painter.galley(pos2(note_left, rect.center().y - note_galley.size().y / 2.0), note_galley, note_color);
    if let Some(path) = path {
        let mut job = egui::text::LayoutJob::simple_singleline(path, FontId::proportional(11.0), PATH_TEXT);
        job.wrap = egui::text::TextWrapping::truncate_at_width((note_left - 8.0 - x).max(0.0));
        let path_galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        painter.galley(pos2(x, rect.center().y - path_galley.size().y / 2.0), path_galley, PATH_TEXT);
    }
    if enabled { response.on_hover_cursor(egui::CursorIcon::PointingHand) } else { response }
}

/// Logo, name, version and description of the program; `top_left` is the top of the block, the logo centred on it.
fn title_block(ui: &Ui, logo: &ImageSource<'static>, top_left: Pos2) {
    let painter = ui.painter();
    let program = osm::program();
    let block_height = 54.0;
    let logo_rect = Rect::from_center_size(pos2(top_left.x + 24.0, top_left.y + block_height / 2.0), vec2(48.0, 48.0));
    egui::Image::new(logo.clone()).paint_at(ui, logo_rect);
    let text_x = top_left.x + 48.0 + 14.0;
    let title = painter.text(pos2(text_x, top_left.y), Align2::LEFT_TOP, program.name, crate::theme::semibold(32.0), TITLE);
    painter.text(pos2(title.right() + 10.0, title.bottom() - 3.0), Align2::LEFT_BOTTOM, program.version, FontId::proportional(12.0), VERSION);
    painter.text(pos2(text_x, title.bottom() + 4.0), Align2::LEFT_TOP, i18n::translate(program.description), FontId::proportional(13.0), crate::theme::WEAK);
}

/// The mock-up's map drawing (roads, buildings, one selected building), in its SVG coordinates, scaled to
/// cover `rect` like `preserveAspectRatio="xMidYMid slice"` and faded out towards the left.
fn backdrop(painter: &egui::Painter, rect: Rect, view_box: [f32; 4]) {
    let [box_x, box_y, box_width, box_height] = view_box;
    let scale = (rect.width() / box_width).max(rect.height() / box_height);
    let origin = rect.center() - vec2(box_width, box_height) * scale / 2.0;
    let to_screen = |x: f32, y: f32| pos2(origin.x + (x - box_x) * scale, origin.y + (y - box_y) * scale);
    let painter = painter.with_clip_rect(rect);
    let road = |from: [f32; 2], to: [f32; 2], color: Color32, width: f32| {
        painter.line_segment([to_screen(from[0], from[1]), to_screen(to[0], to[1])], Stroke::new(width * scale, color));
    };
    road([-149.6, 319.2], [696.2, 11.4], Color32::from_rgb(0x3a, 0x2e, 0x1c), 7.0);
    for (from, to) in [([-101.0, 452.7], [744.7, 144.8]), ([23.9, -116.4], [297.5, 635.4]), ([268.2, -205.3], [541.9, 546.4])] {
        road(from, to, Color32::from_rgb(0x2a, 0x2d, 0x33), 5.0);
    }
    let outline = |points: &[f32]| -> Vec<Pos2> { points.chunks(2).map(|point| to_screen(point[0], point[1])).collect() };
    for building in BUILDINGS {
        painter.add(Shape::closed_line(outline(building), Stroke::new(scale, Color32::from_rgb(0x33, 0x37, 0x3e))));
    }
    let selected_red = Color32::from_rgb(0xe5, 0x48, 0x4d);
    painter.add(Shape::convex_polygon(outline(&SELECTED_BUILDING), Color32::from_rgb(0x2a, 0x1f, 0x21), Stroke::new(1.5 * scale, selected_red)));
    for vertex in SELECTED_BUILDING.chunks(2) {
        let square = Rect::from_center_size(to_screen(vertex[0], vertex[1]), vec2(6.0, 6.0) * scale);
        painter.rect(square, CornerRadius::ZERO, CARD_BG, Stroke::new(1.2 * scale, selected_red), StrokeKind::Middle);
    }
    for corner in [[141.1, 210.0], [385.4, 121.1]] {
        painter.rect_filled(Rect::from_min_size(to_screen(corner[0], corner[1]), vec2(5.0, 5.0) * scale), CornerRadius::ZERO, Color32::from_rgb(0x6b, 0x5a, 0x2a));
    }
    // the mock-up's mask: transparent on the left edge, opaque from the middle on
    let middle = rect.center().x;
    let mut fade = egui::Mesh::default();
    for (x, alpha) in [(rect.left(), 255), (middle, 0)] {
        let color = Color32::from_rgba_unmultiplied(BACKDROP_BG.r(), BACKDROP_BG.g(), BACKDROP_BG.b(), alpha);
        fade.colored_vertex(pos2(x, rect.top()), color);
        fade.colored_vertex(pos2(x, rect.bottom()), color);
    }
    fade.add_triangle(0, 1, 2);
    fade.add_triangle(1, 2, 3);
    painter.add(fade);
}

const SELECTED_BUILDING: [f32; 10] = [219.1, 139.3, 271.8, 120.1, 282.7, 150.2, 230.1, 169.3, 224.9, 155.2];

const BUILDINGS: [&[f32]; 20] = [
    &[139.0, 170.6, 174.7, 157.6, 185.0, 185.8, 149.3, 198.8],
    &[178.9, 160.3, 217.4, 146.3, 226.3, 170.7, 187.8, 184.7],
    &[274.8, 116.9, 304.9, 105.9, 316.5, 137.9, 286.5, 148.8],
    &[309.8, 110.5, 338.9, 99.9, 348.5, 126.2, 319.3, 136.8],
    &[341.0, 97.0, 364.5, 88.5, 374.8, 116.7, 351.3, 125.2],
    &[156.8, 219.4, 183.1, 209.8, 194.0, 239.9, 167.7, 249.5],
    &[185.9, 208.8, 220.7, 196.2, 230.3, 222.5, 195.5, 235.1],
    &[223.5, 195.1, 243.2, 188.0, 254.9, 219.9, 235.1, 227.1],
    &[246.1, 186.9, 282.7, 173.6, 293.0, 201.8, 256.3, 215.1],
    &[285.5, 172.6, 314.7, 162.0, 323.5, 186.4, 294.4, 197.0],
    &[317.5, 160.9, 382.3, 137.3, 393.3, 167.4, 328.4, 191.0],
    &[187.6, 304.0, 228.9, 288.9, 239.2, 317.1, 197.8, 332.2],
    &[233.1, 291.7, 254.7, 283.8, 263.6, 308.2, 242.0, 316.1],
    &[307.2, 258.3, 344.8, 244.7, 355.7, 274.7, 318.1, 288.4],
    &[348.9, 247.4, 413.8, 223.8, 423.4, 250.1, 358.5, 273.7],
    &[256.2, 279.0, 305.0, 261.2, 315.3, 289.4, 294.6, 297.0, 289.5, 282.9, 261.3, 293.1],
    &[385.2, 81.0, 419.0, 68.6, 429.3, 96.8, 395.5, 109.1],
    &[423.2, 71.4, 467.4, 55.3, 476.3, 79.7, 432.1, 95.8],
    &[403.0, 129.8, 446.2, 114.1, 457.2, 144.2, 413.9, 159.9],
    &[449.0, 113.1, 483.8, 100.4, 492.7, 124.8, 457.9, 137.5],
];

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_files_keep_the_newest_once() {
        let mut recent_files = Vec::new();
        remember(&mut recent_files, Path::new("a.osm"), 1);
        remember(&mut recent_files, Path::new("b.osm"), 2);
        remember(&mut recent_files, Path::new("a.osm"), 3);
        let again = recent_files_from_string(&recent_files_to_string(&recent_files));
        assert_eq!(again.iter().map(|recent| (recent.path.to_str().unwrap(), recent.when)).collect::<Vec<_>>(), [("a.osm", 3), ("b.osm", 2)]);
        for i in 0..20 {
            remember(&mut recent_files, Path::new(&format!("{i}.osm")), i);
        }
        assert_eq!(recent_files.len(), RECENT_FILES_KEPT);
    }

    #[test]
    fn folders_are_shortened_in_the_middle() {
        let path = Path::new("C:/Users/me/Workspace/maps/data/a.osm");
        let short = short_folder(path);
        assert!(short.starts_with(&format!("C:{}", std::path::MAIN_SEPARATOR)) && short.contains('…') && short.ends_with(&format!("maps{}data", std::path::MAIN_SEPARATOR)), "{short}");
        assert_eq!(age_label(1000, 1000 + 3600), "Today");
        assert_eq!(age_label(0, 3 * 86_400 + 5), "3 days ago");
    }
}
