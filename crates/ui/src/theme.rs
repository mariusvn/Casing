//! Work theme, taken from the design mock-up (design canvas "OSM editor — dark theme"): blue-grey dark
//! neutrals, one blue for what is selected or pressed. The map's selection red stays map-only.
//! Segoe UI 12 px (SF on macOS), semibold for panel titles.

use egui::{epaint::Shadow, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Visuals};

const fn hex_color(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Window background behind everything.
pub const APP_BG: Color32 = hex_color(0x17191c);
/// Menu bar, toolbar, mode palette.
pub const BAR: Color32 = hex_color(0x1d1f23);
/// Status bar (and native title bar in the mock-up).
pub const STATUS: Color32 = hex_color(0x111315);
/// Right-hand column of panels.
pub const PANEL: Color32 = hex_color(0x1b1d21);
/// Panel title strips.
pub const HEADER: Color32 = hex_color(0x22252a);
pub const TABLE_HEAD: Color32 = hex_color(0x202327);
pub const TABLE_HEAD_LINE: Color32 = hex_color(0x353941);
pub const BORDER: Color32 = hex_color(0x2b2e34);
/// Separator between toolbar groups.
pub const GROUP_SEP: Color32 = hex_color(0x30343a);
pub const TEXT: Color32 = hex_color(0xd3d7dc);
pub const MENU_TEXT: Color32 = hex_color(0xc9cdd3);
pub const ICON: Color32 = hex_color(0xc3c8cf);
pub const WEAK: Color32 = hex_color(0x8f959e);
pub const STATUS_TEXT: Color32 = hex_color(0x9aa0a8);
pub const DISABLED: Color32 = hex_color(0x5c626a);
pub const HOVER: Color32 = hex_color(0x2c3036);
pub const HOVER_BORDER: Color32 = hex_color(0x3a3f46);
pub const PRESSED: Color32 = hex_color(0x23262b);
/// Selected row, pressed tool.
pub const SEL_BG: Color32 = hex_color(0x2a3a4f);
pub const SEL_BORDER: Color32 = hex_color(0x3d5a7d);
pub const SEL_TEXT: Color32 = hex_color(0xe6edf5);
pub const SEL_NOTE: Color32 = hex_color(0x9fb4cc);
pub const SEL_ICON: Color32 = hex_color(0x9cc3f0);
pub const ACCENT: Color32 = hex_color(0x5d97dc);
pub const LINK: Color32 = hex_color(0x7fb0ec);
pub const FOCUS: Color32 = hex_color(0x6aa3e6);
pub const WARN: Color32 = hex_color(0xe8b46a);
pub const ERROR: Color32 = hex_color(0xee7a72);
pub const MAP_BG: Color32 = hex_color(0x131518);
/// Text fields.
pub const FIELD: Color32 = hex_color(0x15171a);

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

/// The bytes of the first font file found among `paths`.
fn first_font(paths: &[&str]) -> Option<Vec<u8>> {
    paths.iter().find_map(|path| std::fs::read(path).ok())
}

fn font_definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let regular = first_font(&["C:\\Windows\\Fonts\\segoeui.ttf", "/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/Helvetica.ttc"]);
    let semibold_file = first_font(&["C:\\Windows\\Fonts\\seguisb.ttf"]);
    let mono = first_font(&["C:\\Windows\\Fonts\\CascadiaMono.ttf", "C:\\Windows\\Fonts\\consola.ttf", "/System/Library/Fonts/SFNSMono.ttf", "/System/Library/Fonts/Menlo.ttc"]);
    if let Some(bytes) = regular {
        fonts.font_data.insert("ui".into(), FontData::from_owned(bytes).into());
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "ui".into());
    }
    if let Some(bytes) = mono {
        fonts.font_data.insert("mono".into(), FontData::from_owned(bytes).into());
        fonts.families.get_mut(&FontFamily::Monospace).unwrap().insert(0, "mono".into());
    }
    // semibold falls back to the regular face where the system has no semibold file (macOS: SF is variable)
    let mut semibold_family = fonts.families[&FontFamily::Proportional].clone();
    if let Some(bytes) = semibold_file {
        fonts.font_data.insert("semi".into(), FontData::from_owned(bytes).into());
        semibold_family.insert(0, "semi".into());
    }
    fonts.families.insert(FontFamily::Name("semibold".into()), semibold_family);
    fonts
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(font_definitions());
    ctx.options_mut(|options| options.zoom_with_keyboard = false);
    let mut visuals = Visuals::dark();
    visuals.panel_fill = APP_BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = FIELD;
    visuals.faint_bg_color = hex_color(0x1f2226);
    visuals.code_bg_color = HOVER;
    visuals.window_stroke = Stroke::new(1.0_f32, HOVER_BORDER);
    visuals.window_shadow = Shadow { offset: [0, 4], blur: 14, spread: 0, color: Color32::from_black_alpha(110) };
    visuals.popup_shadow = Shadow { offset: [0, 3], blur: 8, spread: 0, color: Color32::from_black_alpha(100) };
    visuals.window_corner_radius = CornerRadius::same(3);
    visuals.menu_corner_radius = CornerRadius::same(3);
    visuals.hyperlink_color = LINK;
    visuals.error_fg_color = ERROR;
    visuals.warn_fg_color = WARN;
    visuals.selection.bg_fill = SEL_BG;
    visuals.selection.stroke = Stroke::new(1.0_f32, LINK);
    visuals.text_cursor.stroke = Stroke::new(1.5_f32, FOCUS);
    let corner = CornerRadius::same(2);
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = PANEL;
    widgets.noninteractive.weak_bg_fill = PANEL;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    widgets.noninteractive.corner_radius = corner;
    for (state, fill, border) in [
        (&mut widgets.inactive, hex_color(0x25282d), hex_color(0x363a41)),
        (&mut widgets.hovered, HOVER, HOVER_BORDER),
        (&mut widgets.active, PRESSED, HOVER_BORDER),
        (&mut widgets.open, HOVER, HOVER_BORDER),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.corner_radius = corner;
        state.bg_stroke = Stroke::new(1.0_f32, border);
        state.expansion = 0.0;
    }
    widgets.inactive.fg_stroke = Stroke::new(1.0_f32, MENU_TEXT);
    widgets.hovered.fg_stroke = Stroke::new(1.0_f32, hex_color(0xdfe3e8));
    widgets.active.fg_stroke = Stroke::new(1.0_f32, hex_color(0xdfe3e8));
    widgets.open.fg_stroke = Stroke::new(1.0_f32, hex_color(0xdfe3e8));
    ctx.set_visuals(visuals);
    ctx.global_style_mut(|style| {
        style.text_styles = [
            (TextStyle::Heading, semibold(14.0)),
            (TextStyle::Body, FontId::proportional(12.0)),
            (TextStyle::Button, FontId::proportional(12.0)),
            (TextStyle::Small, FontId::proportional(11.0)),
            (TextStyle::Monospace, FontId::monospace(11.5)),
        ]
        .into();
        // no fades or slides: a work tool reacts instantly
        style.animation_time = 0.0;
        style.spacing.item_spacing = egui::vec2(6.0, 4.0);
        style.spacing.button_padding = egui::vec2(7.0, 2.0);
        style.spacing.interact_size.y = 22.0;
        style.spacing.menu_margin = egui::Margin::same(4);
        style.spacing.window_margin = egui::Margin::same(10);
    });
}
