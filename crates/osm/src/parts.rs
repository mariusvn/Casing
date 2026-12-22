//! Structure tools of josm-3d-buildings: turn an outline into a part, split a building into parts between two
//! of its nodes, add a setback storey (a smaller part on top). Same contract as `ops`: work on an open `Edit`,
//! return a user-facing error when the selection does not fit. Positions are Mercator metres.

use crate::*;

/// 3D keys that describe a volume: they go to the parts, the outline keeps what it is (building=*, address…).
const VOLUME_KEYS: &[&str] = &["height", "min_height", "building:levels", "building:min_level", "roof:levels", "building:colour", "building:material"];

fn is_volume_key(key: &str) -> bool {
    VOLUME_KEYS.contains(&key) || key.starts_with("roof:")
}

/// The one selected closed way tagged building or building:part.
fn selected_volume(dataset: &DataSet, selection: &[Primitive]) -> Result<u32, String> {
    let volumes: Vec<u32> = selection
        .iter()
        .filter_map(|&prim| if let Primitive::Way(way) = prim { Some(way) } else { None })
        .filter(|&way| {
            let prim = Primitive::Way(way);
            dataset.ways[way as usize].is_closed() && (dataset.tag(prim, "building").is_some_and(|v| v != "no") || dataset.tag(prim, "building:part").is_some_and(|v| v != "no"))
        })
        .collect();
    match volumes[..] {
        [way] => Ok(way),
        _ => Err(i18n::tr!("Select one closed building or building part").into()),
    }
}

/// The volume tags of `way`, with building:part=yes.
fn part_tags(dataset: &DataSet, way: u32) -> Vec<(String, String)> {
    let mut tags: Vec<(String, String)> = dataset.tag_pairs(Primitive::Way(way)).into_iter().filter(|(key, _)| is_volume_key(key)).collect();
    tags.push(("building:part".into(), "yes".into()));
    tags
}

/// "To parts": a building:part on the outline's nodes takes its roof and appearance; the outline keeps the rest
/// and its height (the whole building's).
pub fn outline_to_part(edit: &mut Edit, selection: &[Primitive]) -> Result<u32, String> {
    let dataset = edit.dataset();
    let outline = selected_volume(dataset, selection)?;
    if dataset.tag(Primitive::Way(outline), "building").is_none_or(|v| v == "no") {
        return Err(i18n::tr!("Select a building outline").into());
    }
    let nodes = dataset.ways[outline as usize].nodes.clone();
    let part_tags = part_tags(dataset, outline);
    let outline_tags: Vec<(String, String)> =
        dataset.tag_pairs(Primitive::Way(outline)).into_iter().filter(|(key, _)| !is_volume_key(key) || key == "height" || key == "building:levels").collect();
    let tags = edit.intern_tags(&part_tags);
    let part = edit.add_way(nodes, tags);
    let tags = edit.intern_tags(&outline_tags);
    edit.set_tags(Primitive::Way(outline), tags);
    Ok(part)
}

/// Splits a building (or part) into two building:parts along the line between two of its nodes; the outline
/// stays as it is. Returns the two parts.
pub fn split_into_parts(edit: &mut Edit, selection: &[Primitive]) -> Result<[u32; 2], String> {
    let dataset = edit.dataset();
    let volume = selected_volume(dataset, selection)?;
    let ring: Vec<u32> = dataset.ways[volume as usize].nodes[..dataset.ways[volume as usize].nodes.len() - 1].to_vec();
    let cut_nodes: Vec<usize> = selection.iter().filter_map(|&prim| if let Primitive::Node(node) = prim { ring.iter().position(|&n| n == node) } else { None }).collect();
    let [a, b] = cut_nodes[..] else { return Err(i18n::tr!("Select the building and two of its nodes to cut between").into()) };
    let (a, b) = (a.min(b), a.max(b));
    if b - a < 2 || ring.len() - (b - a) < 2 {
        return Err(i18n::tr!("The two nodes are next to each other: nothing to cut").into());
    }
    let mut first: Vec<u32> = ring[a..=b].to_vec();
    first.push(ring[a]);
    let mut second: Vec<u32> = ring[b..].iter().chain(&ring[..=a]).copied().collect();
    second.push(ring[b]);
    let tags = part_tags(dataset, volume);
    let is_part = dataset.tag(Primitive::Way(volume), "building:part").is_some_and(|v| v != "no") && dataset.tag(Primitive::Way(volume), "building").is_none();
    let interned = edit.intern_tags(&tags);
    let parts = [edit.add_way(first, interned.clone()), edit.add_way(second, interned)];
    // a part split in two is replaced by its halves; a building outline stays
    if is_part {
        edit.delete(Primitive::Way(volume));
    }
    Ok(parts)
}

/// Height (m) of the top of a volume: height, else levels × 3 m, else 3 m.
fn top_height(dataset: &DataSet, way: u32) -> f64 {
    let prim = Primitive::Way(way);
    let number = |key| dataset.tag(prim, key).and_then(|value: &str| value.trim().trim_end_matches('m').trim().parse::<f64>().ok());
    number("height").or_else(|| number("building:levels").map(|levels| levels * LEVEL_HEIGHT)).unwrap_or(LEVEL_HEIGHT)
}

/// Storey height assumed when only levels are known.
pub const LEVEL_HEIGHT: f64 = 3.0;

/// The ring moved inwards by `inset` (Mercator metres): each side shifted along its inner normal, corners where
/// the shifted sides meet. Closed ring without its repeated last point. None when it folds (inset too large).
pub fn inset_ring(ring: &[[f64; 2]], inset: f64) -> Option<Vec<[f64; 2]>> {
    let count = ring.len();
    if count < 3 {
        return None;
    }
    let signed_area: f64 = (0..count).map(|i| ring[i][0] * ring[(i + 1) % count][1] - ring[(i + 1) % count][0] * ring[i][1]).sum::<f64>() / 2.0;
    // counter-clockwise: the inside is on the left of each side
    let inward = if signed_area > 0.0 { 1.0 } else { -1.0 };
    let shifted_side = |i: usize| {
        let (a, b) = (ring[i], ring[(i + 1) % count]);
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let length = dx.hypot(dy).max(1e-9);
        let normal = [-dy / length * inward * inset, dx / length * inward * inset];
        ([a[0] + normal[0], a[1] + normal[1]], [dx, dy])
    };
    let mut result = Vec::with_capacity(count);
    for i in 0..count {
        let (previous_point, previous_direction) = shifted_side((i + count - 1) % count);
        let (point, direction) = shifted_side(i);
        let cross = previous_direction[0] * direction[1] - previous_direction[1] * direction[0];
        if cross.abs() < 1e-12 {
            result.push(point);
            continue;
        }
        let t = ((point[0] - previous_point[0]) * direction[1] - (point[1] - previous_point[1]) * direction[0]) / cross;
        result.push([previous_point[0] + previous_direction[0] * t, previous_point[1] + previous_direction[1] * t]);
    }
    let new_area: f64 = (0..count).map(|i| result[i][0] * result[(i + 1) % count][1] - result[(i + 1) % count][0] * result[i][1]).sum::<f64>() / 2.0;
    // a ring that turned over or shrank to nothing has folded
    (new_area * signed_area > 0.0 && new_area.abs() < signed_area.abs()).then_some(result)
}

/// A setback storey: a one-level building:part on top of the selected volume, its walls `inset_metres` (real
/// metres) inside. Returns the new part.
pub fn setback_storey(edit: &mut Edit, selection: &[Primitive], inset_metres: f64) -> Result<u32, String> {
    let dataset = edit.dataset();
    let volume = selected_volume(dataset, selection)?;
    let nodes = &dataset.ways[volume as usize].nodes;
    let ring: Vec<[f64; 2]> = nodes[..nodes.len() - 1].iter().map(|&node| dataset.nodes[node as usize].pos).collect();
    let scale = mercator_scale_factor(ring[0]);
    let inset = inset_ring(&ring, inset_metres * scale).ok_or_else(|| i18n::tr!("The building is too small for this setback"))?;
    let base = top_height(dataset, volume);
    let level_below = dataset.tag(Primitive::Way(volume), "building:levels").and_then(|value| value.parse::<u32>().ok());
    let fmt = |metres: f64| format!("{}", (metres * 100.0).round() / 100.0);
    let mut tags = vec![
        ("building:part".to_string(), "yes".to_string()),
        ("building:levels".to_string(), "1".to_string()),
        ("min_height".to_string(), fmt(base)),
        ("height".to_string(), fmt(base + LEVEL_HEIGHT)),
    ];
    if let Some(levels) = level_below {
        tags.push(("building:min_level".to_string(), levels.to_string()));
    }
    let mut new_nodes: Vec<u32> = inset.iter().map(|&position| edit.add_node(position, Tags::default())).collect();
    new_nodes.push(new_nodes[0]);
    let tags = edit.intern_tags(&tags);
    Ok(edit.add_way(new_nodes, tags))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square_building(tags: &str) -> DataSet {
        read_osm(&format!(
            "<osm><node id='1' version='1' lat='0' lon='0'/><node id='2' version='1' lat='0' lon='0.0002'/><node id='3' version='1' lat='0.0002' lon='0.0002'/>\
             <node id='4' version='1' lat='0.0002' lon='0'/><way id='10' version='1'><nd ref='1'/><nd ref='2'/><nd ref='3'/><nd ref='4'/><nd ref='1'/>{tags}</way></osm>"
        ))
        .unwrap()
    }

    #[test]
    fn outline_to_part_moves_the_roof() {
        let mut dataset = square_building("<tag k='building' v='yes'/><tag k='height' v='9'/><tag k='roof:shape' v='gabled'/><tag k='addr:housenumber' v='3'/>");
        let mut edit = dataset.edit();
        let part = outline_to_part(&mut edit, &[Primitive::Way(0)]).unwrap();
        edit.commit("t");
        let (outline, part) = (Primitive::Way(0), Primitive::Way(part));
        assert_eq!((dataset.tag(outline, "roof:shape"), dataset.tag(outline, "addr:housenumber"), dataset.tag(outline, "height")), (None, Some("3"), Some("9")));
        assert_eq!((dataset.tag(part, "roof:shape"), dataset.tag(part, "building:part"), dataset.tag(part, "addr:housenumber")), (Some("gabled"), Some("yes"), None));
    }

    #[test]
    fn split_between_opposite_corners() {
        let mut dataset = square_building("<tag k='building' v='yes'/><tag k='height' v='9'/>");
        let mut edit = dataset.edit();
        let parts = split_into_parts(&mut edit, &[Primitive::Way(0), Primitive::Node(0), Primitive::Node(2)]).unwrap();
        edit.commit("t");
        for part in parts {
            let way = &dataset.ways[part as usize];
            assert_eq!(way.nodes.len(), 4);
            assert!(way.is_closed());
            assert_eq!(dataset.tag(Primitive::Way(part), "height"), Some("9"));
        }
        assert!(dataset.is_live(Primitive::Way(0)));
        let mut edit = dataset.edit();
        assert!(split_into_parts(&mut edit, &[Primitive::Way(0), Primitive::Node(0), Primitive::Node(1)]).is_err());
    }

    #[test]
    fn setback_storey_on_top() {
        let mut dataset = square_building("<tag k='building' v='yes'/><tag k='building:levels' v='3'/>");
        let mut edit = dataset.edit();
        let part = setback_storey(&mut edit, &[Primitive::Way(0)], 2.0).unwrap();
        edit.commit("t");
        let prim = Primitive::Way(part);
        assert_eq!((dataset.tag(prim, "min_height"), dataset.tag(prim, "height"), dataset.tag(prim, "building:min_level")), (Some("9"), Some("12"), Some("3")));
        // the 22 m square loses 2 m on each side
        let nodes = &dataset.ways[part as usize].nodes;
        let side = distance_m(dataset.nodes[nodes[0] as usize].pos, dataset.nodes[nodes[1] as usize].pos);
        assert!((side - 18.26).abs() < 0.1, "{side}");
        let mut edit = dataset.edit();
        assert!(setback_storey(&mut edit, &[Primitive::Way(0)], 30.0).is_err());
    }

    fn distance_m(a: [f64; 2], b: [f64; 2]) -> f64 {
        (b[0] - a[0]).hypot(b[1] - a[1]) / mercator_scale_factor(a)
    }
}
