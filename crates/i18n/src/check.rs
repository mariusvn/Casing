//! What a program's tests call to check that its interface is fully translated.

use crate::{all_entries, Entries};
use std::collections::HashMap;
use std::path::Path;

/// Panics if a `tr!` string under `crates_directory` has no French entry, neither in `program_catalogs` nor in the
/// shared ones, if placeholders differ, or if two entries translate the same string differently.
pub fn assert_translated(crates_directory: &Path, program_catalogs: &'static [Entries]) {
    let mut catalog: HashMap<&str, &str> = HashMap::new();
    for (english, french) in all_entries(program_catalogs) {
        assert_eq!(placeholders(english), placeholders(french), "placeholders differ for {english:?}");
        if let Some(previous) = catalog.insert(english, french) {
            assert_eq!(previous, french, "two French translations for {english:?}");
        }
    }
    let mut sources = Vec::new();
    rust_sources(crates_directory, &mut sources);
    assert!(!sources.is_empty(), "no Rust file under {}", crates_directory.display());
    let mut missing = Vec::new();
    // this crate's own `tr!` are examples
    for path in sources.iter().filter(|path| !path.starts_with(env!("CARGO_MANIFEST_DIR"))) {
        let source = std::fs::read_to_string(path).unwrap();
        for literal in translated_literals(&source) {
            if !catalog.contains_key(literal.as_str()) {
                missing.push(format!("{}: {literal:?}", path.display()));
            }
        }
    }
    assert!(missing.is_empty(), "strings without a French translation:\n{}", missing.join("\n"));
}

fn placeholders(text: &str) -> Vec<&str> {
    let mut names: Vec<&str> = text
        .split('{')
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .filter(|name| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// The string literals passed to `tr!` in a source file, unescaped the way rustc does for the common escapes.
fn translated_literals(source: &str) -> Vec<String> {
    let mut literals = Vec::new();
    for (index, _) in source.match_indices("tr!(") {
        let preceding = source[..index].chars().next_back();
        if preceding.is_some_and(|character| character.is_alphanumeric() || character == '_') {
            continue;
        }
        let after_macro = &source[index + 4..];
        let Some(literal_body) = after_macro.trim_start().strip_prefix('"') else { continue };
        let mut literal = String::new();
        let mut characters = literal_body.chars();
        while let Some(character) = characters.next() {
            match character {
                '"' => break,
                '\\' => match characters.next() {
                    Some('n') => literal.push('\n'),
                    Some('t') => literal.push('\t'),
                    Some(escaped) => literal.push(escaped),
                    None => break,
                },
                other => literal.push(other),
            }
        }
        literals.push(literal);
    }
    literals
}

fn rust_sources(directory: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}
