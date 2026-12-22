//! A program's actions, their shortcuts, and the user's file that changes them (`keymap.txt`: `ZoomIn = Plus`).

use crate::dialog::{self, Cell, DialogHeader};
use egui::{Key, KeyboardShortcut, Modifiers, RichText};
use i18n::tr;
use std::path::PathBuf;

/// The program's list of actions, usually an enum.
pub trait Action: Copy + PartialEq + std::fmt::Debug + 'static {
    const ALL: &'static [Self];
    /// Its name in the active interface language.
    fn label(self) -> &'static str;
    fn default_shortcuts() -> Vec<(KeyboardShortcut, Self)>;
    /// Name used in keymap.txt.
    fn id(self) -> String {
        format!("{self:?}")
    }
}

/// "Ctrl+Shift+V", "F3": modifiers and key names as written in keymap.txt.
pub fn parse_shortcut(text: &str) -> Option<KeyboardShortcut> {
    let mut modifiers = Modifiers::NONE;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        match part.to_lowercase().as_str() {
            "ctrl" | "cmd" | "command" => modifiers = modifiers | Modifiers::COMMAND,
            "shift" => modifiers = modifiers | Modifiers::SHIFT,
            "alt" | "option" => modifiers = modifiers | Modifiers::ALT,
            _ => key = Some(Key::from_name(part).or_else(|| Key::from_name(&part.to_uppercase()))?),
        }
    }
    Some(KeyboardShortcut::new(modifiers, key?))
}

pub struct Keymap<A> {
    pub bindings: Vec<(KeyboardShortcut, A)>,
    pub path: Option<PathBuf>,
    pub errors: Vec<String>,
}

impl<A: Action> Keymap<A> {
    /// Defaults, overridden by `<config>/<program>/keymap.txt` if it exists.
    pub fn load() -> Keymap<A> {
        let path = dirs::config_dir().map(|config_dir| config_dir.join(osm::program().name).join("keymap.txt"));
        let text = path.as_ref().and_then(|path| std::fs::read_to_string(path).ok());
        Keymap::with_changes(path, &text.unwrap_or_default())
    }

    /// Defaults with the changes written in `text`, which came from `path`.
    pub fn with_changes(path: Option<PathBuf>, text: &str) -> Keymap<A> {
        let mut keymap = Keymap { bindings: A::default_shortcuts(), path, errors: Vec::new() };
        for (line_index, line) in text.lines().enumerate() {
            keymap.apply_line(line_index + 1, line.trim());
        }
        // most modifiers first, so Ctrl+Shift+V is not taken by Ctrl+V
        keymap.bindings.sort_by_key(|binding| {
            let modifiers = binding.0.modifiers;
            std::cmp::Reverse(modifiers.ctrl as u8 + modifiers.command as u8 + modifiers.shift as u8 + modifiers.alt as u8)
        });
        keymap
    }

    fn apply_line(&mut self, line_number: usize, line: &str) {
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        let Some((action_id, shortcut_list)) = line.split_once('=') else {
            return self.errors.push(tr!("line {line}: “action = keys” expected", line = line_number));
        };
        let Some(action) = A::ALL.iter().copied().find(|candidate| candidate.id().eq_ignore_ascii_case(action_id.trim())) else {
            return self.errors.push(tr!("line {line}: unknown action “{action}”", line = line_number, action = action_id.trim()));
        };
        self.bindings.retain(|binding| binding.1 != action);
        for shortcut_text in shortcut_list.split(',').filter(|shortcut_text| !shortcut_text.trim().is_empty()) {
            match parse_shortcut(shortcut_text) {
                Some(shortcut) => {
                    self.bindings.retain(|binding| binding.0 != shortcut);
                    self.bindings.push((shortcut, action));
                }
                None => self.errors.push(tr!("line {line}: unknown key “{key}”", line = line_number, key = shortcut_text.trim())),
            }
        }
    }

    /// The action's shortcut as shown in menus, or "" if it has none.
    pub fn text(&self, ctx: &egui::Context, action: A) -> String {
        self.bindings.iter().find(|binding| binding.1 == action).map(|binding| ctx.format_shortcut(&binding.0)).unwrap_or_default()
    }

    /// "Zoom In  +": what a button without text shows on hover.
    pub fn tooltip(&self, ctx: &egui::Context, action: A) -> String {
        format!("{}  {}", action.label(), self.text(ctx, action)).trim_end().to_string()
    }

    /// The action whose shortcut was pressed this frame (consumed).
    pub fn pressed(&self, ctx: &egui::Context) -> Option<A> {
        ctx.input_mut(|input| {
            for (shortcut, action) in &self.bindings {
                // letters need exact modifiers ("M" must not fire on Shift+M); symbols like "+" often need Shift
                let key_name = shortcut.logical_key.name();
                let is_letter = key_name.len() == 1 && key_name.chars().all(|character| character.is_ascii_alphabetic());
                let modifiers_match = if is_letter { input.modifiers.matches_exact(shortcut.modifiers) } else { input.modifiers.matches_logically(shortcut.modifiers) };
                if modifiers_match && input.consume_key(shortcut.modifiers, shortcut.logical_key) {
                    return Some(*action);
                }
            }
            None
        })
    }

    /// The list of every action and its keys; × or Escape clear `open`.
    pub fn window(&self, ctx: &egui::Context, open: &mut bool) {
        if !*open {
            return;
        }
        dialog::window(ctx, "keyboard_shortcuts", 380.0, DialogHeader::new(tr!("Keyboard Shortcuts")), open, |ui| {
            dialog::body(ui, |ui| {
                egui::ScrollArea::vertical().max_height(480.0).show(ui, |ui| {
                    let rows: Vec<[Cell; 2]> = A::ALL
                        .iter()
                        .map(|&action| {
                            let shortcuts: Vec<String> = self.bindings.iter().filter(|binding| binding.1 == action).map(|binding| ctx.format_shortcut(&binding.0)).collect();
                            [Cell::plain(action.label()), Cell::mono(&shortcuts.join(", "))]
                        })
                        .collect();
                    dialog::table(ui, &[0.62, 0.38], None, &rows);
                });
                if let (Some(path), Some(example)) = (&self.path, A::ALL.first()) {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        dialog::hint(ui, tr!("Editable in"));
                        ui.label(RichText::new(path.display().to_string()).monospace().color(dialog::HINT));
                        dialog::hint(ui, tr!("(e.g. “{action} = Shift+Q”), read at startup.", action = example.id()));
                    });
                }
            });
        });
        if ctx.input(|input| input.key_pressed(Key::Escape)) {
            *open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Test {
        Split,
        Paste,
        PasteTags,
    }

    impl Action for Test {
        const ALL: &'static [Test] = &[Test::Split, Test::Paste, Test::PasteTags];
        fn label(self) -> &'static str {
            "test"
        }
        fn default_shortcuts() -> Vec<(KeyboardShortcut, Test)> {
            [("P", Test::Split), ("Ctrl+V", Test::Paste), ("Ctrl+Shift+V", Test::PasteTags)].map(|(keys, action)| (parse_shortcut(keys).unwrap(), action)).to_vec()
        }
    }

    #[test]
    fn parses_and_overrides() {
        assert_eq!(parse_shortcut("Ctrl+Shift+V"), Some(KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::V)));
        assert_eq!(parse_shortcut("F3"), Some(KeyboardShortcut::new(Modifiers::NONE, Key::F3)));
        let keymap: Keymap<Test> = Keymap::with_changes(None, "# mine\nsplit = Shift+Q\nnope = X\nPaste = Ctrl+Bogus\nPasteTags");
        assert!(keymap.bindings.contains(&(parse_shortcut("Shift+Q").unwrap(), Test::Split)) && !keymap.bindings.iter().any(|binding| binding.1 == Test::Paste));
        assert_eq!(keymap.errors.len(), 3);
        // the longest combination is tried first
        assert_eq!(keymap.bindings[0].1, Test::PasteTags);
    }
}
