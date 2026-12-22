//! Server round trips: merging downloaded data, writing the osmChange to upload, applying the server's
//! answer (new ids and versions).

use crate::*;
use i18n::tr;
use std::fmt::Write as _;

#[derive(Debug, Default, PartialEq)]
pub struct MergeReport {
    pub added: usize,
    pub updated: usize,
    /// Objects the server sent that we modified locally: ours are kept (the upload will tell if it conflicts).
    pub kept_mine: usize,
    /// Of those, the ones the server has a newer version of: the upload would fail on them.
    pub conflicts: Vec<(Kind, i64)>,
}

/// Number of objects an upload would create, modify and delete.
#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub struct Counts {
    pub create: usize,
    pub modify: usize,
    pub delete: usize,
}

impl MergeReport {
    fn keep_mine(&mut self, kind: Kind, mine: &Meta, server: &Meta) {
        self.kept_mine += 1;
        if server.version > mine.version {
            self.conflicts.push((kind, mine.id));
        }
    }
}

impl Counts {
    pub fn total(&self) -> usize {
        self.create + self.modify + self.delete
    }
}

/// One line of the server's diffResult: `new` (new id, new version) is None for a deletion.
#[derive(Debug, Clone, PartialEq)]
pub struct DiffEntry {
    pub kind: Kind,
    pub old_id: i64,
    pub new: Option<(i64, u32)>,
}

#[derive(PartialEq)]
enum UploadAction {
    Create,
    Modify,
    Delete,
}

/// What an upload would do with an object, None when it has nothing to send.
fn upload_action(meta: &Meta) -> Option<UploadAction> {
    match (meta.id < 0, meta.deleted, meta.modified) {
        (true, false, _) => Some(UploadAction::Create),
        (false, false, true) => Some(UploadAction::Modify),
        (false, true, true) => Some(UploadAction::Delete),
        _ => None,
    }
}


/// The primitive kind as shown in messages ("node", "way", "relation").
fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Node => tr!("node"),
        Kind::Way => tr!("way"),
        Kind::Relation => tr!("relation"),
    }
}

impl DataSet {
    /// Before the objects of `other` join: whose server the whole will belong to. Data of two servers can never be
    /// uploaded once together; programs should refuse to mix them before that.
    fn join_origins(&mut self, other: &DataSet) {
        let joined = match (self.origin(), other.origin()) {
            (_, Origin::New) => return,
            (Origin::New, _) => other.server.clone(),
            // the newest address of the same world
            (Origin::Server(mine), Origin::Server(theirs)) if mine == theirs => other.server.clone(),
            (Origin::Server(_), Origin::Server(_)) => {
                self.upload_allowed = false;
                return;
            }
            (Origin::Unknown, _) | (_, Origin::Unknown) => None,
        };
        self.server = joined;
    }

    /// Adds what the server sent. Objects we changed locally are left alone; the others take the server's
    /// version. `force` replaces that one object even if we changed it (conflict resolved as "theirs").
    pub fn merge(&mut self, other: &DataSet, force: Option<(Kind, i64)>) -> MergeReport {
        self.join_origins(other);
        let mut report = MergeReport::default();
        let is_forced = |kind: Kind, id: i64| force == Some((kind, id));
        let import_tags = |strings: &mut Strings, tags: &Tags| {
            Tags(tags.0.iter().map(|&(k, v)| (strings.intern(other.strings.str(k)), strings.intern(other.strings.str(v)))).collect())
        };
        // shortcut: past a quarter of the layer, one bulk index rebuild beats object-by-object updates (estimate)
        let rebuild_index_after = (other.nodes.len() + other.ways.len()) * 4 > self.nodes.len() + self.ways.len();
        for server_node in other.nodes.iter().filter(|node| !node.meta.deleted) {
            let tags = import_tags(&mut self.strings, &server_node.tags);
            let meta = Meta { modified: false, deleted: false, ..server_node.meta.clone() };
            let index = match self.node_ids.get(&server_node.meta.id).copied() {
                Some(i) if self.nodes[i as usize].meta.modified && !is_forced(Kind::Node, server_node.meta.id) => {
                    report.keep_mine(Kind::Node, &self.nodes[i as usize].meta, &server_node.meta);
                    continue;
                }
                Some(i) => {
                    report.updated += 1;
                    i
                }
                None => {
                    report.added += 1;
                    // pushed as deleted: `write_state` then indexes it like an undeleted node
                    self.push_node(Node { meta: Meta { deleted: true, ..meta.clone() }, pos: server_node.pos, tags: Tags::default() })
                }
            };
            self.write_downloaded_state(Primitive::Node(index), State::Node(Node { meta, pos: server_node.pos, tags }), rebuild_index_after);
        }
        for server_way in other.ways.iter().filter(|way| !way.meta.deleted) {
            let tags = import_tags(&mut self.strings, &server_way.tags);
            let nodes: Vec<u32> = server_way
                .nodes
                .iter()
                .filter_map(|&node| self.node_ids.get(&other.nodes[node as usize].meta.id).copied())
                .collect();
            // a way cut short would be uploaded cut short: block uploads, as when reading a file
            if nodes.len() != server_way.nodes.len() {
                self.missing_refs += server_way.nodes.len() - nodes.len();
                self.upload_allowed = false;
            }
            let meta = Meta { modified: false, deleted: false, ..server_way.meta.clone() };
            let index = match self.way_ids.get(&server_way.meta.id).copied() {
                Some(i) if self.ways[i as usize].meta.modified && !is_forced(Kind::Way, server_way.meta.id) => {
                    report.keep_mine(Kind::Way, &self.ways[i as usize].meta, &server_way.meta);
                    continue;
                }
                Some(i) => {
                    report.updated += 1;
                    i
                }
                None => {
                    report.added += 1;
                    self.push_way(Way { meta: Meta { deleted: true, ..meta.clone() }, nodes: Vec::new(), tags: Tags::default() })
                }
            };
            self.write_downloaded_state(Primitive::Way(index), State::Way(Way { meta, nodes, tags }), rebuild_index_after);
        }
        for server_rel in other.relations.iter().filter(|rel| !rel.meta.deleted) {
            let tags = import_tags(&mut self.strings, &server_rel.tags);
            let members: Vec<Member> = server_rel
                .members
                .iter()
                .map(|member| Member { kind: member.kind, id: member.id, role: self.strings.intern(other.strings.str(member.role)) })
                .collect();
            let meta = Meta { modified: false, deleted: false, ..server_rel.meta.clone() };
            match self.rel_ids.get(&server_rel.meta.id).copied() {
                Some(i) if self.relations[i as usize].meta.modified && !is_forced(Kind::Relation, server_rel.meta.id) => {
                    report.keep_mine(Kind::Relation, &self.relations[i as usize].meta, &server_rel.meta)
                }
                Some(i) => {
                    self.write_downloaded_state(Primitive::Relation(i), State::Relation(Relation { meta, members, tags }), rebuild_index_after);
                    report.updated += 1;
                }
                None => {
                    let i = self.push_relation(Relation { meta, members, tags });
                    self.dirty.insert(Primitive::Relation(i));
                    report.added += 1;
                }
            }
        }
        // Update Data downloads the same areas again: keep each once
        for bbox in &other.bounds {
            if !self.bounds.contains(bbox) {
                self.bounds.push(*bbox);
            }
        }
        self.missing_refs += other.missing_refs;
        self.upload_allowed &= other.missing_refs == 0;
        self.merges += 1;
        if rebuild_index_after {
            self.build_index();
        } else {
            self.version += 1;
        }
        report
    }

    /// Merges another layer into this one (JOSM's "Merge layer"), not undoable, like a download. Its local edits
    /// come along: new objects get fresh negative ids here, modified and deleted ones stay so and get uploaded
    /// from this layer. When both layers changed the same object, this layer's version is kept (`kept_mine`).
    pub fn merge_layer(&mut self, source: &DataSet) -> MergeReport {
        self.join_origins(source);
        let mut report = MergeReport::default();
        let mut new_ids: AHashMap<(Kind, i64), i64> = AHashMap::new();
        let source_prims = (0..source.nodes.len() as u32)
            .map(Primitive::Node)
            .chain((0..source.ways.len() as u32).map(Primitive::Way))
            .chain((0..source.relations.len() as u32).map(Primitive::Relation));
        for prim in source_prims.clone() {
            let meta = source.meta(prim);
            if meta.id < 0 && !meta.deleted {
                let new_id = self.allocate_new_id();
                new_ids.insert((prim.kind(), meta.id), new_id);
            }
        }
        let target_id = |kind: Kind, id: i64| if id < 0 { new_ids.get(&(kind, id)).copied() } else { Some(id) };
        for prim in source_prims {
            let source_meta = source.meta(prim);
            // created then deleted, or deleted on a server copy without being edited: nothing to carry
            if source_meta.deleted && (source_meta.id < 0 || !source_meta.modified) {
                continue;
            }
            let Some(id) = target_id(prim.kind(), source_meta.id) else { continue };
            let existing = self.by_id(prim.kind(), id);
            if let Some(existing) = existing {
                let target_meta = self.meta(existing);
                let take_source = match (source_meta.modified, target_meta.modified) {
                    (true, true) => {
                        report.kept_mine += 1;
                        false
                    }
                    (true, false) => true,
                    (false, _) => !target_meta.modified && source_meta.version > target_meta.version,
                };
                if !take_source {
                    continue;
                }
            }
            let meta = Meta { id, ..source_meta.clone() };
            let tags = Tags(source.tags(prim).0.iter().map(|&(k, v)| (self.strings.intern(source.strings.str(k)), self.strings.intern(source.strings.str(v)))).collect());
            let state = match prim {
                Primitive::Node(i) => State::Node(Node { meta, pos: source.nodes[i as usize].pos, tags }),
                Primitive::Way(i) => {
                    let source_nodes = &source.ways[i as usize].nodes;
                    let nodes: Vec<u32> = source_nodes
                        .iter()
                        .filter_map(|&node| target_id(Kind::Node, source.nodes[node as usize].meta.id).and_then(|node_id| self.node_ids.get(&node_id).copied()))
                        .collect();
                    if nodes.len() != source_nodes.len() {
                        self.missing_refs += source_nodes.len() - nodes.len();
                        self.upload_allowed = false;
                    }
                    State::Way(Way { meta, nodes, tags })
                }
                Primitive::Relation(i) => {
                    let members = source.relations[i as usize]
                        .members
                        .iter()
                        .filter_map(|member| Some(Member { kind: member.kind, id: target_id(member.kind, member.id)?, role: self.strings.intern(source.strings.str(member.role)) }))
                        .collect();
                    State::Relation(Relation { meta, members, tags })
                }
            };
            match existing {
                Some(existing) => {
                    self.write_downloaded_state(existing, state, true);
                    report.updated += 1;
                }
                None => {
                    match state {
                        State::Node(node) => self.push_node(node),
                        State::Way(way) => self.push_way(way),
                        State::Relation(relation) => self.push_relation(relation),
                    };
                    report.added += 1;
                }
            }
        }
        self.bounds.extend_from_slice(&source.bounds);
        self.missing_refs += source.missing_refs;
        self.upload_allowed &= source.upload_allowed;
        self.merges += 1;
        self.build_index();
        report
    }

    /// Writes a downloaded state: through `write_state` (index, way count per node and dirty set kept in
    /// step), or as is when `build_index` follows.
    fn write_downloaded_state(&mut self, prim: Primitive, state: State, rebuild_index_after: bool) {
        if !rebuild_index_after {
            return self.write_state(prim, state);
        }
        match (prim, state) {
            (Primitive::Node(i), State::Node(node)) => self.nodes[i as usize] = node,
            (Primitive::Way(i), State::Way(way)) => self.ways[i as usize] = way,
            (Primitive::Relation(i), State::Relation(rel)) => self.relations[i as usize] = rel,
            _ => unreachable!("state kind does not match primitive"),
        }
    }

    /// Conflict resolved as "mine": our content, the server's version number (not undoable, like a download).
    pub fn set_version(&mut self, prim: Primitive, version: u32) {
        match prim {
            Primitive::Node(i) => self.nodes[i as usize].meta.version = version,
            Primitive::Way(i) => self.ways[i as usize].meta.version = version,
            Primitive::Relation(i) => self.relations[i as usize].meta.version = version,
        }
        self.version += 1;
    }

    /// Problems the API would reject (or that would break data), checked before any upload.
    pub fn upload_problems(&self, max_way_nodes: usize) -> Vec<String> {
        let mut problems = Vec::new();
        let is_too_long = |text: &str| text.chars().count() > 255;
        let check_tags = |problems: &mut Vec<String>, object: &str, tags: &Tags| {
            for &(k, v) in &tags.0 {
                let (key, value) = (self.strings.str(k), self.strings.str(v));
                if key.trim().is_empty() {
                    problems.push(tr!("{object}: empty tag key", object = object));
                } else if is_too_long(key) || is_too_long(value) {
                    problems.push(tr!("{object}: tag \"{key}\" longer than 255 characters", object = object, key = key));
                }
            }
        };
        let will_be_sent = |meta: &Meta| upload_action(meta).is_some() && !meta.deleted;
        for node in self.nodes.iter().filter(|node| will_be_sent(&node.meta)) {
            check_tags(&mut problems, &tr!("node {id}", id = node.meta.id), &node.tags);
            // the raw latitude is gone: a node sitting on the Mercator limit was most likely moved there
            if mercator_to_latlon(node.pos).0.abs() >= MAX_MERCATOR_LATITUDE - 1e-7 {
                problems.push(tr!("node {id}: beyond the 85° latitude the map can show, it would be moved", id = node.meta.id));
            }
        }
        for way in self.ways.iter().filter(|way| will_be_sent(&way.meta)) {
            let object = tr!("way {id}", id = way.meta.id);
            if way.nodes.len() < 2 {
                problems.push(tr!("{object}: fewer than 2 nodes", object = object));
            }
            if way.nodes.len() > max_way_nodes {
                problems.push(tr!("{object}: more than {max} nodes (API limit)", object = object, max = max_way_nodes));
            }
            if way.nodes.windows(2).any(|pair| pair[0] == pair[1]) {
                problems.push(tr!("{object}: a node repeated twice in a row", object = object));
            }
            if let Some(&deleted_node) = way.nodes.iter().find(|&&node| self.nodes[node as usize].meta.deleted) {
                problems.push(tr!("{object}: uses deleted node {id}", object = object, id = self.nodes[deleted_node as usize].meta.id));
            }
            check_tags(&mut problems, &object, &way.tags);
        }
        for rel in self.relations.iter().filter(|rel| will_be_sent(&rel.meta)) {
            let object = tr!("relation {id}", id = rel.meta.id);
            for member in &rel.members {
                if self.by_id(member.kind, member.id).is_some_and(|prim| self.meta(prim).deleted) {
                    problems.push(tr!("{object}: deleted member {kind} {id}", object = object, kind = kind_label(member.kind), id = member.id));
                }
            }
            check_tags(&mut problems, &object, &rel.tags);
        }
        // a deleted object still used by a live way we have
        for (i, node) in self.nodes.iter().enumerate() {
            if node.meta.deleted && node.meta.modified && node.meta.id > 0 && self.node_use(i as u32) > 0 {
                problems.push(tr!("node {id}: deleted but still used by a way", id = node.meta.id));
            }
        }
        problems
    }

    /// One line per object an upload would send: "create node -1", "modify way 12 (v3)"…
    pub fn change_list(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut add_line = |kind: Kind, meta: &Meta| {
            let (kind, id, version) = (kind_label(kind), meta.id, meta.version);
            match upload_action(meta) {
                Some(UploadAction::Create) => lines.push(tr!("create {kind} {id}", kind = kind, id = id)),
                Some(UploadAction::Modify) => lines.push(tr!("modify {kind} {id} (v{version})", kind = kind, id = id, version = version)),
                Some(UploadAction::Delete) => lines.push(tr!("delete {kind} {id} (v{version})", kind = kind, id = id, version = version)),
                None => {}
            }
        };
        self.nodes.iter().for_each(|node| add_line(Kind::Node, &node.meta));
        self.ways.iter().for_each(|way| add_line(Kind::Way, &way.meta));
        self.relations.iter().for_each(|rel| add_line(Kind::Relation, &rel.meta));
        lines
    }

    /// What an upload would send.
    pub fn changes(&self) -> Counts {
        let mut counts = Counts::default();
        let metas = self
            .nodes
            .iter()
            .map(|node| &node.meta)
            .chain(self.ways.iter().map(|way| &way.meta))
            .chain(self.relations.iter().map(|rel| &rel.meta));
        for meta in metas {
            match upload_action(meta) {
                Some(UploadAction::Create) => counts.create += 1,
                Some(UploadAction::Modify) => counts.modify += 1,
                Some(UploadAction::Delete) => counts.delete += 1,
                None => {}
            }
        }
        counts
    }

    /// The osmChange document for `changeset`: creations (nodes, ways, relations), modifications, then
    /// deletions in reverse order (relations, ways, nodes) so nothing is deleted while still used.
    pub fn write_osc(&self, changeset: u64) -> String {
        let mut xml = format!("<?xml version='1.0' encoding='UTF-8'?>\n<osmChange version='0.6' generator='{}'>\n", crate::program().name);
        let write_open_tag = |xml: &mut String, kind: &str, meta: &Meta| {
            let _ = write!(xml, "  <{kind} id='{}' changeset='{changeset}'", meta.id);
            if meta.id > 0 {
                let _ = write!(xml, " version='{}'", meta.version);
            }
        };
        let write_node = |xml: &mut String, node: &Node| {
            write_open_tag(xml, "node", &node.meta);
            xml::write_node_body(xml, self, node);
        };
        let write_way = |xml: &mut String, way: &Way| {
            write_open_tag(xml, "way", &way.meta);
            xml::write_way_body(xml, self, way);
        };
        let write_rel = |xml: &mut String, rel: &Relation| {
            write_open_tag(xml, "relation", &rel.meta);
            xml::write_relation_body(xml, self, rel);
        };
        let has_action = |meta: &Meta, wanted: &UploadAction| upload_action(meta).as_ref() == Some(wanted);
        // newest relations have the most negative ids: create the older ones first, they may be members
        let mut created_rels: Vec<&Relation> = self.relations.iter().filter(|rel| has_action(&rel.meta, &UploadAction::Create)).collect();
        created_rels.sort_by_key(|rel| std::cmp::Reverse(rel.meta.id));
        for (section, wanted) in [("create", UploadAction::Create), ("modify", UploadAction::Modify)] {
            let _ = writeln!(xml, " <{section}>");
            self.nodes.iter().filter(|node| has_action(&node.meta, &wanted)).for_each(|node| write_node(&mut xml, node));
            self.ways.iter().filter(|way| has_action(&way.meta, &wanted)).for_each(|way| write_way(&mut xml, way));
            match wanted {
                UploadAction::Create => created_rels.iter().for_each(|rel| write_rel(&mut xml, rel)),
                _ => self.relations.iter().filter(|rel| has_action(&rel.meta, &wanted)).for_each(|rel| write_rel(&mut xml, rel)),
            }
            let _ = writeln!(xml, " </{section}>");
        }
        // deletions without body, as JOSM writes them: id, version and changeset are all the API needs
        xml.push_str(" <delete>\n");
        for rel in self.relations.iter().filter(|rel| has_action(&rel.meta, &UploadAction::Delete)) {
            write_open_tag(&mut xml, "relation", &rel.meta);
            xml.push_str(" />\n");
        }
        for way in self.ways.iter().filter(|way| has_action(&way.meta, &UploadAction::Delete)) {
            write_open_tag(&mut xml, "way", &way.meta);
            xml.push_str(" />\n");
        }
        for node in self.nodes.iter().filter(|node| has_action(&node.meta, &UploadAction::Delete)) {
            write_open_tag(&mut xml, "node", &node.meta);
            xml::write_lat_lon(&mut xml, node);
            xml.push_str(" />\n");
        }
        xml.push_str(" </delete>\n</osmChange>\n");
        xml
    }

    /// Takes the server's answer to an upload: new ids for created objects, new versions, nothing left
    /// to upload. The undo history is dropped (it refers to the old ids).
    pub fn apply_diff(&mut self, diff: &[DiffEntry]) -> Result<(), String> {
        // check everything first: never apply half an answer
        let sent_count = self.changes().total();
        if diff.len() != sent_count {
            return Err(tr!("the server answered for {answered} objects, {sent} sent", answered = diff.len(), sent = sent_count));
        }
        for entry in diff {
            let prim = self
                .by_id(entry.kind, entry.old_id)
                .ok_or_else(|| tr!("unknown {kind} {id}", kind = kind_label(entry.kind), id = entry.old_id))?;
            let meta = self.meta(prim);
            if upload_action(meta).is_none() || entry.new.is_none() != meta.deleted {
                return Err(tr!("{kind} {id} does not match what was sent", kind = kind_label(entry.kind), id = entry.old_id));
            }
        }
        let mut new_id_by_old: AHashMap<(Kind, i64), i64> = AHashMap::new();
        for entry in diff {
            let prim = self
                .by_id(entry.kind, entry.old_id)
                .ok_or_else(|| tr!("server answer: unknown {kind} {id}", kind = kind_label(entry.kind), id = entry.old_id))?;
            let meta = match prim {
                Primitive::Node(i) => &mut self.nodes[i as usize].meta,
                Primitive::Way(i) => &mut self.ways[i as usize].meta,
                Primitive::Relation(i) => &mut self.relations[i as usize].meta,
            };
            meta.modified = false;
            if let Some((new_id, new_version)) = entry.new {
                meta.version = new_version;
                if new_id != entry.old_id {
                    meta.id = new_id;
                    let (index_by_id, i) = match prim {
                        Primitive::Node(i) => (&mut self.node_ids, i),
                        Primitive::Way(i) => (&mut self.way_ids, i),
                        Primitive::Relation(i) => (&mut self.rel_ids, i),
                    };
                    index_by_id.remove(&entry.old_id);
                    index_by_id.insert(new_id, i);
                    new_id_by_old.insert((entry.kind, entry.old_id), new_id);
                }
            }
        }
        if !new_id_by_old.is_empty() {
            for rel in &mut self.relations {
                for member in &mut rel.members {
                    if let Some(&new_id) = new_id_by_old.get(&(member.kind, member.id)) {
                        member.id = new_id;
                    }
                }
            }
        }
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.version += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc_and_diff_roundtrip() {
        let mut dataset = read_osm("<osm><node id='1' version='2' lat='1' lon='1'/><node id='2' version='1' lat='1' lon='2'/>\
            <way id='10' version='3'><nd ref='1'/><nd ref='2'/></way></osm>").unwrap();
        let role = dataset.strings.intern("");
        let mut edit = dataset.edit();
        let new_node = edit.add_node([300000.0, 100000.0], Tags::default());
        let mut way_nodes = edit.dataset().ways[0].nodes.clone();
        way_nodes.push(new_node);
        edit.set_way_nodes(0, way_nodes);
        let new_rel = edit.add_relation(vec![Member { kind: Kind::Node, id: -1, role }], Tags::default());
        edit.commit("edit");
        assert_eq!(dataset.changes(), Counts { create: 2, modify: 1, delete: 0 });
        let osc = dataset.write_osc(42);
        assert!(osc.contains("<node id='-1' changeset='42'") && osc.contains("<way id='10' changeset='42' version='3'>"), "{osc}");
        assert!(osc.contains("<nd ref='-1' />") && osc.contains("<member type='node' ref='-1'"));
        // deletions carry no body
        let mut deletion = read_osm("<osm><node id='1' version='2' lat='1' lon='1'/><node id='2' version='1' lat='1' lon='2'/>\
            <way id='10' version='3'><nd ref='1'/><nd ref='2'/><tag k='a' v='b'/></way></osm>").unwrap();
        let mut edit = deletion.edit();
        crate::ops::delete(&mut edit, &[Primitive::Way(0)]).unwrap();
        edit.commit("del");
        let osc = deletion.write_osc(7);
        assert!(osc.contains("<way id='10' changeset='7' version='3' />") && !osc.contains("<nd ") && !osc.contains("<tag "), "{osc}");
        assert!(osc.contains("<node id='1' changeset='7' version='2' lat="), "{osc}");
        dataset.apply_diff(&[
            DiffEntry { kind: Kind::Node, old_id: -1, new: Some((500, 1)) },
            DiffEntry { kind: Kind::Way, old_id: 10, new: Some((10, 4)) },
            DiffEntry { kind: Kind::Relation, old_id: -2, new: Some((77, 1)) },
        ])
        .unwrap();
        assert_eq!(dataset.changes(), Counts::default());
        assert_eq!(dataset.by_id(Kind::Node, 500), Some(Primitive::Node(new_node)));
        assert_eq!(dataset.relations[new_rel as usize].members[0].id, 500);
        assert_eq!(dataset.ways[0].meta.version, 4);
        assert!(!dataset.can_undo());
    }

    #[test]
    fn diff_must_match_what_was_sent() {
        let mut dataset = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/></osm>").unwrap();
        let mut edit = dataset.edit();
        edit.move_node(0, [5.0, 5.0]);
        edit.commit("m");
        // wrong count or unknown object: nothing applied
        assert!(dataset.apply_diff(&[]).is_err());
        assert!(dataset.apply_diff(&[DiffEntry { kind: Kind::Node, old_id: 2, new: Some((2, 2)) }]).is_err());
        assert!(dataset.apply_diff(&[DiffEntry { kind: Kind::Node, old_id: 1, new: None }]).is_err());
        assert_eq!(dataset.changes().modify, 1);
        dataset.apply_diff(&[DiffEntry { kind: Kind::Node, old_id: 1, new: Some((1, 2)) }]).unwrap();
        assert_eq!(dataset.changes().total(), 0);
    }

    #[test]
    fn upload_problems_found() {
        let mut dataset = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/><node id='2' version='1' lat='1' lon='2'/>\
            <way id='10' version='1'><nd ref='1'/><nd ref='2'/></way></osm>").unwrap();
        assert!(dataset.upload_problems(2000).is_empty());
        let mut edit = dataset.edit();
        edit.delete(Primitive::Node(0)); // without removing it from the way
        edit.set_tag(Primitive::Way(0), "name", Some(&"x".repeat(300)));
        edit.commit("bad");
        let problems = dataset.upload_problems(2000);
        assert!(problems.iter().any(|problem| problem.contains("deleted")) && problems.iter().any(|problem| problem.contains("255")), "{problems:?}");
    }

    #[test]
    fn merge_layer_carries_edits_and_renumbers_new_objects() {
        let mut target = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/><node id='2' version='1' lat='2' lon='2'/></osm>").unwrap();
        let mut edit = target.edit();
        edit.set_tag(Primitive::Node(1), "name", Some("target"));
        edit.add_node([0.0, 0.0], Tags::default());
        edit.commit("t");
        let mut source = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/><node id='2' version='1' lat='2' lon='2'/></osm>").unwrap();
        let mut edit = source.edit();
        edit.set_tag(Primitive::Node(0), "name", Some("source"));
        edit.set_tag(Primitive::Node(1), "name", Some("source"));
        let a = edit.add_node([10.0, 10.0], Tags::default());
        let b = edit.add_node([20.0, 20.0], Tags::default());
        edit.add_way(vec![a, b], Tags::default());
        edit.commit("s");
        let report = target.merge_layer(&source);
        assert_eq!(report, MergeReport { added: 3, updated: 1, kept_mine: 1, conflicts: vec![] });
        assert_eq!(target.tag(Primitive::Node(0), "name"), Some("source"));
        assert!(target.nodes[0].meta.modified);
        assert_eq!(target.tag(Primitive::Node(1), "name"), Some("target"));
        // ids stay distinct from the target's own new node
        let mut new_ids: Vec<i64> = target.nodes.iter().map(|node| node.meta.id).filter(|&id| id < 0).collect();
        new_ids.dedup();
        assert_eq!(new_ids.len(), 3);
        let way = &target.ways[0];
        assert_eq!(way.nodes.iter().map(|&node| target.nodes[node as usize].pos).collect::<Vec<_>>(), vec![[10.0, 10.0], [20.0, 20.0]]);
        assert_eq!(target.changes().create, 4);
    }

    #[test]
    fn merge_keeps_local_edits() {
        let mut dataset = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/><node id='2' version='1' lat='2' lon='2'/></osm>").unwrap();
        let mut edit = dataset.edit();
        edit.set_tag(Primitive::Node(0), "name", Some("mine"));
        edit.commit("t");
        let server = read_osm("<osm><node id='1' version='2' lat='1' lon='1'><tag k='name' v='theirs'/></node>\
            <node id='2' version='2' lat='3' lon='3'/><node id='3' version='1' lat='4' lon='4'/></osm>").unwrap();
        let report = dataset.merge(&server, None);
        assert_eq!(report, MergeReport { added: 1, updated: 1, kept_mine: 1, conflicts: vec![(Kind::Node, 1)] });
        assert_eq!(dataset.tag(Primitive::Node(0), "name"), Some("mine"));
        assert_eq!(dataset.nodes[1].meta.version, 2);
        dataset.merge(&server, Some((Kind::Node, 1)));
        assert_eq!(dataset.tag(Primitive::Node(0), "name"), Some("theirs"));
        assert!(!dataset.nodes[0].meta.modified);
    }

    #[test]
    fn small_merge_updates_the_index() {
        // a layer much bigger than the download, so the merge takes the incremental path
        let mut text = String::from("<osm>");
        for i in 1..=40 {
            text += &format!("<node id='{i}' version='1' lat='{}' lon='1'/>", i as f64 * 0.01);
        }
        text += "<way id='100' version='1'><nd ref='1'/><nd ref='2'/></way></osm>";
        let mut dataset = read_osm(&text).unwrap();
        let generation = dataset.generation;
        let prims_near = |dataset: &DataSet, lat: f64, lon: f64| {
            let center = latlon_to_mercator(lat, lon);
            dataset.query([center[0] - 1.0, center[1] - 1.0, center[0] + 1.0, center[1] + 1.0]).collect::<Vec<_>>()
        };
        // node 3 moves, node 41 and way 101 (using it) are new
        let server = read_osm("<osm><node id='3' version='2' lat='5' lon='5'/><node id='41' version='1' lat='6' lon='6'/>\
            <way id='101' version='1'><nd ref='3'/><nd ref='41'/></way></osm>").unwrap();
        dataset.merge(&server, None);
        assert_eq!(dataset.generation, generation, "no wholesale rebuild");
        let n3 = dataset.by_id(Kind::Node, 3).unwrap();
        assert!(prims_near(&dataset, 5.0, 5.0).contains(&n3));
        assert!(!prims_near(&dataset, 0.03, 1.0).contains(&n3));
        let Primitive::Node(n41) = dataset.by_id(Kind::Node, 41).unwrap() else { panic!() };
        assert_eq!(dataset.node_use(n41), 1);
        let way_101 = dataset.by_id(Kind::Way, 101).unwrap();
        assert!(prims_near(&dataset, 6.0, 6.0).contains(&way_101));
        assert_eq!(dataset.merges, 1);
    }

    /// (id, lat, lon) of each `<node` element of an XML text, read without our parser.
    fn node_coordinates(xml: &str) -> Vec<(i64, f64, f64)> {
        let attribute = |element: &str, name: &str| -> Option<String> {
            let start = element.find(&format!(" {name}="))? + name.len() + 3;
            let quote = element.as_bytes()[start - 1] as char;
            Some(element[start..start + element[start..].find(quote)?].to_string())
        };
        xml.split("<node ").skip(1).filter_map(|element| {
            let element = &element[..element.find('>').unwrap_or(element.len())];
            Some((attribute(element, "id")?.parse().ok()?, attribute(element, "lat")?.parse().ok()?, attribute(element, "lon")?.parse().ok()?))
        }).collect()
    }

    fn sample() -> (String, DataSet) {
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/sample.osm")).unwrap();
        let dataset = read_osm(&text).unwrap();
        (text, dataset)
    }

    #[test]
    fn upload_keeps_every_coordinate_of_the_file() {
        let (text, mut dataset) = sample();
        assert_eq!(dataset.changes().total(), 0);
        let original: AHashMap<i64, (f64, f64)> = node_coordinates(&text).into_iter().map(|(id, lat, lon)| (id, (lat, lon))).collect();
        // a tag on every node: all of them are sent, none may move by even 1e-7°
        let mut edit = dataset.edit();
        for node in 0..edit.dataset().nodes.len() as u32 {
            edit.set_tag(Primitive::Node(node), "check", Some("1"));
        }
        edit.commit("tag all");
        let sent = node_coordinates(&dataset.write_osc(0));
        assert_eq!(sent.len(), original.len());
        for (id, lat, lon) in sent {
            let (file_lat, file_lon) = original[&id];
            assert!((lat - file_lat).abs() < 5e-8 && (lon - file_lon).abs() < 5e-8, "node {id}: {lat},{lon} sent, {file_lat},{file_lon} in the file");
        }
    }

    #[test]
    fn upload_sends_only_what_changed_and_undo_sends_nothing() {
        let (_, mut dataset) = sample();
        let building = (0..dataset.ways.len() as u32).find(|&way| dataset.tag(Primitive::Way(way), "building").is_some() && dataset.ways[way as usize].is_closed()).unwrap();
        let nodes: Vec<u32> = dataset.ways[building as usize].nodes[..3].to_vec();
        let before: Vec<[f64; 2]> = nodes.iter().map(|&node| dataset.nodes[node as usize].pos).collect();
        let mut edit = dataset.edit();
        for (&node, position) in nodes.iter().zip(&before) {
            edit.move_node(node, [position[0] + 10.0, position[1]]);
        }
        edit.commit("move");
        let counts = dataset.changes();
        assert_eq!((counts.create, counts.modify, counts.delete), (0, 3, 0));
        let osc = dataset.write_osc(0);
        assert_eq!(osc.matches("<node ").count(), 3);
        assert!(!osc.contains("<way ") && !osc.contains("<relation "));
        assert!(dataset.upload_problems(2000).is_empty());
        dataset.undo();
        assert_eq!(dataset.changes().total(), 0, "undo must leave nothing to upload");

        // deleting the building: the way and its own untagged nodes, nothing used elsewhere
        let mut edit = dataset.edit();
        crate::ops::delete(&mut edit, &[Primitive::Way(building)]).unwrap();
        edit.commit("delete");
        let counts = dataset.changes();
        assert_eq!((counts.create, counts.modify), (0, 0));
        assert!(counts.delete >= 2);
        assert!(dataset.upload_problems(2000).is_empty(), "{:?}", dataset.upload_problems(2000));
        for (i, node) in dataset.nodes.iter().enumerate() {
            if node.meta.deleted {
                assert_eq!(dataset.node_use(i as u32), 0);
                assert!(dataset.parent_relations(Primitive::Node(i as u32)).is_empty());
            }
        }
        dataset.undo();
        assert_eq!(dataset.changes().total(), 0);
    }

    #[test]
    fn merging_a_cut_way_blocks_the_upload() {
        let mut dataset = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/></osm>").unwrap();
        let cut = read_osm("<osm><node id='2' version='1' lat='1' lon='2'/><way id='10' version='1'><nd ref='2'/><nd ref='3'/></way></osm>").unwrap();
        dataset.merge(&cut, None);
        assert!(!dataset.upload_allowed);
    }
}
