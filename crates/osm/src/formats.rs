//! The other file formats that can be opened: `.osm.pbf`, compressed `.osm` (gzip, bzip2, xz) and GeoJSON.

use crate::*;
use anyhow::{anyhow, bail, Context, Result};
use std::io::{BufReader, Read};
use std::path::Path;

/// Larger `.pbf` files are only read inside an area (a regional extract holds tens of millions of nodes).
pub const PBF_WHOLE_MAX: u64 = 64 << 20;
/// Most decompressed XML read into memory.
const XML_MAX_BYTES: u64 = 3 << 30;

/// Opens any supported file. `area` (WGS84 `[minlon, minlat, maxlon, maxlat]`) limits what is read from
/// a large `.pbf`; other formats are always read whole.
pub fn read_file(path: &Path, area: Option<[f64; 4]>) -> Result<DataSet> {
    let file_name = path.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    if file_name.ends_with(".pbf") {
        let size_bytes = std::fs::metadata(path)?.len();
        let area = match (size_bytes > PBF_WHOLE_MAX, area) {
            (false, _) => None,
            (true, Some(area)) => Some(area),
            (true, None) => bail!(i18n::tr!(
                "{size} MB file, too large to load whole: zoom in on the area you need (0.25 square degrees at most) and open it again, only the visible area will be loaded",
                size = size_bytes >> 20
            )),
        };
        return read_pbf(path, area);
    }
    let file = std::fs::File::open(path)?;
    let mut decompressed: Box<dyn Read> = if file_name.ends_with(".gz") {
        Box::new(flate2::read::MultiGzDecoder::new(BufReader::new(file)))
    } else if file_name.ends_with(".bz2") {
        Box::new(bzip2::read::MultiBzDecoder::new(BufReader::new(file)))
    } else if file_name.ends_with(".xz") {
        let mut bytes = Vec::new();
        lzma_rs::xz_decompress(&mut BufReader::new(file), &mut bytes).map_err(|e| anyhow!("xz: {e:?}"))?;
        Box::new(std::io::Cursor::new(bytes))
    } else {
        Box::new(file)
    };
    let mut text = String::new();
    decompressed.by_ref().take(XML_MAX_BYTES + 1).read_to_string(&mut text).context(i18n::tr!("reading"))?;
    if text.len() as u64 > XML_MAX_BYTES {
        bail!(i18n::tr!("more than {size} GB once decompressed", size = XML_MAX_BYTES >> 30));
    }
    if file_name.ends_with(".geojson") || file_name.ends_with(".json") || text.trim_start().starts_with('{') {
        return read_geojson(&text);
    }
    read_osm(&text)
}

// ---------------- PBF ----------------

type OwnedTags = Vec<(String, String)>;

/// Joins two partial results of a parallel pass (appends the shorter to the longer).
fn concat_results<T>(mut a: Vec<T>, mut b: Vec<T>) -> Vec<T> {
    if a.len() < b.len() {
        std::mem::swap(&mut a, &mut b);
    }
    a.append(&mut b);
    a
}

fn to_owned_tags<'a>(tags: impl Iterator<Item = (&'a str, &'a str)>) -> OwnedTags {
    tags.map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// Reads a `.osm.pbf`. With an area: nodes inside it, every way that uses one of them (made complete by a
/// last pass over the nodes), and relations with a member among those. Without: everything.
/// Each pass decodes the file's blocks on all cores.
pub fn read_pbf(path: &Path, area: Option<[f64; 4]>) -> Result<DataSet> {
    use osmpbf::{Element, ElementReader, RelMemberType};
    let is_inside_area = |lat: f64, lon: f64| area.is_none_or(|a| lon >= a[0] && lat >= a[1] && lon <= a[2] && lat <= a[3]);
    /// (id, lat, lon, version, tags)
    type PbfNode = (i64, f64, f64, Option<i32>, OwnedTags);
    let read_node = |element: &Element, keep: &dyn Fn(i64, f64, f64) -> bool| -> Option<PbfNode> {
        match element {
            Element::Node(n) if keep(n.id(), n.lat(), n.lon()) => Some((n.id(), n.lat(), n.lon(), n.info().version(), to_owned_tags(n.tags()))),
            Element::DenseNode(n) if keep(n.id(), n.lat(), n.lon()) => {
                Some((n.id(), n.lat(), n.lon(), n.info().map(|info| info.version()), to_owned_tags(n.tags())))
            }
            _ => None,
        }
    };
    // pass 1: nodes
    let nodes: Vec<PbfNode> = ElementReader::from_path(path)?.par_map_reduce(
        |element| read_node(&element, &|_, lat, lon| is_inside_area(lat, lon)).into_iter().collect(),
        Vec::new,
        concat_results,
    )?;
    let kept_node_ids: AHashSet<i64> = if area.is_some() { nodes.iter().map(|node| node.0).collect() } else { AHashSet::new() };
    // pass 2: ways using a kept node, relations (filtered below, once all kept ways are known)
    enum PbfParent {
        /// (id, version, node ids, tags)
        Way(i64, Option<i32>, Vec<i64>, OwnedTags),
        /// (id, version, members as (kind, id, role), tags)
        Relation(i64, Option<i32>, Vec<(Kind, i64, String)>, OwnedTags),
    }
    let parents: Vec<PbfParent> = ElementReader::from_path(path)?.par_map_reduce(
        |element| match element {
            Element::Way(way) => {
                let node_ids: Vec<i64> = way.refs().collect();
                if area.is_some() && !node_ids.iter().any(|id| kept_node_ids.contains(id)) {
                    return Vec::new();
                }
                vec![PbfParent::Way(way.id(), way.info().version(), node_ids, to_owned_tags(way.tags()))]
            }
            Element::Relation(rel) => {
                let members = rel
                    .members()
                    .map(|member| {
                        let kind = match member.member_type {
                            RelMemberType::Node => Kind::Node,
                            RelMemberType::Way => Kind::Way,
                            RelMemberType::Relation => Kind::Relation,
                        };
                        (kind, member.member_id, member.role().unwrap_or("").to_string())
                    })
                    .collect();
                vec![PbfParent::Relation(rel.id(), rel.info().version(), members, to_owned_tags(rel.tags()))]
            }
            _ => Vec::new(),
        },
        Vec::new,
        concat_results,
    )?;
    // pass 3: nodes of the kept ways that lie outside the area
    let mut missing_node_ids: AHashSet<i64> = AHashSet::new();
    if area.is_some() {
        for parent in &parents {
            if let PbfParent::Way(_, _, node_ids, _) = parent {
                missing_node_ids.extend(node_ids.iter().filter(|id| !kept_node_ids.contains(id)));
            }
        }
    }
    let outside_nodes: Vec<PbfNode> = if missing_node_ids.is_empty() {
        Vec::new()
    } else {
        ElementReader::from_path(path)?.par_map_reduce(
            |element| read_node(&element, &|id, _, _| missing_node_ids.contains(&id)).into_iter().collect(),
            Vec::new,
            concat_results,
        )?
    };

    let mut dataset = DataSet::new();
    let mut some_version_missing = false;
    let mut some_latitude_clamped = false;
    let mut make_meta = |id: i64, version: Option<i32>| {
        let version = version.filter(|&v| v > 0).map(|v| v as u32);
        some_version_missing |= version.is_none();
        Meta { id, version: version.unwrap_or(0), deleted: false, modified: false }
    };
    for (id, lat, lon, version, tags) in nodes.into_iter().chain(outside_nodes) {
        some_latitude_clamped |= lat.abs() > MAX_MERCATOR_LATITUDE;
        let tags = dataset.intern_pairs(tags.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        dataset.push_node(Node { meta: make_meta(id, version), pos: latlon_to_mercator(lat, lon), tags });
    }
    let mut node_refs_per_way = Vec::new();
    let mut pending_rels = Vec::new();
    for parent in parents {
        match parent {
            PbfParent::Way(id, version, node_ids, tags) => {
                let tags = dataset.intern_pairs(tags.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                dataset.push_way(Way { meta: make_meta(id, version), nodes: Vec::new(), tags });
                node_refs_per_way.push(node_ids);
            }
            PbfParent::Relation(id, version, members, tags) => pending_rels.push((id, version, members, tags)),
        }
    }
    for (id, version, members, tags) in pending_rels {
        let member_is_loaded = |(kind, id, _): &(Kind, i64, String)| match kind {
            Kind::Node => dataset.node_ids.contains_key(id),
            Kind::Way => dataset.way_ids.contains_key(id),
            Kind::Relation => false,
        };
        if area.is_some() && !members.iter().any(member_is_loaded) {
            continue;
        }
        let members = members.into_iter().map(|(kind, id, role)| Member { kind, id, role: dataset.strings.intern(&role) }).collect();
        let tags = dataset.intern_pairs(tags.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        dataset.push_relation(Relation { meta: make_meta(id, version), members, tags });
    }
    if let Some(area) = area {
        let (min_corner, max_corner) = (latlon_to_mercator(area[1], area[0]), latlon_to_mercator(area[3], area[2]));
        dataset.bounds.push([min_corner[0], min_corner[1], max_corner[0], max_corner[1]]);
    }
    // without versions an upload would be refused or overwrite other people's work; clamped nodes would be moved
    dataset.upload_allowed = !some_version_missing && !some_latitude_clamped;
    crate::xml::resolve_refs(&mut dataset, node_refs_per_way);
    Ok(dataset)
}

// ---------------- GeoJSON ----------------

/// GeoJSON (RFC 7946, WGS84) as new objects: points → nodes, lines → ways, polygons → closed ways, or
/// multipolygon relations when they have holes or several parts. Properties become tags. The layer is
/// marked "do not upload": imported data goes to OSM only by copying what was checked into an OSM layer.
pub fn read_geojson(text: &str) -> Result<DataSet> {
    use serde_json::Value;
    let document: Value = serde_json::from_str(text).context("JSON")?;
    if let Some(crs_name) = document.pointer("/crs/properties/name").and_then(Value::as_str) {
        if !(crs_name.contains("CRS84") || crs_name.ends_with(":4326") || crs_name.ends_with("::4326")) {
            bail!(i18n::tr!(
                "projection {projection} not supported: only WGS84 coordinates (EPSG:4326) are read",
                projection = crs_name
            ));
        }
    }
    let mut dataset = DataSet::new();
    dataset.upload_allowed = false;
    let mut geometries: Vec<(&Value, Option<&Value>)> = Vec::new();
    collect_geometries(&document, None, &mut geometries)?;
    for (geometry, properties) in geometries {
        let tags: Vec<(String, String)> = properties
            .and_then(Value::as_object)
            .map(|object| {
                object
                    .iter()
                    .filter_map(|(key, value)| match value {
                        Value::Null => None,
                        Value::String(text) => Some((key.clone(), text.clone())),
                        Value::Number(_) | Value::Bool(_) => Some((key.clone(), value.to_string())),
                        _ => Some((key.clone(), value.to_string())),
                    })
                    .filter(|(key, value)| !key.is_empty() && !value.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        add_geometry(&mut dataset, geometry, &tags)?;
    }
    if dataset.nodes.is_empty() {
        bail!(i18n::tr!("no geometry found"));
    }
    let way_count = dataset.ways.len();
    crate::xml::resolve_refs(&mut dataset, vec![]);
    debug_assert_eq!(way_count, dataset.ways.len());
    Ok(dataset)
}

/// Flattens collections into (geometry, properties of its feature) pairs.
fn collect_geometries<'a>(
    value: &'a serde_json::Value,
    properties: Option<&'a serde_json::Value>,
    geometries: &mut Vec<(&'a serde_json::Value, Option<&'a serde_json::Value>)>,
) -> Result<()> {
    match value.get("type").and_then(|kind| kind.as_str()) {
        Some("FeatureCollection") => {
            let features = value
                .get("features")
                .and_then(|features| features.as_array())
                .ok_or_else(|| anyhow!(i18n::tr!("FeatureCollection without features")))?;
            for feature in features {
                collect_geometries(feature, None, geometries)?;
            }
        }
        Some("Feature") => {
            if let Some(geometry) = value.get("geometry").filter(|geometry| !geometry.is_null()) {
                collect_geometries(geometry, value.get("properties"), geometries)?;
            }
        }
        Some("GeometryCollection") => {
            for geometry in value.get("geometries").and_then(|list| list.as_array()).into_iter().flatten() {
                collect_geometries(geometry, properties, geometries)?;
            }
        }
        Some(_) => geometries.push((value, properties)),
        None => bail!(i18n::tr!("GeoJSON object without type")),
    }
    Ok(())
}

/// A GeoJSON `[lon, lat]` position as Mercator.
fn parse_position(position: &serde_json::Value) -> Result<[f64; 2]> {
    let numbers = position.as_array().ok_or_else(|| anyhow!(i18n::tr!("invalid coordinate")))?;
    let (lon, lat) = (numbers.first().and_then(|x| x.as_f64()), numbers.get(1).and_then(|y| y.as_f64()));
    match (lon, lat) {
        (Some(lon), Some(lat)) if (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat) => Ok(latlon_to_mercator(lat, lon)),
        _ => bail!(i18n::tr!(
            "coordinate outside WGS84: {coordinate} (the file may use another projection)",
            coordinate = position
        )),
    }
}

fn new_object_meta(dataset: &mut DataSet) -> Meta {
    Meta { id: dataset.allocate_new_id(), version: 0, deleted: false, modified: true }
}

fn add_node(dataset: &mut DataSet, pos: [f64; 2], tags: &[(String, String)]) -> u32 {
    let meta = new_object_meta(dataset);
    let tags = dataset.intern_pairs(tags.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    dataset.push_node(Node { meta, pos, tags })
}

/// A line or ring of nodes; a ring reuses its first node to close.
fn add_way(dataset: &mut DataSet, coordinates: &serde_json::Value, tags: &[(String, String)]) -> Result<u32> {
    let positions = coordinates
        .as_array()
        .ok_or_else(|| anyhow!(i18n::tr!("invalid line")))?
        .iter()
        .map(parse_position)
        .collect::<Result<Vec<_>>>()?;
    if positions.len() < 2 {
        bail!(i18n::tr!("line with fewer than 2 points"));
    }
    let closed = positions.len() > 3 && positions.first() == positions.last();
    let mut nodes: Vec<u32> = positions[..positions.len() - usize::from(closed)].iter().map(|&pos| add_node(dataset, pos, &[])).collect();
    nodes.dedup_by(|a, b| dataset.nodes[*a as usize].pos == dataset.nodes[*b as usize].pos);
    if closed {
        nodes.push(nodes[0]);
    }
    let meta = new_object_meta(dataset);
    let tags = dataset.intern_pairs(tags.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    Ok(dataset.push_way(Way { meta, nodes, tags }))
}

fn add_geometry(dataset: &mut DataSet, geometry: &serde_json::Value, tags: &[(String, String)]) -> Result<()> {
    let coordinates = geometry.get("coordinates").ok_or_else(|| anyhow!(i18n::tr!("geometry without coordinates")))?;
    let array_items = |value: &serde_json::Value| value.as_array().cloned().unwrap_or_default();
    match geometry.get("type").and_then(|kind| kind.as_str()).unwrap_or("") {
        "Point" => {
            add_node(dataset, parse_position(coordinates)?, tags);
        }
        "MultiPoint" => {
            for position in array_items(coordinates) {
                add_node(dataset, parse_position(&position)?, tags);
            }
        }
        "LineString" => {
            add_way(dataset, coordinates, tags)?;
        }
        "MultiLineString" => {
            for line in array_items(coordinates) {
                add_way(dataset, &line, tags)?;
            }
        }
        "Polygon" if array_items(coordinates).len() == 1 => {
            add_way(dataset, &array_items(coordinates)[0], tags)?;
        }
        geometry_type @ ("Polygon" | "MultiPolygon") => {
            let polygons = if geometry_type == "Polygon" { vec![coordinates.clone()] } else { array_items(coordinates) };
            let mut members = Vec::new();
            for polygon in polygons {
                // the first ring of a polygon is its outline, the others are holes
                for (ring_index, ring) in array_items(&polygon).iter().enumerate() {
                    let way = add_way(dataset, ring, &[])?;
                    let role = dataset.strings.intern(if ring_index == 0 { "outer" } else { "inner" });
                    members.push(Member { kind: Kind::Way, id: dataset.ways[way as usize].meta.id, role });
                }
            }
            let mut relation_tags: Vec<(String, String)> = vec![("type".into(), "multipolygon".into())];
            relation_tags.extend(tags.iter().filter(|(key, _)| key != "type").cloned());
            let meta = new_object_meta(dataset);
            let tags = dataset.intern_pairs(relation_tags.iter().map(|(k, v)| (k.as_str(), v.as_str())));
            dataset.push_relation(Relation { meta, members, tags });
        }
        other => bail!(i18n::tr!("geometry {geometry_type} not supported", geometry_type = other)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geojson_features() {
        let dataset = read_geojson(
            r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","properties":{"name":"A","n":3,"x":null},"geometry":{"type":"Point","coordinates":[3.87,43.61]}},
            {"type":"Feature","properties":{"highway":"path"},"geometry":{"type":"LineString","coordinates":[[3.87,43.61],[3.88,43.62]]}},
            {"type":"Feature","properties":{"building":"yes"},"geometry":{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}},
            {"type":"Feature","properties":{"landuse":"grass"},"geometry":{"type":"Polygon","coordinates":[[[0,0],[4,0],[4,4],[0,4],[0,0]],[[1,1],[2,1],[2,2],[1,1]]]}}
            ]}"#,
        )
        .unwrap();
        assert!(!dataset.upload_allowed);
        assert_eq!(dataset.ways.len(), 4);
        assert_eq!(dataset.relations.len(), 1);
        let point = Primitive::Node(0);
        assert_eq!(dataset.tag(point, "name"), Some("A"));
        assert_eq!(dataset.tag(point, "n"), Some("3"));
        assert_eq!(dataset.tag(point, "x"), None);
        // the triangle is a closed way of 3 distinct nodes
        let triangle = &dataset.ways[1];
        assert!(triangle.is_closed() && triangle.nodes.len() == 4);
        assert_eq!(dataset.tag(Primitive::Relation(0), "type"), Some("multipolygon"));
        assert_eq!(dataset.tag(Primitive::Relation(0), "landuse"), Some("grass"));
        assert!(dataset.meta(Primitive::Way(0)).id < 0 && dataset.meta(Primitive::Way(0)).modified);
        assert!(read_geojson(r#"{"type":"Point","coordinates":[700000,6200000]}"#).is_err());
    }
}
