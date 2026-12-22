//! OSM data model: compact storage, spatial index, undoable edits.
//!
//! Primitives live in vectors and are addressed by `u32` index; an index never moves, deleted primitives stay
//! (flagged) until the layer is closed. Positions are Web Mercator metres (EPSG:3857).

mod formats;
mod program;
mod xml;
pub mod ops;
pub mod tools;
pub mod join_areas;
pub mod review;
pub mod search;
pub mod validate;
pub mod tag_checker;
pub mod parts;
#[cfg(feature = "josm-rules")]
mod tag_checks;
mod sync;

pub use sync::{Counts, DiffEntry, MergeReport};

pub use program::{program, set_program, Program};
pub use formats::{read_file, read_geojson, read_pbf, PBF_WHOLE_MAX};
pub use xml::{read_osm, write_osm};

use ahash::{AHashMap, AHashSet};
use rstar::{primitives::GeomWithData, primitives::Rectangle, RTree, AABB};

pub type Symbol = u32;

/// String interner: every key and value is stored once per data set.
#[derive(Default, Clone)]
pub struct Strings {
    text_by_symbol: Vec<Box<str>>,
    symbol_by_text: AHashMap<Box<str>, Symbol>,
}

impl Strings {
    pub fn intern(&mut self, text: &str) -> Symbol {
        if let Some(&symbol) = self.symbol_by_text.get(text) {
            return symbol;
        }
        let symbol = self.text_by_symbol.len() as Symbol;
        self.text_by_symbol.push(text.into());
        self.symbol_by_text.insert(text.into(), symbol);
        symbol
    }
    pub fn get(&self, text: &str) -> Option<Symbol> {
        self.symbol_by_text.get(text).copied()
    }
    pub fn str(&self, symbol: Symbol) -> &str {
        &self.text_by_symbol[symbol as usize]
    }
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Tags(pub Vec<(Symbol, Symbol)>);

impl Tags {
    pub fn get(&self, key: Symbol) -> Option<Symbol> {
        self.0.iter().find(|tag| tag.0 == key).map(|tag| tag.1)
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Primitive {
    Node(u32),
    Way(u32),
    Relation(u32),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Kind {
    Node,
    Way,
    Relation,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Node => "node",
            Kind::Way => "way",
            Kind::Relation => "relation",
        }
    }
}

impl Primitive {
    pub fn kind(self) -> Kind {
        match self {
            Primitive::Node(_) => Kind::Node,
            Primitive::Way(_) => Kind::Way,
            Primitive::Relation(_) => Kind::Relation,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    pub id: i64,
    pub version: u32,
    pub deleted: bool,
    pub modified: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub meta: Meta,
    pub pos: [f64; 2],
    pub tags: Tags,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Way {
    pub meta: Meta,
    pub nodes: Vec<u32>,
    pub tags: Tags,
}

impl Way {
    pub fn is_closed(&self) -> bool {
        self.nodes.len() > 2 && self.nodes.first() == self.nodes.last()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub kind: Kind,
    pub id: i64,
    pub role: Symbol,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Relation {
    pub meta: Meta,
    pub members: Vec<Member>,
    pub tags: Tags,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Node(Node),
    Way(Way),
    Relation(Relation),
}

impl State {
    fn meta_mut(&mut self) -> &mut Meta {
        match self {
            State::Node(node) => &mut node.meta,
            State::Way(way) => &mut way.meta,
            State::Relation(relation) => &mut relation.meta,
        }
    }
}

struct Change {
    prim: Primitive,
    before: State,
    after: State,
}

pub struct Command {
    pub name: String,
    changes: Vec<Change>,
}

impl Command {
    pub fn len(&self) -> usize {
        self.changes.len()
    }
}

type IndexEntry = GeomWithData<Rectangle<[f64; 2]>, Primitive>;

/// Earth radius of the Web Mercator sphere, in metres.
pub const EARTH_RADIUS_METRES: f64 = 6378137.0;

/// Web Mercator stops here: nodes beyond it are drawn, and would be saved, at this latitude.
pub const MAX_MERCATOR_LATITUDE: f64 = 85.05112878;

pub fn latlon_to_mercator(lat: f64, lon: f64) -> [f64; 2] {
    let lat = lat.clamp(-MAX_MERCATOR_LATITUDE, MAX_MERCATOR_LATITUDE);
    [lon.to_radians() * EARTH_RADIUS_METRES, ((lat.to_radians() / 2.0) + std::f64::consts::FRAC_PI_4).tan().ln() * EARTH_RADIUS_METRES]
}

pub fn mercator_to_latlon(mercator: [f64; 2]) -> (f64, f64) {
    let lon = (mercator[0] / EARTH_RADIUS_METRES).to_degrees();
    let lat = (2.0 * (mercator[1] / EARTH_RADIUS_METRES).exp().atan() - std::f64::consts::FRAC_PI_2).to_degrees();
    (lat, lon)
}

/// Mercator metres per real metre at this position (1/cos(lat)).
pub fn mercator_scale_factor(mercator: [f64; 2]) -> f64 {
    (mercator[1] / EARTH_RADIUS_METRES).sinh().hypot(1.0)
}

#[derive(Default)]
pub struct DataSet {
    pub strings: Strings,
    pub nodes: Vec<Node>,
    pub ways: Vec<Way>,
    pub relations: Vec<Relation>,
    node_ids: AHashMap<i64, u32>,
    way_ids: AHashMap<i64, u32>,
    rel_ids: AHashMap<i64, u32>,
    next_id: i64,
    /// Downloaded areas, Mercator [minx, miny, maxx, maxy].
    pub bounds: Vec<[f64; 4]>,
    spatial_index: RTree<IndexEntry>,
    /// Box under which each way is currently stored in `spatial_index` (None: not indexed).
    indexed_way_bboxes: Vec<Option<[f64; 4]>>,
    /// Number of live ways using each node (junctions have 2+).
    way_count_per_node: Vec<u16>,
    dirty: AHashSet<Primitive>,
    pub undo_stack: Vec<Command>,
    pub redo_stack: Vec<Command>,
    /// Bumped on every change; lets the UI and autosave notice edits.
    pub version: u64,
    /// Refs to objects missing from the loaded file (their data is not there).
    pub missing_refs: usize,
    /// False when the file asked for upload="never" (or false), or when uploading it would damage data.
    pub upload_allowed: bool,
    /// Changeset of an upload whose outcome is unknown (timeout): uploading again could apply it twice.
    /// Saved in the file so that it survives a restart.
    pub pending_changeset: Option<u64>,
    /// The server the objects come from, which gave them their numbers: on another one the same numbers are other
    /// objects. Saved in the file. See `origin`.
    pub server: Option<ServerMark>,
    /// Bumped when the data set is rebuilt wholesale (load, big merge): caches start over.
    pub generation: u64,
    /// Bumped by each merge of downloaded data (validation results go stale).
    pub merges: u64,
    /// When set, a commit that changes an object outside it is rolled back (3D building edit mode).
    pub edit_scope: Option<EditScope>,
    /// Bumped by each commit `edit_scope` rolled back, so the UI can say why nothing happened.
    pub refused_edits: u64,
}

/// What data remembers of the server it comes from.
#[derive(Clone, Debug)]
pub struct ServerMark {
    /// Where the server was the last time (`api::Server::identity`), for people to recognise it.
    pub address: String,
    /// The identity of its data, for the servers that have one (landleft): the same address may serve another world
    /// tomorrow, and the same world be served elsewhere.
    pub world: Option<String>,
}

/// The world decides; the address only when neither has one. A server that began to say its world, or stopped, is not
/// known to be the same.
impl PartialEq for ServerMark {
    fn eq(&self, other: &ServerMark) -> bool {
        match (&self.world, &other.world) {
            (Some(mine), Some(theirs)) => mine == theirs,
            (None, None) => self.address == other.address,
            _ => false,
        }
    }
}

/// Where the numbered objects of a data set come from.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Origin<'a> {
    /// Everything was made here: it may go to any server.
    New,
    Server(&'a ServerMark),
    /// From a file that does not say (other programs, versions that did not write it).
    Unknown,
}

/// The objects edits may change; everything created after the scope was set is in it too.
#[derive(Clone, Default)]
pub struct EditScope {
    pub allowed: AHashSet<Primitive>,
    /// Outside the scope but changed along with it: ways sharing a wall with it take the nodes added on that wall.
    pub linked: AHashSet<Primitive>,
    /// Node, way and relation counts when the scope was set: objects at or past them are new.
    pub first_new: [u32; 3],
}

impl EditScope {
    pub fn new(dataset: &DataSet, allowed: AHashSet<Primitive>, linked: AHashSet<Primitive>) -> Self {
        EditScope { allowed, linked, first_new: [dataset.nodes.len() as u32, dataset.ways.len() as u32, dataset.relations.len() as u32] }
    }

    /// What a commit may change: the scope and what is linked to it.
    pub fn may_change(&self, prim: Primitive) -> bool {
        self.allows(prim) || self.linked.contains(&prim)
    }

    pub fn allows(&self, prim: Primitive) -> bool {
        let is_new = match prim {
            Primitive::Node(index) => index >= self.first_new[0],
            Primitive::Way(index) => index >= self.first_new[1],
            Primitive::Relation(index) => index >= self.first_new[2],
        };
        is_new || self.allowed.contains(&prim)
    }
}

impl DataSet {
    pub fn new() -> Self {
        DataSet { upload_allowed: true, ..Default::default() }
    }

    pub fn origin(&self) -> Origin<'_> {
        if let Some(server) = &self.server {
            return Origin::Server(server);
        }
        let mut ids = self.nodes.iter().map(|node| node.meta.id).chain(self.ways.iter().map(|way| way.meta.id));
        // a new relation may name members that only the server has
        let mut relation_ids = self.relations.iter().flat_map(|relation| std::iter::once(relation.meta.id).chain(relation.members.iter().map(|member| member.id)));
        if ids.any(|id| id >= 0) || relation_ids.any(|id| id >= 0) { Origin::Unknown } else { Origin::New }
    }

    // ---------- reading ----------

    pub fn tag(&self, prim: Primitive, key: &str) -> Option<&str> {
        let key = self.strings.get(key)?;
        self.tags(prim).get(key).map(|value| self.strings.str(value))
    }

    pub fn tags(&self, prim: Primitive) -> &Tags {
        match prim {
            Primitive::Node(i) => &self.nodes[i as usize].tags,
            Primitive::Way(i) => &self.ways[i as usize].tags,
            Primitive::Relation(i) => &self.relations[i as usize].tags,
        }
    }

    pub fn tag_pairs(&self, prim: Primitive) -> Vec<(String, String)> {
        self.tags(prim).0.iter().map(|&(k, v)| (self.strings.str(k).to_string(), self.strings.str(v).to_string())).collect()
    }

    pub fn meta(&self, prim: Primitive) -> &Meta {
        match prim {
            Primitive::Node(i) => &self.nodes[i as usize].meta,
            Primitive::Way(i) => &self.ways[i as usize].meta,
            Primitive::Relation(i) => &self.relations[i as usize].meta,
        }
    }

    /// Number of live ways using node `node`.
    pub fn node_use(&self, node: u32) -> u16 {
        self.way_count_per_node[node as usize]
    }

    pub fn is_live(&self, prim: Primitive) -> bool {
        !self.meta(prim).deleted
    }

    pub fn state(&self, prim: Primitive) -> State {
        match prim {
            Primitive::Node(i) => State::Node(self.nodes[i as usize].clone()),
            Primitive::Way(i) => State::Way(self.ways[i as usize].clone()),
            Primitive::Relation(i) => State::Relation(self.relations[i as usize].clone()),
        }
    }

    pub fn by_id(&self, kind: Kind, id: i64) -> Option<Primitive> {
        match kind {
            Kind::Node => self.node_ids.get(&id).map(|&i| Primitive::Node(i)),
            Kind::Way => self.way_ids.get(&id).map(|&i| Primitive::Way(i)),
            Kind::Relation => self.rel_ids.get(&id).map(|&i| Primitive::Relation(i)),
        }
    }

    pub fn live_prims(&self) -> impl Iterator<Item = Primitive> + '_ {
        let live_nodes = self.nodes.iter().enumerate().filter(|(_, node)| !node.meta.deleted).map(|(i, _)| Primitive::Node(i as u32));
        let live_ways = self.ways.iter().enumerate().filter(|(_, way)| !way.meta.deleted).map(|(i, _)| Primitive::Way(i as u32));
        let live_rels = self.relations.iter().enumerate().filter(|(_, rel)| !rel.meta.deleted).map(|(i, _)| Primitive::Relation(i as u32));
        live_nodes.chain(live_ways).chain(live_rels)
    }

    /// True when something would be uploaded or saved (objects created then deleted do not count).
    pub fn is_modified(&self) -> bool {
        let has_pending_change = |meta: &Meta| meta.modified && !(meta.id < 0 && meta.deleted);
        self.nodes.iter().any(|node| has_pending_change(&node.meta))
            || self.ways.iter().any(|way| has_pending_change(&way.meta))
            || self.relations.iter().any(|rel| has_pending_change(&rel.meta))
    }

    pub fn way_bbox(&self, way: u32) -> Option<[f64; 4]> {
        bbox(self.ways[way as usize].nodes.iter().map(|&node| self.nodes[node as usize].pos))
    }

    /// Bounding box of a primitive; a relation's box covers its node and way members (not sub-relations).
    pub fn prim_bbox(&self, prim: Primitive) -> Option<[f64; 4]> {
        match prim {
            Primitive::Node(node) => {
                let pos = self.nodes[node as usize].pos;
                Some([pos[0], pos[1], pos[0], pos[1]])
            }
            Primitive::Way(way) => self.way_bbox(way),
            Primitive::Relation(rel) => {
                let mut relation_bbox: Option<[f64; 4]> = None;
                for member in &self.relations[rel as usize].members {
                    if let Some(member_prim) = self.by_id(member.kind, member.id).filter(|found| found.kind() != Kind::Relation) {
                        if let Some(member_bbox) = self.prim_bbox(member_prim) {
                            relation_bbox = Some(relation_bbox.map_or(member_bbox, |so_far| union(so_far, member_bbox)));
                        }
                    }
                }
                relation_bbox
            }
        }
    }

    /// Live ways that contain node `node` (found through the spatial index, no back references to maintain).
    pub fn parent_ways(&self, node: u32) -> Vec<u32> {
        let pos = self.nodes[node as usize].pos;
        let mut ways: Vec<u32> = self
            .spatial_index
            .locate_in_envelope_intersecting(AABB::from_point(pos))
            .filter_map(|entry| match entry.data {
                Primitive::Way(way) if self.ways[way as usize].nodes.contains(&node) => Some(way),
                _ => None,
            })
            .collect();
        ways.sort_unstable();
        ways
    }

    /// Live relations that have `prim` as a member.
    pub fn parent_relations(&self, prim: Primitive) -> Vec<u32> {
        let (kind, id) = (prim.kind(), self.meta(prim).id);
        (0..self.relations.len() as u32)
            .filter(|&rel_index| {
                let rel = &self.relations[rel_index as usize];
                !rel.meta.deleted && rel.members.iter().any(|member| member.kind == kind && member.id == id)
            })
            .collect()
    }

    /// Primitives (nodes and ways) whose index box intersects `envelope` [minx,miny,maxx,maxy].
    pub fn query(&self, envelope: [f64; 4]) -> impl Iterator<Item = Primitive> + '_ {
        self.spatial_index
            .locate_in_envelope_intersecting(AABB::from_corners([envelope[0], envelope[1]], [envelope[2], envelope[3]]))
            .map(|entry| entry.data)
    }

    /// Primitives changed since the last call (for renderers and caches).
    pub fn take_dirty(&mut self) -> AHashSet<Primitive> {
        std::mem::take(&mut self.dirty)
    }

    // ---------- building ----------

    pub(crate) fn intern_pairs<'a>(&mut self, pairs: impl Iterator<Item = (&'a str, &'a str)>) -> Tags {
        Tags(pairs.map(|(k, v)| (self.strings.intern(k), self.strings.intern(v))).collect())
    }

    /// A fresh negative id, below every id already in the data set.
    fn allocate_new_id(&mut self) -> i64 {
        self.next_id -= 1;
        self.next_id
    }

    pub(crate) fn push_node(&mut self, node: Node) -> u32 {
        let index = self.nodes.len() as u32;
        self.next_id = self.next_id.min(node.meta.id);
        self.node_ids.insert(node.meta.id, index);
        self.nodes.push(node);
        self.way_count_per_node.push(0);
        index
    }

    pub(crate) fn push_way(&mut self, way: Way) -> u32 {
        let index = self.ways.len() as u32;
        self.next_id = self.next_id.min(way.meta.id);
        self.way_ids.insert(way.meta.id, index);
        self.ways.push(way);
        self.indexed_way_bboxes.push(None);
        index
    }

    pub(crate) fn push_relation(&mut self, rel: Relation) -> u32 {
        let index = self.relations.len() as u32;
        self.next_id = self.next_id.min(rel.meta.id);
        self.rel_ids.insert(rel.meta.id, index);
        self.relations.push(rel);
        index
    }

    /// Rebuilds the spatial index from scratch (after loading).
    pub fn build_index(&mut self) {
        self.generation += 1;
        let mut entries = Vec::with_capacity(self.nodes.len() + self.ways.len());
        for (i, node) in self.nodes.iter().enumerate() {
            if !node.meta.deleted {
                entries.push(IndexEntry::new(Rectangle::from_corners(node.pos, node.pos), Primitive::Node(i as u32)));
            }
        }
        self.indexed_way_bboxes = vec![None; self.ways.len()];
        for i in 0..self.ways.len() {
            if self.ways[i].meta.deleted {
                continue;
            }
            if let Some(way_bbox) = self.way_bbox(i as u32) {
                self.indexed_way_bboxes[i] = Some(way_bbox);
                entries.push(IndexEntry::new(bbox_rectangle(way_bbox), Primitive::Way(i as u32)));
            }
        }
        self.spatial_index = RTree::bulk_load(entries);
        self.way_count_per_node = vec![0; self.nodes.len()];
        for way in self.ways.iter().filter(|way| !way.meta.deleted) {
            for &node in distinct_nodes(&way.nodes) {
                self.way_count_per_node[node as usize] = self.way_count_per_node[node as usize].saturating_add(1);
            }
        }
        self.dirty.clear();
        self.version += 1;
    }

    fn reindex_way(&mut self, way: u32) {
        if let Some(old_bbox) = self.indexed_way_bboxes[way as usize].take() {
            self.spatial_index.remove(&IndexEntry::new(bbox_rectangle(old_bbox), Primitive::Way(way)));
        }
        if !self.ways[way as usize].meta.deleted {
            if let Some(new_bbox) = self.way_bbox(way) {
                self.spatial_index.insert(IndexEntry::new(bbox_rectangle(new_bbox), Primitive::Way(way)));
                self.indexed_way_bboxes[way as usize] = Some(new_bbox);
            }
        }
    }

    /// Writes a state and keeps the index, the way count per node and the dirty set in step.
    fn write_state(&mut self, prim: Primitive, state: State) {
        self.version += 1;
        self.dirty.insert(prim);
        match (prim, state) {
            (Primitive::Node(i), State::Node(new_node)) => {
                let old_node = &self.nodes[i as usize];
                let (old_pos, was_deleted) = (old_node.pos, old_node.meta.deleted);
                let index_changes = old_pos != new_node.pos || was_deleted != new_node.meta.deleted;
                let parent_ways = if index_changes && !was_deleted { self.parent_ways(i) } else { Vec::new() };
                if index_changes && !was_deleted {
                    self.spatial_index.remove(&IndexEntry::new(Rectangle::from_corners(old_pos, old_pos), prim));
                }
                if index_changes && !new_node.meta.deleted {
                    self.spatial_index.insert(IndexEntry::new(Rectangle::from_corners(new_node.pos, new_node.pos), prim));
                }
                self.nodes[i as usize] = new_node;
                for way in parent_ways {
                    self.reindex_way(way);
                    self.dirty.insert(Primitive::Way(way));
                }
            }
            (Primitive::Way(i), State::Way(new_way)) => {
                let old_way = std::mem::replace(&mut self.ways[i as usize], new_way);
                if !old_way.meta.deleted {
                    for &node in distinct_nodes(&old_way.nodes) {
                        self.way_count_per_node[node as usize] = self.way_count_per_node[node as usize].saturating_sub(1);
                        self.dirty.insert(Primitive::Node(node));
                    }
                }
                if !self.ways[i as usize].meta.deleted {
                    for &node in distinct_nodes(&self.ways[i as usize].nodes) {
                        self.way_count_per_node[node as usize] = self.way_count_per_node[node as usize].saturating_add(1);
                        self.dirty.insert(Primitive::Node(node));
                    }
                }
                self.reindex_way(i);
            }
            (Primitive::Relation(i), State::Relation(new_rel)) => self.relations[i as usize] = new_rel,
            _ => unreachable!("state kind does not match primitive"),
        }
    }

    // ---------- editing ----------

    pub fn edit(&mut self) -> Edit<'_> {
        Edit { dataset: self, states_before: Vec::new(), touched: AHashSet::new() }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Undoes the last command; returns its name.
    pub fn undo(&mut self) -> Option<String> {
        let command = self.undo_stack.pop()?;
        for change in command.changes.iter().rev() {
            self.write_state(change.prim, change.before.clone());
        }
        let name = command.name.clone();
        self.redo_stack.push(command);
        Some(name)
    }

    /// Redoes the last undone command; returns its name.
    pub fn redo(&mut self) -> Option<String> {
        let command = self.redo_stack.pop()?;
        for change in &command.changes {
            self.write_state(change.prim, change.after.clone());
        }
        let name = command.name.clone();
        self.undo_stack.push(command);
        Some(name)
    }
}

fn bbox_rectangle(bbox: [f64; 4]) -> Rectangle<[f64; 2]> {
    Rectangle::from_corners([bbox[0], bbox[1]], [bbox[2], bbox[3]])
}

/// One undoable change set. Every mutation goes through here; `commit` records it on the undo stack.
pub struct Edit<'a> {
    /// Also read directly by `ops` (same crate).
    dataset: &'a mut DataSet,
    /// State of each touched primitive before this edit, in the order they were first touched.
    states_before: Vec<(Primitive, State)>,
    touched: AHashSet<Primitive>,
}

impl Edit<'_> {
    pub fn dataset(&self) -> &DataSet {
        self.dataset
    }

    fn remember_state_before(&mut self, prim: Primitive) {
        if self.touched.insert(prim) {
            self.states_before.push((prim, self.dataset.state(prim)));
        }
    }

    /// Applies `change` to the state of `prim` and flags it modified.
    pub fn update(&mut self, prim: Primitive, change: impl FnOnce(&mut State)) {
        self.remember_state_before(prim);
        let mut state = self.dataset.state(prim);
        change(&mut state);
        state.meta_mut().modified = true;
        self.dataset.write_state(prim, state);
    }

    // New primitives are pushed deleted, then undeleted through `update` so the undo stack records their creation.
    pub fn add_node(&mut self, pos: [f64; 2], tags: Tags) -> u32 {
        let id = self.dataset.allocate_new_id();
        let index = self.dataset.push_node(Node { meta: Meta { id, version: 0, deleted: true, modified: true }, pos, tags });
        self.update(Primitive::Node(index), |state| state.meta_mut().deleted = false);
        index
    }

    pub fn add_way(&mut self, nodes: Vec<u32>, tags: Tags) -> u32 {
        let id = self.dataset.allocate_new_id();
        let index = self.dataset.push_way(Way { meta: Meta { id, version: 0, deleted: true, modified: true }, nodes, tags });
        self.update(Primitive::Way(index), |state| state.meta_mut().deleted = false);
        index
    }

    pub fn add_relation(&mut self, members: Vec<Member>, tags: Tags) -> u32 {
        let id = self.dataset.allocate_new_id();
        let index = self.dataset.push_relation(Relation { meta: Meta { id, version: 0, deleted: true, modified: true }, members, tags });
        self.update(Primitive::Relation(index), |state| state.meta_mut().deleted = false);
        index
    }

    pub fn move_node(&mut self, node: u32, pos: [f64; 2]) {
        self.update(Primitive::Node(node), |state| {
            if let State::Node(node) = state {
                node.pos = pos
            }
        });
    }

    pub fn set_way_nodes(&mut self, way: u32, nodes: Vec<u32>) {
        self.update(Primitive::Way(way), |state| {
            if let State::Way(way) = state {
                way.nodes = nodes
            }
        });
    }

    pub fn set_members(&mut self, rel: u32, members: Vec<Member>) {
        self.update(Primitive::Relation(rel), |state| {
            if let State::Relation(rel) = state {
                rel.members = members
            }
        });
    }

    pub fn set_tags(&mut self, prim: Primitive, tags: Tags) {
        if *self.dataset.tags(prim) == tags {
            return;
        }
        self.update(prim, |state| match state {
            State::Node(node) => node.tags = tags,
            State::Way(way) => way.tags = tags,
            State::Relation(rel) => rel.tags = tags,
        });
    }

    /// Sets (Some) or removes (None) one tag.
    pub fn set_tag(&mut self, prim: Primitive, key: &str, value: Option<&str>) {
        let key = self.dataset.strings.intern(key);
        let mut tags = self.dataset.tags(prim).clone();
        match (tags.0.iter().position(|tag| tag.0 == key), value) {
            (Some(i), Some(value)) => tags.0[i].1 = self.dataset.strings.intern(value),
            (None, Some(value)) => tags.0.push((key, self.dataset.strings.intern(value))),
            (Some(i), None) => {
                tags.0.remove(i);
            }
            (None, None) => {}
        }
        self.set_tags(prim, tags);
    }

    /// Interns one string (a member role).
    pub fn intern(&mut self, text: &str) -> Symbol {
        self.dataset.strings.intern(text)
    }

    /// Interns key/value pairs, skipping pairs with an empty key.
    pub fn intern_tags(&mut self, pairs: &[(String, String)]) -> Tags {
        Tags(pairs.iter().filter(|(key, _)| !key.is_empty()).map(|(k, v)| (self.dataset.strings.intern(k), self.dataset.strings.intern(v))).collect())
    }

    /// Flags `prim` deleted. Callers remove references to it first (see `ops::delete`).
    pub fn delete(&mut self, prim: Primitive) {
        if self.dataset.is_live(prim) {
            self.update(prim, |state| state.meta_mut().deleted = true);
        }
    }

    /// Undoes everything this edit did (an action that failed half-way leaves no trace).
    pub fn rollback(self) {
        for (prim, state) in self.states_before.into_iter().rev() {
            self.dataset.write_state(prim, state);
        }
    }

    pub fn commit(self, name: &str) -> bool {
        self.commit_with(name, false)
    }

    /// `merge`: fold into the previous command of the same name (a drag that spans many frames).
    /// Returns false when nothing changed (no command recorded).
    pub fn commit_with(self, name: &str, merge: bool) -> bool {
        let dataset = self.dataset;
        if let Some(scope) = &dataset.edit_scope
            && self.states_before.iter().any(|(prim, before)| !scope.may_change(*prim) && *before != dataset.state(*prim))
        {
            for (prim, state) in self.states_before.into_iter().rev() {
                dataset.write_state(prim, state);
            }
            dataset.refused_edits += 1;
            return false;
        }
        let mut changes: Vec<Change> = self
            .states_before
            .into_iter()
            .map(|(prim, before)| Change { prim, after: dataset.state(prim), before })
            .filter(|change| change.before != change.after)
            .collect();
        if changes.is_empty() {
            return false;
        }
        dataset.redo_stack.clear();
        if merge {
            if let Some(last_command) = dataset.undo_stack.last_mut().filter(|command| command.name == name) {
                for change in changes.drain(..) {
                    match last_command.changes.iter_mut().find(|earlier| earlier.prim == change.prim) {
                        Some(earlier) => earlier.after = change.after,
                        None => last_command.changes.push(change),
                    }
                }
                return true;
            }
        }
        dataset.undo_stack.push(Command { name: name.to_string(), changes });
        true
    }
}

/// Node list without the closing repeat (each node of a simple way once).
fn distinct_nodes(nodes: &[u32]) -> &[u32] {
    if nodes.len() > 1 && nodes.first() == nodes.last() { &nodes[..nodes.len() - 1] } else { nodes }
}

/// Closed rings of multipolygon `rel`, joined from its member ways by their ends: (nodes without the closing
/// repeat, is outer). Open leftovers are dropped.
pub fn multipolygon_rings(dataset: &DataSet, rel: u32) -> Vec<(Vec<u32>, bool)> {
    // [outer pieces, inner pieces]
    let mut pieces_by_role: [Vec<Vec<u32>>; 2] = [Vec::new(), Vec::new()];
    for member in &dataset.relations[rel as usize].members {
        if member.kind != Kind::Way {
            continue;
        }
        let Some(Primitive::Way(way_index)) = dataset.by_id(Kind::Way, member.id) else { continue };
        let way = &dataset.ways[way_index as usize];
        if way.meta.deleted || way.nodes.len() < 2 {
            continue;
        }
        let is_inner = dataset.strings.str(member.role) == "inner";
        pieces_by_role[is_inner as usize].push(way.nodes.clone());
    }
    let mut rings = Vec::new();
    for (role_index, mut pieces) in pieces_by_role.into_iter().enumerate() {
        while let Some(mut ring) = pieces.pop() {
            loop {
                if ring.len() >= 4 && ring.first() == ring.last() {
                    ring.pop();
                    rings.push((ring, role_index == 0));
                    break;
                }
                let ring_end = *ring.last().unwrap();
                let Some(next_index) = pieces.iter().position(|piece| piece[0] == ring_end || *piece.last().unwrap() == ring_end) else { break };
                let mut next_piece = pieces.swap_remove(next_index);
                if next_piece[0] != ring_end {
                    next_piece.reverse();
                }
                ring.extend_from_slice(&next_piece[1..]);
            }
        }
    }
    rings
}

/// Even-odd point in polygon (ring without the closing repeat).
pub fn point_in_ring(point: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let vertex_count = ring.len();
    for i in 0..vertex_count {
        let (a, b) = (ring[i], ring[(i + vertex_count - 1) % vertex_count]);
        if (a[1] > point[1]) != (b[1] > point[1]) && point[0] < (b[0] - a[0]) * (point[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
    }
    inside
}

/// [minx, miny, maxx, maxy] of the points, None when there are none.
pub fn bbox(points: impl Iterator<Item = [f64; 2]>) -> Option<[f64; 4]> {
    let mut bounds: Option<[f64; 4]> = None;
    for point in points {
        bounds = Some(match bounds {
            None => [point[0], point[1], point[0], point[1]],
            Some(b) => [b[0].min(point[0]), b[1].min(point[1]), b[2].max(point[0]), b[3].max(point[1])],
        });
    }
    bounds
}

/// Smallest box containing both boxes.
pub fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Distance from `point` to segment ab and the parameter t (0 at a, 1 at b) of the closest point.
pub fn distance_to_segment(point: [f64; 2], a: [f64; 2], b: [f64; 2]) -> (f64, f64) {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared == 0.0 { 0.0 } else { (((point[0] - a[0]) * dx + (point[1] - a[1]) * dy) / length_squared).clamp(0.0, 1.0) };
    let (x, y) = (a[0] + t * dx - point[0], a[1] + t * dy - point[1]);
    ((x * x + y * y).sqrt(), t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_node_way() -> DataSet {
        let mut dataset = DataSet::new();
        let mut edit = dataset.edit();
        let first = edit.add_node([0.0, 0.0], Tags::default());
        let second = edit.add_node([10.0, 0.0], Tags::default());
        edit.add_way(vec![first, second], Tags::default());
        edit.commit("add");
        dataset
    }

    #[test]
    fn edit_scope_rolls_back_changes_outside_it() {
        let mut dataset = two_node_way();
        dataset.edit_scope = Some(EditScope::new(&dataset, [Primitive::Node(0)].into_iter().collect(), [Primitive::Way(0)].into_iter().collect()));
        let mut edit = dataset.edit();
        edit.move_node(0, [1.0, 1.0]);
        let new_node = edit.add_node([5.0, 5.0], Tags::default());
        assert!(edit.commit("inside"));
        assert_eq!(dataset.nodes[0].pos, [1.0, 1.0]);
        // a node made in the scope stays editable
        let mut edit = dataset.edit();
        edit.move_node(new_node, [6.0, 6.0]);
        assert!(edit.commit("new"));
        let undo_depth = dataset.undo_stack.len();
        let mut edit = dataset.edit();
        edit.move_node(0, [2.0, 2.0]);
        edit.move_node(1, [3.0, 3.0]);
        assert!(!edit.commit("outside"));
        assert_eq!((dataset.nodes[0].pos, dataset.nodes[1].pos, dataset.refused_edits), ([1.0, 1.0], [10.0, 0.0], 1));
        assert_eq!(dataset.undo_stack.len(), undo_depth);
        // a linked way may change, without being in the scope
        let mut edit = dataset.edit();
        let inserted = edit.add_node([5.0, 0.0], Tags::default());
        ops::insert_into_segment(&mut edit, 0, 1, inserted);
        assert!(edit.commit("linked"));
        assert_eq!(dataset.ways[0].nodes, vec![0, inserted, 1]);
        assert!(!dataset.edit_scope.as_ref().unwrap().allows(Primitive::Way(0)));
    }

    #[test]
    fn undo_redo_and_index() {
        let mut dataset = two_node_way();
        assert_eq!(dataset.parent_ways(0), vec![0]);
        assert_eq!(dataset.node_use(0), 1);
        let mut edit = dataset.edit();
        edit.move_node(1, [100.0, 50.0]);
        edit.commit("move");
        assert_eq!(dataset.way_bbox(0), Some([0.0, 0.0, 100.0, 50.0]));
        assert_eq!(dataset.query([90.0, 40.0, 110.0, 60.0]).count(), 2); // node + way
        dataset.undo();
        assert_eq!(dataset.nodes[1].pos, [10.0, 0.0]);
        assert_eq!(dataset.query([90.0, 40.0, 110.0, 60.0]).count(), 0);
        dataset.undo();
        assert!(dataset.nodes.iter().all(|n| n.meta.deleted));
        assert_eq!(dataset.node_use(0), 0);
        assert!(!dataset.is_modified());
        dataset.redo();
        dataset.redo();
        assert_eq!(dataset.nodes[1].pos, [100.0, 50.0]);
    }

    #[test]
    fn merge_drag() {
        let mut dataset = two_node_way();
        for x in 1..5 {
            let mut edit = dataset.edit();
            edit.move_node(0, [x as f64, 0.0]);
            edit.commit_with("Move", true);
        }
        assert_eq!(dataset.undo_stack.len(), 2);
        dataset.undo();
        assert_eq!(dataset.nodes[0].pos, [0.0, 0.0]);
    }

    #[test]
    fn merc_roundtrip() {
        let mercator = latlon_to_mercator(43.6001514, 3.8964726);
        let (lat, lon) = mercator_to_latlon(mercator);
        assert!((lat - 43.6001514).abs() < 1e-9 && (lon - 3.8964726).abs() < 1e-9);
    }
}
