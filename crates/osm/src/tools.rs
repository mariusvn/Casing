//! JOSM's "Tools" and "More tools" beyond the basic edits of `ops`: distribute, mirror, symmetry, circles
//! and arcs, moving or disconnecting nodes, multipolygons, intersections, splitting areas and ways,
//! extracting nodes, replacing geometry, terraces. Same contract as `ops`: work on an open `Edit`, return a
//! user-facing error when the selection does not fit. Positions are Mercator metres.

use crate::ops::{EditResult, remap_way_nodes, replace_relation_member, ring_nodes, selected_nodes, selected_ways};
use crate::*;
use std::f64::consts::TAU;

fn node_position(dataset: &DataSet, node: u32) -> [f64; 2] {
    dataset.nodes[node as usize].pos
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

fn lerp(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// Nodes of the selection: selected nodes and the nodes of selected ways, once each.
fn selection_nodes(dataset: &DataSet, selection: &[Primitive]) -> Vec<u32> {
    let mut nodes = selected_nodes(dataset, selection);
    for way_index in selected_ways(dataset, selection) {
        nodes.extend(ring_nodes(&dataset.ways[way_index as usize]));
    }
    let mut seen = AHashSet::new();
    nodes.retain(|node| seen.insert(*node));
    nodes
}

/// Shift+B: spreads nodes evenly between the two ends (of an open way, or the two farthest selected nodes).
pub fn distribute(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let (ways, nodes) = (selected_ways(dataset, selection), selected_nodes(dataset, selection));
    let ordered_nodes: Vec<u32> = match (&ways[..], nodes.len()) {
        ([way_index], 0) if !dataset.ways[*way_index as usize].is_closed() => dataset.ways[*way_index as usize].nodes.clone(),
        ([], node_count) if node_count >= 3 => {
            let mut farthest_pair = (0, 1, 0.0);
            for i in 0..node_count {
                for j in i + 1..node_count {
                    let pair_distance = distance(node_position(dataset, nodes[i]), node_position(dataset, nodes[j]));
                    if pair_distance > farthest_pair.2 {
                        farthest_pair = (i, j, pair_distance);
                    }
                }
            }
            let (start, end) = (node_position(dataset, nodes[farthest_pair.0]), node_position(dataset, nodes[farthest_pair.1]));
            let mut by_position_along: Vec<(f64, u32)> =
                nodes.iter().map(|&node| (distance_to_segment(node_position(dataset, node), start, end).1, node)).collect();
            by_position_along.sort_by(|a, b| a.0.total_cmp(&b.0));
            by_position_along.into_iter().map(|(_, node)| node).collect()
        }
        _ => return Err(i18n::tr!("Select an open way, or at least 3 nodes").into()),
    };
    if ordered_nodes.len() < 3 {
        return Err(i18n::tr!("At least 3 nodes are needed").into());
    }
    let start = node_position(edit.dataset(), ordered_nodes[0]);
    let end = node_position(edit.dataset(), *ordered_nodes.last().unwrap());
    let interval_count = ordered_nodes.len() - 1;
    for (k, &node) in ordered_nodes.iter().enumerate().take(interval_count).skip(1) {
        edit.move_node(node, lerp(start, end, k as f64 / interval_count as f64));
    }
    Ok(())
}

/// Shift+M: mirrors the selection left to right around its middle.
pub fn mirror(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let nodes = selection_nodes(edit.dataset(), selection);
    if nodes.is_empty() {
        return Err(i18n::tr!("Nothing to mirror").into());
    }
    let (min_x, max_x) =
        nodes.iter().map(|&node| node_position(edit.dataset(), node)[0]).fold((f64::MAX, f64::MIN), |(min, max), x| (min.min(x), max.max(x)));
    let middle_x = (min_x + max_x) / 2.0;
    for node in nodes {
        let position = node_position(edit.dataset(), node);
        edit.move_node(node, [2.0 * middle_x - position[0], position[1]]);
    }
    Ok(())
}

/// Alt+Shift+S: mirrors the selected ways across the line through the two selected (lone) nodes.
pub fn symmetry(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let axis_nodes = selected_nodes(dataset, selection);
    let [axis_a, axis_b] = axis_nodes[..] else {
        return Err(i18n::tr!("Select the objects and 2 nodes that form the axis").into());
    };
    let (axis_start, axis_end) = (node_position(dataset, axis_a), node_position(dataset, axis_b));
    let non_node_selection: Vec<Primitive> = selection.iter().copied().filter(|prim| prim.kind() != Kind::Node).collect();
    let mut nodes = selection_nodes(dataset, &non_node_selection);
    nodes.retain(|&node| node != axis_a && node != axis_b);
    let axis_length = distance(axis_start, axis_end);
    if nodes.is_empty() || axis_length == 0.0 {
        return Err(i18n::tr!("Also select the ways to mirror").into());
    }
    let (dx, dy) = ((axis_end[0] - axis_start[0]) / axis_length, (axis_end[1] - axis_start[1]) / axis_length);
    for node in nodes {
        let position = node_position(edit.dataset(), node);
        let along = (position[0] - axis_start[0]) * dx + (position[1] - axis_start[1]) * dy;
        let foot = [axis_start[0] + along * dx, axis_start[1] + along * dy];
        edit.move_node(node, [2.0 * foot[0] - position[0], 2.0 * foot[1] - position[1]]);
    }
    Ok(())
}

/// Centre of the circle through 3 points; None when they are aligned.
fn circumcenter(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> Option<[f64; 2]> {
    let denominator = 2.0 * (a[0] * (b[1] - c[1]) + b[0] * (c[1] - a[1]) + c[0] * (a[1] - b[1]));
    if denominator.abs() < 1e-12 {
        return None;
    }
    let (a_squared, b_squared, c_squared) = (a[0] * a[0] + a[1] * a[1], b[0] * b[0] + b[1] * b[1], c[0] * c[0] + c[1] * c[1]);
    Some([
        (a_squared * (b[1] - c[1]) + b_squared * (c[1] - a[1]) + c_squared * (a[1] - b[1])) / denominator,
        (a_squared * (c[0] - b[0]) + b_squared * (a[0] - c[0]) + c_squared * (b[0] - a[0])) / denominator,
    ])
}

/// Shift+O: a new round closed way of 16 nodes through 2 selected nodes (a diameter) or 3 (the circle through them).
pub fn create_circle(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let nodes = selected_nodes(dataset, selection);
    let points: Vec<[f64; 2]> = nodes.iter().map(|&node| node_position(dataset, node)).collect();
    let center = match points[..] {
        [a, b] => lerp(a, b, 0.5),
        [a, b, c] => circumcenter(a, b, c).ok_or(i18n::tr!("The 3 nodes are aligned"))?,
        _ => return Err(i18n::tr!("Select 2 nodes (a diameter) or 3 nodes").into()),
    };
    let radius = distance(center, points[0]);
    let angle_of = |point: [f64; 2]| (point[1] - center[1]).atan2(point[0] - center[0]).rem_euclid(TAU);
    let mut nodes_by_angle: Vec<(f64, u32)> = nodes.iter().zip(&points).map(|(&node, &point)| (angle_of(point), node)).collect();
    let step = TAU / 16.0;
    let base_angle = nodes_by_angle[0].0;
    for k in 0..16 {
        let angle = (base_angle + k as f64 * step).rem_euclid(TAU);
        // Skip slots that an existing selected node already fills.
        let slot_taken = nodes_by_angle.iter().any(|(existing_angle, _)| {
            let gap = (angle - existing_angle).abs();
            gap.min(TAU - gap) < step / 2.0
        });
        if !slot_taken {
            let new_node = edit.add_node([center[0] + radius * angle.cos(), center[1] + radius * angle.sin()], Tags::default());
            nodes_by_angle.push((angle, new_node));
        }
    }
    nodes_by_angle.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut node_list: Vec<u32> = nodes_by_angle.into_iter().map(|(_, node)| node).collect();
    node_list.push(node_list[0]);
    edit.add_way(node_list, Tags::default());
    Ok(())
}

/// Shift+C: arc of a circle through 3 selected nodes, in the order they were selected (a node every
/// 15° or less). Replaces the a–b–c run in every way that has it (ways sharing it stay joined, as in JOSM),
/// else draws a new way.
pub fn circle_arc(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    let [first, middle, last] = nodes[..] else { return Err(i18n::tr!("Select 3 nodes").into()) };
    let (first_point, middle_point, last_point) =
        (node_position(edit.dataset(), first), node_position(edit.dataset(), middle), node_position(edit.dataset(), last));
    let center = circumcenter(first_point, middle_point, last_point).ok_or(i18n::tr!("The 3 nodes are aligned"))?;
    let radius = distance(center, first_point);
    let angle_of = |point: [f64; 2]| (point[1] - center[1]).atan2(point[0] - center[0]);
    let (first_angle, middle_angle, last_angle) = (angle_of(first_point), angle_of(middle_point), angle_of(last_point));
    // Counter-clockwise from the first node, the arc must reach the middle node before the last one.
    let counter_clockwise = (middle_angle - first_angle).rem_euclid(TAU) < (last_angle - first_angle).rem_euclid(TAU);
    let signed_sweep = |from: f64, to: f64| {
        if counter_clockwise { (to - from).rem_euclid(TAU) } else { -(from - to).rem_euclid(TAU) }
    };
    let mut arc_path = vec![first];
    for (from_angle, to_angle, end_node) in [(first_angle, middle_angle, middle), (middle_angle, last_angle, last)] {
        let sweep = signed_sweep(from_angle, to_angle);
        let segment_count = (sweep.abs() / 15f64.to_radians()).ceil().max(1.0) as usize;
        for i in 1..segment_count {
            let angle = from_angle + sweep * i as f64 / segment_count as f64;
            arc_path.push(edit.add_node([center[0] + radius * angle.cos(), center[1] + radius * angle.sin()], Tags::default()));
        }
        arc_path.push(end_node);
    }
    let mut replaced_any = false;
    for way_index in edit.dataset().parent_ways(middle) {
        let node_list = edit.dataset().ways[way_index as usize].nodes.clone();
        for i in 1..node_list.len().saturating_sub(1) {
            let run = (node_list[i - 1], node_list[i], node_list[i + 1]);
            if run == (first, middle, last) || run == (last, middle, first) {
                let mut arc = arc_path.clone();
                if run.0 == last {
                    arc.reverse();
                }
                let mut new_nodes = node_list[..i - 1].to_vec();
                new_nodes.extend(arc);
                new_nodes.extend_from_slice(&node_list[i + 2..]);
                edit.set_way_nodes(way_index, new_nodes);
                replaced_any = true;
                break;
            }
        }
    }
    if !replaced_any {
        edit.add_way(arc_path, Tags::default());
    }
    Ok(())
}

/// N: moves each selected node to the nearest point of a selected way (or of the nearest way within `tolerance`),
/// without joining it.
pub fn move_onto_way(edit: &mut Edit, selection: &[Primitive], tolerance: f64) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    let chosen_ways = selected_ways(edit.dataset(), selection);
    if nodes.is_empty() {
        return Err(i18n::tr!("Select a node (and the way)").into());
    }
    let mut moved_any = false;
    for node in nodes {
        let dataset = edit.dataset();
        let position = node_position(dataset, node);
        let candidate_ways: Vec<u32> = if chosen_ways.is_empty() {
            let search_box = [position[0] - tolerance, position[1] - tolerance, position[0] + tolerance, position[1] + tolerance];
            dataset.query(search_box)
                .filter_map(|prim| if let Primitive::Way(way_index) = prim { Some(way_index) } else { None })
                .filter(|&way_index| !dataset.ways[way_index as usize].nodes.contains(&node))
                .collect()
        } else {
            chosen_ways.clone()
        };
        // (distance, nearest point)
        let mut nearest: Option<(f64, [f64; 2])> = None;
        for way_index in candidate_ways {
            for segment in dataset.ways[way_index as usize].nodes.windows(2) {
                if segment.contains(&node) {
                    continue;
                }
                let (start, end) = (node_position(dataset, segment[0]), node_position(dataset, segment[1]));
                let (segment_distance, along) = distance_to_segment(position, start, end);
                if nearest.is_none_or(|(best_distance, _)| segment_distance < best_distance) {
                    nearest = Some((segment_distance, lerp(start, end, along)));
                }
            }
        }
        if let Some((_, target)) = nearest.filter(|(best_distance, _)| !chosen_ways.is_empty() || *best_distance <= tolerance) {
            edit.move_node(node, target);
            moved_any = true;
        }
    }
    if moved_any { Ok(()) } else { Err(i18n::tr!("No way close enough").into()) }
}

/// Alt+J: takes the selected node(s) out of the selected ways. With no way selected, like JOSM, only a node in
/// a single way: with several, which one to leave is the user's choice.
pub fn disconnect(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    let chosen_ways = selected_ways(edit.dataset(), selection);
    if nodes.is_empty() {
        return Err(i18n::tr!("Select the node to disconnect").into());
    }
    let mut disconnected_any = false;
    for node in nodes {
        let ways: Vec<u32> = edit
            .dataset()
            .parent_ways(node)
            .into_iter()
            .filter(|way_index| chosen_ways.is_empty() || chosen_ways.contains(way_index))
            .collect();
        if chosen_ways.is_empty() && ways.len() > 1 {
            return Err(i18n::tr!("Several ways pass through this node: also select the way").into());
        }
        for way_index in ways {
            let node_list = remap_way_nodes(&edit.dataset().ways[way_index as usize], |other| (other != node).then_some(other))
                .ok_or(i18n::tr!("The way would not have enough nodes left"))?;
            edit.set_way_nodes(way_index, node_list);
            disconnected_any = true;
        }
    }
    if disconnected_any { Ok(()) } else { Err(i18n::tr!("The node is not part of these ways").into()) }
}

/// Joins ways end to end into closed rings: (ways of the ring, its nodes without the closing repeat).
/// None when some way is left over or a ring does not close.
fn chain_rings(dataset: &DataSet, ways: &[u32]) -> Option<Vec<(Vec<u32>, Vec<u32>)>> {
    let mut unused: Vec<u32> = ways.to_vec();
    let mut rings = Vec::new();
    while let Some(first_way) = unused.pop() {
        let mut ring = dataset.ways[first_way as usize].nodes.clone();
        let mut ring_ways = vec![first_way];
        while ring.len() < 4 || ring.first() != ring.last() {
            let end = *ring.last()?;
            let next_position = unused.iter().position(|&way_index| {
                let nodes = &dataset.ways[way_index as usize].nodes;
                nodes[0] == end || *nodes.last().unwrap() == end
            })?;
            let next_way = unused.swap_remove(next_position);
            let mut next_nodes = dataset.ways[next_way as usize].nodes.clone();
            if next_nodes[0] != end {
                next_nodes.reverse();
            }
            ring.extend_from_slice(&next_nodes[1..]);
            ring_ways.push(next_way);
        }
        ring.pop();
        rings.push((ring_ways, ring));
    }
    Some(rings)
}

/// Ctrl+B: a multipolygon from the selected ways (closed, or joining into rings). A ring inside another is
/// "inner". When every outer way has the same tags, they move to the relation.
pub fn create_multipolygon(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let ways = selected_ways(dataset, selection);
    if ways.is_empty() {
        return Err(i18n::tr!("Select the ways that form the multipolygon").into());
    }
    let rings = chain_rings(dataset, &ways).ok_or(i18n::tr!("The ways do not form closed rings"))?;
    let ring_points: Vec<Vec<[f64; 2]>> =
        rings.iter().map(|(_, ring)| ring.iter().map(|&node| node_position(dataset, node)).collect()).collect();
    // A ring nested in an odd number of other rings is a hole.
    let is_inner: Vec<bool> = (0..rings.len())
        .map(|i| (0..rings.len()).filter(|&j| j != i && point_in_ring(ring_points[i][0], &ring_points[j])).count() % 2 == 1)
        .collect();
    let outer_ways: Vec<u32> =
        rings.iter().zip(&is_inner).filter(|(_, inner)| !**inner).flat_map(|((ring_ways, _), _)| ring_ways.clone()).collect();
    let first_outer_tags = dataset.ways[outer_ways[0] as usize].tags.clone();
    let outer_tags_shared =
        !first_outer_tags.is_empty() && outer_ways.iter().all(|&way_index| dataset.ways[way_index as usize].tags == first_outer_tags);
    let mut member_ids = Vec::new();
    for ((ring_ways, _), &inner) in rings.iter().zip(&is_inner) {
        for &way_index in ring_ways {
            member_ids.push((dataset.ways[way_index as usize].meta.id, inner));
        }
    }
    let mut relation_tags: Vec<(String, String)> = if outer_tags_shared {
        first_outer_tags.0.iter().map(|&(key, value)| (dataset.strings.str(key).to_string(), dataset.strings.str(value).to_string())).collect()
    } else {
        Vec::new()
    };
    relation_tags.retain(|(key, _)| key != "type");
    relation_tags.insert(0, ("type".into(), "multipolygon".into()));
    let members: Vec<Member> = member_ids
        .into_iter()
        .map(|(id, inner)| Member { kind: Kind::Way, id, role: edit.intern(if inner { "inner" } else { "outer" }) })
        .collect();
    let relation_tags = edit.intern_tags(&relation_tags);
    if outer_tags_shared {
        for &way_index in &outer_ways {
            edit.set_tags(Primitive::Way(way_index), Tags::default());
        }
    }
    edit.add_relation(members, relation_tags);
    Ok(())
}

/// Ctrl+Shift+B: adds the selected ways to the selected multipolygon ("inner" inside one of its outer rings).
pub fn update_multipolygon(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let multipolygons: Vec<u32> = selection
        .iter()
        .filter_map(|prim| if let Primitive::Relation(relation_index) = *prim { Some(relation_index) } else { None })
        .filter(|&relation_index| dataset.tag(Primitive::Relation(relation_index), "type") == Some("multipolygon"))
        .collect();
    let [relation_index] = multipolygons[..] else {
        return Err(i18n::tr!("Select a multipolygon and the ways to add to it").into());
    };
    let relation = dataset.relations[relation_index as usize].clone();
    let outer_ways: Vec<u32> = relation
        .members
        .iter()
        .filter(|member| member.kind == Kind::Way && dataset.strings.str(member.role) != "inner")
        .filter_map(|member| if let Some(Primitive::Way(way_index)) = dataset.by_id(Kind::Way, member.id) { Some(way_index) } else { None })
        .collect();
    let outer_rings: Vec<Vec<[f64; 2]>> = chain_rings(dataset, &outer_ways)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, ring)| ring.iter().map(|&node| node_position(dataset, node)).collect())
        .collect();
    // (way id, inner)
    let new_members: Vec<(i64, bool)> = selected_ways(dataset, selection)
        .into_iter()
        .filter(|&way_index| {
            let way_id = dataset.ways[way_index as usize].meta.id;
            !relation.members.iter().any(|member| member.kind == Kind::Way && member.id == way_id)
        })
        .map(|way_index| {
            let first_node = node_position(dataset, dataset.ways[way_index as usize].nodes[0]);
            (dataset.ways[way_index as usize].meta.id, outer_rings.iter().any(|ring| point_in_ring(first_node, ring)))
        })
        .collect();
    if new_members.is_empty() {
        return Err(i18n::tr!("No new way to add").into());
    }
    let mut members = relation.members.clone();
    for (id, inner) in new_members {
        members.push(Member { kind: Kind::Way, id, role: edit.intern(if inner { "inner" } else { "outer" }) });
    }
    edit.set_members(relation_index, members);
    Ok(())
}

/// Intersection of segments ab and cd as (t on ab, u on cd), both strictly inside.
fn segment_intersection(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> Option<(f64, f64)> {
    let (ab, cd) = ([b[0] - a[0], b[1] - a[1]], [d[0] - c[0], d[1] - c[1]]);
    let denominator = ab[0] * cd[1] - ab[1] * cd[0];
    if denominator.abs() < 1e-12 {
        return None;
    }
    let (ac_x, ac_y) = (c[0] - a[0], c[1] - a[1]);
    let (t, u) = ((ac_x * cd[1] - ac_y * cd[0]) / denominator, (ac_x * ab[1] - ac_y * ab[0]) / denominator);
    let epsilon = 1e-9;
    (t > epsilon && t < 1.0 - epsilon && u > epsilon && u < 1.0 - epsilon).then_some((t, u))
}

/// Shift+I: a shared node wherever the selected ways cross.
pub fn add_intersections(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let ways = selected_ways(dataset, selection);
    // (way, segment index, start, end)
    let segments: Vec<(u32, usize, [f64; 2], [f64; 2])> = ways
        .iter()
        .flat_map(|&way_index| {
            dataset.ways[way_index as usize]
                .nodes
                .windows(2)
                .enumerate()
                .map(move |(i, pair)| (way_index, i, node_position(dataset, pair[0]), node_position(dataset, pair[1])))
                .collect::<Vec<_>>()
        })
        .collect();
    // (crossing point, (way, segment, t) on the first way, same on the second)
    let mut crossings: Vec<([f64; 2], (u32, usize, f64), (u32, usize, f64))> = Vec::new();
    for i in 0..segments.len() {
        for j in i + 1..segments.len() {
            let (first, second) = (&segments[i], &segments[j]);
            if first.0 == second.0 && first.1.abs_diff(second.1) <= 1 {
                continue;
            }
            if let Some((t, u)) = segment_intersection(first.2, first.3, second.2, second.3) {
                crossings.push((lerp(first.2, first.3, t), (first.0, first.1, t), (second.0, second.1, u)));
            }
        }
    }
    if crossings.is_empty() {
        return Err(i18n::tr!("The selected ways do not cross").into());
    }
    // Per way: (segment index, position along it, new node).
    let mut insertions: AHashMap<u32, Vec<(usize, f64, u32)>> = AHashMap::new();
    for (point, on_first, on_second) in crossings {
        let new_node = edit.add_node(point, Tags::default());
        insertions.entry(on_first.0).or_default().push((on_first.1, on_first.2, new_node));
        insertions.entry(on_second.0).or_default().push((on_second.1, on_second.2, new_node));
    }
    for (way_index, mut way_insertions) in insertions {
        way_insertions.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap());
        let old_nodes = edit.dataset().ways[way_index as usize].nodes.clone();
        let mut new_nodes = Vec::with_capacity(old_nodes.len() + way_insertions.len());
        for (i, &node) in old_nodes.iter().enumerate() {
            new_nodes.push(node);
            new_nodes.extend(way_insertions.iter().filter(|insertion| insertion.0 == i).map(|insertion| insertion.2));
        }
        edit.set_way_nodes(way_index, new_nodes);
    }
    Ok(())
}

/// Alt+X: cuts a closed way in two, along a selected way joining two of its nodes, or straight between two
/// selected nodes of it. Both parts keep the tags; an untagged cutting way is used up.
pub fn split_object(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let ways = selected_ways(dataset, selection);
    let closed_ways: Vec<u32> = ways.iter().copied().filter(|&way_index| dataset.ways[way_index as usize].is_closed()).collect();
    let [area_way] = closed_ways[..] else {
        return Err(i18n::tr!("Select a closed way, and the way that cuts it (or 2 of its nodes)").into());
    };
    let outline = ring_nodes(&dataset.ways[area_way as usize]).to_vec();
    let cutting_ways: Vec<u32> = ways.iter().copied().filter(|&way_index| way_index != area_way).collect();
    let (cut_start, cut_end, cut_interior, cutting_way): (u32, u32, Vec<u32>, Option<u32>) =
        match (&cutting_ways[..], &selected_nodes(dataset, selection)[..]) {
            ([cutter], _) => {
                let cutter_nodes = &dataset.ways[*cutter as usize].nodes;
                let (start, end) = (cutter_nodes[0], *cutter_nodes.last().unwrap());
                if !outline.contains(&start) || !outline.contains(&end) || start == end {
                    return Err(i18n::tr!("The cutting way must start and end on the outline").into());
                }
                (start, end, cutter_nodes[1..cutter_nodes.len() - 1].to_vec(), Some(*cutter))
            }
            ([], [start, end]) if outline.contains(start) && outline.contains(end) => (*start, *end, Vec::new(), None),
            _ => return Err(i18n::tr!("Select a closed way, and the way that cuts it (or 2 of its nodes)").into()),
        };
    let start_index = outline.iter().position(|&node| node == cut_start).unwrap();
    let end_index = outline.iter().position(|&node| node == cut_end).unwrap();
    let outline_len = outline.len();
    let walk_outline = |from: usize, to: usize| -> Vec<u32> {
        let mut walked = vec![outline[from]];
        let mut k = from;
        while k != to {
            k = (k + 1) % outline_len;
            walked.push(outline[k]);
        }
        walked
    };
    // Part one: start → end along the outline, back to start along the cut. Part two: end → start, then the cut.
    let mut part_one = walk_outline(start_index, end_index);
    part_one.extend(cut_interior.iter().rev());
    part_one.push(cut_start);
    let mut part_two = walk_outline(end_index, start_index);
    part_two.extend(cut_interior.iter());
    part_two.push(cut_end);
    if part_one.len() < 4 || part_two.len() < 4 {
        return Err(i18n::tr!("The two nodes are neighbours: nothing to cut").into());
    }
    let tags = dataset.ways[area_way as usize].tags.clone();
    let area_way_id = dataset.ways[area_way as usize].meta.id;
    let relations = dataset.parent_relations(Primitive::Way(area_way));
    let (kept_part, new_part) = if part_one.len() >= part_two.len() { (part_one, part_two) } else { (part_two, part_one) };
    edit.set_way_nodes(area_way, kept_part);
    let new_way = edit.add_way(new_part, tags);
    let new_way_id = edit.dataset().ways[new_way as usize].meta.id;
    for relation_index in relations {
        let mut members = edit.dataset().relations[relation_index as usize].members.clone();
        if let Some(member) = members.iter().find(|member| member.kind == Kind::Way && member.id == area_way_id).cloned() {
            members.push(Member { kind: Kind::Way, id: new_way_id, role: member.role });
            edit.set_members(relation_index, members);
        }
    }
    if let Some(cutter) = cutting_way.filter(|&cutter| edit.dataset().ways[cutter as usize].tags.is_empty()) {
        edit.delete(Primitive::Way(cutter));
    }
    Ok(())
}

/// Ctrl+Alt+Shift+P: splits every way that passes through the selected node(s).
pub fn split_adjacent(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    let mut split_any = false;
    for node in nodes {
        for way_index in edit.dataset().parent_ways(node) {
            let way = &edit.dataset().ways[way_index as usize];
            if way.is_closed() || way.nodes.first() == Some(&node) || way.nodes.last() == Some(&node) {
                continue;
            }
            split_any |= crate::ops::split(edit, &[Primitive::Node(node), Primitive::Way(way_index)]).is_ok();
        }
    }
    if split_any { Ok(()) } else { Err(i18n::tr!("No way passes through this node (other than at its ends)").into()) }
}

/// Alt+Shift+J: takes the selected node out of its ways, leaving a plain node in its place. The node keeps
/// its tags and history.
pub fn extract_node(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    let mut extracted_any = false;
    for node in nodes {
        let parent_ways = edit.dataset().parent_ways(node);
        if parent_ways.is_empty() {
            continue;
        }
        let replacement = edit.add_node(node_position(edit.dataset(), node), Tags::default());
        for way_index in parent_ways {
            let node_list =
                edit.dataset().ways[way_index as usize].nodes.iter().map(|&other| if other == node { replacement } else { other }).collect();
            edit.set_way_nodes(way_index, node_list);
        }
        extracted_any = true;
    }
    if extracted_any { Ok(()) } else { Err(i18n::tr!("Select a node that is part of a way").into()) }
}

/// Ctrl+Shift+G: the older object (existing on OSM) takes the geometry of the newer one, which is
/// removed, so the history stays on the old id. Tags of the new one are added.
pub fn replace_geometry(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let [first, second] = selection[..] else { return Err(i18n::tr!("Select the old and the new object").into()) };
    if first.kind() != second.kind() || first.kind() == Kind::Relation {
        return Err(i18n::tr!("Select 2 ways, or 2 nodes").into());
    }
    let dataset = edit.dataset();
    // Uploaded (positive) ids before new ones, then the smallest.
    let age_key = |prim: Primitive| {
        let id = dataset.meta(prim).id;
        (id < 0, id.abs())
    };
    let (old, new) = if age_key(first) <= age_key(second) { (first, second) } else { (second, first) };
    let mut tags: Vec<(String, String)> = dataset.tag_pairs(old);
    for (key, value) in dataset.tag_pairs(new) {
        if !tags.iter().any(|(existing_key, _)| *existing_key == key) {
            tags.push((key, value));
        }
    }
    let tags = edit.intern_tags(&tags);
    match (old, new) {
        (Primitive::Way(old_way), Primitive::Way(new_way)) => {
            let old_nodes: Vec<u32> = edit.dataset().ways[old_way as usize].nodes.clone();
            let new_nodes = edit.dataset().ways[new_way as usize].nodes.clone();
            edit.set_way_nodes(old_way, new_nodes.clone());
            edit.set_tags(old, tags);
            replace_relation_member(edit, new, Some(old));
            edit.delete(new);
            for node in old_nodes {
                let dataset = edit.dataset();
                let orphaned = !new_nodes.contains(&node)
                    && dataset.node_use(node) == 0
                    && dataset.nodes[node as usize].tags.is_empty()
                    && dataset.parent_relations(Primitive::Node(node)).is_empty();
                if orphaned {
                    edit.delete(Primitive::Node(node));
                }
            }
        }
        (Primitive::Node(old_node), Primitive::Node(new_node)) => {
            edit.move_node(old_node, node_position(edit.dataset(), new_node));
            edit.set_tags(old, tags);
            for way_index in edit.dataset().parent_ways(new_node) {
                let node_list =
                    edit.dataset().ways[way_index as usize].nodes.iter().map(|&other| if other == new_node { old_node } else { other }).collect();
                edit.set_way_nodes(way_index, node_list);
            }
            replace_relation_member(edit, new, Some(old));
            edit.delete(new);
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// Shift+L (utilsplugin2's Align Way Nodes): straightens a stretch of the one way that holds every selected node.
/// One node goes onto the line between its two neighbours; two nodes stay and the nodes between them are aligned
/// (on a closed way, the shorter way round); more nodes: the inner ones are aligned between the first and the last.
pub fn align_way_nodes(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let selected_node_list = selected_nodes(dataset, selection);
    let mut common_ways: Option<Vec<u32>> = None;
    for &node in &selected_node_list {
        let parent_ways = dataset.parent_ways(node);
        common_ways = Some(match common_ways {
            None => parent_ways,
            Some(ways) => ways.into_iter().filter(|way_index| parent_ways.contains(way_index)).collect(),
        });
    }
    let [way_index] = common_ways.unwrap_or_default()[..] else {
        return Err(i18n::tr!("Select nodes of a single way").into());
    };
    let way = &dataset.ways[way_index as usize];
    let closed = way.is_closed();
    if way.nodes.len() < if closed { 4 } else { 3 } {
        return Err(i18n::tr!("The way with selected nodes can not be straightened.").into());
    }
    // a closed way without its closing repeat, so walking round it never meets a node twice
    let ring: &[u32] = if closed { ring_nodes(way) } else { &way.nodes };
    let ring_length = ring.len();
    let mut remaining: AHashSet<u32> = selected_node_list.iter().copied().collect();
    let selected_count = remaining.len();
    let selected_positions: Vec<usize> = (0..ring_length).filter(|&i| remaining.contains(&ring[i])).collect();
    // on a closed way, start at the selected node that ends the longest run of unselected ones (as JOSM)
    let mut first_position = selected_positions[0];
    if closed && selected_positions.len() > 1 {
        let mut longest_gap = 0;
        for (k, &position) in selected_positions.iter().enumerate() {
            let next = selected_positions[(k + 1) % selected_positions.len()];
            let gap = (next + ring_length - position) % ring_length;
            if gap > longest_gap {
                longest_gap = gap;
                first_position = next;
            }
        }
    }
    // the guides first and last, the nodes to align between them
    let mut aligned: Vec<u32> = Vec::new();
    for step in 0..ring_length {
        let i = if closed { (first_position + step) % ring_length } else { first_position + step };
        if i >= ring_length {
            break;
        }
        let node = ring[i];
        if remaining.remove(&node) {
            aligned.push(node);
            if selected_count == 1 {
                let previous = if i > 0 { i - 1 } else if closed { ring_length - 1 } else { i + 2 };
                let next = if i + 1 < ring_length { i + 1 } else if closed { 0 } else { i - 2 };
                aligned.insert(0, ring[previous]);
                aligned.push(ring[next]);
            }
            if remaining.is_empty() {
                break;
            }
        } else if selected_count == 2 && remaining.len() == 1 {
            aligned.push(node);
        }
    }
    if aligned.len() < 3 {
        return Err(i18n::tr!("Nothing to align between the selected nodes").into());
    }
    let (start, end) = (node_position(dataset, aligned[0]), node_position(dataset, *aligned.last().unwrap()));
    let direction = [end[0] - start[0], end[1] - start[1]];
    let length_squared = (direction[0] * direction[0] + direction[1] * direction[1]).max(1e-18);
    let targets: Vec<(u32, [f64; 2])> = aligned[1..aligned.len() - 1]
        .iter()
        .map(|&node| {
            let point = node_position(dataset, node);
            let along = ((point[0] - start[0]) * direction[0] + (point[1] - start[1]) * direction[1]) / length_squared;
            (node, lerp(start, end, along))
        })
        .collect();
    for (node, target) in targets {
        if distance(node_position(edit.dataset(), node), target) > 1e-9 {
            edit.move_node(node, target);
        }
    }
    Ok(())
}

/// Alt+Shift+G (utilsplugin2's UnGlue Relation): a selected object that is a member of several relations stays in
/// the first and is replaced by a copy (same tags, same nodes or members) in each of the others.
pub fn unglue_relation(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let mut copied_any = false;
    for &prim in selection {
        let relations = edit.dataset().parent_relations(prim);
        for &relation_index in relations.iter().skip(1) {
            let dataset = edit.dataset();
            let copy = match prim {
                Primitive::Node(node) => {
                    let original = &dataset.nodes[node as usize];
                    let (position, tags) = (original.pos, original.tags.clone());
                    Primitive::Node(edit.add_node(position, tags))
                }
                Primitive::Way(way) => {
                    let original = &dataset.ways[way as usize];
                    let (nodes, tags) = (original.nodes.clone(), original.tags.clone());
                    Primitive::Way(edit.add_way(nodes, tags))
                }
                Primitive::Relation(relation) => {
                    let original = &dataset.relations[relation as usize];
                    let (members, tags) = (original.members.clone(), original.tags.clone());
                    Primitive::Relation(edit.add_relation(members, tags))
                }
            };
            replace_member_in_relation(edit, relation_index, prim, copy);
            copied_any = true;
        }
    }
    if copied_any { Ok(()) } else { Err(i18n::tr!("Select objects that are members of several relations").into()) }
}

/// Every occurrence of `from` in the relation becomes `to`, with the same role.
fn replace_member_in_relation(edit: &mut Edit, relation_index: u32, from: Primitive, to: Primitive) {
    let dataset = edit.dataset();
    let (kind, from_id, to_id) = (from.kind(), dataset.meta(from).id, dataset.meta(to).id);
    let mut members = dataset.relations[relation_index as usize].members.clone();
    members.iter_mut().filter(|member| member.kind == kind && member.id == from_id).for_each(|member| member.id = to_id);
    edit.set_members(relation_index, members);
}

/// utilsplugin2's Replace Membership: in every relation the first selected object belongs to, the second one
/// takes its place, with its role.
pub fn replace_membership(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let [first, second] = selection[..] else { return Err(i18n::tr!("Select 2 objects: the member, then its replacement").into()) };
    let relations = edit.dataset().parent_relations(first);
    if relations.is_empty() {
        return Err(i18n::tr!("The first selected object is not part of any relation").into());
    }
    for relation_index in relations {
        replace_member_in_relation(edit, relation_index, first, second);
    }
    Ok(())
}

/// utilsplugin2's Paste Relations: the selected objects join the relations the copied objects (`copied`) are
/// members of. The role is the copied objects' one when they agree, else empty; in an associatedStreet,
/// highways are "street" and objects with a house number "house".
pub fn paste_relations(edit: &mut Edit, selection: &[Primitive], copied: &[Primitive]) -> EditResult {
    if selection.is_empty() {
        return Err(i18n::tr!("nothing selected").into());
    }
    let dataset = edit.dataset();
    // (relation, role) in the order they are found
    let mut roles_by_relation: Vec<(u32, Option<String>)> = Vec::new();
    for &prim in copied {
        let (kind, id) = (prim.kind(), dataset.meta(prim).id);
        for relation_index in dataset.parent_relations(prim) {
            let entry_index = match roles_by_relation.iter().position(|entry| entry.0 == relation_index) {
                Some(entry_index) => entry_index,
                None => {
                    roles_by_relation.push((relation_index, None));
                    roles_by_relation.len() - 1
                }
            };
            let role = &mut roles_by_relation[entry_index].1;
            for member in dataset.relations[relation_index as usize].members.iter().filter(|member| member.kind == kind && member.id == id) {
                let member_role = dataset.strings.str(member.role);
                match role {
                    None => *role = Some(member_role.to_string()),
                    Some(known) if known != member_role => {
                        *role = Some(String::new());
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
    }
    if roles_by_relation.is_empty() {
        return Err(i18n::tr!("The copied objects are not members of any relation").into());
    }
    let mut changed_any = false;
    for (relation_index, role) in roles_by_relation {
        let dataset = edit.dataset();
        let relation = &dataset.relations[relation_index as usize];
        let associated_street = dataset.tag(Primitive::Relation(relation_index), "type") == Some("associatedStreet");
        let mut members = relation.members.clone();
        let mut new_roles: Vec<(Kind, i64, String)> = Vec::new();
        for &prim in selection {
            let (kind, id) = (prim.kind(), dataset.meta(prim).id);
            if prim == Primitive::Relation(relation_index) || members.iter().any(|member| member.kind == kind && member.id == id) {
                continue;
            }
            let mut role_text = role.clone().unwrap_or_default();
            if associated_street {
                if dataset.tag(prim, "highway").is_some() {
                    role_text = "street".into();
                } else if dataset.tag(prim, "addr:housenumber").is_some() {
                    role_text = "house".into();
                }
            }
            new_roles.push((kind, id, role_text));
        }
        if new_roles.is_empty() {
            continue;
        }
        for (kind, id, role_text) in new_roles {
            members.push(Member { kind, id, role: edit.intern(&role_text) });
        }
        edit.set_members(relation_index, members);
        changed_any = true;
    }
    if changed_any { Ok(()) } else { Err(i18n::tr!("The selected objects are already members of these relations").into()) }
}

/// Corners of a rectangle on base a→b reaching the line through c (Draw buildings).
pub fn building_corners(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> [[f64; 2]; 4] {
    let base_length = distance(a, b).max(1e-9);
    let normal = [-(b[1] - a[1]) / base_length, (b[0] - a[0]) / base_length];
    let depth = (c[0] - a[0]) * normal[0] + (c[1] - a[1]) * normal[1];
    [a, b, [b[0] + normal[0] * depth, b[1] + normal[1] * depth], [a[0] + normal[0] * depth, a[1] + normal[1] * depth]]
}

/// Shift+T: cuts a 4-cornered building in `parts` houses along its long sides. With `numbers`
/// (first, step), each house gets addr:housenumber; `street` sets addr:street.
pub fn terrace(edit: &mut Edit, selection: &[Primitive], parts: usize, numbers: Option<(i64, i64)>, street: Option<&str>) -> EditResult {
    let ways = selected_ways(edit.dataset(), selection);
    let [way_index] = ways[..] else { return Err(i18n::tr!("Select a building").into()) };
    let way = edit.dataset().ways[way_index as usize].clone();
    let corners = ring_nodes(&way).to_vec();
    if !way.is_closed() || corners.len() != 4 {
        return Err(i18n::tr!("The building must have exactly 4 corners").into());
    }
    if parts < 2 {
        return Err(i18n::tr!("At least 2 houses").into());
    }
    let corner_points: Vec<[f64; 2]> = corners.iter().map(|&node| node_position(edit.dataset(), node)).collect();
    // Long sides: 0→1 and 3→2, or 1→2 and 0→3.
    let first_pair_longer = distance(corner_points[0], corner_points[1]) + distance(corner_points[2], corner_points[3])
        >= distance(corner_points[1], corner_points[2]) + distance(corner_points[3], corner_points[0]);
    let (side_a_start, side_a_end, side_b_start, side_b_end) = if first_pair_longer { (0, 1, 3, 2) } else { (1, 2, 0, 3) };
    let mut side_a = vec![corners[side_a_start]];
    let mut side_b = vec![corners[side_b_start]];
    for k in 1..parts {
        let fraction = k as f64 / parts as f64;
        side_a.push(edit.add_node(lerp(corner_points[side_a_start], corner_points[side_a_end], fraction), Tags::default()));
        side_b.push(edit.add_node(lerp(corner_points[side_b_start], corner_points[side_b_end], fraction), Tags::default()));
    }
    side_a.push(corners[side_a_end]);
    side_b.push(corners[side_b_end]);
    let base_tags: Vec<(String, String)> =
        edit.dataset().tag_pairs(Primitive::Way(way_index)).into_iter().filter(|(key, _)| key != "addr:housenumber").collect();
    for k in 0..parts {
        let house_nodes = vec![side_a[k], side_a[k + 1], side_b[k + 1], side_b[k], side_a[k]];
        let mut house_tags = base_tags.clone();
        if let Some((first_number, step)) = numbers {
            house_tags.push(("addr:housenumber".into(), (first_number + step * k as i64).to_string()));
        }
        if let Some(street_name) = street.filter(|name| !name.trim().is_empty()) {
            house_tags.retain(|(key, _)| key != "addr:street");
            house_tags.push(("addr:street".into(), street_name.trim().into()));
        }
        let house_tags = edit.intern_tags(&house_tags);
        if k == 0 {
            edit.set_way_nodes(way_index, house_nodes);
            edit.set_tags(Primitive::Way(way_index), house_tags);
        } else {
            edit.add_way(house_nodes, house_tags);
        }
    }
    Ok(())
}

/// Ctrl+Alt+Shift+V: reverses the house numbers of the selected houses along the row.
pub fn reverse_terrace(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    // (way, centre, house number)
    let mut houses: Vec<(u32, [f64; 2], String)> = selected_ways(dataset, selection)
        .into_iter()
        .filter_map(|way_index| {
            let house_number = dataset.tag(Primitive::Way(way_index), "addr:housenumber")?.to_string();
            let outline = ring_nodes(&dataset.ways[way_index as usize]);
            let count = outline.len() as f64;
            let center = outline.iter().fold([0.0, 0.0], |sum, &node| {
                let position = node_position(dataset, node);
                [sum[0] + position[0] / count, sum[1] + position[1] / count]
            });
            Some((way_index, center, house_number))
        })
        .collect();
    if houses.len() < 2 {
        return Err(i18n::tr!("Select at least 2 numbered houses").into());
    }
    let (min_x, max_x) = houses.iter().fold((f64::MAX, f64::MIN), |(min, max), house| (min.min(house.1[0]), max.max(house.1[0])));
    let (min_y, max_y) = houses.iter().fold((f64::MAX, f64::MIN), |(min, max), house| (min.min(house.1[1]), max.max(house.1[1])));
    let row_along_x = max_x - min_x >= max_y - min_y;
    houses.sort_by(|a, b| if row_along_x { a.1[0].total_cmp(&b.1[0]) } else { a.1[1].total_cmp(&b.1[1]) });
    let reversed_numbers: Vec<String> = houses.iter().rev().map(|house| house.2.clone()).collect();
    for (house, number) in houses.iter().zip(reversed_numbers) {
        edit.set_tag(Primitive::Way(house.0), "addr:housenumber", Some(&number));
    }
    Ok(())
}

/// X (extrude mode): pushes segment `segment` (nodes `segment` and `segment + 1`) of `way` by `offset`, in Mercator
/// metres. `translate`: moves the segment's two nodes. Otherwise two new nodes are inserted between them, so the
/// way gains a rectangle on that side; a lone segment becomes a closed rectangle.
pub fn extrude(edit: &mut Edit, way: u32, segment: usize, offset: [f64; 2], translate: bool) -> EditResult {
    let nodes = edit.dataset().ways[way as usize].nodes.clone();
    let (Some(&a), Some(&b)) = (nodes.get(segment), nodes.get(segment + 1)) else { return Err(i18n::tr!("no such segment").into()) };
    let pushed = |node: u32| {
        let position = node_position(edit.dataset(), node);
        [position[0] + offset[0], position[1] + offset[1]]
    };
    let (pushed_a, pushed_b) = (pushed(a), pushed(b));
    if translate {
        edit.move_node(a, pushed_a);
        edit.move_node(b, pushed_b);
        return Ok(());
    }
    let (new_a, new_b) = (edit.add_node(pushed_a, Tags::default()), edit.add_node(pushed_b, Tags::default()));
    let mut extruded = nodes.clone();
    extruded.splice(segment + 1..segment + 1, [new_a, new_b]);
    if nodes.len() == 2 {
        extruded.push(a);
    }
    edit.set_way_nodes(way, extruded);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dataset_from_xml(xml: &str) -> DataSet {
        read_osm(&format!("<osm>{xml}</osm>")).unwrap()
    }
    fn node_xml(id: i64, lat: f64, lon: f64) -> String {
        format!("<node id='{id}' version='1' lat='{lat}' lon='{lon}'/>")
    }
    fn way_xml(id: i64, node_refs: &[i64], tags: &str) -> String {
        let nd_elements: String = node_refs.iter().map(|node_ref| format!("<nd ref='{node_ref}'/>")).collect();
        format!("<way id='{id}' version='1'>{nd_elements}{tags}</way>")
    }
    fn run(dataset: &mut DataSet, selection: &[Primitive], action: impl FnOnce(&mut Edit, &[Primitive]) -> EditResult) {
        let mut edit = dataset.edit();
        action(&mut edit, selection).unwrap();
        edit.commit("t");
    }
    fn way_index_of(dataset: &DataSet, id: i64) -> u32 {
        let Some(Primitive::Way(way_index)) = dataset.by_id(Kind::Way, id) else { panic!() };
        way_index
    }

    #[test]
    fn distribute_spreads_evenly() {
        let mut dataset =
            dataset_from_xml(&format!("{}{}{}{}", node_xml(1, 0.0, 0.0), node_xml(2, 0.0, 0.001), node_xml(3, 0.0, 0.0025), node_xml(4, 0.0, 0.003)));
        let selection: Vec<Primitive> = (0..4).map(Primitive::Node).collect();
        run(&mut dataset, &selection, distribute);
        let xs: Vec<f64> = (0..4).map(|i| dataset.nodes[i].pos[0]).collect();
        assert!(((xs[1] - xs[0]) - (xs[3] - xs[2])).abs() < 1e-6 && ((xs[2] - xs[1]) - (xs[1] - xs[0])).abs() < 1e-6, "{xs:?}");
    }

    #[test]
    fn symmetry_reflects_across_axis() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.001, 0.0),
            node_xml(3, 0.0, 0.001),
            node_xml(4, 0.001, 0.001),
            way_xml(10, &[3, 4], "")
        ));
        let axis_x = dataset.nodes[0].pos[0];
        let x_before = dataset.nodes[2].pos[0];
        run(&mut dataset, &[Primitive::Node(0), Primitive::Node(1), Primitive::Way(0)], symmetry);
        assert!((dataset.nodes[2].pos[0] - (2.0 * axis_x - x_before)).abs() < 1e-6);
    }

    #[test]
    fn multipolygon_with_hole() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.01),
            node_xml(3, 0.01, 0.01),
            node_xml(4, 0.01, 0.0),
            node_xml(5, 0.004, 0.004),
            node_xml(6, 0.004, 0.006),
            node_xml(7, 0.006, 0.006),
            way_xml(10, &[1, 2, 3], "<tag k='landuse' v='grass'/>"),
            way_xml(11, &[3, 4, 1], "<tag k='landuse' v='grass'/>"),
            way_xml(12, &[5, 6, 7, 5], "")
        ));
        run(&mut dataset, &[Primitive::Way(0), Primitive::Way(1), Primitive::Way(2)], create_multipolygon);
        let relation = Primitive::Relation(0);
        assert_eq!(dataset.tag(relation, "type"), Some("multipolygon"));
        assert_eq!(dataset.tag(relation, "landuse"), Some("grass"));
        assert!(dataset.tags(Primitive::Way(0)).is_empty());
        let roles: Vec<&str> = dataset.relations[0].members.iter().map(|member| dataset.strings.str(member.role)).collect();
        assert_eq!(roles.iter().filter(|role| **role == "inner").count(), 1, "{roles:?}");
    }

    #[test]
    fn crossing_ways_get_a_node() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.01, 0.01),
            node_xml(3, 0.0, 0.01),
            node_xml(4, 0.01, 0.0),
            way_xml(10, &[1, 2], ""),
            way_xml(11, &[3, 4], "")
        ));
        run(&mut dataset, &[Primitive::Way(0), Primitive::Way(1)], add_intersections);
        assert_eq!(dataset.ways[0].nodes.len(), 3);
        assert_eq!(dataset.ways[0].nodes[1], dataset.ways[1].nodes[1]);
    }

    #[test]
    fn split_area_between_two_nodes() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.01),
            node_xml(3, 0.0, 0.02),
            node_xml(4, 0.01, 0.02),
            node_xml(5, 0.01, 0.01),
            node_xml(6, 0.01, 0.0),
            way_xml(10, &[1, 2, 3, 4, 5, 6, 1], "<tag k='building' v='yes'/>")
        ));
        run(&mut dataset, &[Primitive::Way(0), Primitive::Node(1), Primitive::Node(4)], split_object);
        assert_eq!(dataset.ways.len(), 2);
        assert!(dataset.ways.iter().all(|way| way.is_closed() && way.nodes.len() == 5));
        assert_eq!(dataset.tag(Primitive::Way(1), "building"), Some("yes"));
    }

    #[test]
    fn terrace_and_reverse() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.003),
            node_xml(3, 0.001, 0.003),
            node_xml(4, 0.001, 0.0),
            way_xml(10, &[1, 2, 3, 4, 1], "<tag k='building' v='house'/>")
        ));
        run(&mut dataset, &[Primitive::Way(0)], |edit, selection| terrace(edit, selection, 3, Some((2, 2)), Some("Rue A")));
        assert_eq!(dataset.ways.len(), 3);
        let numbers: Vec<&str> = (0..3).map(|way_index| dataset.tag(Primitive::Way(way_index), "addr:housenumber").unwrap()).collect();
        assert_eq!(numbers, ["2", "4", "6"]);
        run(&mut dataset, &[Primitive::Way(0), Primitive::Way(1), Primitive::Way(2)], reverse_terrace);
        assert_eq!(dataset.tag(Primitive::Way(0), "addr:housenumber"), Some("6"));
        assert_eq!(dataset.tag(Primitive::Way(2), "addr:street"), Some("Rue A"));
    }

    #[test]
    fn replace_keeps_old_id() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.001),
            node_xml(3, 0.001, 0.0),
            node_xml(4, 0.001, 0.001),
            way_xml(10, &[1, 2], "<tag k='highway' v='path'/>"),
            way_xml(-5, &[3, 4], "<tag k='surface' v='dirt'/>")
        ));
        let new_way = way_index_of(&dataset, -5);
        run(&mut dataset, &[Primitive::Way(0), Primitive::Way(new_way)], replace_geometry);
        let old_way = way_index_of(&dataset, 10);
        assert_eq!(dataset.ways[old_way as usize].nodes, vec![2, 3]);
        assert_eq!(dataset.tag(Primitive::Way(old_way), "surface"), Some("dirt"));
        assert!(!dataset.is_live(Primitive::Way(new_way)) && !dataset.is_live(Primitive::Node(0)));
    }

    #[test]
    fn extract_and_disconnect() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.001),
            node_xml(3, 0.0, 0.002),
            way_xml(10, &[1, 2, 3], "")
        ));
        run(&mut dataset, &[Primitive::Node(1)], extract_node);
        assert!(!dataset.ways[0].nodes.contains(&1) && dataset.ways[0].nodes.len() == 3);
        let middle_node = dataset.ways[0].nodes[1];
        run(&mut dataset, &[Primitive::Node(middle_node)], disconnect);
        assert_eq!(dataset.ways[0].nodes, vec![0, 2]);
    }
    #[test]
    fn extrude_segment_into_rectangle_or_translate_it() {
        let xml = format!("{}{}{}", node_xml(1, 0.0, 0.0), node_xml(2, 0.0, 0.001), way_xml(10, &[1, 2], ""));
        let mut dataset = dataset_from_xml(&xml);
        let way = match dataset.by_id(Kind::Way, 10) { Some(Primitive::Way(way)) => way, _ => unreachable!() };
        let mut edit = dataset.edit();
        extrude(&mut edit, way, 0, [0.0, 50.0], false).unwrap();
        edit.commit("extrude");
        let nodes = dataset.ways[way as usize].nodes.clone();
        assert_eq!(nodes.len(), 5);
        assert!(dataset.ways[way as usize].is_closed());
        assert!((dataset.nodes[nodes[1] as usize].pos[1] - dataset.nodes[nodes[0] as usize].pos[1] - 50.0).abs() < 1e-9);
        let before = dataset.nodes[nodes[1] as usize].pos;
        let mut edit = dataset.edit();
        extrude(&mut edit, way, 1, [10.0, 0.0], true).unwrap();
        edit.commit("move");
        assert_eq!(dataset.ways[way as usize].nodes.len(), 5);
        assert!((dataset.nodes[nodes[1] as usize].pos[0] - before[0] - 10.0).abs() < 1e-9);
    }

    #[test]
    fn align_way_nodes_between_two_selected_or_around_one() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.001),
            node_xml(3, 0.0005, 0.002),
            node_xml(4, 0.0, 0.003),
            node_xml(5, 0.0007, 0.004),
            way_xml(10, &[1, 2, 3, 4, 5], "")
        ));
        run(&mut dataset, &[Primitive::Node(1), Primitive::Node(3)], align_way_nodes);
        assert!((dataset.nodes[2].pos[1] - dataset.nodes[1].pos[1]).abs() < 1e-6);
        assert!(dataset.nodes[4].pos[1] > dataset.nodes[1].pos[1] + 1.0, "nodes outside the stretch stay");
        run(&mut dataset, &[Primitive::Node(3)], align_way_nodes);
        let (a, b, c) = (dataset.nodes[2].pos, dataset.nodes[3].pos, dataset.nodes[4].pos);
        assert!(((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() < 1e-3);
    }

    fn relation_xml(id: i64, members: &[(&str, i64, &str)], tags: &str) -> String {
        let member_elements: String =
            members.iter().map(|(kind, member_ref, role)| format!("<member type='{kind}' ref='{member_ref}' role='{role}'/>")).collect();
        format!("<relation id='{id}' version='1'>{member_elements}{tags}</relation>")
    }

    #[test]
    fn unglue_relation_replace_membership_and_paste_relations() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.001),
            node_xml(3, 0.0, 0.002),
            way_xml(10, &[1, 2], "<tag k='highway' v='residential'/>"),
            way_xml(11, &[2, 3], "<tag k='highway' v='residential'/>"),
            relation_xml(20, &[("way", 10, "forward")], "<tag k='type' v='route'/>"),
            relation_xml(21, &[("way", 10, "")], "<tag k='type' v='associatedStreet'/>"),
            relation_xml(22, &[("way", 10, "outer")], "")
        ));
        let member_ids = |dataset: &DataSet, relation: u32| dataset.relations[relation as usize].members.iter().map(|member| member.id).collect::<Vec<_>>();
        run(&mut dataset, &[Primitive::Way(1)], |edit, _| paste_relations(edit, &[Primitive::Way(1)], &[Primitive::Way(0)]));
        assert_eq!(member_ids(&dataset, 0), vec![10, 11]);
        assert_eq!(dataset.strings.str(dataset.relations[0].members[1].role), "forward");
        assert_eq!(dataset.strings.str(dataset.relations[1].members[1].role), "street");
        run(&mut dataset, &[Primitive::Way(0), Primitive::Way(1)], |edit, _| {
            edit.set_members(2, vec![]);
            Ok(())
        });
        run(&mut dataset, &[Primitive::Way(0)], unglue_relation);
        assert_eq!(member_ids(&dataset, 0), vec![10, 11], "the first relation keeps the original");
        let copy_id = member_ids(&dataset, 1)[0];
        assert!(copy_id < 0);
        let copy = way_index_of(&dataset, copy_id);
        assert_eq!(dataset.ways[copy as usize].nodes, dataset.ways[0].nodes);
        assert_eq!(dataset.tag(Primitive::Way(copy), "highway"), Some("residential"));
        run(&mut dataset, &[Primitive::Way(1), Primitive::Way(0)], replace_membership);
        assert_eq!(member_ids(&dataset, 0), vec![10, 10]);
        assert_eq!(member_ids(&dataset, 1), vec![copy_id, 10]);
    }
}
