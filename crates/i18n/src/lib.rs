//! User interface translations.
//!
//! English source strings double as lookup keys: `tr!("Cancel")` returns "Cancel" in English and the French
//! catalog entry in French. A string with no entry falls back to English. The language is set once at startup,
//! so changing it takes a restart.
//!
//! This crate holds the French of the shared crates; a program adds its own with `add_french`.
//!
//! Dynamic values go through named placeholders, never `format!` around `tr!`, so that translators can move
//! them: `tr!("Merging into «{layer}»", layer = name)`. Format numbers before passing them in.

use std::collections::HashMap;
use std::sync::OnceLock;

pub mod check;
mod fr;

/// (English source string, French translation) pairs.
pub type Entries = &'static [(&'static str, &'static str)];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Language {
    #[default]
    English,
    French,
}

impl Language {
    pub const ALL: [Language; 2] = [Language::English, Language::French];

    /// Stable code used in settings files.
    pub fn code(self) -> &'static str {
        match self {
            Language::English => "en",
            Language::French => "fr",
        }
    }

    pub fn from_code(code: &str) -> Option<Language> {
        Language::ALL.into_iter().find(|language| language.code() == code)
    }

    /// The language's name in itself, as shown in the language menu.
    pub fn native_name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::French => "Français",
        }
    }
}

static ACTIVE_LANGUAGE: OnceLock<Language> = OnceLock::new();
static PROGRAM_FRENCH: OnceLock<&'static [Entries]> = OnceLock::new();
static FRENCH_CATALOG: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();

/// Sets the interface language. Only the first call has an effect: the language is fixed for the whole run.
pub fn set_language(language: Language) {
    let _ = ACTIVE_LANGUAGE.set(language);
}

/// Adds the program's own French texts, at startup: they are not read any more once a string was translated.
pub fn add_french(catalogs: &'static [Entries]) {
    debug_assert!(FRENCH_CATALOG.get().is_none(), "add_french comes after the first translation");
    let _ = PROGRAM_FRENCH.set(catalogs);
}

pub fn language() -> Language {
    ACTIVE_LANGUAGE.get().copied().unwrap_or_default()
}

fn all_entries(program_catalogs: &'static [Entries]) -> impl Iterator<Item = (&'static str, &'static str)> {
    fr::CATALOGS.iter().chain(program_catalogs).copied().flatten().copied()
}

/// The active language's translation of an English source string.
pub fn translate(english: &'static str) -> &'static str {
    match language() {
        Language::English => english,
        Language::French => FRENCH_CATALOG
            .get_or_init(|| all_entries(PROGRAM_FRENCH.get().copied().unwrap_or_default()).collect())
            .get(english)
            .copied()
            .unwrap_or(english),
    }
}

/// `value` with `decimals` digits after the decimal separator of the active language ("0.25" or "0,25").
pub fn format_decimal(value: f64, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    match language() {
        Language::English => text,
        Language::French => text.replace('.', ","),
    }
}

/// Whether `count` takes the plural form: English pluralises 0 ("0 nodes"), French does not ("0 nœud").
pub fn is_plural(count: usize) -> bool {
    match language() {
        Language::English => count != 1,
        Language::French => count > 1,
    }
}

/// `number` with thousands grouped the way the active language writes them ("1,234,567" or "1 234 567").
pub fn group_digits(number: i64) -> String {
    let separator = match language() {
        Language::English => ',',
        Language::French => ' ',
    };
    let digits = number.unsigned_abs().to_string();
    let mut grouped = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(separator);
        }
        grouped.push(digit);
    }
    if number < 0 { format!("-{grouped}") } else { grouped }
}

/// Translates an English UI string; `tr!("Text {name}", name = value)` also fills named placeholders.
#[macro_export]
macro_rules! tr {
    ($english:literal) => {
        $crate::translate($english)
    };
    ($english:literal, $($name:ident = $value:expr),+ $(,)?) => {{
        let mut text = $crate::translate($english).to_string();
        $(text = text.replace(concat!("{", stringify!($name), "}"), &$value.to_string());)+
        text
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_crates_are_translated() {
        check::assert_translated(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap(), &[]);
    }

    #[test]
    fn placeholders_are_filled() {
        assert_eq!(tr!("{count} objects in {layer}", count = 3, layer = "Data"), "3 objects in Data");
        assert_eq!(Language::from_code("fr"), Some(Language::French));
        assert_eq!(Language::from_code("xx"), None);
        assert_eq!(group_digits(-1234567), "-1,234,567");
        assert!(is_plural(0) && !is_plural(1) && is_plural(2));
    }
}
