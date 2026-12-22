//! Editing actions. Each takes an open `Edit` (the caller commits it, one undo step per action) and returns
//! a user-facing error when the selection does not fit.

use crate::*;
use std::f64::consts::TAU;

pub type EditResult = Result<(), String>;

/// The way's nodes without the closing repeat of a closed way.
pub(crate) fn ring_nodes(way: &Way) -> &[u32] {
    if way.is_closed() { &way.nodes[..way.nodes.len() - 1] } else { &way.nodes }
}

pub(crate) fn selected_ways(dataset: &DataSet, selection: &[Primitive]) -> Vec<u32> {
    selection
        .iter()
        .filter_map(|prim| if let Primitive::Way(way_index) = *prim { Some(way_index) } else { None })
        .filter(|&way_index| !dataset.ways[way_index as usize].meta.deleted)
        .collect()
}

pub(crate) fn selected_nodes(dataset: &DataSet, selection: &[Primitive]) -> Vec<u32> {
    selection
        .iter()
        .filter_map(|prim| if let Primitive::Node(node_index) = *prim { Some(node_index) } else { None })
        .filter(|&node_index| !dataset.nodes[node_index as usize].meta.deleted)
        .collect()
}

/// Way node list after replacing nodes with `replacement` (None = remove), dropping consecutive repeats.
/// Returns None when the way no longer has 2 distinct nodes.
pub(crate) fn remap_way_nodes(way: &Way, replacement: impl Fn(u32) -> Option<u32>) -> Option<Vec<u32>> {
    let closed = way.is_closed();
    let mut remapped: Vec<u32> = Vec::with_capacity(way.nodes.len());
    for &node in ring_nodes(way) {
        if let Some(new_node) = replacement(node) {
            if remapped.last() != Some(&new_node) {
                remapped.push(new_node);
            }
        }
    }
    if closed {
        while remapped.len() > 1 && remapped.first() == remapped.last() {
            remapped.pop();
        }
        if remapped.len() >= 3 {
            remapped.push(remapped[0]);
        }
    }
    (remapped.len() >= 2).then_some(remapped)
}

/// In every relation holding `from`, replaces it with `to`, or removes it when `to` is None or already a member.
/// Relations left empty are deleted.
pub(crate) fn replace_relation_member(edit: &mut Edit, from: Primitive, to: Option<Primitive>) {
    let relations = edit.dataset().parent_relations(from);
    replace_relation_member_in(edit, from, to, &relations);
}

/// `replace_relation_member` limited to `relations`, the relations known to hold `from` (see `relations_by_member`).
fn replace_relation_member_in(edit: &mut Edit, from: Primitive, to: Option<Primitive>, relations: &[u32]) {
    let (kind, from_id) = (from.kind(), edit.dataset().meta(from).id);
    let to_id = to.map(|target| edit.dataset().meta(target).id);
    for &relation_index in relations {
        let relation = &edit.dataset().relations[relation_index as usize];
        if relation.meta.deleted || !relation.members.iter().any(|member| member.kind == kind && member.id == from_id) {
            continue;
        }
        let mut members = relation.members.clone();
        let already_member = to_id.is_some_and(|target_id| members.iter().any(|member| member.kind == kind && member.id == target_id));
        match to_id {
            Some(target_id) if !already_member => {
                members.iter_mut().filter(|member| member.kind == kind && member.id == from_id).for_each(|member| member.id = target_id)
            }
            _ => members.retain(|member| !(member.kind == kind && member.id == from_id)),
        }
        if members.is_empty() {
            edit.delete(Primitive::Relation(relation_index));
        } else {
            edit.set_members(relation_index, members);
        }
    }
}

/// Member (kind, id) -> live relations holding it, built once instead of scanning every relation per object.
fn relations_by_member(dataset: &DataSet) -> AHashMap<(Kind, i64), Vec<u32>> {
    let mut index: AHashMap<(Kind, i64), Vec<u32>> = AHashMap::new();
    for (relation_index, relation) in dataset.relations.iter().enumerate().filter(|(_, relation)| !relation.meta.deleted) {
        for member in &relation.members {
            let holders = index.entry((member.kind, member.id)).or_default();
            if holders.last() != Some(&(relation_index as u32)) {
                holders.push(relation_index as u32);
            }
        }
    }
    index
}

/// Deletes the selection and what only it used: untagged nodes of deleted ways, ways left with
/// fewer than 2 nodes, empty relations. Removes deleted members from relations.
pub fn delete(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let mut to_delete: AHashSet<Primitive> = selection.iter().copied().filter(|&prim| dataset.is_live(prim)).collect();
    if to_delete.is_empty() {
        return Err(i18n::tr!("Nothing to delete").into());
    }
    let member_index = relations_by_member(dataset);
    let no_relations: Vec<u32> = Vec::new();
    let relations_of = |dataset: &DataSet, prim: Primitive| member_index.get(&(prim.kind(), dataset.meta(prim).id)).unwrap_or(&no_relations);
    let in_live_relation =
        |dataset: &DataSet, prim: Primitive| relations_of(dataset, prim).iter().any(|&relation_index| !dataset.relations[relation_index as usize].meta.deleted);
    for way_index in selected_ways(dataset, selection) {
        for &node_index in &dataset.ways[way_index as usize].nodes {
            let node = Primitive::Node(node_index);
            let only_in_deleted_ways = dataset.parent_ways(node_index).iter().all(|&parent| to_delete.contains(&Primitive::Way(parent)));
            if dataset.tags(node).is_empty() && only_in_deleted_ways && !in_live_relation(dataset, node) {
                to_delete.insert(node);
            }
        }
    }
    let deleted_nodes: Vec<u32> =
        to_delete.iter().filter_map(|prim| if let Primitive::Node(node_index) = *prim { Some(node_index) } else { None }).collect();
    let mut shortened_ways: AHashSet<u32> = AHashSet::new();
    for &node_index in &deleted_nodes {
        shortened_ways.extend(edit.dataset().parent_ways(node_index).into_iter().filter(|&way_index| !to_delete.contains(&Primitive::Way(way_index))));
    }
    for way_index in shortened_ways {
        match remap_way_nodes(&edit.dataset().ways[way_index as usize], |node| (!to_delete.contains(&Primitive::Node(node))).then_some(node)) {
            Some(remaining_nodes) => edit.set_way_nodes(way_index, remaining_nodes),
            None => {
                let former_nodes: Vec<u32> = edit.dataset().ways[way_index as usize].nodes.clone();
                to_delete.insert(Primitive::Way(way_index));
                let relations = relations_of(edit.dataset(), Primitive::Way(way_index)).clone();
                replace_relation_member_in(edit, Primitive::Way(way_index), None, &relations);
                edit.delete(Primitive::Way(way_index));
                for node_index in former_nodes {
                    let node = Primitive::Node(node_index);
                    let dataset = edit.dataset();
                    if !to_delete.contains(&node) && dataset.tags(node).is_empty() && dataset.parent_ways(node_index).is_empty() && !in_live_relation(dataset, node) {
                        to_delete.insert(node);
                    }
                }
            }
        }
    }
    let mut deletion_order: Vec<Primitive> = to_delete.into_iter().collect();
    deletion_order.sort(); // nodes, then ways, then relations; deleted in reverse so parents go first
    for &prim in deletion_order.iter().rev() {
        if edit.dataset().is_live(prim) {
            let relations = relations_of(edit.dataset(), prim).clone();
            replace_relation_member_in(edit, prim, None, &relations);
            edit.delete(prim);
        }
    }
    Ok(())
}

fn rotate(point: [f64; 2], angle: f64) -> [f64; 2] {
    let (sin, cos) = angle.sin_cos();
    [point[0] * cos - point[1] * sin, point[0] * sin + point[1] * cos]
}

fn centroid(points: &[[f64; 2]]) -> [f64; 2] {
    let count = points.len() as f64;
    points.iter().fold([0.0, 0.0], |sum, point| [sum[0] + point[0] / count, sum[1] + point[1] / count])
}

/// Q: makes every corner of each selected way a right angle (or straight).
pub fn orthogonalize(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let ways = selected_ways(edit.dataset(), selection);
    if ways.is_empty() {
        return Err(i18n::tr!("Select one or more ways").into());
    }
    for way_index in ways {
        let way = edit.dataset().ways[way_index as usize].clone();
        let closed = way.is_closed();
        let node_ids = ring_nodes(&way).to_vec();
        let node_count = node_ids.len();
        if node_count < 3 {
            return Err(i18n::tr!("A way to orthogonalize needs at least 3 nodes").into());
        }
        let points: Vec<[f64; 2]> = node_ids.iter().map(|&node| edit.dataset().nodes[node as usize].pos).collect();
        let center = centroid(&points);
        let edge_count = if closed { node_count } else { node_count - 1 };
        let edge = |corners: &[[f64; 2]], i: usize| (corners[i], corners[(i + 1) % node_count]);
        // Main direction: length-weighted mean of the edge angles taken modulo 90° (angle × 4 on the unit circle).
        let (mut sum_x, mut sum_y) = (0.0, 0.0);
        for i in 0..edge_count {
            let (start, end) = edge(&points, i);
            let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
            let (length, angle) = (dx.hypot(dy), dy.atan2(dx));
            sum_x += length * (4.0 * angle).cos();
            sum_y += length * (4.0 * angle).sin();
        }
        let main_angle = sum_y.atan2(sum_x) / 4.0;
        // Work in a frame where the main direction is the x axis.
        let mut aligned: Vec<[f64; 2]> =
            points.iter().map(|point| rotate([point[0] - center[0], point[1] - center[1]], -main_angle)).collect();
        let horizontal: Vec<bool> = (0..edge_count)
            .map(|i| {
                let (start, end) = edge(&aligned, i);
                (end[0] - start[0]).abs() >= (end[1] - start[1]).abs()
            })
            .collect();
        let first_edge = if closed {
            match (0..edge_count).find(|&i| horizontal[i] != horizontal[(i + edge_count - 1) % edge_count]) {
                Some(corner_edge) => corner_edge,
                None => return Err(i18n::tr!("The way is already straight").into()),
            }
        } else {
            0
        };
        // Runs of consecutive edges with the same direction: (horizontal, edge indices).
        let mut runs: Vec<(bool, Vec<usize>)> = Vec::new();
        for offset in 0..edge_count {
            let i = (first_edge + offset) % edge_count;
            match runs.last_mut() {
                Some(run) if run.0 == horizontal[i] => run.1.push(i),
                _ => runs.push((horizontal[i], vec![i])),
            }
        }
        // Each run becomes one straight line at the length-weighted mean of its edges' positions.
        let mut fixed_x: Vec<Option<f64>> = vec![None; node_count];
        let mut fixed_y: Vec<Option<f64>> = vec![None; node_count];
        for (is_horizontal, edges) in &runs {
            let (mut weighted_sum, mut total_length) = (0.0, 0.0);
            for &i in edges {
                let (start, end) = edge(&aligned, i);
                let length = (end[0] - start[0]).hypot(end[1] - start[1]).max(1e-9);
                let offset = if *is_horizontal { (start[1] + end[1]) / 2.0 } else { (start[0] + end[0]) / 2.0 };
                weighted_sum += offset * length;
                total_length += length;
            }
            let line_offset = weighted_sum / total_length;
            for &i in edges {
                for j in [i, (i + 1) % node_count] {
                    if *is_horizontal { fixed_y[j] = Some(line_offset) } else { fixed_x[j] = Some(line_offset) }
                }
            }
        }
        for j in 0..node_count {
            if let Some(x) = fixed_x[j] {
                aligned[j][0] = x;
            }
            if let Some(y) = fixed_y[j] {
                aligned[j][1] = y;
            }
        }
        for (j, &node) in node_ids.iter().enumerate() {
            let rotated_back = rotate(aligned[j], main_angle);
            edit.move_node(node, [rotated_back[0] + center[0], rotated_back[1] + center[1]]);
        }
    }
    Ok(())
}

/// O: places the nodes of a closed way evenly on a circle.
pub fn circle(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let ways = selected_ways(edit.dataset(), selection);
    let [way_index] = ways[..] else { return Err(i18n::tr!("Select a closed way").into()) };
    let way = edit.dataset().ways[way_index as usize].clone();
    if !way.is_closed() {
        return Err(i18n::tr!("Select a closed way").into());
    }
    let node_ids = ring_nodes(&way).to_vec();
    let points: Vec<[f64; 2]> = node_ids.iter().map(|&node| edit.dataset().nodes[node as usize].pos).collect();
    let count = points.len();
    // Polygon centroid (shoelace); falls back to the mean of the nodes for a degenerate ring.
    let (mut double_area, mut centroid_x, mut centroid_y) = (0.0, 0.0, 0.0);
    for i in 0..count {
        let (current, next) = (points[i], points[(i + 1) % count]);
        let cross = current[0] * next[1] - next[0] * current[1];
        double_area += cross;
        centroid_x += (current[0] + next[0]) * cross;
        centroid_y += (current[1] + next[1]) * cross;
    }
    let center = if double_area.abs() < 1e-9 {
        centroid(&points)
    } else {
        [centroid_x / (3.0 * double_area), centroid_y / (3.0 * double_area)]
    };
    let radius = points.iter().map(|point| (point[0] - center[0]).hypot(point[1] - center[1])).sum::<f64>() / count as f64;
    let first_angle = (points[0][1] - center[1]).atan2(points[0][0] - center[0]);
    let direction = if double_area >= 0.0 { 1.0 } else { -1.0 };
    for (i, &node) in node_ids.iter().enumerate() {
        let angle = first_angle + direction * TAU * i as f64 / count as f64;
        edit.move_node(node, [center[0] + radius * angle.cos(), center[1] + radius * angle.sin()]);
    }
    Ok(())
}

/// Weighted least squares: the [a, b, c] for which a·x + b·y + c is closest to `target` at the given (x, y).
/// None when the points do not determine it (aligned).
fn fit_plane(samples: impl Iterator<Item = ([f64; 2], f64, f64)>) -> Option<[f64; 3]> {
    let (mut matrix, mut right_side) = ([[0.0; 3]; 3], [0.0; 3]);
    for ([x, y], target, weight) in samples {
        let row = [x, y, 1.0];
        for i in 0..3 {
            for j in 0..3 {
                matrix[i][j] += weight * row[i] * row[j];
            }
            right_side[i] += weight * row[i] * target;
        }
    }
    let determinant = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let divisor = determinant(&matrix);
    if divisor.abs() <= 1e-12 * matrix[0][0].max(matrix[1][1]).max(matrix[2][2]).powi(3) {
        return None;
    }
    Some(std::array::from_fn(|column| {
        let mut replaced = matrix;
        for i in 0..3 {
            replaced[i][column] = right_side[i];
        }
        determinant(&replaced) / divisor
    }))
}

/// The circle (centre, radius) that most of the points are close to: the sum of the distances to it is
/// minimised, not of their squares, so a few stray points barely pull it. None when the points are aligned.
fn best_circle(points: &[[f64; 2]]) -> Option<([f64; 2], f64)> {
    // around the origin and about 1 in size, for precision: Mercator coordinates are in the millions
    let origin = centroid(points);
    let scale = points.iter().map(|point| (point[0] - origin[0]).hypot(point[1] - origin[1])).fold(0.0, f64::max);
    if scale == 0.0 {
        return None;
    }
    let local: Vec<[f64; 2]> = points.iter().map(|point| [(point[0] - origin[0]) / scale, (point[1] - origin[1]) / scale]).collect();
    // start: x² + y² = 2·cx·x + 2·cy·y + (r² - cx² - cy²) is linear in its unknowns
    let [double_x, double_y, constant] = fit_plane(local.iter().map(|&[x, y]| ([x, y], x * x + y * y, 1.0)))?;
    let mut center = [double_x / 2.0, double_y / 2.0];
    let mut radius = (constant + center[0] * center[0] + center[1] * center[1]).sqrt();
    let total_distance = |center: [f64; 2], radius: f64| {
        local.iter().map(|point| ((point[0] - center[0]).hypot(point[1] - center[1]) - radius).abs()).sum::<f64>()
    };
    let mut best = (total_distance(center, radius), center, radius);
    // Gauss-Newton steps, each point weighted by the inverse of its distance to the current circle
    for _ in 0..50 {
        let samples = local.iter().map(|point| {
            let (dx, dy) = (point[0] - center[0], point[1] - center[1]);
            let from_center = dx.hypot(dy).max(1e-9);
            ([dx / from_center, dy / from_center], from_center, 1.0 / (from_center - radius).abs().max(1e-6))
        });
        let Some([step_x, step_y, new_radius]) = fit_plane(samples) else { break };
        center = [center[0] + step_x, center[1] + step_y];
        radius = new_radius;
        let total = total_distance(center, radius);
        if radius > 0.0 && total < best.0 {
            best = (total, center, radius);
        }
    }
    let (_, center, radius) = best;
    Some(([origin[0] + center[0] * scale, origin[1] + center[1] * scale], radius * scale))
}

/// Alt+O: moves the selected nodes (or, when none is, the nodes of the selected way) onto the circle that fits
/// them best. Each moves straight towards or away from the centre, so their spacing is kept.
pub fn fit_circle(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let mut node_ids = selected_nodes(dataset, selection);
    if node_ids.is_empty() {
        if let [way_index] = selected_ways(dataset, selection)[..] {
            node_ids = ring_nodes(&dataset.ways[way_index as usize]).to_vec();
        }
    }
    // there is always a circle through 3 nodes: nothing would move
    if node_ids.len() < 4 {
        return Err(i18n::tr!("Select at least 4 nodes, or a way that has them").into());
    }
    let points: Vec<[f64; 2]> = node_ids.iter().map(|&node| dataset.nodes[node as usize].pos).collect();
    let (center, radius) = best_circle(&points).ok_or(i18n::tr!("The nodes are aligned"))?;
    for (point, &node) in points.iter().zip(&node_ids) {
        let angle = (point[1] - center[1]).atan2(point[0] - center[0]);
        edit.move_node(node, [center[0] + radius * angle.cos(), center[1] + radius * angle.sin()]);
    }
    Ok(())
}

/// L: puts the selected nodes (or the nodes of the selected way) on the line through the two farthest ones.
pub fn align_line(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let mut node_ids = selected_nodes(dataset, selection);
    if node_ids.len() < 3 {
        if let [way_index] = selected_ways(dataset, selection)[..] {
            node_ids = ring_nodes(&dataset.ways[way_index as usize]).to_vec();
        }
    }
    if node_ids.len() < 3 {
        return Err(i18n::tr!("Select at least 3 nodes or a way").into());
    }
    let points: Vec<[f64; 2]> = node_ids.iter().map(|&node| dataset.nodes[node as usize].pos).collect();
    let (mut longest, mut farthest_pair) = (-1.0, (0, 1));
    for i in 0..points.len() {
        for j in i + 1..points.len() {
            let distance = (points[i][0] - points[j][0]).hypot(points[i][1] - points[j][1]);
            if distance > longest {
                longest = distance;
                farthest_pair = (i, j);
            }
        }
    }
    let (start, end) = (points[farthest_pair.0], points[farthest_pair.1]);
    let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
    let squared_length = dx * dx + dy * dy;
    if squared_length == 0.0 {
        return Err(i18n::tr!("The nodes are all at the same position").into());
    }
    for (k, &node) in node_ids.iter().enumerate() {
        let point = points[k];
        let along = ((point[0] - start[0]) * dx + (point[1] - start[1]) * dy) / squared_length;
        edit.move_node(node, [start[0] + along * dx, start[1] + along * dy]);
    }
    Ok(())
}

/// R: reverses the node order of the selected ways.
pub fn reverse(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let ways = selected_ways(edit.dataset(), selection);
    if ways.is_empty() {
        return Err(i18n::tr!("Select one or more ways").into());
    }
    for way_index in ways {
        let mut nodes = edit.dataset().ways[way_index as usize].nodes.clone();
        nodes.reverse();
        edit.set_way_nodes(way_index, nodes);
    }
    Ok(())
}

/// P: splits a way at the selected node(s). Each new part gets the tags and the relation memberships.
pub fn split(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let dataset = edit.dataset();
    let split_nodes = selected_nodes(dataset, selection);
    if split_nodes.is_empty() {
        return Err(i18n::tr!("Select the node(s) to split at").into());
    }
    let chosen_ways = selected_ways(dataset, selection);
    let mut candidates: Vec<u32> = split_nodes
        .iter()
        .flat_map(|&node| dataset.parent_ways(node))
        .filter(|way_index| chosen_ways.is_empty() || chosen_ways.contains(way_index))
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    candidates.retain(|&way_index| {
        let way = &dataset.ways[way_index as usize];
        let is_interior =
            |node: &u32| if way.is_closed() { way.nodes.contains(node) } else { way.nodes[1..way.nodes.len() - 1].contains(node) };
        let interior_count = split_nodes.iter().filter(|node| is_interior(node)).count();
        if way.is_closed() { interior_count >= 2 } else { interior_count >= 1 }
    });
    let way_index = match candidates[..] {
        [way_index] => way_index,
        [] => return Err(i18n::tr!("No way to split at these nodes (a closed way needs 2 nodes)").into()),
        _ => return Err(i18n::tr!("Several ways pass through this node: also select the way to split").into()),
    };
    let way = dataset.ways[way_index as usize].clone();
    let mut node_list = way.nodes.clone();
    if way.is_closed() {
        // Start the ring at a split node so that every part is a contiguous run.
        let first_split = node_list.iter().position(|node| split_nodes.contains(node)).unwrap();
        node_list.pop();
        node_list.rotate_left(first_split);
        node_list.push(node_list[0]);
    }
    let mut parts: Vec<Vec<u32>> = vec![vec![node_list[0]]];
    for (i, &node) in node_list.iter().enumerate().skip(1) {
        parts.last_mut().unwrap().push(node);
        if i + 1 < node_list.len() && split_nodes.contains(&node) {
            parts.push(vec![node]);
        }
    }
    // The longest part keeps the original way (and its history).
    let kept_part = (0..parts.len()).max_by_key(|&i| parts[i].len()).unwrap();
    let relations = edit.dataset().parent_relations(Primitive::Way(way_index));
    let original_id = way.meta.id;
    let mut new_way_ids = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if i == kept_part {
            edit.set_way_nodes(way_index, part.clone());
        } else {
            let new_way = edit.add_way(part.clone(), way.tags.clone());
            new_way_ids.push(edit.dataset().ways[new_way as usize].meta.id);
        }
    }
    for relation_index in relations {
        let mut members = Vec::new();
        for member in &edit.dataset().relations[relation_index as usize].members {
            members.push(member.clone());
            if member.kind == Kind::Way && member.id == original_id {
                members.extend(new_way_ids.iter().map(|&id| Member { kind: Kind::Way, id, role: member.role }));
            }
        }
        edit.set_members(relation_index, members);
    }
    Ok(())
}

/// Union of the tags of `prims`; differing values are joined with ';' (as JOSM proposes).
pub fn merged_tags(edit: &mut Edit, prims: &[Primitive]) -> Tags {
    let mut values_by_key: Vec<(Symbol, Vec<Symbol>)> = Vec::new();
    for &prim in prims {
        for &(key, value) in &edit.dataset().tags(prim).0 {
            match values_by_key.iter_mut().find(|entry| entry.0 == key) {
                Some(entry) if !entry.1.contains(&value) => entry.1.push(value),
                Some(_) => {}
                None => values_by_key.push((key, vec![value])),
            }
        }
    }
    let pairs: Vec<(Symbol, Symbol)> = values_by_key
        .into_iter()
        .map(|(key, values)| {
            if values.len() == 1 {
                (key, values[0])
            } else {
                let joined = values.iter().map(|&value| edit.dataset().strings.str(value)).collect::<Vec<_>>().join(";");
                (key, edit.dataset.strings.intern(&joined))
            }
        })
        .collect();
    Tags(pairs)
}

/// The primitive with the smallest positive (already uploaded) id, else the first one.
pub(crate) fn oldest_primitive(dataset: &DataSet, prims: &[Primitive]) -> Primitive {
    *prims.iter().filter(|prim| dataset.meta(**prim).id > 0).min_by_key(|prim| dataset.meta(**prim).id).unwrap_or(&prims[0])
}

/// C: joins ways that share end nodes into one (kept on the oldest way).
pub fn combine(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let ways = selected_ways(edit.dataset(), selection);
    if ways.len() < 2 {
        return Err(i18n::tr!("Select at least 2 ways").into());
    }
    let dataset = edit.dataset();
    let mut remaining: Vec<u32> = ways[1..].to_vec();
    let mut chain = dataset.ways[ways[0] as usize].nodes.clone();
    while !remaining.is_empty() {
        // (index in `remaining`, nodes to add, whether they go at the end of the chain)
        let found = remaining.iter().enumerate().find_map(|(i, &way_index)| {
            let nodes = &dataset.ways[way_index as usize].nodes;
            let (way_first, way_last) = (nodes[0], *nodes.last().unwrap());
            let (chain_first, chain_last) = (chain[0], *chain.last().unwrap());
            if way_first == chain_last {
                Some((i, nodes[1..].to_vec(), true, false))
            } else if way_last == chain_last {
                Some((i, nodes[..nodes.len() - 1].iter().rev().copied().collect(), true, true))
            } else if way_last == chain_first {
                Some((i, nodes[..nodes.len() - 1].to_vec(), false, false))
            } else if way_first == chain_first {
                Some((i, nodes[1..].iter().rev().copied().collect(), false, true))
            } else {
                None
            }
        });
        let Some((i, part, at_end, reversed)) = found else {
            return Err(i18n::tr!("These ways do not connect end to end").into());
        };
        // the combined way keeps the first way's direction: a reversed oneway or sidewalk:left would now be wrong
        if reversed && has_direction_tags(dataset, remaining[i]) {
            return Err(i18n::tr!("Ways point in opposite directions: reverse one first").into());
        }
        if at_end {
            chain.extend(part);
        } else {
            let mut prepended = part;
            prepended.extend(chain);
            chain = prepended;
        }
        remaining.remove(i);
    }
    let prims: Vec<Primitive> = ways.iter().map(|&way_index| Primitive::Way(way_index)).collect();
    let target = oldest_primitive(edit.dataset(), &prims);
    let tags = merged_tags(edit, &prims);
    let Primitive::Way(target_way) = target else { unreachable!() };
    edit.set_way_nodes(target_way, chain);
    edit.set_tags(target, tags);
    for prim in prims.into_iter().filter(|&prim| prim != target) {
        replace_relation_member(edit, prim, Some(target));
        edit.delete(prim);
    }
    Ok(())
}

fn has_direction_tags(dataset: &DataSet, way_index: u32) -> bool {
    dataset.ways[way_index as usize].tags.0.iter().any(|&(key, _)| {
        let key = dataset.strings.str(key);
        key == "oneway" || ["left", "right", "forward", "backward"].iter().any(|word| key.contains(word))
    })
}

/// M: merges the selected nodes into the oldest one, placed at the last selected node.
pub fn merge_nodes(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    if nodes.len() < 2 {
        return Err(i18n::tr!("Select at least 2 nodes").into());
    }
    let prims: Vec<Primitive> = nodes.iter().map(|&node| Primitive::Node(node)).collect();
    let target = oldest_primitive(edit.dataset(), &prims);
    let Primitive::Node(target_node) = target else { unreachable!() };
    let merged_position = edit.dataset().nodes[*nodes.last().unwrap() as usize].pos;
    let tags = merged_tags(edit, &prims);
    let mut parent_ways: Vec<u32> = nodes.iter().flat_map(|&node| edit.dataset().parent_ways(node)).collect();
    parent_ways.sort_unstable();
    parent_ways.dedup();
    for way_index in parent_ways {
        let remapped = remap_way_nodes(&edit.dataset().ways[way_index as usize], |node| Some(if nodes.contains(&node) { target_node } else { node }));
        match remapped {
            Some(node_list) => edit.set_way_nodes(way_index, node_list),
            None => {
                replace_relation_member(edit, Primitive::Way(way_index), None);
                edit.delete(Primitive::Way(way_index));
            }
        }
    }
    edit.move_node(target_node, merged_position);
    edit.set_tags(target, tags);
    for prim in prims.into_iter().filter(|&prim| prim != target) {
        replace_relation_member(edit, prim, Some(target));
        edit.delete(prim);
    }
    Ok(())
}

/// Inserts `node` between `a` and `b` in every way where they follow each other (in either order), so that ways
/// sharing that segment, like two buildings side by side, stay joined.
pub fn insert_into_segment(edit: &mut Edit, a: u32, b: u32, node: u32) {
    for way in edit.dataset().parent_ways(a) {
        let old_nodes = &edit.dataset().ways[way as usize].nodes;
        let mut new_nodes = Vec::with_capacity(old_nodes.len() + 1);
        for (i, &current) in old_nodes.iter().enumerate() {
            new_nodes.push(current);
            if let Some(&next) = old_nodes.get(i + 1)
                && ((current, next) == (a, b) || (current, next) == (b, a))
            {
                new_nodes.push(node);
            }
        }
        if new_nodes.len() != old_nodes.len() {
            edit.set_way_nodes(way, new_nodes);
        }
    }
}

/// J, like JOSM: inserts each selected node into the nearest way segment within `tolerance` (Mercator metres),
/// and into every other segment as near (one per way), so ways sharing that segment stay joined. With ways
/// selected, only their segments count.
pub fn join_node_to_way(edit: &mut Edit, selection: &[Primitive], tolerance: f64) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    if nodes.is_empty() {
        return Err(i18n::tr!("Select a node").into());
    }
    let chosen_ways = selected_ways(edit.dataset(), selection);
    let mut joined_any = false;
    for node in nodes {
        let dataset = edit.dataset();
        let position = dataset.nodes[node as usize].pos;
        let search_box = [position[0] - tolerance, position[1] - tolerance, position[0] + tolerance, position[1] + tolerance];
        let candidate_ways: Vec<u32> = if chosen_ways.is_empty() {
            dataset.query(search_box).filter_map(|prim| if let Primitive::Way(way_index) = prim { Some(way_index) } else { None }).collect()
        } else {
            chosen_ways.clone()
        };
        // nearest segment of each way: (distance, way, index of the segment's first node)
        let mut nearest_per_way: Vec<(f64, u32, usize)> = Vec::new();
        for way_index in candidate_ways {
            let way_nodes = &dataset.ways[way_index as usize].nodes;
            let nearest_segment = way_nodes
                .windows(2)
                .enumerate()
                .filter(|(_, segment)| !segment.contains(&node))
                .filter_map(|(i, segment)| {
                    let (distance, along) = distance_to_segment(position, dataset.nodes[segment[0] as usize].pos, dataset.nodes[segment[1] as usize].pos);
                    (distance <= tolerance && along > 0.0 && along < 1.0).then_some((distance, way_index, i))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            nearest_per_way.extend(nearest_segment);
        }
        let Some(min_distance) = nearest_per_way.iter().map(|candidate| candidate.0).min_by(f64::total_cmp) else { continue };
        // a millimetre apart: the same segment, shared by several ways
        for (_, way_index, segment) in nearest_per_way.into_iter().filter(|candidate| candidate.0 <= min_distance + 1e-3) {
            let mut node_list = edit.dataset().ways[way_index as usize].nodes.clone();
            node_list.insert(segment + 1, node);
            edit.set_way_nodes(way_index, node_list);
            joined_any = true;
        }
    }
    if joined_any { Ok(()) } else { Err(i18n::tr!("No way close enough to the node").into()) }
}

/// G, like JOSM: a node shared by several ways gets its own copy in some of them.
/// - a way, with some of its nodes (or alone: all its nodes): only that way gets copies;
/// - nodes alone: every parent way but one gets a copy, the original staying in an unmodified way if any.
pub fn unglue(edit: &mut Edit, selection: &[Primitive]) -> EditResult {
    let nodes = selected_nodes(edit.dataset(), selection);
    let ways = selected_ways(edit.dataset(), selection);
    let usage = i18n::tr!("Select either a node shared by several ways, or a way with some of its nodes");
    let shared = |edit: &Edit, node: u32| edit.dataset().parent_ways(node).len() >= 2;
    let mut unglued_any = false;
    match ways[..] {
        [way] => {
            let way_nodes = &edit.dataset().ways[way as usize].nodes;
            if nodes.iter().any(|node| !way_nodes.contains(node)) {
                return Err(usage.into());
            }
            let mut to_unglue = if nodes.is_empty() { ring_nodes(&edit.dataset().ways[way as usize]).to_vec() } else { nodes };
            to_unglue.sort_unstable();
            to_unglue.dedup();
            to_unglue.retain(|&node| shared(edit, node));
            for node in to_unglue {
                give_own_copy(edit, way, node);
                unglued_any = true;
            }
        }
        [] => {
            for node in nodes {
                let mut parent_ways = edit.dataset().parent_ways(node);
                // the original stays where it changes the least: an unmodified way first
                parent_ways.sort_by_key(|&way| edit.dataset().ways[way as usize].meta.modified);
                for way in parent_ways.into_iter().skip(1) {
                    give_own_copy(edit, way, node);
                    unglued_any = true;
                }
            }
        }
        _ => return Err(usage.into()),
    }
    if unglued_any { Ok(()) } else { Err(i18n::tr!("Select a node shared by several ways").into()) }
}

/// Replaces `node` in `way` (every occurrence, the closing one too) by a new untagged node at the same place.
fn give_own_copy(edit: &mut Edit, way: u32, node: u32) {
    let position = edit.dataset().nodes[node as usize].pos;
    let copy = edit.add_node(position, Tags::default());
    let node_list = edit.dataset().ways[way as usize].nodes.iter().map(|&other| if other == node { copy } else { other }).collect();
    edit.set_way_nodes(way, node_list);
}

/// Douglas–Peucker between `first` and `last`: marks in `keep` the points that deviate more than `tolerance`.
/// A point already kept (tagged, junction) also splits the range, so the line still passes through it.
fn douglas_peucker(points: &[[f64; 2]], keep: &mut [bool], first: usize, last: usize, tolerance: f64) {
    if last <= first + 1 {
        return;
    }
    let (mut farthest, mut max_distance) = (first, -1.0);
    for i in first + 1..last {
        let distance = distance_to_segment(points[i], points[first], points[last]).0;
        if distance > max_distance {
            max_distance = distance;
            farthest = i;
        }
    }
    if max_distance > tolerance || keep[farthest] {
        keep[farthest] = true;
        douglas_peucker(points, keep, first, farthest, tolerance);
        douglas_peucker(points, keep, farthest, last, tolerance);
    }
}

/// Shift+Y: removes nodes that deviate less than `metres` from the simplified line (Douglas–Peucker).
/// Tagged nodes and junctions are kept.
pub fn simplify(edit: &mut Edit, selection: &[Primitive], metres: f64) -> EditResult {
    let ways = selected_ways(edit.dataset(), selection);
    if ways.is_empty() {
        return Err(i18n::tr!("Select one or more ways").into());
    }
    let mut removed: Vec<u32> = Vec::new();
    for way_index in ways {
        let way = edit.dataset().ways[way_index as usize].clone();
        let node_list = &way.nodes;
        if node_list.len() < 3 {
            continue;
        }
        let points: Vec<[f64; 2]> = node_list.iter().map(|&node| edit.dataset().nodes[node as usize].pos).collect();
        let tolerance = metres * mercator_scale_factor(points[0]);
        let mut keep: Vec<bool> =
            node_list.iter().map(|&node| !edit.dataset().nodes[node as usize].tags.is_empty() || edit.dataset().node_use(node) > 1).collect();
        let last = node_list.len() - 1;
        keep[0] = true;
        keep[last] = true;
        if way.is_closed() {
            // Second anchor: the node farthest from the first, so the ring cannot collapse.
            let distance_from_first = |k: usize| (points[k][0] - points[0][0]).hypot(points[k][1] - points[0][1]);
            let farthest = (1..last).max_by(|&i, &j| distance_from_first(i).total_cmp(&distance_from_first(j))).unwrap();
            keep[farthest] = true;
            douglas_peucker(&points, &mut keep, 0, farthest, tolerance);
            douglas_peucker(&points, &mut keep, farthest, last, tolerance);
        } else {
            douglas_peucker(&points, &mut keep, 0, last, tolerance);
        }
        let kept_nodes: Vec<u32> = node_list.iter().zip(&keep).filter(|(_, kept)| **kept).map(|(node, _)| *node).collect();
        if kept_nodes.len() < node_list.len() {
            removed.extend(node_list.iter().zip(&keep).filter(|(_, kept)| !**kept).map(|(node, _)| *node));
            edit.set_way_nodes(way_index, kept_nodes);
        }
    }
    if removed.is_empty() {
        return Err(i18n::tr!("Nothing to simplify").into());
    }
    for node in removed {
        if edit.dataset().parent_ways(node).is_empty() && edit.dataset().parent_relations(Primitive::Node(node)).is_empty() {
            edit.delete(Primitive::Node(node));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_closed_way(dataset: &mut DataSet, points: &[[f64; 2]]) -> u32 {
        let mut edit = dataset.edit();
        let mut node_ids: Vec<u32> = points.iter().map(|&point| edit.add_node(point, Tags::default())).collect();
        node_ids.push(node_ids[0]);
        let way_index = edit.add_way(node_ids, Tags::default());
        edit.commit("add");
        way_index
    }

    fn add_open_way(dataset: &mut DataSet, points: &[[f64; 2]]) -> u32 {
        let mut edit = dataset.edit();
        let node_ids: Vec<u32> = points.iter().map(|&point| edit.add_node(point, Tags::default())).collect();
        let way_index = edit.add_way(node_ids, Tags::default());
        edit.commit("add");
        way_index
    }

    fn run(dataset: &mut DataSet, action: impl FnOnce(&mut Edit) -> EditResult) -> EditResult {
        let mut edit = dataset.edit();
        let result = action(&mut edit);
        edit.commit("op");
        result
    }

    /// Two squares side by side sharing the wall x = 10: (left, right, wall bottom node, wall top node).
    fn two_buildings(dataset: &mut DataSet) -> (u32, u32, u32, u32) {
        let left = add_closed_way(dataset, &[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]);
        let (bottom, top) = (dataset.ways[left as usize].nodes[1], dataset.ways[left as usize].nodes[2]);
        let mut edit = dataset.edit();
        let (far_bottom, far_top) = (edit.add_node([20.0, 0.0], Tags::default()), edit.add_node([20.0, 10.0], Tags::default()));
        let right = edit.add_way(vec![bottom, far_bottom, far_top, top, bottom], Tags::default());
        edit.commit("add");
        (left, right, bottom, top)
    }

    #[test]
    fn fit_circle_moves_part_of_a_way_along_the_radii() {
        // a rounded end (radius 10 around a Mercator-sized centre, uneven spacing, one stray node) on a rectangle
        let (center, angles) = ([600_000.0, 5_900_000.0], [-90.0_f64, -70.0, -20.0, 5.0, 40.0, 75.0, 90.0]);
        let distances = [10.0, 10.0, 10.0, 11.5, 10.0, 10.0, 10.0];
        let mut points: Vec<[f64; 2]> = angles
            .iter()
            .zip(distances)
            .map(|(angle, distance)| [center[0] + distance * angle.to_radians().cos(), center[1] + distance * angle.to_radians().sin()])
            .collect();
        points.extend([[center[0] - 30.0, center[1] + 10.0], [center[0] - 30.0, center[1] - 10.0]]);
        let mut dataset = DataSet::new();
        let way = add_closed_way(&mut dataset, &points);
        let nodes = ring_nodes(&dataset.ways[way as usize]).to_vec();
        let mut selection: Vec<Primitive> = nodes[..7].iter().map(|&node| Primitive::Node(node)).collect();
        selection.push(Primitive::Way(way));
        run(&mut dataset, |edit| fit_circle(edit, &selection)).unwrap();
        for (i, angle) in angles.iter().enumerate() {
            let position = dataset.nodes[nodes[i] as usize].pos;
            let (dx, dy) = (position[0] - center[0], position[1] - center[1]);
            assert!((dx.hypot(dy) - 10.0).abs() < 0.01, "node {i} is {} from the centre", dx.hypot(dy));
            assert!((dy.atan2(dx).to_degrees() - angle).abs() < 0.1, "node {i} turned around the centre");
        }
        // the rest of the polygon stays in place
        assert_eq!([7, 8].map(|i| dataset.nodes[nodes[i] as usize].pos), [points[7], points[8]]);

        // a few nodes of a way never move the whole way; aligned nodes have no circle
        assert!(run(&mut dataset, |edit| fit_circle(edit, &selection[5..])).is_err());
        let line = add_open_way(&mut dataset, &[[0.0, 0.0], [1.0, 1.0], [2.0, 2.0], [5.0, 5.0]]);
        assert!(run(&mut dataset, |edit| fit_circle(edit, &[Primitive::Way(line)])).is_err());
    }

    #[test]
    fn best_circle_of_noisy_points() {
        // whole ring and a 60° arc, 1 % noise
        for sweep in [360.0_f64, 60.0] {
            let points: Vec<[f64; 2]> = (0..24)
                .map(|i| {
                    let (angle, distance) = ((sweep * i as f64 / 24.0).to_radians(), 20.0 + 0.2 * (i as f64 * 2.4).sin());
                    [distance * angle.cos(), distance * angle.sin()]
                })
                .collect();
            let (center, radius) = best_circle(&points).unwrap();
            assert!(center[0].hypot(center[1]) < 2.0 && (radius - 20.0).abs() < 2.0, "{sweep}°: {center:?} {radius}");
        }
    }

    #[test]
    fn unglue_with_a_way_selected_only_unglues_that_way() {
        let mut dataset = DataSet::new();
        let (left, right, bottom, top) = two_buildings(&mut dataset);
        run(&mut dataset, |edit| unglue(edit, &[Primitive::Way(right), Primitive::Node(top)])).unwrap();
        assert!(dataset.ways[left as usize].nodes.contains(&top));
        assert!(!dataset.ways[right as usize].nodes.contains(&top));
        // the other shared node, not selected, stays shared
        assert!(dataset.ways[right as usize].nodes.contains(&bottom));
        // a node that is not in the selected way is refused
        let mut dataset = DataSet::new();
        let (left, _, _, _) = two_buildings(&mut dataset);
        let lone = add_open_way(&mut dataset, &[[50.0, 50.0], [60.0, 50.0]]);
        let lone_node = dataset.ways[lone as usize].nodes[0];
        assert!(run(&mut dataset, |edit| unglue(edit, &[Primitive::Way(left), Primitive::Node(lone_node)])).is_err());
    }

    #[test]
    fn unglue_a_way_alone_frees_all_its_shared_nodes() {
        let mut dataset = DataSet::new();
        let (left, right, bottom, top) = two_buildings(&mut dataset);
        run(&mut dataset, |edit| unglue(edit, &[Primitive::Way(right)])).unwrap();
        assert!(!dataset.ways[right as usize].nodes.iter().any(|node| [bottom, top].contains(node)));
        assert!(dataset.ways[left as usize].nodes.contains(&bottom) && dataset.ways[left as usize].nodes.contains(&top));
        assert!(dataset.ways[right as usize].is_closed());
    }

    #[test]
    fn join_node_goes_into_a_shared_segment_and_only_into_selected_ways() {
        let mut dataset = DataSet::new();
        let (left, right, _, _) = two_buildings(&mut dataset);
        let mut edit = dataset.edit();
        let node = edit.add_node([10.2, 5.0], Tags::default());
        edit.commit("node");
        run(&mut dataset, |edit| join_node_to_way(edit, &[Primitive::Node(node)], 1.0)).unwrap();
        assert!(dataset.ways[left as usize].nodes.contains(&node) && dataset.ways[right as usize].nodes.contains(&node));
        let mut dataset = DataSet::new();
        let (left, right, _, _) = two_buildings(&mut dataset);
        let mut edit = dataset.edit();
        let node = edit.add_node([10.2, 5.0], Tags::default());
        edit.commit("node");
        run(&mut dataset, |edit| join_node_to_way(edit, &[Primitive::Node(node), Primitive::Way(left)], 1.0)).unwrap();
        assert!(dataset.ways[left as usize].nodes.contains(&node) && !dataset.ways[right as usize].nodes.contains(&node));
    }

    #[test]
    fn node_inserted_in_a_shared_segment_joins_every_way() {
        let mut dataset = DataSet::new();
        let left = add_closed_way(&mut dataset, &[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]);
        let (shared_a, shared_b) = (dataset.ways[left as usize].nodes[1], dataset.ways[left as usize].nodes[2]);
        // the building on the right runs along the shared wall the other way
        let mut edit = dataset.edit();
        let (far_bottom, far_top) = (edit.add_node([20.0, 0.0], Tags::default()), edit.add_node([20.0, 10.0], Tags::default()));
        let right = edit.add_way(vec![shared_a, far_bottom, far_top, shared_b, shared_a], Tags::default());
        edit.commit("add");
        let mut edit = dataset.edit();
        let middle = edit.add_node([10.0, 5.0], Tags::default());
        insert_into_segment(&mut edit, shared_a, shared_b, middle);
        edit.commit("insert");
        assert_eq!(dataset.ways[left as usize].nodes[1..4], [shared_a, middle, shared_b]);
        assert_eq!(dataset.ways[right as usize].nodes[3..6], [shared_b, middle, shared_a]);
    }

    #[test]
    fn delete_removes_members_and_empty_relations() {
        let mut dataset = DataSet::new();
        let way_a = add_open_way(&mut dataset, &[[0.0, 0.0], [1.0, 0.0]]);
        let way_b = add_open_way(&mut dataset, &[[0.0, 1.0], [1.0, 1.0]]);
        let (id_a, id_b) = (dataset.ways[way_a as usize].meta.id, dataset.ways[way_b as usize].meta.id);
        let mut edit = dataset.edit();
        let role = edit.intern("outer");
        let both = edit.add_relation(
            vec![Member { kind: Kind::Way, id: id_a, role }, Member { kind: Kind::Way, id: id_b, role }],
            Tags::default(),
        );
        let only_a = edit.add_relation(vec![Member { kind: Kind::Way, id: id_a, role }], Tags::default());
        edit.commit("rels");
        run(&mut dataset, |edit| delete(edit, &[Primitive::Way(way_a)])).unwrap();
        assert_eq!(dataset.relations[both as usize].members.iter().map(|member| member.id).collect::<Vec<_>>(), vec![id_b]);
        assert!(dataset.relations[only_a as usize].meta.deleted);
        assert!(dataset.ways[way_a as usize].meta.deleted && !dataset.ways[way_b as usize].meta.deleted);
        // the deleted way's untagged nodes go with it
        assert!(dataset.nodes.iter().filter(|node| node.meta.deleted).count() == 2);
    }

    #[test]
    fn orthogonalize_makes_right_angles() {
        let mut dataset = DataSet::new();
        let way_index = add_closed_way(&mut dataset, &[[0.0, 0.0], [10.0, 0.5], [10.3, 9.0], [-0.4, 10.0]]);
        run(&mut dataset, |edit| orthogonalize(edit, &[Primitive::Way(way_index)])).unwrap();
        let corners: Vec<[f64; 2]> = dataset.ways[way_index as usize].nodes[..4].iter().map(|&node| dataset.nodes[node as usize].pos).collect();
        for i in 0..4 {
            let (a, b, c) = (corners[i], corners[(i + 1) % 4], corners[(i + 2) % 4]);
            let dot = (a[0] - b[0]) * (c[0] - b[0]) + (a[1] - b[1]) * (c[1] - b[1]);
            assert!(dot.abs() < 1e-6, "corner {i} not square: {dot}");
        }
    }

    #[test]
    fn split_and_combine_roundtrip() {
        let mut dataset = DataSet::new();
        let way_index = add_open_way(&mut dataset, &[[0.0, 0.0], [1.0, 0.0], [2.0, 0.0], [3.0, 0.0]]);
        let middle_node = dataset.ways[way_index as usize].nodes[2];
        run(&mut dataset, |edit| split(edit, &[Primitive::Node(middle_node)])).unwrap();
        let live_ways: Vec<u32> = (0..dataset.ways.len() as u32).filter(|&i| dataset.is_live(Primitive::Way(i))).collect();
        assert_eq!(live_ways.len(), 2);
        assert_eq!(dataset.ways[way_index as usize].nodes.len(), 3);
        run(&mut dataset, |edit| combine(edit, &[Primitive::Way(live_ways[1]), Primitive::Way(live_ways[0])])).unwrap();
        let live_ways: Vec<u32> = (0..dataset.ways.len() as u32).filter(|&i| dataset.is_live(Primitive::Way(i))).collect();
        assert_eq!(live_ways.len(), 1);
        assert_eq!(dataset.ways[live_ways[0] as usize].nodes.len(), 4);
    }

    #[test]
    fn combine_refuses_to_reverse_a_oneway() {
        let mut dataset = DataSet::new();
        let way_a = add_open_way(&mut dataset, &[[0.0, 0.0], [1.0, 0.0]]);
        let shared = dataset.ways[way_a as usize].nodes[1];
        let mut edit = dataset.edit();
        let start_node = edit.add_node([2.0, 0.0], Tags::default());
        let oneway = Tags(vec![(edit.intern("oneway"), edit.intern("yes"))]);
        let way_b = edit.add_way(vec![start_node, shared], oneway);
        edit.commit("add");
        let version = dataset.version;
        assert!(run(&mut dataset, |edit| combine(edit, &[Primitive::Way(way_a), Primitive::Way(way_b)])).is_err());
        assert_eq!(dataset.version, version);
        assert!(dataset.is_live(Primitive::Way(way_a)) && dataset.is_live(Primitive::Way(way_b)));
    }

    #[test]
    fn delete_way_takes_its_orphan_nodes() {
        let mut dataset = DataSet::new();
        let way_a = add_open_way(&mut dataset, &[[0.0, 0.0], [1.0, 0.0]]);
        let shared = dataset.ways[way_a as usize].nodes[1];
        let mut edit = dataset.edit();
        let end_node = edit.add_node([2.0, 0.0], Tags::default());
        let way_b = edit.add_way(vec![shared, end_node], Tags::default());
        edit.commit("add");
        run(&mut dataset, |edit| delete(edit, &[Primitive::Way(way_a)])).unwrap();
        assert!(!dataset.is_live(Primitive::Node(dataset.ways[way_a as usize].nodes[0])));
        assert!(dataset.is_live(Primitive::Node(shared)));
        // deleting a node of a 2-node way deletes the way
        run(&mut dataset, |edit| delete(edit, &[Primitive::Node(end_node)])).unwrap();
        assert!(!dataset.is_live(Primitive::Way(way_b)));
        assert!(!dataset.is_live(Primitive::Node(shared)));
    }

    #[test]
    fn merge_and_unglue() {
        let mut dataset = DataSet::new();
        let way_a = add_open_way(&mut dataset, &[[0.0, 0.0], [1.0, 0.0]]);
        let way_b = add_open_way(&mut dataset, &[[1.0, 0.1], [2.0, 0.0]]);
        let (end_of_a, start_of_b) = (dataset.ways[way_a as usize].nodes[1], dataset.ways[way_b as usize].nodes[0]);
        run(&mut dataset, |edit| merge_nodes(edit, &[Primitive::Node(end_of_a), Primitive::Node(start_of_b)])).unwrap();
        assert_eq!(dataset.ways[way_b as usize].nodes[0], dataset.ways[way_a as usize].nodes[1]);
        let junction = dataset.ways[way_a as usize].nodes[1];
        assert_eq!(dataset.node_use(junction), 2);
        run(&mut dataset, |edit| unglue(edit, &[Primitive::Node(junction)])).unwrap();
        assert_eq!(dataset.node_use(junction), 1);
    }

    #[test]
    fn simplify_drops_collinear() {
        let mut dataset = DataSet::new();
        let way_index = add_open_way(&mut dataset, &[[0.0, 0.0], [1.0, 0.01], [2.0, 0.0], [3.0, 5.0]]);
        run(&mut dataset, |edit| simplify(edit, &[Primitive::Way(way_index)], 0.5)).unwrap();
        assert_eq!(dataset.ways[way_index as usize].nodes.len(), 3);
    }
}
