//! .osm XML (API 0.6 / JOSM flavour: `action` attributes, negative ids for new objects).

use crate::*;
use anyhow::{bail, Context, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::fmt::Write as _;

fn for_each_attribute<'a>(element: &'a BytesStart<'a>, mut visit: impl FnMut(&str, std::borrow::Cow<'a, str>)) -> Result<()> {
    for attribute in element.attributes() {
        let attribute = attribute?;
        visit(attribute.key.as_ref(), attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0)?);
    }
    Ok(())
}

/// The primitive whose child elements (`tag`, `nd`, `member`) are being read.
enum OpenPrimitive {
    None,
    Node(u32),
    Way(u32),
    Relation(u32),
}

pub fn read_osm(text: &str) -> Result<DataSet> {
    let mut dataset = DataSet::new();
    let mut reader = Reader::from_str(text);
    let mut open_primitive = OpenPrimitive::None;
    // Way node refs are resolved at the end: nodes may come after the ways that use them.
    let mut node_refs_per_way: Vec<Vec<i64>> = Vec::new();
    // objects from the server without a version (Overpass without meta): an upload would overwrite others' work
    let mut some_version_missing = false;
    // nodes beyond the Mercator limit are moved to it: uploading them would move them on the server
    let mut some_latitude_clamped = false;
    loop {
        let event = reader
            .read_event()
            .with_context(|| i18n::tr!("XML error at byte {position}", position = reader.buffer_position()))?;
        let (element, is_empty_element) = match &event {
            Event::Start(element) => (element, false),
            Event::Empty(element) => (element, true),
            Event::End(element) => {
                if matches!(element.name().as_ref(), "node" | "way" | "relation") {
                    open_primitive = OpenPrimitive::None;
                }
                continue;
            }
            Event::Eof => break,
            _ => continue,
        };
        match element.name().as_ref() {
            "osm" => {
                let (mut address, mut world) = (None, None);
                for_each_attribute(element, |key, value| match key {
                    "upload" if value == "never" || value == "false" => dataset.upload_allowed = false,
                    "pending_changeset" => dataset.pending_changeset = value.parse().ok(),
                    "server" if !value.is_empty() => address = Some(value.into_owned()),
                    "world" if !value.is_empty() => world = Some(value.into_owned()),
                    _ => {}
                })?;
                if address.is_some() || world.is_some() {
                    dataset.server = Some(ServerMark { address: address.unwrap_or_default(), world });
                }
            }
            "bounds" => {
                let (mut min_lat, mut min_lon, mut max_lat, mut max_lon) = (0.0, 0.0, 0.0, 0.0);
                for_each_attribute(element, |key, value| {
                    let degrees = value.parse().unwrap_or(0.0);
                    match key {
                        "minlat" => min_lat = degrees,
                        "minlon" => min_lon = degrees,
                        "maxlat" => max_lat = degrees,
                        "maxlon" => max_lon = degrees,
                        _ => {}
                    }
                })?;
                let (min_corner, max_corner) = (latlon_to_mercator(min_lat, min_lon), latlon_to_mercator(max_lat, max_lon));
                dataset.bounds.push([min_corner[0], min_corner[1], max_corner[0], max_corner[1]]);
            }
            element_name @ ("node" | "way" | "relation") => {
                let mut meta = Meta { id: 0, version: 0, deleted: false, modified: false };
                let (mut lat, mut lon) = (f64::NAN, f64::NAN);
                let mut visible = true;
                let mut has_version = false;
                for_each_attribute(element, |key, value| match key {
                    "id" => meta.id = value.parse().unwrap_or(0),
                    "version" => {
                        has_version = true;
                        meta.version = value.parse().unwrap_or(0)
                    }
                    "lat" => lat = value.parse().unwrap_or(f64::NAN),
                    "lon" => lon = value.parse().unwrap_or(f64::NAN),
                    "visible" => visible = value != "false",
                    "action" => match &*value {
                        "modify" => meta.modified = true,
                        "delete" => {
                            meta.modified = true;
                            meta.deleted = true
                        }
                        _ => {}
                    },
                    _ => {}
                })?;
                if meta.id == 0 {
                    bail!(i18n::tr!("{element} without id at byte {position}", element = element_name, position = reader.buffer_position()));
                }
                if !visible {
                    continue; // history leftovers: not editable data
                }
                some_version_missing |= meta.id > 0 && !has_version;
                some_latitude_clamped |= lat.abs() > MAX_MERCATOR_LATITUDE;
                open_primitive = match element_name {
                    "node" => {
                        if lat.is_nan() || lon.is_nan() {
                            bail!(i18n::tr!("node {id} without coordinates", id = meta.id));
                        }
                        OpenPrimitive::Node(dataset.push_node(Node { meta, pos: latlon_to_mercator(lat, lon), tags: Tags::default() }))
                    }
                    "way" => {
                        node_refs_per_way.push(Vec::new());
                        OpenPrimitive::Way(dataset.push_way(Way { meta, nodes: Vec::new(), tags: Tags::default() }))
                    }
                    _ => OpenPrimitive::Relation(dataset.push_relation(Relation { meta, members: Vec::new(), tags: Tags::default() })),
                };
                if is_empty_element {
                    open_primitive = OpenPrimitive::None;
                }
            }
            "tag" => {
                let (mut tag_key, mut tag_value) = (None, None);
                for_each_attribute(element, |attribute, value| match attribute {
                    "k" => tag_key = Some(value),
                    "v" => tag_value = Some(value),
                    _ => {}
                })?;
                let (Some(tag_key), Some(tag_value)) = (tag_key, tag_value) else { continue };
                let tag = (dataset.strings.intern(&tag_key), dataset.strings.intern(&tag_value));
                match open_primitive {
                    OpenPrimitive::Node(i) => dataset.nodes[i as usize].tags.0.push(tag),
                    OpenPrimitive::Way(i) => dataset.ways[i as usize].tags.0.push(tag),
                    OpenPrimitive::Relation(i) => dataset.relations[i as usize].tags.0.push(tag),
                    OpenPrimitive::None => {}
                }
            }
            "nd" => {
                if let OpenPrimitive::Way(_) = open_primitive {
                    for_each_attribute(element, |key, value| {
                        if key == "ref" {
                            node_refs_per_way.last_mut().unwrap().push(value.parse().unwrap_or(0));
                        }
                    })?;
                }
            }
            "member" => {
                if let OpenPrimitive::Relation(i) = open_primitive {
                    let (mut kind, mut id, mut role) = (None, 0i64, String::new());
                    for_each_attribute(element, |key, value| match key {
                        "type" => {
                            kind = match &*value {
                                "node" => Some(Kind::Node),
                                "way" => Some(Kind::Way),
                                "relation" => Some(Kind::Relation),
                                _ => None,
                            }
                        }
                        "ref" => id = value.parse().unwrap_or(0),
                        "role" => role = value.into_owned(),
                        _ => {}
                    })?;
                    if let Some(kind) = kind {
                        let role = dataset.strings.intern(&role);
                        dataset.relations[i as usize].members.push(Member { kind, id, role });
                    }
                }
            }
            _ => {}
        }
    }
    dataset.upload_allowed &= !some_version_missing && !some_latitude_clamped;
    resolve_refs(&mut dataset, node_refs_per_way);
    Ok(dataset)
}

/// Gives way `i` the nodes of `node_refs_per_way[i]` (ids), counts the missing ones, then builds the index.
pub(crate) fn resolve_refs(dataset: &mut DataSet, node_refs_per_way: Vec<Vec<i64>>) {
    for (way_index, node_ids) in node_refs_per_way.into_iter().enumerate() {
        let mut nodes = Vec::with_capacity(node_ids.len());
        for id in node_ids {
            match dataset.node_ids.get(&id) {
                Some(&node) => nodes.push(node),
                None => dataset.missing_refs += 1,
            }
        }
        dataset.ways[way_index].nodes = nodes;
    }
    // a way missing some of its nodes would be uploaded cut short
    dataset.upload_allowed &= dataset.missing_refs == 0;
    dataset.build_index();
}

fn escape_xml(text: &str) -> std::borrow::Cow<'_, str> {
    quick_xml::escape::escape(text)
}

// Element bodies shared by the .osm and the osmChange writers; each writer writes its own opening attributes.

fn write_tags(xml: &mut String, dataset: &DataSet, tags: &Tags) {
    for &(k, v) in &tags.0 {
        let _ = writeln!(xml, "    <tag k='{}' v='{}' />", escape_xml(dataset.strings.str(k)), escape_xml(dataset.strings.str(v)));
    }
}

pub(crate) fn write_lat_lon(xml: &mut String, node: &Node) {
    let (lat, lon) = mercator_to_latlon(node.pos);
    let _ = write!(xml, " lat='{lat:.7}' lon='{lon:.7}'");
}

/// From the coordinates to the end of the element.
pub(crate) fn write_node_body(xml: &mut String, dataset: &DataSet, node: &Node) {
    write_lat_lon(xml, node);
    if node.tags.is_empty() {
        xml.push_str(" />\n");
    } else {
        xml.push_str(">\n");
        write_tags(xml, dataset, &node.tags);
        xml.push_str("  </node>\n");
    }
}

pub(crate) fn write_way_body(xml: &mut String, dataset: &DataSet, way: &Way) {
    xml.push_str(">\n");
    for &node in &way.nodes {
        let _ = writeln!(xml, "    <nd ref='{}' />", dataset.nodes[node as usize].meta.id);
    }
    write_tags(xml, dataset, &way.tags);
    xml.push_str("  </way>\n");
}

pub(crate) fn write_relation_body(xml: &mut String, dataset: &DataSet, rel: &Relation) {
    xml.push_str(">\n");
    for member in &rel.members {
        let role = escape_xml(dataset.strings.str(member.role));
        let _ = writeln!(xml, "    <member type='{}' ref='{}' role='{}' />", member.kind.name(), member.id, role);
    }
    write_tags(xml, dataset, &rel.tags);
    xml.push_str("  </relation>\n");
}

/// Writes the data set the way JOSM does, so JOSM can open it and upload it.
pub fn write_osm(dataset: &DataSet) -> String {
    let mut xml = String::with_capacity(dataset.nodes.len() * 120);
    let program_name = crate::program().name;
    xml.push_str("<?xml version='1.0' encoding='UTF-8'?>\n");
    let _ = write!(xml, "<osm version='0.6' generator='{program_name}'{}", if dataset.upload_allowed { "" } else { " upload='never'" });
    if let Some(changeset) = dataset.pending_changeset {
        let _ = write!(xml, " pending_changeset='{changeset}'");
    }
    if let Some(server) = &dataset.server {
        let _ = write!(xml, " server='{}'", escape_xml(&server.address));
        if let Some(world) = &server.world {
            let _ = write!(xml, " world='{}'", escape_xml(world));
        }
    }
    xml.push_str(">\n");
    for bounds in &dataset.bounds {
        let ((min_lat, min_lon), (max_lat, max_lon)) = (mercator_to_latlon([bounds[0], bounds[1]]), mercator_to_latlon([bounds[2], bounds[3]]));
        let _ = writeln!(xml, "  <bounds minlat='{min_lat:.7}' minlon='{min_lon:.7}' maxlat='{max_lat:.7}' maxlon='{max_lon:.7}' origin='{program_name}' />");
    }
    let write_open_tag = |xml: &mut String, kind: &str, meta: &Meta| {
        let _ = write!(xml, "  <{kind} id='{}'", meta.id);
        if meta.deleted {
            xml.push_str(" action='delete'");
        } else if meta.modified {
            xml.push_str(" action='modify'");
        }
        xml.push_str(" visible='true'");
        if meta.id > 0 {
            let _ = write!(xml, " version='{}'", meta.version);
        }
    };
    // created then deleted (never existed), or deletion already uploaded
    let is_skipped = |meta: &Meta| meta.deleted && (meta.id < 0 || !meta.modified);
    for node in dataset.nodes.iter().filter(|node| !is_skipped(&node.meta)) {
        write_open_tag(&mut xml, "node", &node.meta);
        write_node_body(&mut xml, dataset, node);
    }
    for way in dataset.ways.iter().filter(|way| !is_skipped(&way.meta)) {
        write_open_tag(&mut xml, "way", &way.meta);
        write_way_body(&mut xml, dataset, way);
    }
    for rel in dataset.relations.iter().filter(|rel| !is_skipped(&rel.meta)) {
        write_open_tag(&mut xml, "relation", &rel.meta);
        write_relation_body(&mut xml, dataset, rel);
    }
    xml.push_str("</osm>\n");
    xml
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_nodes_block_upload() {
        let cut = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/><way id='5' version='1'><nd ref='1'/><nd ref='2'/></way></osm>").unwrap();
        assert_eq!(cut.missing_refs, 1);
        assert!(!cut.upload_allowed);
        assert!(write_osm(&cut).contains("upload='never'"));
        let whole = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/><node id='2' version='1' lat='1' lon='2'/><way id='5' version='1'><nd ref='1'/><nd ref='2'/></way></osm>").unwrap();
        assert!(whole.upload_allowed);
    }

    #[test]
    fn unsafe_uploads_are_blocked() {
        assert!(!read_osm("<osm><node id='1' version='1' lat='-89.99' lon='1'/></osm>").unwrap().upload_allowed);
        assert!(!read_osm("<osm><node id='1' lat='1' lon='1'/></osm>").unwrap().upload_allowed);
        // new objects have no version
        assert!(read_osm("<osm><node id='-1' lat='1' lon='1'/></osm>").unwrap().upload_allowed);
    }

    #[test]
    fn pending_changeset_survives_a_save() {
        let mut dataset = read_osm("<osm><node id='1' version='1' lat='1' lon='1'/></osm>").unwrap();
        dataset.pending_changeset = Some(42);
        let again = read_osm(&write_osm(&dataset)).unwrap();
        assert_eq!(again.pending_changeset, Some(42));
        assert!(again.upload_allowed);
    }

    #[test]
    fn data_stays_tied_to_its_server() {
        let numbered = "<osm><node id='1' version='1' lat='1' lon='1'/></osm>";
        let mark = |address: &str, world: Option<&str>| ServerMark { address: address.into(), world: world.map(str::to_string) };
        let of = |address: Option<&str>| DataSet { server: address.map(|address| mark(address, None)), ..read_osm(numbered).unwrap() };
        let of_world = |address: &str, world: &str| DataSet { server: Some(mark(address, Some(world))), ..read_osm(numbered).unwrap() };
        let new = || read_osm("<osm><node id='-1' lat='1' lon='1'/></osm>").unwrap();
        assert_eq!((new().origin(), of(None).origin(), of(Some("http://a")).origin()), (Origin::New, Origin::Unknown, Origin::Server(&mark("http://a", None))));
        // a new relation with a member of the server
        assert_eq!(read_osm("<osm><relation id='-1'><member type='way' ref='7' role=''/></relation></osm>").unwrap().origin(), Origin::Unknown);
        // it survives a save, whatever the address holds
        assert_eq!(read_osm(&write_osm(&of(Some("http://a/'&<")))).unwrap().origin(), Origin::Server(&mark("http://a/'&<", None)));
        let again = read_osm(&write_osm(&of_world("http://a", "0123"))).unwrap().server.unwrap();
        assert_eq!((again.address.as_str(), again.world.as_deref()), ("http://a", Some("0123")));
        assert_eq!(read_osm(&write_osm(&of(None))).unwrap().origin(), Origin::Unknown);
        for merge in [|mine: &mut DataSet, other: &DataSet| drop(mine.merge(other, None)), |mine: &mut DataSet, other: &DataSet| drop(mine.merge_layer(other))] {
            let merged = |mut mine: DataSet, other: DataSet| {
                merge(&mut mine, &other);
                (mine.server, mine.upload_allowed)
            };
            let a = || Some(mark("http://a", None));
            assert_eq!(merged(new(), of(Some("http://a"))), (a(), true));
            assert_eq!(merged(of(Some("http://a")), new()), (a(), true));
            assert_eq!(merged(of(Some("http://a")), of(Some("http://a"))), (a(), true));
            // the same world elsewhere is the same, at its new address; another one at the same address is not
            let (moved, allowed) = merged(of_world("http://a", "1"), of_world("http://b", "1"));
            assert_eq!((moved.unwrap().address.as_str(), allowed), ("http://b", true));
            assert!(!merged(of_world("http://a", "1"), of_world("http://a", "2")).1);
            assert!(!merged(of_world("http://a", "1"), of(Some("http://a"))).1);
            // what is not known stays so; two servers never go anywhere
            assert_eq!(merged(of(None), of(Some("http://a"))), (None, true));
            assert_eq!(merged(of(Some("http://a")), of(None)), (None, true));
            assert!(!merged(of(Some("http://a")), of(Some("http://b"))).1);
        }
    }

    #[test]
    fn sample_roundtrip() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/sample.osm");
        let text = std::fs::read_to_string(path).unwrap();
        let dataset = read_osm(&text).unwrap();
        assert!(dataset.nodes.len() > 1000 && dataset.ways.len() > 100);
        let again = read_osm(&write_osm(&dataset)).unwrap();
        assert_eq!(again.nodes.len(), dataset.nodes.len());
        assert_eq!(again.ways.len(), dataset.ways.len());
        assert_eq!(again.relations.len(), dataset.relations.len());
        for (a, b) in dataset.nodes.iter().zip(&again.nodes) {
            let (before, after) = (mercator_to_latlon(a.pos), mercator_to_latlon(b.pos));
            assert!((before.0 - after.0).abs() < 1e-7 && (before.1 - after.1).abs() < 1e-7);
            assert_eq!(a.tags.0.len(), b.tags.0.len());
        }
        assert_eq!(write_osm(&again), write_osm(&dataset));
    }

    #[test]
    fn actions_and_escaping() {
        let xml = "<osm version='0.6'><node id='-3' action='modify' lat='1' lon='2'><tag k='name' v='a &amp; &apos;b&apos; &lt;c&gt;'/></node>\
                 <node id='5' version='2' action='delete' lat='1' lon='2'/></osm>";
        let dataset = read_osm(xml).unwrap();
        assert_eq!(dataset.tag(Primitive::Node(0), "name"), Some("a & 'b' <c>"));
        assert!(dataset.nodes[1].meta.deleted);
        let out = write_osm(&dataset);
        assert!(out.contains("action='delete'") && out.contains("version='2'"));
        assert_eq!(read_osm(&out).unwrap().tag(Primitive::Node(0), "name"), Some("a & 'b' <c>"));
    }
}
