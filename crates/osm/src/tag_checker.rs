//! JOSM's tag checker rules (deprecated and wrong tags), read from the table generated out of its MapCSS
//! (`tag_checks.rs`, tools/import_josm_validator.py), with their messages and one-click fixes. The table is under the
//! GPL: without the `josm-rules` feature it is empty and no rule fails.

use crate::*;
use std::sync::OnceLock;

/// A tag test: op (see the importer: EQ, HAS, NOT, NE, TRUE, FALSE), key, value.
pub struct Cond(pub u8, pub &'static str, pub &'static str);

const EQ: u8 = 0;
const HAS: u8 = 1;
const NOT: u8 = 2;
const NE: u8 = 3;
const TRUE: u8 = 4;
const FALSE: u8 = 5;

pub struct TagCheck {
    /// Bits: node 1, way 2, relation 4.
    pub kinds: u8,
    /// Ways must be closed, relations multipolygons (MapCSS `area` and `:closed`).
    pub closed: bool,
    pub conds: &'static [Cond],
    /// 0 error, 1 warning, 2 other.
    pub severity: u8,
    /// English message with `{0}`, `{1}` placeholders filled from `args`.
    pub message: &'static str,
    /// `{0.tag}`, `{1.key}`, `{0.value}` or plain text.
    pub args: &'static [&'static str],
    pub alternatives: &'static [&'static str],
    pub fix_add: &'static [(&'static str, &'static str)],
    pub fix_remove: &'static [&'static str],
    pub fix_change_key: &'static [(&'static str, &'static str)],
}

#[cfg(feature = "josm-rules")]
pub use crate::tag_checks::TAG_CHECKS;
#[cfg(not(feature = "josm-rules"))]
pub static TAG_CHECKS: &[TagCheck] = &[];

impl TagCheck {
    pub fn has_fix(&self) -> bool {
        !self.fix_add.is_empty() || !self.fix_remove.is_empty() || !self.fix_change_key.is_empty()
    }
}

fn is_true(value: &str) -> bool {
    matches!(value, "yes" | "true" | "1")
}

fn is_false(value: &str) -> bool {
    matches!(value, "no" | "false" | "0")
}

fn kind_bit(prim: Primitive) -> u8 {
    match prim {
        Primitive::Node(_) => 1,
        Primitive::Way(_) => 2,
        Primitive::Relation(_) => 4,
    }
}

fn matches(dataset: &DataSet, prim: Primitive, check: &TagCheck) -> bool {
    if check.kinds & kind_bit(prim) == 0 {
        return false;
    }
    if check.closed {
        let closed = match prim {
            Primitive::Node(_) => false,
            Primitive::Way(i) => dataset.ways[i as usize].is_closed(),
            Primitive::Relation(_) => dataset.tag(prim, "type") == Some("multipolygon"),
        };
        if !closed {
            return false;
        }
    }
    check.conds.iter().all(|&Cond(op, key, value)| {
        let actual = dataset.tag(prim, key);
        match op {
            EQ => actual == Some(value),
            HAS => actual.is_some(),
            NOT => actual.is_none(),
            NE => actual != Some(value),
            TRUE => actual.is_some_and(is_true),
            FALSE => actual.is_some_and(is_false),
            _ => false,
        }
    })
}

/// Rule indices by the key their first positive condition tests: an object is only tried against the rules
/// of its own keys.
fn rules_by_key() -> &'static AHashMap<&'static str, Vec<usize>> {
    static INDEX: OnceLock<AHashMap<&'static str, Vec<usize>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut index: AHashMap<&'static str, Vec<usize>> = AHashMap::new();
        for (rule_index, check) in TAG_CHECKS.iter().enumerate() {
            // shortcut: rules with only negative conditions are not run (the imported table has none)
            if let Some(Cond(_, key, _)) = check.conds.iter().find(|cond| matches!(cond.0, EQ | HAS | TRUE | FALSE)) {
                index.entry(key).or_default().push(rule_index);
            }
        }
        index
    })
}

/// Indices in `TAG_CHECKS` of the rules `prim` breaks.
pub fn failed_checks(dataset: &DataSet, prim: Primitive) -> Vec<usize> {
    let index = rules_by_key();
    let mut failed: Vec<usize> = dataset
        .tags(prim)
        .0
        .iter()
        .filter_map(|&(key, _)| index.get(dataset.strings.str(key)))
        .flatten()
        .copied()
        .filter(|&rule_index| matches(dataset, prim, &TAG_CHECKS[rule_index]))
        .collect();
    failed.sort_unstable();
    failed.dedup();
    failed
}

/// `{0.tag}`, `{1.key}`, `{0.value}` replaced by the matched condition's key and the object's value.
fn fill_placeholders(dataset: &DataSet, prim: Primitive, check: &TagCheck, text: &str) -> String {
    let mut result = text.to_string();
    for (i, &Cond(_, key, cond_value)) in check.conds.iter().enumerate() {
        let value = dataset.tag(prim, key).unwrap_or(cond_value);
        result = result.replace(&format!("{{{i}.key}}"), key).replace(&format!("{{{i}.value}}"), value).replace(&format!("{{{i}.tag}}"), &format!("{key}={value}"));
    }
    result
}

/// The rule's message for this object, in the interface language, with its first alternative.
pub fn message(dataset: &DataSet, prim: Primitive, rule_index: usize) -> String {
    let check = &TAG_CHECKS[rule_index];
    let mut text = i18n::translate(check.message).to_string();
    for (i, argument) in check.args.iter().enumerate() {
        text = text.replace(&format!("{{{i}}}"), &fill_placeholders(dataset, prim, check, argument));
    }
    match check.alternatives.first() {
        Some(alternative) => format!("{text} → {}", fill_placeholders(dataset, prim, check, alternative)),
        None => text,
    }
}

/// Applies the rule's fix: keys renamed, removed, then tags added.
pub fn fix(edit: &mut Edit, prim: Primitive, rule_index: usize) {
    let check = &TAG_CHECKS[rule_index];
    let dataset = edit.dataset();
    let mut tags = dataset.tag_pairs(prim);
    let renames: Vec<(String, String)> = check.fix_change_key.iter().map(|(old, new)| (fill_placeholders(dataset, prim, check, old), fill_placeholders(dataset, prim, check, new))).collect();
    let removals: Vec<String> = check.fix_remove.iter().map(|key| fill_placeholders(dataset, prim, check, key)).collect();
    let additions: Vec<(String, String)> = check.fix_add.iter().map(|(key, value)| (fill_placeholders(dataset, prim, check, key), fill_placeholders(dataset, prim, check, value))).collect();
    for (old_key, new_key) in renames {
        let value = tags.iter().find(|tag| tag.0 == old_key).map(|tag| tag.1.clone());
        tags.retain(|tag| tag.0 != old_key && tag.0 != new_key);
        if let Some(value) = value {
            tags.push((new_key, value));
        }
    }
    tags.retain(|tag| !removals.contains(&tag.0));
    for (key, value) in additions {
        tags.retain(|tag| tag.0 != key);
        tags.push((key, value));
    }
    let tags = edit.intern_tags(&tags);
    edit.set_tags(prim, tags);
}

#[cfg(all(test, feature = "josm-rules"))]
mod tests {
    use super::*;

    #[test]
    fn finds_and_fixes_deprecated_tags() {
        let mut dataset = read_osm("<osm><node id='1' version='1' lat='0' lon='0'><tag k='highway' v='ford'/></node></osm>").unwrap();
        let node = Primitive::Node(0);
        let failed = failed_checks(&dataset, node);
        let rule = *failed.iter().find(|&&rule| TAG_CHECKS[rule].has_fix()).expect("highway=ford on a node is deprecated");
        assert_eq!(message(&dataset, node, rule), "highway=ford is deprecated → ford=yes");
        let mut edit = dataset.edit();
        fix(&mut edit, node, rule);
        edit.commit("fix");
        assert_eq!((dataset.tag(node, "highway"), dataset.tag(node, "ford")), (None, Some("yes")));
        assert!(failed_checks(&dataset, node).is_empty());
    }
}
