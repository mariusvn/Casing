//! Checks of a program's window: `--script` plays synthetic input without touching the real mouse or keyboard, and
//! `--screenshot` saves a picture of the window, then quits.
//!
//! Commands separated by ';': `click x y [mods]`, `drag x1 y1 x2 y2 [mods]`, `pan x1 y1 x2 y2` (right button), `move x y`, `key K [mods]`,
//! `text …`, `wheel n`, `wait n` (frames), `sleep s` (seconds), `dump`. Coordinates are window points; mods like `ctrl+shift`.

use egui::{Event, Key, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput};
use std::collections::VecDeque;
use std::path::PathBuf;

enum Step {
    Events(Vec<Event>, Modifiers),
    Dump,
    /// Real time, for network loads (tiles): frames run as long as it lasts.
    Sleep(f64),
    Until(std::time::Instant),
}

pub struct Script {
    steps: VecDeque<Step>,
}

/// "ctrl+shift" -> modifiers; unknown names are ignored.
fn parse_modifiers(text: Option<&str>) -> Modifiers {
    let mut modifiers = Modifiers::NONE;
    for name in text.unwrap_or("").split('+') {
        match name {
            "ctrl" | "cmd" => modifiers = modifiers | Modifiers::COMMAND,
            "shift" => modifiers = modifiers | Modifiers::SHIFT,
            "alt" => modifiers = modifiers | Modifiers::ALT,
            _ => {}
        }
    }
    modifiers
}

impl Script {
    pub fn parse(source: &str) -> Result<Script, String> {
        let mut steps = VecDeque::new();
        for command in source.split(';').map(str::trim).filter(|command| !command.is_empty()) {
            let words: Vec<&str> = command.split_whitespace().collect();
            let number_at = |i: usize| -> Result<f32, String> { words.get(i).and_then(|word| word.parse().ok()).ok_or(format!("number expected: {command}")) };
            let position_at = |i: usize| -> Result<Pos2, String> { Ok(Pos2::new(number_at(i)?, number_at(i + 1)?)) };
            let button = if words[0] == "pan" { PointerButton::Secondary } else { PointerButton::Primary };
            let button_event = |pos: Pos2, pressed: bool, modifiers: Modifiers| Event::PointerButton { pos, button, pressed, modifiers };
            match words[0] {
                "move" => steps.push_back(Step::Events(vec![Event::PointerMoved(position_at(1)?)], Modifiers::NONE)),
                "click" => {
                    let (pos, modifiers) = (position_at(1)?, parse_modifiers(words.get(3).copied()));
                    steps.push_back(Step::Events(vec![Event::PointerMoved(pos)], modifiers));
                    steps.push_back(Step::Events(vec![button_event(pos, true, modifiers)], modifiers));
                    steps.push_back(Step::Events(vec![button_event(pos, false, modifiers)], modifiers));
                    steps.push_back(Step::Events(vec![], Modifiers::NONE));
                }
                "drag" | "pan" => {
                    let (start, end, modifiers) = (position_at(1)?, position_at(3)?, parse_modifiers(words.get(5).copied()));
                    steps.push_back(Step::Events(vec![Event::PointerMoved(start)], modifiers));
                    steps.push_back(Step::Events(vec![button_event(start, true, modifiers)], modifiers));
                    for k in 1..=8 {
                        steps.push_back(Step::Events(vec![Event::PointerMoved(start.lerp(end, k as f32 / 8.0))], modifiers));
                    }
                    steps.push_back(Step::Events(vec![button_event(end, false, modifiers)], modifiers));
                    steps.push_back(Step::Events(vec![], Modifiers::NONE));
                }
                "key" => {
                    let key = Key::from_name(words.get(1).ok_or("key expected")?).ok_or(format!("unknown key: {command}"))?;
                    let modifiers = parse_modifiers(words.get(2).copied());
                    let key_event = |pressed| Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers };
                    steps.push_back(Step::Events(vec![key_event(true)], modifiers));
                    steps.push_back(Step::Events(vec![key_event(false)], Modifiers::NONE));
                }
                "text" => steps.push_back(Step::Events(vec![Event::Text(command.get(5..).unwrap_or("").to_string())], Modifiers::NONE)),
                "wheel" => steps.push_back(Step::Events(
                    vec![Event::MouseWheel { unit: MouseWheelUnit::Line, delta: egui::vec2(0.0, number_at(1)?), modifiers: Modifiers::NONE, phase: egui::TouchPhase::Move }],
                    Modifiers::NONE,
                )),
                "wait" => {
                    for _ in 0..number_at(1)? as usize {
                        steps.push_back(Step::Events(vec![], Modifiers::NONE));
                    }
                }
                "dump" => steps.push_back(Step::Dump),
                "sleep" => steps.push_back(Step::Sleep(number_at(1)? as f64)),
                _ => return Err(format!("unknown command: {command}")),
            }
        }
        Ok(Script { steps })
    }

    pub fn done(&self) -> bool {
        self.steps.is_empty()
    }

    /// Feeds the next step into this frame's input. Returns true when the step asks for a state dump.
    pub fn feed(&mut self, raw: &mut RawInput) -> bool {
        match self.steps.pop_front() {
            Some(Step::Events(events, modifiers)) => {
                raw.modifiers = modifiers;
                raw.events.extend(events);
                false
            }
            Some(Step::Dump) => true,
            Some(Step::Sleep(seconds)) => {
                self.steps.push_front(Step::Until(std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds)));
                false
            }
            Some(Step::Until(deadline)) => {
                if std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    self.steps.push_front(Step::Until(deadline));
                }
                false
            }
            None => false,
        }
    }
}

/// The picture of an automated run: taken once the script is over, then the window closes.
pub struct Screenshot {
    pub path: PathBuf,
    requested: bool,
}

impl Screenshot {
    pub fn new(path: PathBuf) -> Screenshot {
        Screenshot { path, requested: false }
    }

    /// Call it at the end of each frame; `ready`: nothing is left to load or to play.
    pub fn end_frame(&mut self, ctx: &egui::Context, ready: bool) {
        ctx.request_repaint();
        if !ready {
            return;
        }
        let image = ctx.input(|input| input.raw.events.iter().find_map(|event| if let Event::Screenshot { image, .. } = event { Some(image.clone()) } else { None }));
        if let Some(image) = image {
            if let Err(e) = image::save_buffer(&self.path, image.as_raw(), image.size[0] as u32, image.size[1] as u32, image::ExtendedColorType::Rgba8) {
                eprintln!("{}: {e}", self.path.display());
                std::process::exit(1);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if !self.requested {
            self.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plays_steps_in_order() {
        let mut script = Script::parse("click 10 20 ctrl; key F11; dump").unwrap();
        let mut clicks = 0;
        let mut dumped = false;
        while !script.done() {
            let mut input = RawInput::default();
            dumped |= script.feed(&mut input);
            clicks += input.events.iter().filter(|event| matches!(event, Event::PointerButton { pressed: true, modifiers, .. } if modifiers.command)).count();
        }
        assert_eq!((clicks, dumped), (1, true));
        assert!(Script::parse("jump 1").is_err() && Script::parse("click 10").is_err());
    }
}
