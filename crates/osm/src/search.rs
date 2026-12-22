//! JOSM search syntax (Ctrl+F), the common part: `highway=residential`, `building=*`, `name:Rue` (value contains),
//! `type:way`, `id:123`, `new`, `modified`, `untagged`, `closed`, bare words (any key or value contains them),
//! `"quoted text"`, `-term` (not), terms side by side (and), `OR` or `|` (or). Case-insensitive except `=` values.

use crate::{DataSet, Kind, Primitive};

#[derive(Debug, PartialEq)]
enum Test {
    /// Key exists (value `*`) or has this exact value.
    KeyValue(String, Option<String>),
    /// The value of the key contains this text.
    KeyContains(String, String),
    Kind(Kind),
    Id(i64),
    New,
    Modified,
    Untagged,
    Closed,
    /// Some key or value contains this text.
    Text(String),
}

#[derive(Debug, PartialEq)]
struct Term {
    negated: bool,
    test: Test,
}

/// Terms joined by "or" of terms joined by "and".
/// shortcut: no parentheses, no regular expressions; add them when someone needs them.
#[derive(Debug)]
pub struct Query(Vec<Vec<Term>>);

/// Words, with double-quoted parts kept together (quotes removed).
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in text.chars() {
        match character {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn parse_test(word: &str) -> Result<Test, String> {
    if let Some((key, value)) = word.split_once('=') {
        return Ok(Test::KeyValue(key.to_string(), (value != "*").then(|| value.to_string())));
    }
    if let Some((key, value)) = word.split_once(':') {
        return Ok(match key.to_lowercase().as_str() {
            "type" => Test::Kind(match value.to_lowercase().as_str() {
                "node" => Kind::Node,
                "way" => Kind::Way,
                "relation" => Kind::Relation,
                _ => return Err(i18n::tr!("unknown type: {kind}", kind = value)),
            }),
            "id" => Test::Id(value.parse().map_err(|_| i18n::tr!("not an id: {id}", id = value))?),
            _ => Test::KeyContains(key.to_string(), value.to_lowercase()),
        });
    }
    Ok(match word.to_lowercase().as_str() {
        "new" => Test::New,
        "modified" => Test::Modified,
        "untagged" => Test::Untagged,
        "closed" => Test::Closed,
        lowercase => Test::Text(lowercase.to_string()),
    })
}

impl Query {
    pub fn parse(text: &str) -> Result<Query, String> {
        let mut alternatives = vec![Vec::new()];
        for word in words(text) {
            if word == "OR" || word == "|" {
                alternatives.push(Vec::new());
                continue;
            }
            let (negated, test_text) = match word.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, word.as_str()),
            };
            alternatives.last_mut().unwrap().push(Term { negated, test: parse_test(test_text)? });
        }
        if alternatives.iter().any(Vec::is_empty) {
            return Err(i18n::tr!("empty search").into());
        }
        Ok(Query(alternatives))
    }

    pub fn matches(&self, dataset: &DataSet, prim: Primitive) -> bool {
        self.0.iter().any(|terms| terms.iter().all(|term| test_matches(&term.test, dataset, prim) != term.negated))
    }

    /// Live objects that match.
    pub fn find(&self, dataset: &DataSet) -> Vec<Primitive> {
        dataset.live_prims().filter(|&prim| self.matches(dataset, prim)).collect()
    }
}

fn test_matches(test: &Test, dataset: &DataSet, prim: Primitive) -> bool {
    let tags = || dataset.tags(prim).0.iter().map(|&(key, value)| (dataset.strings.str(key), dataset.strings.str(value)));
    let meta = dataset.meta(prim);
    match test {
        Test::KeyValue(key, None) => dataset.tag(prim, key).is_some(),
        Test::KeyValue(key, Some(value)) => dataset.tag(prim, key) == Some(value.as_str()),
        Test::KeyContains(key, text) => dataset.tag(prim, key).is_some_and(|value| value.to_lowercase().contains(text)),
        Test::Kind(kind) => prim.kind() == *kind,
        Test::Id(id) => meta.id == *id,
        Test::New => meta.id < 0,
        Test::Modified => meta.modified,
        Test::Untagged => dataset.tags(prim).is_empty(),
        Test::Closed => matches!(prim, Primitive::Way(way) if dataset.ways[way as usize].is_closed()),
        Test::Text(text) => tags().any(|(key, value)| key.to_lowercase().contains(text) || value.to_lowercase().contains(text)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn josm_search_terms() {
        let xml = "<osm><node id='1' version='1' lat='0' lon='0'><tag k='amenity' v='cafe'/><tag k='name' v='Café du Port'/></node>\
                   <node id='2' version='1' lat='0' lon='0.001'/><node id='3' version='1' lat='0.001' lon='0'/>\
                   <way id='10' version='1'><nd ref='1'/><nd ref='2'/><nd ref='3'/><nd ref='1'/><tag k='building' v='yes'/></way></osm>";
        let dataset = crate::read_osm(xml).unwrap();
        let ids = |query: &str| -> Vec<i64> { Query::parse(query).unwrap().find(&dataset).into_iter().map(|prim| dataset.meta(prim).id).collect() };
        assert_eq!(ids("amenity=cafe"), vec![1]);
        assert_eq!(ids("building=*"), vec![10]);
        assert_eq!(ids("name:port"), vec![1]);
        assert_eq!(ids("\"du port\""), vec![1]);
        assert_eq!(ids("type:node untagged"), vec![2, 3]);
        assert_eq!(ids("type:node -untagged"), vec![1]);
        assert_eq!(ids("id:2 OR closed"), vec![2, 10]);
        assert!(Query::parse("type:area").is_err());
        assert!(Query::parse("cafe OR").is_err());
    }
}
