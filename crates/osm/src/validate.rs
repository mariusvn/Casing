//! Data checks, before upload and on demand (PLAN 1.6): duplicate nodes, untagged ways and lonely nodes, areas
//! that do not close, self-intersecting ways, buildings that cross each other or a road, road ends that stop
//! just short of another road; ways of different kinds crossing without a junction, bridge or culvert; nodes
//! very close together; JOSM's tag checker rules (`tag_checker`), suspicious tags and 3D tags (parts outside their
//! building, roof tags without roof:shape, heights). Distances are real metres (Mercator metres divided by
//! `mercator_scale_factor`).

use crate::*;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum Severity {
    Error,
    Warning,
}

/// What was found; also the group title in the results panel.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum IssueCode {
    UnclosedArea,
    DuplicateNodes,
    SelfIntersection,
    CrossingBuildings,
    HighwayThroughBuilding,
    UnconnectedEnd,
    UntaggedWay,
    LonelyNode,
    WrongTag,
    DeprecatedTag,
    TagSuggestion,
    SuspiciousTag,
    VeryCloseNodes,
    CrossingHighways,
    CrossingHighwayRailway,
    CrossingHighwayWaterway,
    CrossingRailwayWaterway,
    PartOutsideBuilding,
    RoofWithoutShape,
    WrongHeight,
}

impl IssueCode {
    pub fn title(self) -> &'static str {
        match self {
            IssueCode::UnclosedArea => i18n::tr!("Unclosed area"),
            IssueCode::DuplicateNodes => i18n::tr!("Duplicated nodes"),
            IssueCode::SelfIntersection => i18n::tr!("Self-intersecting way"),
            IssueCode::CrossingBuildings => i18n::tr!("Crossing buildings"),
            IssueCode::HighwayThroughBuilding => i18n::tr!("Crossing building/highway"),
            IssueCode::UnconnectedEnd => i18n::tr!("Way end node near other highway"),
            IssueCode::UntaggedWay => i18n::tr!("Untagged way"),
            IssueCode::LonelyNode => i18n::tr!("Untagged and unconnected node"),
            IssueCode::WrongTag => i18n::tr!("Wrong tags"),
            IssueCode::DeprecatedTag => i18n::tr!("Deprecated tags"),
            IssueCode::TagSuggestion => i18n::tr!("Tag suggestions"),
            IssueCode::SuspiciousTag => i18n::tr!("Suspicious tag"),
            IssueCode::VeryCloseNodes => i18n::tr!("Very close nodes"),
            IssueCode::CrossingHighways => i18n::tr!("Crossing highways"),
            IssueCode::CrossingHighwayRailway => i18n::tr!("Crossing highway/railway"),
            IssueCode::CrossingHighwayWaterway => i18n::tr!("Crossing waterway/highway"),
            IssueCode::CrossingRailwayWaterway => i18n::tr!("Crossing waterway/railway"),
            IssueCode::PartOutsideBuilding => i18n::tr!("Building part outside its building"),
            IssueCode::RoofWithoutShape => i18n::tr!("Roof tags without roof:shape"),
            IssueCode::WrongHeight => i18n::tr!("Wrong height"),
        }
    }

    pub fn severity(self) -> Severity {
        match self {
            IssueCode::UnclosedArea | IssueCode::DuplicateNodes | IssueCode::WrongTag => Severity::Error,
            _ => Severity::Warning,
        }
    }
}

/// A one-click correction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fix {
    /// Merge the issue's nodes into one (ops::merge_nodes).
    MergeNodes,
    /// Delete the issue's objects (ops::delete).
    Delete,
    /// Apply the tag checker rule with this index in `tag_checker::TAG_CHECKS` to the issue's object.
    TagCheck(usize),
    /// Trim the spaces around the object's keys and values.
    TrimTags,
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub code: IssueCode,
    pub message: String,
    pub prims: Vec<Primitive>,
    pub fix: Option<Fix>,
}

impl Issue {
    pub fn severity(&self) -> Severity {
        self.code.severity()
    }

    /// Stable name of the issue for the ignore list: its kind and its objects' ids, not their indices.
    pub fn ignore_key(&self, dataset: &DataSet) -> String {
        let objects: Vec<String> = self.prims.iter().map(|&prim| format!("{}{}", &prim.kind().name()[..1], dataset.meta(prim).id)).collect();
        format!("{:?}:{}:{}", self.code, self.message, objects.join(","))
    }
}

/// Nodes of the same way closer than this (real metres), but not duplicates: probably a slip of the mouse.
pub const VERY_CLOSE_M: f64 = 0.2;

fn object_label(dataset: &DataSet, prim: Primitive) -> String {
    let id = dataset.meta(prim).id;
    match prim {
        Primitive::Node(_) => i18n::tr!("node {id}", id = id),
        Primitive::Way(_) => i18n::tr!("way {id}", id = id),
        Primitive::Relation(_) => i18n::tr!("relation {id}", id = id),
    }
}

/// End of a road this close (real metres) to another road, unconnected: probably meant to join it.
pub const UNCONNECTED_M: f64 = 3.0;
/// Nodes closer than this (real metres) are duplicates.
pub const DUPLICATE_M: f64 = 0.01;

/// What an upload sends that can be checked: created and modified objects, the ways of moved nodes and the
/// nodes of changed ways.
pub fn changed_scope(dataset: &DataSet) -> AHashSet<Primitive> {
    let mut scope = AHashSet::new();
    let is_changed = |meta: &Meta| !meta.deleted && (meta.modified || meta.id < 0);
    for (node_index, node) in dataset.nodes.iter().enumerate() {
        if is_changed(&node.meta) {
            scope.insert(Primitive::Node(node_index as u32));
            for way_index in dataset.parent_ways(node_index as u32) {
                scope.insert(Primitive::Way(way_index));
            }
        }
    }
    for (way_index, way) in dataset.ways.iter().enumerate() {
        if is_changed(&way.meta) {
            scope.insert(Primitive::Way(way_index as u32));
            // its nodes go with it: a duplicate node on a changed way is sent too
            scope.extend(way.nodes.iter().map(|&node| Primitive::Node(node)));
        }
    }
    for (relation_index, relation) in dataset.relations.iter().enumerate() {
        if is_changed(&relation.meta) {
            scope.insert(Primitive::Relation(relation_index as u32));
        }
    }
    scope
}

/// Runs every check. With `only`, checks the objects in it (and reports what they are involved in).
pub fn validate(dataset: &DataSet, only: Option<&AHashSet<Primitive>>) -> Vec<Issue> {
    let in_scope = |prim: Primitive| dataset.is_live(prim) && only.is_none_or(|scope| scope.contains(&prim));
    let ways: Vec<u32> = (0..dataset.ways.len() as u32).filter(|&way_index| in_scope(Primitive::Way(way_index))).collect();
    let nodes: Vec<u32> = (0..dataset.nodes.len() as u32).filter(|&node_index| in_scope(Primitive::Node(node_index))).collect();
    // ways that belong to a relation (multipolygon parts are not unclosed areas, members are not "untagged")
    let mut relation_member_way_ids: AHashSet<i64> = AHashSet::new();
    for relation in dataset.relations.iter().filter(|relation| !relation.meta.deleted) {
        relation_member_way_ids.extend(relation.members.iter().filter(|member| member.kind == Kind::Way).map(|member| member.id));
    }
    let mut issues = Vec::new();
    find_duplicate_nodes(dataset, &nodes, &mut issues);
    for &node_index in &nodes {
        let node = &dataset.nodes[node_index as usize];
        if meaningful_tag_count(dataset, &node.tags) == 0 && dataset.node_use(node_index) == 0 && dataset.parent_relations(Primitive::Node(node_index)).is_empty() {
            issues.push(Issue {
                code: IssueCode::LonelyNode,
                message: i18n::tr!("node {id}", id = node.meta.id),
                prims: vec![Primitive::Node(node_index)],
                fix: Some(Fix::Delete),
            });
        }
    }
    for &way_index in &ways {
        let way = &dataset.ways[way_index as usize];
        let id = way.meta.id;
        let prim = Primitive::Way(way_index);
        if meaningful_tag_count(dataset, &way.tags) == 0 && !relation_member_way_ids.contains(&id) {
            issues.push(Issue { code: IssueCode::UntaggedWay, message: i18n::tr!("way {id}", id = id), prims: vec![prim], fix: None });
        }
        if !way.is_closed() && is_area(dataset, prim) && !relation_member_way_ids.contains(&id) {
            let message = i18n::tr!("way {id} ({label})", id = id, label = short_label(dataset, prim));
            issues.push(Issue { code: IssueCode::UnclosedArea, message, prims: vec![prim], fix: None });
        }
        if let Some(crossing_at) = self_crossing(dataset, way_index) {
            let message = i18n::tr!("way {id} ({label})", id = id, label = short_label(dataset, prim));
            issues.push(Issue { code: IssueCode::SelfIntersection, message, prims: vec![prim, crossing_at], fix: None });
        }
    }
    find_crossing_ways(dataset, &ways, &mut issues);
    find_unconnected_road_ends(dataset, &ways, &mut issues);
    find_very_close_nodes(dataset, &ways, &mut issues);
    let relations = (0..dataset.relations.len() as u32).map(Primitive::Relation).filter(|&prim| in_scope(prim));
    for prim in nodes.iter().map(|&i| Primitive::Node(i)).chain(ways.iter().map(|&i| Primitive::Way(i))).chain(relations) {
        if dataset.tags(prim).is_empty() {
            continue;
        }
        check_tags(dataset, prim, &mut issues);
        check_3d_tags(dataset, prim, &mut issues);
    }
    issues.sort_by(|a, b| (a.severity(), a.code).cmp(&(b.severity(), b.code)));
    issues
}

/// JOSM's tag checker rules and suspicious keys or values.
fn check_tags(dataset: &DataSet, prim: Primitive, issues: &mut Vec<Issue>) {
    for rule_index in crate::tag_checker::failed_checks(dataset, prim) {
        let check = &crate::tag_checker::TAG_CHECKS[rule_index];
        let code = match check.severity {
            0 => IssueCode::WrongTag,
            1 => IssueCode::DeprecatedTag,
            _ => IssueCode::TagSuggestion,
        };
        let message = format!("{}: {}", object_label(dataset, prim), crate::tag_checker::message(dataset, prim, rule_index));
        issues.push(Issue { code, message, prims: vec![prim], fix: check.has_fix().then_some(Fix::TagCheck(rule_index)) });
    }
    for (key, value) in dataset.tag_pairs(prim) {
        let problem = if key.trim() != key || value.trim() != value {
            Some((i18n::tr!("{object}: spaces around “{key}={value}”", object = object_label(dataset, prim), key = key.trim(), value = value.trim()), Some(Fix::TrimTags)))
        } else if key.contains(char::is_whitespace) {
            Some((i18n::tr!("{object}: key “{key}” contains a space", object = object_label(dataset, prim), key = key), None))
        } else if value.is_empty() {
            Some((i18n::tr!("{object}: “{key}” has an empty value", object = object_label(dataset, prim), key = key), None))
        } else {
            None
        };
        if let Some((message, fix)) = problem {
            issues.push(Issue { code: IssueCode::SuspiciousTag, message, prims: vec![prim], fix });
        }
    }
}

/// "12", "12.5", "12 m" in metres; None when it is not a number.
fn metres(value: &str) -> Option<f64> {
    value.trim().trim_end_matches('m').trim().parse().ok()
}

/// 3D tags (Simple 3D Buildings): roof tags without a shape, heights that are not numbers or below min_height,
/// building parts outside their building.
fn check_3d_tags(dataset: &DataSet, prim: Primitive, issues: &mut Vec<Issue>) {
    let is_building = dataset.tag(prim, "building").is_some_and(|value| value != "no");
    let is_part = dataset.tag(prim, "building:part").is_some_and(|value| value != "no");
    if !is_building && !is_part {
        return;
    }
    let label = object_label(dataset, prim);
    let has_roof_tags = dataset.tag_pairs(prim).iter().any(|(key, _)| key.starts_with("roof:") && key != "roof:shape" && key != "roof:colour" && key != "roof:material");
    if has_roof_tags && dataset.tag(prim, "roof:shape").is_none() {
        issues.push(Issue { code: IssueCode::RoofWithoutShape, message: label.clone(), prims: vec![prim], fix: None });
    }
    for key in ["height", "min_height", "roof:height"] {
        if let Some(value) = dataset.tag(prim, key).filter(|value| metres(value).is_none()) {
            issues.push(Issue { code: IssueCode::WrongHeight, message: i18n::tr!("{object}: {key}={value} is not a number of metres", object = label, key = key, value = value), prims: vec![prim], fix: None });
        }
    }
    if let (Some(height), Some(min_height)) = (dataset.tag(prim, "height").and_then(metres), dataset.tag(prim, "min_height").and_then(metres)) {
        if height <= min_height {
            issues.push(Issue { code: IssueCode::WrongHeight, message: i18n::tr!("{object}: height is not above min_height", object = label), prims: vec![prim], fix: None });
        }
    }
    if let (true, Primitive::Way(way_index)) = (is_part && !is_building, prim) {
        if dataset.ways[way_index as usize].is_closed() && !inside_some_building(dataset, way_index) {
            issues.push(Issue { code: IssueCode::PartOutsideBuilding, message: label, prims: vec![prim], fix: None });
        }
    }
}

/// Point in a closed way's polygon (even-odd), or within 0.2 m of its outline.
fn inside_outline(dataset: &DataSet, outline: u32, point: [f64; 2]) -> bool {
    let nodes = &dataset.ways[outline as usize].nodes;
    let position = |node: u32| dataset.nodes[node as usize].pos;
    let tolerance = 0.2 * mercator_scale_factor(point);
    let mut inside = false;
    for segment in nodes.windows(2) {
        let (a, b) = (position(segment[0]), position(segment[1]));
        if distance_to_segment(point, a, b).0 <= tolerance {
            return true;
        }
        if (a[1] > point[1]) != (b[1] > point[1]) && point[0] < a[0] + (point[1] - a[1]) / (b[1] - a[1]) * (b[0] - a[0]) {
            inside = !inside;
        }
    }
    inside
}

/// A building part lies within a building: an outline tagged building, or an outer way of a building relation.
fn inside_some_building(dataset: &DataSet, part: u32) -> bool {
    let Some(bbox) = dataset.way_bbox(part) else { return true };
    let is_outline = |way: u32| {
        let prim = Primitive::Way(way);
        dataset.ways[way as usize].is_closed()
            && (dataset.tag(prim, "building").is_some_and(|value| value != "no")
                || dataset.parent_relations(prim).iter().any(|&relation| dataset.tag(Primitive::Relation(relation), "building").is_some_and(|value| value != "no")))
    };
    let part_nodes = &dataset.ways[part as usize].nodes;
    dataset
        .query(bbox)
        .filter_map(|prim| if let Primitive::Way(other) = prim { Some(other) } else { None })
        .filter(|&other| other != part && dataset.is_live(Primitive::Way(other)) && is_outline(other))
        .any(|outline| part_nodes.iter().all(|&node| inside_outline(dataset, outline, dataset.nodes[node as usize].pos)))
}

/// Consecutive nodes of a way closer than `VERY_CLOSE_M` but further apart than duplicates.
fn find_very_close_nodes(dataset: &DataSet, ways: &[u32], issues: &mut Vec<Issue>) {
    for &way_index in ways {
        for segment in dataset.ways[way_index as usize].nodes.windows(2) {
            let distance = distance_metres(dataset.nodes[segment[0] as usize].pos, dataset.nodes[segment[1] as usize].pos);
            if distance > DUPLICATE_M && distance < VERY_CLOSE_M {
                let ids = format!("{}, {}", dataset.nodes[segment[0] as usize].meta.id, dataset.nodes[segment[1] as usize].meta.id);
                issues.push(Issue {
                    code: IssueCode::VeryCloseNodes,
                    message: i18n::tr!("nodes {ids}", ids = ids),
                    prims: vec![Primitive::Node(segment[0]), Primitive::Node(segment[1])],
                    fix: Some(Fix::MergeNodes),
                });
            }
        }
    }
}

/// Number of tags that say what an object is (not source, note, created_by…).
fn meaningful_tag_count(dataset: &DataSet, tags: &Tags) -> usize {
    tags.0
        .iter()
        .filter(|&&(key, _)| !matches!(dataset.strings.str(key), "source" | "created_by" | "note" | "fixme" | "FIXME" | "comment"))
        .count()
}

/// Short description: its name, else its main tag.
fn short_label(dataset: &DataSet, prim: Primitive) -> String {
    if let Some(name) = dataset.tag(prim, "name") {
        return name.to_string();
    }
    for key in ["building", "highway", "landuse", "natural", "leisure", "amenity", "waterway", "railway", "barrier"] {
        if let Some(value) = dataset.tag(prim, key) {
            return format!("{key}={value}");
        }
    }
    i18n::tr!("unnamed").into()
}

/// Tags that describe a surface, so the way must be closed.
pub fn is_area(dataset: &DataSet, p: Primitive) -> bool {
    let tag = |key| dataset.tag(p, key);
    if tag("area") == Some("no") {
        return false;
    }
    tag("area") == Some("yes")
        || tag("building").is_some_and(|value| value != "no")
        || tag("building:part").is_some_and(|value| value != "no")
        || tag("landuse").is_some()
        || matches!(tag("natural"), Some("water" | "wood" | "scrub" | "heath" | "grassland" | "wetland" | "sand" | "beach" | "bare_rock" | "scree" | "glacier" | "mud" | "shingle"))
        || matches!(tag("leisure"), Some("park" | "pitch" | "garden" | "playground" | "sports_centre" | "stadium" | "swimming_pool" | "golf_course" | "nature_reserve"))
        || matches!(tag("amenity"), Some("parking" | "school" | "university" | "college" | "hospital" | "grave_yard"))
}

/// Real metres between two Mercator positions.
fn distance_metres(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1]) / mercator_scale_factor(a)
}

fn find_duplicate_nodes(dataset: &DataSet, nodes: &[u32], issues: &mut Vec<Issue>) {
    let mut already_reported: AHashSet<u32> = AHashSet::new();
    for &node_index in nodes {
        if already_reported.contains(&node_index) {
            continue;
        }
        let position = dataset.nodes[node_index as usize].pos;
        let search_radius = DUPLICATE_M * mercator_scale_factor(position);
        let search_box = [position[0] - search_radius, position[1] - search_radius, position[0] + search_radius, position[1] + search_radius];
        let mut group: Vec<u32> = dataset
            .query(search_box)
            .filter_map(|prim| if let Primitive::Node(other) = prim { Some(other) } else { None })
            .filter(|&other| dataset.is_live(Primitive::Node(other)) && distance_metres(position, dataset.nodes[other as usize].pos) <= DUPLICATE_M)
            .collect();
        // lonely nodes are not in the spatial index: look for them too when the scope has them
        if !group.contains(&node_index) {
            group.push(node_index);
        }
        group.sort_unstable();
        group.dedup();
        if group.len() > 1 {
            already_reported.extend(group.iter().copied());
            let ids: Vec<String> = group.iter().map(|&other| dataset.nodes[other as usize].meta.id.to_string()).collect();
            issues.push(Issue {
                code: IssueCode::DuplicateNodes,
                message: i18n::tr!("nodes {ids}", ids = ids.join(", ")),
                prims: group.into_iter().map(Primitive::Node).collect(),
                fix: Some(Fix::MergeNodes),
            });
        }
    }
}

/// Intersection of segments ab and cd strictly inside both (shared ends do not count).
pub fn segments_cross(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> Option<[f64; 2]> {
    let (ab, cd) = ([b[0] - a[0], b[1] - a[1]], [d[0] - c[0], d[1] - c[1]]);
    let denominator = ab[0] * cd[1] - ab[1] * cd[0];
    if denominator.abs() < 1e-12 {
        return None;
    }
    let (ac_x, ac_y) = (c[0] - a[0], c[1] - a[1]);
    let (t, u) = ((ac_x * cd[1] - ac_y * cd[0]) / denominator, (ac_x * ab[1] - ac_y * ab[0]) / denominator);
    let epsilon = 1e-9;
    (t > epsilon && t < 1.0 - epsilon && u > epsilon && u < 1.0 - epsilon).then(|| [a[0] + ab[0] * t, a[1] + ab[1] * t])
}

/// A way crossing itself: two of its segments cross, or it passes twice through a node (other than closing).
/// Returns the node where it happens, or the first node of the crossing segment.
fn self_crossing(dataset: &DataSet, way_index: u32) -> Option<Primitive> {
    let nodes = &dataset.ways[way_index as usize].nodes;
    let node_count = nodes.len();
    // shortcut: ways over 4000 nodes are skipped, the pairwise segment test is quadratic
    if node_count < 4 || node_count > 4000 {
        return None;
    }
    let without_closing = if dataset.ways[way_index as usize].is_closed() { &nodes[..node_count - 1] } else { &nodes[..] };
    let mut seen = AHashSet::new();
    for &node in without_closing {
        if !seen.insert(node) {
            return Some(Primitive::Node(node));
        }
    }
    let position = |i: usize| dataset.nodes[nodes[i] as usize].pos;
    for i in 0..node_count - 1 {
        for j in i + 2..node_count - 1 {
            if segments_cross(position(i), position(i + 1), position(j), position(j + 1)).is_some() {
                return Some(Primitive::Node(nodes[i]));
            }
        }
    }
    None
}

fn layer_of(dataset: &DataSet, prim: Primitive) -> i32 {
    dataset.tag(prim, "layer").and_then(|value| value.trim().parse().ok()).unwrap_or(0)
}

/// Some segment of way a crosses some segment of way b.
fn ways_cross(dataset: &DataSet, a: u32, b: u32) -> bool {
    let position = |node: u32| dataset.nodes[node as usize].pos;
    let (nodes_a, nodes_b) = (&dataset.ways[a as usize].nodes, &dataset.ways[b as usize].nodes);
    for segment_a in nodes_a.windows(2) {
        for segment_b in nodes_b.windows(2) {
            if segments_cross(position(segment_a[0]), position(segment_a[1]), position(segment_b[0]), position(segment_b[1])).is_some() {
                return true;
            }
        }
    }
    false
}

fn is_building(dataset: &DataSet, way_index: u32) -> bool {
    dataset.tag(Primitive::Way(way_index), "building").is_some_and(|value| value != "no")
}

/// A road that may cross a building: on the ground, not in a tunnel, not covered, not indoors.
fn is_open_road(dataset: &DataSet, way_index: u32) -> bool {
    let prim = Primitive::Way(way_index);
    dataset.tag(prim, "highway").is_some()
        && dataset.tag(prim, "tunnel").is_none_or(|value| value == "no")
        && dataset.tag(prim, "covered").is_none_or(|value| value == "no")
        && dataset.tag(prim, "indoor").is_none_or(|value| value == "no")
        && dataset.tag(prim, "area") != Some("yes")
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CrossingKind {
    Building,
    Road,
    Railway,
    Waterway,
}

/// What a way is for the crossing checks; None: it may cross anything.
fn crossing_kind(dataset: &DataSet, way_index: u32) -> Option<CrossingKind> {
    let prim = Primitive::Way(way_index);
    let on_ground = dataset.tag(prim, "tunnel").is_none_or(|value| value == "no") && dataset.tag(prim, "bridge").is_none_or(|value| value == "no");
    if is_building(dataset, way_index) {
        Some(CrossingKind::Building)
    } else if is_open_road(dataset, way_index) {
        Some(CrossingKind::Road)
    } else if on_ground && matches!(dataset.tag(prim, "railway"), Some("rail" | "light_rail" | "tram" | "subway" | "narrow_gauge" | "monorail" | "funicular")) {
        Some(CrossingKind::Railway)
    } else if on_ground && matches!(dataset.tag(prim, "waterway"), Some("river" | "stream" | "canal" | "drain" | "ditch")) {
        Some(CrossingKind::Waterway)
    } else {
        None
    }
}

/// Ways of these kinds crossing on the same layer without a junction, bridge or culvert.
fn find_crossing_ways(dataset: &DataSet, ways: &[u32], issues: &mut Vec<Issue>) {
    let mut reported_pairs: AHashSet<(u32, u32)> = AHashSet::new();
    for &way_index in ways {
        let Some(kind) = crossing_kind(dataset, way_index) else { continue };
        let Some(bbox) = dataset.way_bbox(way_index) else { continue };
        let others: Vec<u32> = dataset
            .query(bbox)
            .filter_map(|prim| if let Primitive::Way(other) = prim { Some(other) } else { None })
            .filter(|&other| other != way_index && dataset.is_live(Primitive::Way(other)))
            .collect();
        for other in others {
            let pair = (way_index.min(other), way_index.max(other));
            if reported_pairs.contains(&pair) || layer_of(dataset, Primitive::Way(way_index)) != layer_of(dataset, Primitive::Way(other)) {
                continue;
            }
            let Some(other_kind) = crossing_kind(dataset, other) else { continue };
            let code = match (kind.min(other_kind), kind.max(other_kind)) {
                (CrossingKind::Building, CrossingKind::Building) => IssueCode::CrossingBuildings,
                (CrossingKind::Building, CrossingKind::Road) => IssueCode::HighwayThroughBuilding,
                (CrossingKind::Road, CrossingKind::Road) => IssueCode::CrossingHighways,
                (CrossingKind::Road, CrossingKind::Railway) => IssueCode::CrossingHighwayRailway,
                (CrossingKind::Road, CrossingKind::Waterway) => IssueCode::CrossingHighwayWaterway,
                (CrossingKind::Railway, CrossingKind::Waterway) => IssueCode::CrossingRailwayWaterway,
                _ => continue,
            };
            if ways_cross(dataset, way_index, other) {
                reported_pairs.insert(pair);
                let (first_id, second_id) = (dataset.ways[way_index as usize].meta.id, dataset.ways[other as usize].meta.id);
                issues.push(Issue {
                    code,
                    message: i18n::tr!("ways {first} and {second}", first = first_id, second = second_id),
                    prims: vec![Primitive::Way(way_index), Primitive::Way(other)],
                    fix: None,
                });
            }
        }
    }
}

/// Free road ends within `UNCONNECTED_M` of another road they do not join.
fn find_unconnected_road_ends(dataset: &DataSet, ways: &[u32], issues: &mut Vec<Issue>) {
    for &way_index in ways {
        let way = &dataset.ways[way_index as usize];
        if way.is_closed() || !is_open_road(dataset, way_index) || way.nodes.len() < 2 {
            continue;
        }
        for &end_node in [way.nodes[0], *way.nodes.last().unwrap()].iter() {
            let end = Primitive::Node(end_node);
            let intentionally_free = dataset.tag(end, "noexit") == Some("yes") || dataset.tag(end, "entrance").is_some() || dataset.tag(end, "barrier").is_some();
            if dataset.node_use(end_node) > 1 || intentionally_free {
                continue;
            }
            let end_position = dataset.nodes[end_node as usize].pos;
            let search_radius = UNCONNECTED_M * mercator_scale_factor(end_position);
            let search_box = [
                end_position[0] - search_radius,
                end_position[1] - search_radius,
                end_position[0] + search_radius,
                end_position[1] + search_radius,
            ];
            let nearby_road = dataset.query(search_box).filter_map(|prim| if let Primitive::Way(other) = prim { Some(other) } else { None }).find(|&other| {
                other != way_index
                    && dataset.is_live(Primitive::Way(other))
                    && dataset.tag(Primitive::Way(other), "highway").is_some()
                    && !dataset.ways[other as usize].nodes.contains(&end_node)
                    && dataset.ways[other as usize].nodes.windows(2).any(|segment| {
                        let (distance, _) = distance_to_segment(end_position, dataset.nodes[segment[0] as usize].pos, dataset.nodes[segment[1] as usize].pos);
                        distance / mercator_scale_factor(end_position) <= UNCONNECTED_M
                    })
            });
            if let Some(other) = nearby_road {
                let message = i18n::tr!(
                    "way {way}, less than {distance} m from way {other}",
                    way = way.meta.id,
                    distance = UNCONNECTED_M,
                    other = dataset.ways[other as usize].meta.id
                );
                issues.push(Issue { code: IssueCode::UnconnectedEnd, message, prims: vec![end, Primitive::Way(way_index), Primitive::Way(other)], fix: None });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dataset_from_xml(xml: &str) -> DataSet {
        read_osm(&format!("<osm>{xml}</osm>")).unwrap()
    }
    fn nd(id: i64, lat: f64, lon: f64) -> String {
        format!("<node id='{id}' version='1' lat='{lat}' lon='{lon}'/>")
    }
    fn way(id: i64, node_refs: &[i64], tags: &str) -> String {
        let nd_elements: String = node_refs.iter().map(|node_ref| format!("<nd ref='{node_ref}'/>")).collect();
        format!("<way id='{id}' version='1'>{nd_elements}{tags}</way>")
    }
    fn found_codes(dataset: &DataSet) -> Vec<IssueCode> {
        let mut codes: Vec<IssueCode> = validate(dataset, None).iter().map(|issue| issue.code).collect();
        codes.sort();
        codes.dedup();
        codes
    }

    #[test]
    fn finds_each_problem() {
        let building = "<tag k='building' v='yes'/>";
        let dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}{}{}{}{}{}{}{}{}{}",
            // two overlapping buildings
            nd(1, 0.0, 0.0), nd(2, 0.0, 0.001), nd(3, 0.001, 0.001), nd(4, 0.001, 0.0),
            nd(5, 0.0005, 0.0005), nd(6, 0.0005, 0.0015), nd(7, 0.0015, 0.0015), nd(8, 0.0015, 0.0005),
            way(10, &[1, 2, 3, 4, 1], building), way(11, &[5, 6, 7, 8, 5], building),
            // an unclosed landuse, an untagged way, a lonely node, a duplicate of node 1
            nd(20, 0.01, 0.0), nd(21, 0.01, 0.001), nd(22, 0.011, 0.001),
            way(30, &[20, 21, 22], "<tag k='landuse' v='grass'/>"),
            nd(40, 0.02, 0.0),
            nd(41, 0.0, 0.0)
        ));
        let codes = found_codes(&dataset);
        assert!(codes.contains(&IssueCode::CrossingBuildings), "{codes:?}");
        assert!(codes.contains(&IssueCode::UnclosedArea), "{codes:?}");
        assert!(codes.contains(&IssueCode::LonelyNode), "{codes:?}");
        assert!(codes.contains(&IssueCode::DuplicateNodes), "{codes:?}");
    }

    #[test]
    fn road_end_near_road() {
        let highway = "<tag k='highway' v='residential'/>";
        // a road ending 1 m short of another (1e-5 deg of latitude ≈ 1.1 m)
        let dataset = dataset_from_xml(&format!("{}{}{}{}{}{}", nd(1, 0.0, 0.0), nd(2, 0.0, 0.001), nd(3, 0.00001, 0.0005), nd(4, 0.001, 0.0005), way(10, &[1, 2], highway), way(11, &[3, 4], highway)));
        assert!(found_codes(&dataset).contains(&IssueCode::UnconnectedEnd));
        // a self-crossing road (a bow tie)
        let dataset = dataset_from_xml(&format!("{}{}{}{}{}", nd(1, 0.0, 0.0), nd(2, 0.001, 0.001), nd(3, 0.0, 0.001), nd(4, 0.001, 0.0), way(10, &[1, 2, 3, 4], highway)));
        assert!(found_codes(&dataset).contains(&IssueCode::SelfIntersection));
    }

    #[test]
    fn finds_crossings_tags_and_3d_problems() {
        let highway = "<tag k='highway' v='residential'/>";
        let river = "<tag k='waterway' v='river'/>";
        let dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}{}{}",
            nd(1, 0.0, 0.0), nd(2, 0.0, 0.002), nd(3, -0.001, 0.001), nd(4, 0.001, 0.001), nd(5, 0.001, 0.0015),
            way(10, &[1, 2], highway), way(11, &[3, 4], highway), way(12, &[3, 5], river),
            "<node id='6' version='1' lat='1' lon='1'><tag k='highway' v='ford'/><tag k='name ' v='x'/></node>"
        ));
        let codes = found_codes(&dataset);
        for code in [IssueCode::CrossingHighways, IssueCode::CrossingHighwayWaterway, IssueCode::SuspiciousTag] {
            assert!(codes.contains(&code), "{code:?} not in {codes:?}");
        }
        // highway=ford on a node: one of JOSM's rules
        assert_eq!(codes.contains(&IssueCode::DeprecatedTag), cfg!(feature = "josm-rules"), "{codes:?}");
        let part = "<tag k='building:part' v='yes'/><tag k='height' v='5'/><tag k='min_height' v='6'/><tag k='roof:height' v='2'/>";
        let dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}{}{}{}",
            nd(1, 0.0, 0.0), nd(2, 0.0, 0.001), nd(3, 0.001, 0.001), nd(4, 0.001, 0.0),
            nd(5, 0.002, 0.002), nd(6, 0.002, 0.003), nd(7, 0.003, 0.003),
            way(10, &[1, 2, 3, 4, 1], "<tag k='building' v='yes'/>"), way(11, &[5, 6, 7, 5], part), way(12, &[1, 2, 3, 1], part)
        ));
        let issues = validate(&dataset, None);
        let outside: Vec<i64> = issues.iter().filter(|issue| issue.code == IssueCode::PartOutsideBuilding).map(|issue| dataset.meta(issue.prims[0]).id).collect();
        assert_eq!(outside, vec![11]);
        let codes = found_codes(&dataset);
        assert!(codes.contains(&IssueCode::RoofWithoutShape) && codes.contains(&IssueCode::WrongHeight), "{codes:?}");
    }

    #[test]
    fn scope_limits_to_changes() {
        let dataset = dataset_from_xml(&format!("{}{}", nd(1, 0.0, 0.0), nd(2, 0.01, 0.0)));
        assert_eq!(validate(&dataset, None).len(), 2);
        assert!(validate(&dataset, Some(&changed_scope(&dataset))).is_empty());
    }
}
