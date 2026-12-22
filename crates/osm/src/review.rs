//! Pre-upload review against the server: what the upload would really do to the objects as they are on the
//! server now. It catches what a bug or a slip would send without anyone noticing: nodes moved far, ways that
//! lost most of their nodes, tags removed, tagged objects deleted, objects changed on the server meanwhile.

use crate::*;
use i18n::tr;

/// Nodes moved further than this (metres on the ground) are reported.
pub const FAR_MOVE_METRES: f64 = 20.0;

/// Objects the upload would modify or delete and that exist on the server (positive ids), to fetch for the review.
pub fn objects_to_check(dataset: &DataSet) -> Vec<(Kind, i64)> {
    let sent = |meta: &Meta| meta.id > 0 && meta.modified;
    let nodes = dataset.nodes.iter().filter(|node| sent(&node.meta)).map(|node| (Kind::Node, node.meta.id));
    let ways = dataset.ways.iter().filter(|way| sent(&way.meta)).map(|way| (Kind::Way, way.meta.id));
    let relations = dataset.relations.iter().filter(|rel| sent(&rel.meta)).map(|rel| (Kind::Relation, rel.meta.id));
    nodes.chain(ways).chain(relations).collect()
}

fn label(kind: Kind, id: i64) -> String {
    match kind {
        Kind::Node => tr!("node {id}", id = id),
        Kind::Way => tr!("way {id}", id = id),
        Kind::Relation => tr!("relation {id}", id = id),
    }
}

/// "1.2 km", "35 m".
fn distance_text(metres: f64) -> String {
    if metres >= 1000.0 { tr!("{distance} km", distance = i18n::format_decimal(metres / 1000.0, 1)) } else { tr!("{distance} m", distance = i18n::format_decimal(metres, 0)) }
}

/// Warnings, most worrying first. `server` holds the server's current state of `objects_to_check(local)`
/// (ways with their nodes: without them the node counts are not compared).
pub fn review(local: &DataSet, server: &DataSet) -> Vec<String> {
    let mut warnings = Vec::new();
    let mut far_moves: Vec<(f64, i64)> = Vec::new();
    for (kind, id) in objects_to_check(local) {
        let local_prim = local.by_id(kind, id).expect("listed from the layer");
        let local_meta = local.meta(local_prim);
        let Some(server_prim) = server.by_id(kind, id) else {
            warnings.push(tr!("{object}: not on the server any more (deleted there?)", object = label(kind, id)));
            continue;
        };
        let server_meta = server.meta(server_prim);
        if server_meta.version != local_meta.version {
            warnings.push(tr!(
                "{object}: changed on the server since your download (version {mine} → {theirs}): the upload will conflict",
                object = label(kind, id),
                mine = local_meta.version,
                theirs = server_meta.version
            ));
        }
        let server_tags = server.tag_pairs(server_prim);
        if local_meta.deleted {
            if !server_tags.is_empty() {
                let tags: Vec<String> = server_tags.iter().take(3).map(|(key, value)| format!("{key}={value}")).collect();
                warnings.push(tr!("deletes {object} ({tags})", object = label(kind, id), tags = tags.join(", ")));
            }
            continue;
        }
        let removed_keys: Vec<&str> = server_tags.iter().filter(|(key, _)| local.tag(local_prim, key).is_none()).map(|(key, _)| key.as_str()).collect();
        if !removed_keys.is_empty() {
            warnings.push(tr!("{object}: removes the tags {keys}", object = label(kind, id), keys = removed_keys.join(", ")));
        }
        match (local_prim, server_prim) {
            (Primitive::Node(local_node), Primitive::Node(server_node)) => {
                let (from, to) = (server.nodes[server_node as usize].pos, local.nodes[local_node as usize].pos);
                let metres = (to[0] - from[0]).hypot(to[1] - from[1]) / mercator_scale_factor(from);
                if metres > FAR_MOVE_METRES {
                    far_moves.push((metres, id));
                }
            }
            (Primitive::Way(local_way), Primitive::Way(server_way)) if server.missing_refs == 0 => {
                let (before, after) = (server.ways[server_way as usize].nodes.len(), local.ways[local_way as usize].nodes.len());
                if after * 2 < before && before - after >= 3 {
                    warnings.push(tr!("{object}: goes from {before} to {after} nodes", object = label(kind, id), before = before, after = after));
                }
            }
            _ => {}
        }
    }
    if !far_moves.is_empty() {
        far_moves.sort_by(|a, b| b.0.total_cmp(&a.0));
        let largest: Vec<String> = far_moves.iter().take(3).map(|&(metres, id)| format!("{} ({})", label(Kind::Node, id), distance_text(metres))).collect();
        let (count, limit, largest) = (far_moves.len(), FAR_MOVE_METRES, largest.join(", "));
        warnings.insert(
            0,
            if i18n::is_plural(count) {
                tr!("{count} nodes moved more than {limit} m from where they are on the server: {largest}", count = count, limit = limit, largest = largest)
            } else {
                tr!("1 node moved more than {limit} m from where it is on the server: {largest}", limit = limit, largest = largest)
            },
        );
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "<osm><node id='1' version='1' lat='43.6' lon='3.87'/><node id='2' version='1' lat='43.6' lon='3.871'/>\
        <node id='3' version='1' lat='43.601' lon='3.871'/><node id='4' version='1' lat='43.601' lon='3.87'><tag k='amenity' v='bench'/></node>\
        <node id='5' version='4' lat='43.602' lon='3.87'/>\
        <way id='10' version='2'><nd ref='1'/><nd ref='2'/><nd ref='3'/><nd ref='4'/><nd ref='1'/><tag k='building' v='yes'/><tag k='name' v='Mairie'/></way></osm>";

    fn layer_with(edit_layer: impl FnOnce(&mut Edit)) -> DataSet {
        let mut dataset = read_osm(SERVER).unwrap();
        let mut edit = dataset.edit();
        edit_layer(&mut edit);
        edit.commit("test");
        dataset
    }

    #[test]
    fn small_moves_say_nothing() {
        let local = layer_with(|edit| {
            let node = edit.dataset().by_id(Kind::Node, 1).unwrap();
            let Primitive::Node(node) = node else { unreachable!() };
            let pos = edit.dataset().nodes[node as usize].pos;
            edit.move_node(node, [pos[0] + 3.0, pos[1]]);
        });
        let server = read_osm(SERVER).unwrap();
        assert!(review(&local, &server).is_empty());
        assert_eq!(objects_to_check(&local), vec![(Kind::Node, 1)]);
    }

    #[test]
    fn dangerous_changes_are_reported() {
        let local = layer_with(|edit| {
            let Some(Primitive::Node(node)) = edit.dataset().by_id(Kind::Node, 2) else { unreachable!() };
            let pos = edit.dataset().nodes[node as usize].pos;
            edit.move_node(node, [pos[0] + 5000.0, pos[1]]);
            let Some(Primitive::Way(way)) = edit.dataset().by_id(Kind::Way, 10) else { unreachable!() };
            let first = edit.dataset().ways[way as usize].nodes[0];
            let second = edit.dataset().ways[way as usize].nodes[1];
            edit.set_way_nodes(way, vec![first, second]);
            edit.set_tag(Primitive::Way(way), "name", None);
            let bench = edit.dataset().by_id(Kind::Node, 4).unwrap();
            edit.delete(bench);
            let old = edit.dataset().by_id(Kind::Node, 5).unwrap();
            edit.set_tag(old, "note", Some("x"));
        });
        let mut server = read_osm(SERVER).unwrap();
        // node 5 changed on the server meanwhile
        let Some(Primitive::Node(node)) = server.by_id(Kind::Node, 5) else { unreachable!() };
        server.nodes[node as usize].meta.version = 5;
        let warnings = review(&local, &server).join("\n");
        assert!(warnings.starts_with("1 node moved more than 20 m"), "{warnings}");
        assert!(warnings.contains("node 2 (3,6 km)") || warnings.contains("node 2 (3.6 km)"), "{warnings}");
        assert!(warnings.contains("way 10: goes from 5 to 2 nodes"), "{warnings}");
        assert!(warnings.contains("way 10: removes the tags name"), "{warnings}");
        assert!(warnings.contains("deletes node 4 (amenity=bench)"), "{warnings}");
        assert!(warnings.contains("node 5: changed on the server"), "{warnings}");
    }

    #[test]
    fn deleted_on_server_is_reported() {
        let local = layer_with(|edit| {
            let node = edit.dataset().by_id(Kind::Node, 5).unwrap();
            edit.set_tag(node, "note", Some("x"));
        });
        let server = read_osm("<osm><node id='1' version='1' lat='43.6' lon='3.87'/></osm>").unwrap();
        assert_eq!(review(&local, &server), vec!["node 5: not on the server any more (deleted there?)".to_string()]);
    }
}
