"""Turns JOSM's tag checker rules (resources/data/validator/deprecated.mapcss) into crates/osm/src/tag_checks.rs.

Keeps the rules whose selectors are plain tag tests on node, way, relation, area or * (with :closed), and their
message, alternatives and fixes (fixAdd, fixRemove, fixChangeKey). Regular expressions, eval(), parent and child
selectors and other pseudo-classes are left out.

Usage: python tools/import_josm_validator.py <deprecated.mapcss>
"""
import re
import sys
from pathlib import Path

OUTPUT_PATH = Path(__file__).resolve().parent.parent / "crates/osm/src/tag_checks.rs"
# condition ops, mirrored in tag_checks.rs (Cond)
EQ, HAS, NOT, NE, TRUE, FALSE = range(6)
# object kinds a rule applies to, as bits: node 1, way 2, relation 4; area = closed ways and relations
KINDS = {"*": 7, "node": 1, "way": 2, "relation": 4, "area": 6}
SEVERITIES = {"throwError": 0, "throwWarning": 1, "throwOther": 2}

CONDITION = re.compile(r'\[\s*(!)?\s*("[^"]*"|[\w:.\-]+)\s*(?:(!=|=)\s*("[^"]*"|[^\]\s?]+))?\s*(\?!|\?)?\s*\]')
SELECTOR = re.compile(r'^(\*|node|way|relation|area)((?:\[[^\]]*\])*)((?::closed)?)$')
TR_CALL = re.compile(r'^tr\(\s*"((?:[^"\\]|\\.)*)"\s*((?:,\s*"[^"]*"\s*)*)\)$')


def unquote(text):
    text = text.strip()
    return text[1:-1] if len(text) >= 2 and text[0] == text[-1] == '"' else text


def parse_condition(match):
    negated, key, op, value, question = match.groups()
    key = unquote(key)
    if question:
        if op or (negated and question == "?!"):
            return None
        return (FALSE if (question == "?!") != bool(negated) else TRUE, key, "")
    if op is None:
        return (NOT if negated else HAS, key, "")
    if negated:
        return None
    value = unquote(value)
    if value == "*" or any(character in value for character in "/{}"):
        return None
    return (EQ if op == "=" else NE, key, value)


def parse_selector(text):
    """(kinds, closed, conditions) or None when the selector is not plain tag tests."""
    text = re.sub(r"\s+", "", text)
    match = SELECTOR.match(text)
    if not match:
        return None
    kind, conditions_text, closed = match.groups()
    conditions = []
    position = 0
    for condition in CONDITION.finditer(conditions_text):
        if condition.start() != position:
            return None
        parsed = parse_condition(condition)
        if parsed is None:
            return None
        conditions.append(parsed)
        position = condition.end()
    if position != len(conditions_text) or not conditions:
        return None
    return KINDS[kind], kind == "area" or bool(closed), conditions


def parse_message(text):
    """(template, arguments) of a tr(...) call, or None."""
    match = TR_CALL.match(text.strip())
    if not match:
        return None
    template, arguments_text = match.groups()
    arguments = re.findall(r'"([^"]*)"', arguments_text)
    # Java MessageFormat writes a quote as ''
    return template.replace("''", "'"), arguments


def properties(block):
    """(name, value) pairs of a rule's declarations, values unquoted."""
    pairs = []
    for declaration in re.split(r";\s*(?=[\w-]+\s*:|$)", block):
        declaration = declaration.strip()
        if ":" not in declaration:
            continue
        name, value = declaration.split(":", 1)
        pairs.append((name.strip(), value.strip()))
    return pairs


def rust_string(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def main():
    source = Path(sys.argv[1]).read_text(encoding="utf-8")
    source = re.sub(r"/\*.*?\*/", "", source, flags=re.S)
    rules = []
    skipped = 0
    # a block ends with a line holding only "}": messages contain braces ("{0}")
    for selectors_text, block in re.findall(r"([^{}]+?)\{(.*?)\n\s*\}", source, flags=re.S):
        pairs = properties(block)
        throws = [(SEVERITIES[name], value) for name, value in pairs if name in SEVERITIES]
        if not throws:
            continue
        severity, message_text = throws[0]
        message = parse_message(message_text) if message_text.startswith("tr(") else (unquote(message_text), [])
        unsupported_fix = any(name.startswith("fix") and (name not in ("fixAdd", "fixRemove", "fixChangeKey") or "(" in value) for name, value in pairs)
        if message is None or unsupported_fix:
            skipped += 1
            continue
        alternatives = [unquote(value) for name, value in pairs if name == "suggestAlternative"]
        fix_add, fix_remove, fix_change_key = [], [], []
        for name, value in pairs:
            value = unquote(value)
            if name == "fixAdd" and "=" in value:
                fix_add.append(tuple(part.strip() for part in value.split("=", 1)))
            elif name == "fixRemove":
                fix_remove.append(value.strip())
            elif name == "fixChangeKey" and "=>" in value:
                fix_change_key.append(tuple(part.strip() for part in value.split("=>", 1)))
        for selector_text in selectors_text.split(","):
            selector_text = selector_text.strip()
            if not selector_text:
                continue
            selector = parse_selector(selector_text)
            if selector is None:
                skipped += 1
                continue
            rules.append((selector, severity, message, alternatives, fix_add, fix_remove, fix_change_key))
    lines = [
        "// Generated by tools/import_josm_validator.py from JOSM's deprecated.mapcss (GPL-2.0-or-later, JOSM contributors). Do not edit.",
        "use crate::tag_checker::{Cond, TagCheck};",
        "",
        "#[rustfmt::skip]",
        "pub static TAG_CHECKS: &[TagCheck] = &[",
    ]
    for (kinds, closed, conditions), severity, (template, arguments), alternatives, fix_add, fix_remove, fix_change_key in rules:
        conds = ", ".join(f"Cond({op}, {rust_string(key)}, {rust_string(value)})" for op, key, value in conditions)
        lines.append(
            f"    TagCheck {{ kinds: {kinds}, closed: {str(closed).lower()}, conds: &[{conds}], severity: {severity}, "
            f"message: {rust_string(template)}, args: &[{', '.join(map(rust_string, arguments))}], "
            f"alternatives: &[{', '.join(map(rust_string, alternatives))}], "
            f"fix_add: &[{', '.join(f'({rust_string(k)}, {rust_string(v)})' for k, v in fix_add)}], "
            f"fix_remove: &[{', '.join(map(rust_string, fix_remove))}], "
            f"fix_change_key: &[{', '.join(f'({rust_string(a)}, {rust_string(b)})' for a, b in fix_change_key)}] }},"
        )
    lines.append("];")
    OUTPUT_PATH.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"{len(rules)} rules written to {OUTPUT_PATH}, {skipped} selectors or rules skipped")


if __name__ == "__main__":
    main()
