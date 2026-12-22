//! Command palette: a search line over the program's actions.

use crate::keymap::{Action, Keymap};
use crate::{dialog, icons, panels, theme};
use egui::{ImageSource, Key, Ui};
use i18n::tr;

#[derive(Default)]
pub struct Palette {
    query: String,
    selected: usize,
}

/// A search line over a list, no title strip.
pub fn search_window(ctx: &egui::Context, window_id: &str, query: &mut String, hint: &str, list: impl FnOnce(&mut Ui)) {
    egui::Window::new(window_id).title_bar(false).resizable(false).collapsible(false).frame(dialog::frame()).anchor(egui::Align2::CENTER_TOP, [0.0, 60.0]).show(ctx, |ui| {
        ui.set_width(460.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::Frame::new().inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (icon_rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 22.0), egui::Sense::hover());
                icons::paint(ui, icons::icon!("search"), icon_rect.center(), 16.0, theme::WEAK);
                ui.add(egui::TextEdit::singleline(query).hint_text(hint).frame(egui::Frame::NONE).font(egui::FontId::proportional(13.0)).desired_width(f32::INFINITY)).request_focus();
            });
        });
        let search_line_rect = ui.min_rect();
        ui.painter().hline(search_line_rect.x_range(), search_line_rect.bottom() - 0.5, egui::Stroke::new(1.0_f32, dialog::BOX_LINE));
        egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 4)).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, true]).max_height(12.0 * 24.0).show(ui, list);
        });
    });
}

/// Shows the palette while it is open; returns the action chosen and closes it then, or on Escape. `icon`: the
/// action's icon and whether it can run now.
pub fn show<A: Action>(ctx: &egui::Context, open_palette: &mut Option<Palette>, keymap: &Keymap<A>, icon: impl Fn(A) -> (Option<ImageSource<'static>>, bool)) -> Option<A> {
    let palette = open_palette.as_mut()?;
    let query = palette.query.to_lowercase();
    let hits: Vec<A> = A::ALL.iter().copied().filter(|&action| action.label().to_lowercase().contains(&query) && icon(action).1).collect();
    let (down, up, enter, escape) = ctx.input(|input| (input.key_pressed(Key::ArrowDown), input.key_pressed(Key::ArrowUp), input.key_pressed(Key::Enter), input.key_pressed(Key::Escape)));
    palette.selected = (palette.selected + down as usize).saturating_sub(up as usize).min(hits.len().saturating_sub(1));
    let selected = palette.selected;
    let mut chosen = hits.get(selected).copied().filter(|_| enter);
    search_window(ctx, "command_palette", &mut palette.query, tr!("Action…"), |ui| {
        for (i, &action) in hits.iter().enumerate() {
            let row = panels::list_row(ui, i == selected, icon(action).0, action.label(), &keymap.text(ctx, action));
            if i == selected && (down || up) {
                row.scroll_to_me(None);
            }
            if row.clicked() {
                chosen = Some(action);
            }
        }
        if hits.is_empty() {
            panels::message(ui, tr!("No action"));
        }
    });
    if chosen.is_some() || escape {
        *open_palette = None;
    }
    chosen
}
