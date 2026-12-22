//! Shift+J, JOSM's "Join overlapping Areas" (JoinAreasAction): closed ways that cross or touch become the
//! outline of their union. Each outline keeps the oldest way it is made of, holes left by the union become
//! the inner ways of a new multipolygon, and the pieces inside the union are deleted. Tags that differ
//! between the ways are settled first by a `TagDecision` each, as in JOSM's tag conflict dialog.
//!
//! JOSM splits the ways at every crossing and walks the pieces; here the outline is found segment by segment
//! (a segment is kept when the union lies on one side of it only), then chained into rings. Same result.

use crate::ops::{oldest_primitive, ring_nodes, selected_ways};
use crate::*;
use std::f64::consts::TAU;

/// What becomes of a key the ways do not agree on (JOSM's choices in its tag conflict dialog).
#[derive(Clone, Debug, PartialEq)]
pub enum TagChoice {
    /// The user has not chosen yet: joining waits.
    Undecided,
    Keep(String),
    /// Every value, joined with ";".
    KeepAll,
    Delete,
}

/// A key whose value differs between the ways to join, or that some tagged ways lack.
#[derive(Clone, Debug)]
pub struct TagDecision {
    pub key: String,
    /// Its distinct values, in the order the ways have them.
    pub values: Vec<String>,
    /// Some tagged way does not have the key.
    pub missing_on_some: bool,
    pub choice: TagChoice,
}

/// What the join made: the outline and inner ways (to select), and whether relations the joined
/// ways belonged to were changed (JOSM then asks to check them).
pub struct Joined {
    pub ways: Vec<u32>,
    pub relations_changed: bool,
}

/// Tags whose conflicts JOSM never asks about (its discardable keys).
const DISCARDED_KEYS: &[&str] = &["created_by"];
/// Tags that stay on the outer way when its tags move to a new multipolygon (JOSM's multipoly.lineartagstokeep).
const LINEAR_KEYS: &[&str] = &["barrier", "fence_type", "source"];
/// Nodes closer than this are the same point (Mercator metres): JOSM's NodePositionComparator.
const SAME_POSITION: f64 = 0.01;

/// Checks the selection as JOSM does before joining and lists the keys to settle. `Err`: why it cannot join.
/// Decisions left `Undecided` need the user (the dialog); the others are JOSM's defaults.
pub fn prepare(dataset: &DataSet, selection: &[Primitive]) -> Result<Vec<TagDecision>, String> {
    let ways = ways_to_join(dataset, selection)?;
    if !has_join_point(dataset, &ways) {
        return Err(i18n::tr!("No intersection found. Nothing was changed.").into());
    }
    Ok(tag_decisions(dataset, &ways))
}

/// Joins the selected closed ways. `decisions`: those of `prepare`, all decided.
pub fn join_areas(edit: &mut Edit, selection: &[Primitive], decisions: &[TagDecision]) -> Result<Joined, String> {
    let ways = ways_to_join(edit.dataset(), selection)?;
    if !has_join_point(edit.dataset(), &ways) {
        return Err(i18n::tr!("No intersection found. Nothing was changed.").into());
    }
    let tags = resolved_tags(edit.dataset(), &ways, decisions)?;
    let original_nodes: Vec<u32> = ways.iter().flat_map(|&way_index| edit.dataset().ways[way_index as usize].nodes.clone()).collect();
    merge_nodes_at_same_position(edit, &ways);
    let way_prims: Vec<Primitive> = ways.iter().map(|&way_index| Primitive::Way(way_index)).collect();
    // touching ways do not cross: then there is nothing to add
    let _ = crate::tools::add_intersections(edit, &way_prims);
    insert_nodes_lying_on_segments(edit, &ways);
    let (outer_rings, hole_rings) = outline_rings(edit.dataset(), &ways)?;
    let holes_by_outer = holes_inside_outers(edit.dataset(), &outer_rings, &hole_rings);

    let memberships = leave_relations(edit, &ways);
    let ways_by_segment = ways_by_segment(edit.dataset(), &ways);
    let mut used_ways: Vec<u32> = Vec::new();
    let mut joined = Joined { ways: Vec::new(), relations_changed: !memberships.is_empty() && ways.len() > 1 };
    let mut relations_to_delete: Vec<u32> = Vec::new();
    let tags = edit.intern_tags(&tags);
    for (outer_ring, hole_indices) in outer_rings.iter().zip(&holes_by_outer) {
        let outer_way = ring_to_way(edit, outer_ring, &ways_by_segment, &mut used_ways);
        edit.set_tags(Primitive::Way(outer_way), tags.clone());
        joined.ways.push(outer_way);
        let mut inner_ways = Vec::new();
        for &hole_index in hole_indices {
            let inner_way = ring_to_way(edit, &hole_rings[hole_index], &ways_by_segment, &mut used_ways);
            edit.set_tags(Primitive::Way(inner_way), Tags::default());
            inner_ways.push(inner_way);
        }
        joined.ways.extend(&inner_ways);
        let own_multipolygon = (!inner_ways.is_empty()).then(|| {
            let inner_role = edit.intern("inner");
            let members = inner_ways.iter().map(|&way_index| Member { kind: Kind::Way, id: edit.dataset().ways[way_index as usize].meta.id, role: inner_role }).collect();
            let relation_tags = edit.intern_tags(&[("type".to_string(), "multipolygon".to_string())]);
            edit.add_relation(members, relation_tags)
        });
        let merged_into_another = add_to_relations(edit, &memberships, outer_way, own_multipolygon, &mut relations_to_delete);
        if let (Some(relation_index), false) = (own_multipolygon, merged_into_another) {
            move_tags_to_multipolygon(edit, outer_way, relation_index);
        }
    }
    for relation_index in relations_to_delete {
        edit.delete(Primitive::Relation(relation_index));
    }
    let mut candidate_orphans = original_nodes;
    for &way_index in ways.iter().filter(|way_index| !used_ways.contains(way_index)) {
        candidate_orphans.extend(edit.dataset().ways[way_index as usize].nodes.clone());
        edit.delete(Primitive::Way(way_index));
    }
    candidate_orphans.sort_unstable();
    candidate_orphans.dedup();
    for node in candidate_orphans {
        let dataset = edit.dataset();
        let orphaned = dataset.is_live(Primitive::Node(node))
            && dataset.node_use(node) == 0
            && dataset.nodes[node as usize].tags.is_empty()
            && dataset.parent_relations(Primitive::Node(node)).is_empty();
        if orphaned {
            edit.delete(Primitive::Node(node));
        }
    }
    Ok(joined)
}

/// The selected ways, checked as JOSM does: all closed, and no multipolygon it cannot handle.
fn ways_to_join(dataset: &DataSet, selection: &[Primitive]) -> Result<Vec<u32>, String> {
    let ways = selected_ways(dataset, selection);
    if ways.is_empty() {
        return Err(i18n::tr!("Please select at least one closed way that should be joined.").into());
    }
    if ways.iter().any(|&way_index| !dataset.ways[way_index as usize].is_closed()) {
        return Err(i18n::tr!("One of the selected ways is not closed and therefore cannot be joined.").into());
    }
    let mut relations: Vec<u32> = ways.iter().flat_map(|&way_index| dataset.parent_relations(Primitive::Way(way_index))).collect();
    relations.sort_unstable();
    relations.dedup();
    let mut outers_seen: Vec<u32> = Vec::new();
    for relation_index in relations {
        if dataset.tag(Primitive::Relation(relation_index), "type") != Some("multipolygon") {
            continue;
        }
        let (mut outer_ways, mut inner_ways) = (Vec::new(), Vec::new());
        for member in dataset.relations[relation_index as usize].members.iter().filter(|member| member.kind == Kind::Way) {
            let Some(Primitive::Way(way_index)) = dataset.by_id(Kind::Way, member.id) else { continue };
            let role = dataset.strings.str(member.role);
            if role.eq_ignore_ascii_case("outer") {
                outer_ways.push(way_index);
            } else if role.eq_ignore_ascii_case("inner") {
                inner_ways.push(way_index);
            }
        }
        if !outer_ways.iter().any(|way_index| ways.contains(way_index)) {
            continue;
        }
        if outer_ways.len() > 1 {
            return Err(i18n::tr!("Sorry. Cannot handle multipolygon relations with multiple outer ways.").into());
        }
        if inner_ways.iter().any(|way_index| ways.contains(way_index)) {
            return Err(i18n::tr!("Cannot join inner and outer ways of a multipolygon").into());
        }
        if outers_seen.contains(&outer_ways[0]) {
            return Err(i18n::tr!("Sorry. Cannot handle way that is outer in multiple multipolygon relations.").into());
        }
        outers_seen.push(outer_ways[0]);
    }
    Ok(ways)
}

/// JOSM's test before joining: the ways share a node, or a segment meets another (ends included).
fn has_join_point(dataset: &DataSet, ways: &[u32]) -> bool {
    let mut seen_nodes = AHashSet::new();
    for &way_index in ways {
        if ring_nodes(&dataset.ways[way_index as usize]).iter().any(|&node| !seen_nodes.insert(node)) {
            return true;
        }
    }
    let segments: Vec<(u32, u32)> =
        ways.iter().flat_map(|&way_index| dataset.ways[way_index as usize].nodes.windows(2).map(|pair| (pair[0], pair[1]))).collect();
    let position = |node: u32| dataset.nodes[node as usize].pos;
    for i in 0..segments.len() {
        for j in i + 1..segments.len() {
            let ((a, b), (c, d)) = (segments[i], segments[j]);
            if [a, b].iter().any(|node| [c, d].contains(node)) {
                continue;
            }
            if segments_meet(position(a), position(b), position(c), position(d)) {
                return true;
            }
        }
    }
    false
}

/// Segments ab and cd cross or touch (an end on the other segment); parallel ones never do, as in JOSM.
fn segments_meet(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let (ab, cd) = ([b[0] - a[0], b[1] - a[1]], [d[0] - c[0], d[1] - c[1]]);
    let denominator = ab[0] * cd[1] - ab[1] * cd[0];
    if denominator.abs() < 1e-12 {
        return false;
    }
    let (ac_x, ac_y) = (c[0] - a[0], c[1] - a[1]);
    let (t, u) = ((ac_x * cd[1] - ac_y * cd[0]) / denominator, (ac_x * ab[1] - ac_y * ab[0]) / denominator);
    let tolerance_t = SAME_POSITION / ab[0].hypot(ab[1]).max(1e-12);
    let tolerance_u = SAME_POSITION / cd[0].hypot(cd[1]).max(1e-12);
    (-tolerance_t..=1.0 + tolerance_t).contains(&t) && (-tolerance_u..=1.0 + tolerance_u).contains(&u)
}

/// The keys to settle, JOSM's way: a key with one value is kept (even if some ways lack it), several values
/// wait for the user.
fn tag_decisions(dataset: &DataSet, ways: &[u32]) -> Vec<TagDecision> {
    let tagged_ways: Vec<u32> = ways.iter().copied().filter(|&way_index| !dataset.ways[way_index as usize].tags.is_empty()).collect();
    let mut decisions: Vec<TagDecision> = Vec::new();
    for &way_index in &tagged_ways {
        for (key, value) in dataset.tag_pairs(Primitive::Way(way_index)) {
            if DISCARDED_KEYS.contains(&key.as_str()) {
                continue;
            }
            match decisions.iter_mut().find(|decision| decision.key == key) {
                Some(decision) if !decision.values.contains(&value) => decision.values.push(value),
                Some(_) => {}
                None => decisions.push(TagDecision { key, values: vec![value], missing_on_some: false, choice: TagChoice::Undecided }),
            }
        }
    }
    for decision in &mut decisions {
        decision.missing_on_some = tagged_ways.iter().any(|&way_index| dataset.tag(Primitive::Way(way_index), &decision.key).is_none());
        if decision.values.len() == 1 {
            decision.choice = TagChoice::Keep(decision.values[0].clone());
        }
    }
    decisions.retain(|decision| decision.values.len() > 1 || decision.missing_on_some);
    decisions
}

/// The tags every joined outline gets.
fn resolved_tags(dataset: &DataSet, ways: &[u32], decisions: &[TagDecision]) -> Result<Vec<(String, String)>, String> {
    let mut tags: Vec<(String, String)> = Vec::new();
    for decision in tag_decisions(dataset, ways).into_iter().chain(all_agreed_keys(dataset, ways)) {
        if tags.iter().any(|(key, _)| *key == decision.key) {
            continue;
        }
        let choice = decisions.iter().find(|given| given.key == decision.key).map_or(&decision.choice, |given| &given.choice);
        match choice {
            TagChoice::Undecided => return Err(i18n::tr!("Some tag conflicts are not resolved").into()),
            TagChoice::Keep(value) => tags.push((decision.key.clone(), value.clone())),
            TagChoice::KeepAll => tags.push((decision.key.clone(), decision.values.join(";"))),
            TagChoice::Delete => {}
        }
    }
    Ok(tags)
}

/// The keys every tagged way has with the same value, as decided `Keep`.
fn all_agreed_keys(dataset: &DataSet, ways: &[u32]) -> Vec<TagDecision> {
    let mut agreed: Vec<TagDecision> = Vec::new();
    for &way_index in ways {
        for (key, value) in dataset.tag_pairs(Primitive::Way(way_index)) {
            if !DISCARDED_KEYS.contains(&key.as_str()) && !agreed.iter().any(|decision| decision.key == key) {
                agreed.push(TagDecision { key, values: vec![value.clone()], missing_on_some: false, choice: TagChoice::Keep(value) });
            }
        }
    }
    agreed
}

/// Distinct nodes at the same place become one (the first met), and a node repeated in a row is dropped.
fn merge_nodes_at_same_position(edit: &mut Edit, ways: &[u32]) {
    let mut node_at: AHashMap<(i64, i64), u32> = AHashMap::new();
    for &way_index in ways {
        let dataset = edit.dataset();
        let old_nodes = dataset.ways[way_index as usize].nodes.clone();
        let mut new_nodes: Vec<u32> = Vec::with_capacity(old_nodes.len());
        for &node in &old_nodes {
            let position = dataset.nodes[node as usize].pos;
            let cell = ((position[0] / SAME_POSITION).round() as i64, (position[1] / SAME_POSITION).round() as i64);
            let kept_node = *node_at.entry(cell).or_insert(node);
            if new_nodes.last() != Some(&kept_node) {
                new_nodes.push(kept_node);
            }
        }
        if new_nodes != old_nodes {
            edit.set_way_nodes(way_index, new_nodes);
        }
    }
}

/// A corner of one way lying on a segment of another (a T, an edge along an edge) becomes a node of that
/// segment, so the outline can turn there.
fn insert_nodes_lying_on_segments(edit: &mut Edit, ways: &[u32]) {
    let dataset = edit.dataset();
    let corners: Vec<(u32, [f64; 2])> = {
        let mut nodes: Vec<u32> = ways.iter().flat_map(|&way_index| dataset.ways[way_index as usize].nodes.clone()).collect();
        nodes.sort_unstable();
        nodes.dedup();
        nodes.into_iter().map(|node| (node, dataset.nodes[node as usize].pos)).collect()
    };
    for &way_index in ways {
        let dataset = edit.dataset();
        let mut nodes = dataset.ways[way_index as usize].nodes.clone();
        let mut changed = false;
        let mut i = 0;
        while i + 1 < nodes.len() {
            let (start, end) = (dataset.nodes[nodes[i] as usize].pos, dataset.nodes[nodes[i + 1] as usize].pos);
            let length = start.iter().zip(&end).map(|(a, b)| (b - a) * (b - a)).sum::<f64>().sqrt().max(1e-12);
            let on_segment = corners
                .iter()
                .filter(|(node, _)| *node != nodes[i] && *node != nodes[i + 1])
                .filter_map(|&(node, position)| {
                    let (distance, along) = distance_to_segment(position, start, end);
                    let inside = along * length > SAME_POSITION && (1.0 - along) * length > SAME_POSITION;
                    (distance < SAME_POSITION && inside).then_some((along, node))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            match on_segment {
                Some((_, node)) => {
                    nodes.insert(i + 1, node);
                    changed = true;
                }
                None => i += 1,
            }
        }
        if changed {
            edit.set_way_nodes(way_index, nodes);
        }
    }
}

/// The union's outline: (outer rings, holes), each a list of nodes without the closing repeat.
fn outline_rings(dataset: &DataSet, ways: &[u32]) -> Result<(Vec<Vec<u32>>, Vec<Vec<u32>>), String> {
    let position = |node: u32| dataset.nodes[node as usize].pos;
    let polygons: Vec<Vec<[f64; 2]>> = ways.iter().map(|&way_index| ring_nodes(&dataset.ways[way_index as usize]).iter().map(|&node| position(node)).collect()).collect();
    let inside_union = |point: [f64; 2]| polygons.iter().any(|polygon| point_in_ring(point, polygon));
    // A segment is on the outline when the union is on one side of it only; it is then directed with the
    // union on its left, so outer rings turn anticlockwise and holes clockwise.
    let mut seen_segments: AHashSet<(u32, u32)> = AHashSet::new();
    let mut outline_segments: Vec<(u32, u32)> = Vec::new();
    for &way_index in ways {
        for pair in dataset.ways[way_index as usize].nodes.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a == b || !seen_segments.insert((a.min(b), a.max(b))) {
                continue;
            }
            let (start, end) = (position(a), position(b));
            let length = (end[0] - start[0]).hypot(end[1] - start[1]).max(1e-12);
            let offset = (length * 0.01).min(1e-3);
            let left = [-(end[1] - start[1]) / length * offset, (end[0] - start[0]) / length * offset];
            let middle = [(start[0] + end[0]) / 2.0, (start[1] + end[1]) / 2.0];
            let left_inside = inside_union([middle[0] + left[0], middle[1] + left[1]]);
            if left_inside != inside_union([middle[0] - left[0], middle[1] - left[1]]) {
                outline_segments.push(if left_inside { (a, b) } else { (b, a) });
            }
        }
    }
    let mut outgoing: AHashMap<u32, Vec<u32>> = AHashMap::new();
    for &(from, to) in &outline_segments {
        outgoing.entry(from).or_default().push(to);
    }
    let cannot_join = i18n::tr!("Cannot join these areas");
    let (mut outer_rings, mut hole_rings) = (Vec::new(), Vec::new());
    for &(first, second) in &outline_segments {
        let Some(targets) = outgoing.get_mut(&first) else { continue };
        let Some(index) = targets.iter().position(|&to| to == second) else { continue };
        targets.swap_remove(index);
        let mut walk = vec![first];
        let (mut previous, mut current) = (first, second);
        while current != first {
            if walk.len() > outline_segments.len() {
                return Err(cannot_join.into());
            }
            walk.push(current);
            let targets = outgoing.get_mut(&current).filter(|targets| !targets.is_empty()).ok_or(cannot_join)?;
            // the first segment clockwise from the one we came along: the walk then follows a single face
            let here = position(current);
            let back = position(previous);
            let back_angle = (back[1] - here[1]).atan2(back[0] - here[0]);
            let turn = |target: u32| {
                let towards = position(target);
                ((towards[1] - here[1]).atan2(towards[0] - here[0]) - back_angle).rem_euclid(TAU)
            };
            let chosen = (0..targets.len()).max_by(|&i, &j| turn(targets[i]).total_cmp(&turn(targets[j]))).unwrap();
            previous = current;
            current = targets.swap_remove(chosen);
        }
        // a walk through a node twice (a hole touching the outline, areas touching at a corner) is several rings
        for ring in split_at_repeated_nodes(&walk) {
            if ring.len() < 3 {
                continue;
            }
            let points: Vec<[f64; 2]> = ring.iter().map(|&node| position(node)).collect();
            if doubled_signed_area(&points) > 0.0 { outer_rings.push(ring) } else { hole_rings.push(ring) }
        }
    }
    if outer_rings.is_empty() {
        return Err(cannot_join.into());
    }
    Ok((outer_rings, hole_rings))
}

/// Simple rings of a closed walk (without its closing repeat) that may pass through a node more than once.
fn split_at_repeated_nodes(walk: &[u32]) -> Vec<Vec<u32>> {
    let mut rings = Vec::new();
    let mut stack: Vec<u32> = Vec::new();
    for &node in walk.iter().chain(walk.first()) {
        if let Some(start) = stack.iter().position(|&seen| seen == node) {
            rings.push(stack.split_off(start));
        }
        stack.push(node);
    }
    rings
}

fn doubled_signed_area(points: &[[f64; 2]]) -> f64 {
    (0..points.len())
        .map(|i| {
            let (p, q) = (points[i], points[(i + 1) % points.len()]);
            p[0] * q[1] - q[0] * p[1]
        })
        .sum()
}

/// For each outer ring, the holes it directly contains: each hole goes to the smallest outer around it.
fn holes_inside_outers(dataset: &DataSet, outer_rings: &[Vec<u32>], hole_rings: &[Vec<u32>]) -> Vec<Vec<usize>> {
    let points_of = |ring: &[u32]| ring.iter().map(|&node| dataset.nodes[node as usize].pos).collect::<Vec<_>>();
    let outer_points: Vec<Vec<[f64; 2]>> = outer_rings.iter().map(|ring| points_of(ring)).collect();
    let mut holes_by_outer = vec![Vec::new(); outer_rings.len()];
    for (hole_index, hole) in hole_rings.iter().enumerate() {
        let around = (0..outer_rings.len())
            .filter(|&outer_index| {
                // a hole node that is not on the outer ring tells which side it is on (JOSM's wayInsideWay)
                let probe = hole.iter().find(|node| !outer_rings[outer_index].contains(node)).unwrap_or(&hole[0]);
                point_in_ring(dataset.nodes[*probe as usize].pos, &outer_points[outer_index])
            })
            .min_by(|&a, &b| doubled_signed_area(&outer_points[a]).total_cmp(&doubled_signed_area(&outer_points[b])));
        if let Some(outer_index) = around {
            holes_by_outer[outer_index].push(hole_index);
        }
    }
    holes_by_outer
}

/// For each segment (lower node first), the joined ways that run along it.
fn ways_by_segment(dataset: &DataSet, ways: &[u32]) -> AHashMap<(u32, u32), Vec<u32>> {
    let mut by_segment: AHashMap<(u32, u32), Vec<u32>> = AHashMap::new();
    for &way_index in ways {
        for pair in dataset.ways[way_index as usize].nodes.windows(2) {
            let entry = by_segment.entry((pair[0].min(pair[1]), pair[0].max(pair[1]))).or_default();
            if !entry.contains(&way_index) {
                entry.push(way_index);
            }
        }
    }
    by_segment
}

/// Puts a ring on the oldest unused way that runs along it (keeping that way's direction and first node), else
/// on a new way. Returns the way.
fn ring_to_way(edit: &mut Edit, ring: &[u32], ways_by_segment: &AHashMap<(u32, u32), Vec<u32>>, used_ways: &mut Vec<u32>) -> u32 {
    let mut candidates: Vec<Primitive> = Vec::new();
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        for &way_index in ways_by_segment.get(&(a.min(b), a.max(b))).into_iter().flatten() {
            if !used_ways.contains(&way_index) && !candidates.contains(&Primitive::Way(way_index)) {
                candidates.push(Primitive::Way(way_index));
            }
        }
    }
    let mut nodes = ring.to_vec();
    let Some(Primitive::Way(kept_way)) = (!candidates.is_empty()).then(|| oldest_primitive(edit.dataset(), &candidates)) else {
        nodes.push(nodes[0]);
        return edit.add_way(nodes, Tags::default());
    };
    used_ways.push(kept_way);
    let original = edit.dataset().ways[kept_way as usize].nodes.clone();
    let runs_along = |a: u32, b: u32| original.windows(2).any(|pair| pair == [a, b]);
    let (forward, backward) = (0..nodes.len()).fold((0, 0), |(forward, backward), i| {
        let (a, b) = (nodes[i], nodes[(i + 1) % nodes.len()]);
        (forward + usize::from(runs_along(a, b)), backward + usize::from(runs_along(b, a)))
    });
    if backward > forward {
        nodes.reverse();
    }
    if let Some(start) = nodes.iter().position(|&node| node == original[0]) {
        nodes.rotate_left(start);
    }
    nodes.push(nodes[0]);
    edit.set_way_nodes(kept_way, nodes);
    kept_way
}

/// Takes the joined ways out of every relation: (relation, role) for each, so the outline can go back in.
fn leave_relations(edit: &mut Edit, ways: &[u32]) -> Vec<(u32, String)> {
    let mut memberships: Vec<(u32, String)> = Vec::new();
    for &way_index in ways {
        let way_id = edit.dataset().ways[way_index as usize].meta.id;
        for relation_index in edit.dataset().parent_relations(Primitive::Way(way_index)) {
            let dataset = edit.dataset();
            let mut members = dataset.relations[relation_index as usize].members.clone();
            let is_this_way = |member: &Member| member.kind == Kind::Way && member.id == way_id;
            let role = dataset.strings.str(members.iter().find(|member| is_this_way(member)).unwrap().role).to_string();
            members.retain(|member| !is_this_way(member));
            edit.set_members(relation_index, members);
            if !memberships.contains(&(relation_index, role.clone())) {
                memberships.push((relation_index, role));
            }
        }
    }
    memberships
}

/// JOSM's fixRelations: the outline joins the relations the joined ways were in, with their role. Several
/// multipolygons it is outer of (its own new one included) are merged into a new one. Returns whether its own
/// multipolygon was merged away.
fn add_to_relations(edit: &mut Edit, memberships: &[(u32, String)], outer_way: u32, own_multipolygon: Option<u32>, relations_to_delete: &mut Vec<u32>) -> bool {
    let outer_id = edit.dataset().ways[outer_way as usize].meta.id;
    let mut multipolygons_as_outer: Vec<(u32, String)> = own_multipolygon.map(|relation_index| (relation_index, "outer".to_string())).into_iter().collect();
    for (relation_index, role) in memberships {
        let relation_type = edit.dataset().tag(Primitive::Relation(*relation_index), "type");
        if matches!(relation_type, Some("multipolygon" | "boundary")) && role.eq_ignore_ascii_case("outer") {
            multipolygons_as_outer.push((*relation_index, role.clone()));
            continue;
        }
        add_member(edit, *relation_index, outer_id, role);
    }
    match &multipolygons_as_outer[..] {
        [] => false,
        [(relation_index, role)] => {
            add_member(edit, *relation_index, outer_id, role);
            false
        }
        several => {
            let mut members: Vec<Member> = Vec::new();
            let mut tags: Vec<(String, String)> = Vec::new();
            for &(relation_index, _) in several {
                let dataset = edit.dataset();
                for member in &dataset.relations[relation_index as usize].members {
                    if !members.contains(member) {
                        members.push(member.clone());
                    }
                }
                for (key, value) in dataset.tag_pairs(Primitive::Relation(relation_index)) {
                    match tags.iter_mut().find(|(existing_key, _)| *existing_key == key) {
                        Some(tag) => tag.1 = value,
                        None => tags.push((key, value)),
                    }
                }
                relations_to_delete.push(relation_index);
            }
            members.push(Member { kind: Kind::Way, id: outer_id, role: edit.intern("outer") });
            let tags = edit.intern_tags(&tags);
            edit.add_relation(members, tags);
            true
        }
    }
}

fn add_member(edit: &mut Edit, relation_index: u32, way_id: i64, role: &str) {
    let mut members = edit.dataset().relations[relation_index as usize].members.clone();
    members.push(Member { kind: Kind::Way, id: way_id, role: edit.intern(role) });
    edit.set_members(relation_index, members);
}

/// JOSM's removeTagsFromWaysIfNeeded for a multipolygon with one outer way: its tags move to the relation,
/// but linear ones (barrier…) and natural=coastline stay; area=* goes.
fn move_tags_to_multipolygon(edit: &mut Edit, outer_way: u32, relation_index: u32) {
    let outer = Primitive::Way(outer_way);
    let relation = Primitive::Relation(relation_index);
    for (key, value) in edit.dataset().tag_pairs(outer) {
        let stays = LINEAR_KEYS.contains(&key.as_str()) || (key == "natural" && value == "coastline");
        if stays {
            continue;
        }
        if key != "area" && edit.dataset().tag(relation, &key).is_none() {
            edit.set_tag(relation, &key, Some(&value));
        }
        edit.set_tag(outer, &key, None);
    }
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
    fn square_xml(first_id: i64, way_id: i64, south: f64, west: f64, size: f64, tags: &str) -> String {
        let corners = [(south, west), (south, west + size), (south + size, west + size), (south + size, west)];
        let nodes: String = corners.iter().enumerate().map(|(i, &(lat, lon))| node_xml(first_id + i as i64, lat, lon)).collect();
        let ids: Vec<i64> = (0..4).map(|i| first_id + i).chain([first_id]).collect();
        nodes + &way_xml(way_id, &ids, tags)
    }
    fn join(dataset: &mut DataSet, selection: &[Primitive], decisions: &[TagDecision]) -> Result<Joined, String> {
        let mut edit = dataset.edit();
        let joined = join_areas(&mut edit, selection, decisions);
        if joined.is_ok() {
            edit.commit("join");
        } else {
            edit.rollback();
        }
        joined
    }
    fn live_ways(dataset: &DataSet) -> Vec<usize> {
        (0..dataset.ways.len()).filter(|&i| !dataset.ways[i].meta.deleted).collect()
    }
    const WAYS_0_1: [Primitive; 2] = [Primitive::Way(0), Primitive::Way(1)];

    #[test]
    fn two_overlapping_squares_become_one_outline_on_the_older_way() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}",
            square_xml(1, 10, 0.0, 0.0, 0.002, "<tag k='building' v='yes'/>"),
            square_xml(5, 11, 0.001, 0.001, 0.002, "<tag k='building' v='yes'/><tag k='name' v='A'/>")
        ));
        let decisions = prepare(&dataset, &WAYS_0_1).unwrap();
        assert_eq!(decisions.len(), 1, "name is only on one way: kept without asking");
        assert_eq!(decisions[0].choice, TagChoice::Keep("A".into()));
        let joined = join(&mut dataset, &WAYS_0_1, &decisions).unwrap();
        assert_eq!(joined.ways, vec![0]);
        assert_eq!(live_ways(&dataset), vec![0]);
        assert_eq!(dataset.ways[0].nodes.len(), 9, "6 corners and 2 crossings, closed");
        assert_eq!(dataset.ways[0].nodes[0], 0, "starts where it started");
        assert_eq!(dataset.tag(Primitive::Way(0), "name"), Some("A"));
        assert!(dataset.nodes[2].meta.deleted && dataset.nodes[4].meta.deleted, "the corners inside the union go");
    }

    #[test]
    fn differing_values_wait_for_a_decision() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}",
            square_xml(1, 10, 0.0, 0.0, 0.002, "<tag k='building' v='yes'/>"),
            square_xml(5, 11, 0.001, 0.001, 0.002, "<tag k='building' v='house'/>")
        ));
        let mut decisions = prepare(&dataset, &WAYS_0_1).unwrap();
        assert_eq!(decisions[0].choice, TagChoice::Undecided);
        assert!(join(&mut dataset, &WAYS_0_1, &decisions).is_err());
        decisions[0].choice = TagChoice::Keep("house".into());
        join(&mut dataset, &WAYS_0_1, &decisions).unwrap();
        assert_eq!(dataset.tag(Primitive::Way(0), "building"), Some("house"));
    }

    #[test]
    fn areas_that_neither_cross_nor_touch_are_refused() {
        let dataset = dataset_from_xml(&format!("{}{}", square_xml(1, 10, 0.0, 0.0, 0.001, ""), square_xml(5, 11, 0.0, 0.005, 0.001, "")));
        assert!(prepare(&dataset, &WAYS_0_1).is_err());
        let nested = dataset_from_xml(&format!("{}{}", square_xml(1, 10, 0.0, 0.0, 0.004, ""), square_xml(5, 11, 0.001, 0.001, 0.001, "")));
        assert!(prepare(&nested, &WAYS_0_1).is_err(), "JOSM needs a crossing or a shared node");
    }

    #[test]
    fn squares_sharing_a_side_join_without_it() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.001),
            node_xml(3, 0.001, 0.001),
            node_xml(4, 0.001, 0.0),
            node_xml(5, 0.0, 0.002),
            node_xml(6, 0.001, 0.002),
            way_xml(10, &[1, 2, 3, 4, 1], "<tag k='landuse' v='grass'/>"),
            way_xml(11, &[2, 5, 6, 3, 2], "<tag k='landuse' v='grass'/>")
        ));
        join(&mut dataset, &WAYS_0_1, &[]).unwrap();
        assert_eq!(live_ways(&dataset), vec![0]);
        assert_eq!(dataset.ways[0].nodes.len(), 7, "6 corners, closed: the shared side is gone");
    }

    #[test]
    fn squares_touching_at_a_corner_stay_two_areas() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}{}{}{}{}{}",
            node_xml(1, 0.0, 0.0),
            node_xml(2, 0.0, 0.001),
            node_xml(3, 0.001, 0.001),
            node_xml(4, 0.001, 0.0),
            node_xml(5, 0.001, 0.002),
            node_xml(6, 0.002, 0.002),
            node_xml(7, 0.002, 0.001),
            way_xml(10, &[1, 2, 3, 4, 1], "<tag k='landuse' v='grass'/>"),
            way_xml(11, &[3, 5, 6, 7, 3], "")
        ));
        let joined = join(&mut dataset, &WAYS_0_1, &[]).unwrap();
        assert_eq!(joined.ways.len(), 2);
        assert_eq!(live_ways(&dataset), vec![0, 1]);
        assert_eq!(dataset.tag(Primitive::Way(1), "landuse"), Some("grass"), "both get the joined tags");
    }

    #[test]
    fn a_frame_makes_a_multipolygon_with_the_tags_on_the_relation() {
        let rectangle = |first_id: i64, way_id: i64, south: f64, west: f64, north: f64, east: f64| {
            let corners = [(south, west), (south, east), (north, east), (north, west)];
            let nodes: String = corners.iter().enumerate().map(|(i, &(lat, lon))| node_xml(first_id + i as i64, lat, lon)).collect();
            nodes + &way_xml(way_id, &[first_id, first_id + 1, first_id + 2, first_id + 3, first_id], "")
        };
        let mut dataset = dataset_from_xml(&format!(
            "{}{}{}{}",
            rectangle(1, 20, 0.0, 0.0, 0.001, 0.003),
            rectangle(5, 21, 0.002, 0.0, 0.003, 0.003),
            rectangle(9, 22, -0.0005, 0.0005, 0.0035, 0.0009),
            rectangle(13, 23, -0.0005, 0.0021, 0.0035, 0.0025)
        ));
        let mut edit = dataset.edit();
        for way_index in 0..4 {
            edit.set_tag(Primitive::Way(way_index), "landuse", Some("grass"));
        }
        edit.set_tag(Primitive::Way(0), "barrier", Some("hedge"));
        edit.commit("tags");
        let selection: Vec<Primitive> = (0..4).map(Primitive::Way).collect();
        let decisions = prepare(&dataset, &selection).unwrap();
        let joined = join(&mut dataset, &selection, &decisions).unwrap();
        assert_eq!(joined.ways.len(), 2, "the outline and the hole");
        let relation_index = dataset.relations.len() as u32 - 1;
        let relation = Primitive::Relation(relation_index);
        assert_eq!(dataset.tag(relation, "type"), Some("multipolygon"));
        assert_eq!(dataset.tag(relation, "landuse"), Some("grass"));
        assert_eq!(dataset.tag(Primitive::Way(joined.ways[0]), "landuse"), None, "moved to the relation");
        assert_eq!(dataset.tag(Primitive::Way(joined.ways[0]), "barrier"), Some("hedge"), "linear tags stay");
        let mut roles: Vec<&str> = dataset.relations[relation_index as usize].members.iter().map(|member| dataset.strings.str(member.role)).collect();
        roles.sort_unstable();
        assert_eq!(roles, vec!["inner", "outer"]);
    }

    #[test]
    fn the_outline_takes_the_relation_memberships() {
        let mut dataset = dataset_from_xml(&format!(
            "{}{}<relation id='30' version='1'><member type='way' ref='11' role='house'/><tag k='type' v='associatedStreet'/></relation>",
            square_xml(1, 10, 0.0, 0.0, 0.002, ""),
            square_xml(5, 11, 0.001, 0.001, 0.002, "")
        ));
        let joined = join(&mut dataset, &WAYS_0_1, &[]).unwrap();
        assert!(joined.relations_changed);
        let members = &dataset.relations[0].members;
        assert_eq!(members.len(), 1);
        assert_eq!((members[0].id, dataset.strings.str(members[0].role)), (10, "house"));
    }

    #[test]
    fn multipolygon_inner_and_outer_together_are_refused() {
        let dataset = dataset_from_xml(&format!(
            "{}{}<relation id='30' version='1'><member type='way' ref='10' role='outer'/><member type='way' ref='11' role='inner'/><tag k='type' v='multipolygon'/></relation>",
            square_xml(1, 10, 0.0, 0.0, 0.004, ""),
            square_xml(5, 11, 0.001, 0.001, 0.001, "")
        ));
        assert_eq!(prepare(&dataset, &WAYS_0_1).unwrap_err(), "Cannot join inner and outer ways of a multipolygon");
    }
}
