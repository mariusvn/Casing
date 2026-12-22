//! Background imagery: XYZ / TMS tile sources, fetched by worker threads, kept on disk
//! (`<cache>/<program>/tiles/<source>/<z>/<x>/<y>`) and in GPU textures. While a tile loads, the nearest loaded
//! ancestor is drawn scaled up, so panning never shows holes. Per-source offset in metres (east, north).

use crate::view::View;
use ahash::{AHashMap, AHashSet};
use egui::{Color32, ColorImage, Painter, Pos2, Rect, TextureHandle, TextureOptions};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: String,
    /// `{z}`, `{x}`, `{y}`, `{-y}` (TMS rows), `{u}` (Bing quadkey), `{switch:a,b,c}` (sub-domains); WMS:
    /// `{bbox}` (the tile's box in EPSG:3857), `{proj}`, `{width}`, `{height}`.
    pub url: String,
    pub max_zoom: u8,
    pub attribution: String,
    /// Simultaneous downloads allowed by the provider's usage policy.
    pub conns: usize,
    /// Added by the user (saved with the settings).
    pub custom: bool,
    /// The map of a server whose data is being edited: never kept on disk, where it would be out of date for a month
    /// (so `Imagery::colour_at` does not know it). See `Imagery::forget`.
    pub live: bool,
    /// OAuth token of that server, when it only shows its map to its users.
    pub token: Option<String>,
}

impl Source {
    /// Where a tile is kept on disk; empty: nowhere.
    fn cache_path(&self, cache_directory: Option<&PathBuf>, z: u8, x: u32, y: u32) -> PathBuf {
        cache_directory.filter(|_| !self.live).map(|directory| directory.join(&self.id).join(z.to_string()).join(x.to_string()).join(y.to_string())).unwrap_or_default()
    }
}

pub fn builtin() -> Vec<Source> {
    let builtin_source = |id: &str, name: &str, url: &str, max_zoom, attribution: &str, conns| Source { id: id.into(), name: name.into(), url: url.into(), max_zoom, attribution: attribution.into(), conns, custom: false, live: false, token: None };
    vec![
        // tile.openstreetmap.org usage policy: identified client, at most 2 connections
        builtin_source("osm", "OpenStreetMap (standard)", "https://tile.openstreetmap.org/{z}/{x}/{y}.png", 19, i18n::tr!("© OpenStreetMap contributors"), 2),
        // the tile address editor-layer-index lists for Bing; Microsoft allows tracing it for OSM
        builtin_source("bing", "Bing aerial imagery", "https://ecn.{switch:t0,t1,t2,t3}.tiles.virtualearth.net/tiles/a{u}.jpeg?g=587&n=z", 20, "© Microsoft", 4),
        // blankTile=false: a 404 where it has no imagery at this zoom, not a grey "Map data not yet available" tile
        builtin_source("esri", "Esri World Imagery", "https://server.arcgisonline.com/ArcGIS/rest/services/World_Imagery/MapServer/tile/{z}/{y}/{x}?blankTile=false", 19, "Esri, Maxar, Earthstar Geographics", 4),
        // listed in editor-layer-index with permission to trace for OSM: older but often clearer than the above
        builtin_source("esri.clarity", "Esri World Imagery (Clarity) Beta", "https://clarity.maptiles.arcgis.com/arcgis/rest/services/World_Imagery/MapServer/tile/{z}/{y}/{x}", 19, "Esri, Maxar, Earthstar Geographics", 4),
        builtin_source(
            "fr.ign.bdortho",
            "IGN BD ORTHO (France)",
            "https://data.geopf.fr/wmts?SERVICE=WMTS&REQUEST=GetTile&VERSION=1.0.0&LAYER=ORTHOIMAGERY.ORTHOPHOTOS&STYLE=normal&TILEMATRIXSET=PM&FORMAT=image/jpeg&TILEMATRIX={z}&TILEROW={y}&TILECOL={x}",
            20,
            "IGN BD ORTHO",
            4,
        ),
    ]
}

/// Tile address: (source id, z, x, y).
type TileKey = (Arc<str>, u8, u32, u32);

/// Width of the Mercator world square, metres.
const WORLD_WIDTH: f64 = 2.0 * std::f64::consts::PI * osm::EARTH_RADIUS_METRES;
const CACHE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// Seconds before a failed tile is requested again.
const RETRY_DELAY: f64 = 30.0;
const MAX_LOADED_TILES: usize = 600;

fn tile_url(source: &Source, z: u8, x: u32, y: u32) -> String {
    let mut url = source.url.replace("{z}", &z.to_string()).replace("{x}", &x.to_string()).replace("{y}", &y.to_string()).replace("{-y}", &((1u32 << z) - 1 - y).to_string());
    if url.contains("{u}") {
        url = url.replace("{u}", &quadkey(z, x, y));
    }
    if url.contains("{bbox}") {
        let [min_x, min_y, max_x, max_y] = tile_box(z, x, y);
        url = url.replace("{bbox}", &format!("{min_x:.3},{min_y:.3},{max_x:.3},{max_y:.3}")).replace("{proj}", "EPSG:3857").replace("{width}", "256").replace("{height}", "256");
    }
    if let Some(switch_start) = url.find("{switch:") {
        if let Some(switch_length) = url[switch_start..].find('}') {
            let subdomains: Vec<String> = url[switch_start + 8..switch_start + switch_length].split(',').map(str::to_string).collect();
            let subdomain = subdomains[((x + y) as usize) % subdomains.len().max(1)].clone();
            url.replace_range(switch_start..switch_start + switch_length + 1, &subdomain);
        }
    }
    url
}

/// Bing tile name: one base-4 digit per zoom level, x bit + 2 × y bit, coarsest level first.
fn quadkey(z: u8, x: u32, y: u32) -> String {
    (1..=z).rev().map(|level| char::from(b'0' + (((x >> (level - 1)) & 1) + 2 * ((y >> (level - 1)) & 1)) as u8)).collect()
}

/// Mercator box of a tile: [minx, miny, maxx, maxy].
fn tile_box(z: u8, x: u32, y: u32) -> [f64; 4] {
    let tile_width = WORLD_WIDTH / (1u64 << z) as f64;
    let (min_x, max_y) = (x as f64 * tile_width - WORLD_WIDTH / 2.0, WORLD_WIDTH / 2.0 - y as f64 * tile_width);
    [min_x, max_y - tile_width, min_x + tile_width, max_y]
}

struct Job {
    key: TileKey,
    url: String,
    token: Option<String>,
    /// Empty: not kept on disk.
    cache_path: PathBuf,
    max_connections: usize,
}

enum Fetched {
    Image(ColorImage),
    /// The server has no tile here (404, blank).
    None,
    Error(String),
}

/// State shared with the download workers.
#[derive(Default)]
struct Shared {
    /// (jobs waiting, popped last first; keys being downloaded).
    queue: Mutex<(Vec<Job>, AHashSet<TileKey>)>,
    jobs_available: Condvar,
    active_downloads: AtomicUsize,
}

enum TileSlot {
    /// Texture and the frame it was last drawn in.
    Ready(TextureHandle, u64),
    /// Time of the failure (seconds, egui clock); infinite when the server has no tile there.
    Missing(f64),
}

pub struct Imagery {
    pub sources: Vec<Source>,
    /// Index into `sources` of the background shown under the data.
    pub active: Option<usize>,
    pub visible: bool,
    pub opacity: f32,
    /// Offset per source id, metres (east, north).
    pub offsets: AHashMap<String, [f64; 2]>,
    tiles: AHashMap<TileKey, TileSlot>,
    shared: Arc<Shared>,
    fetched_sender: Sender<(TileKey, Fetched)>,
    fetched_receiver: Receiver<(TileKey, Fetched)>,
    worker_count: usize,
    /// Tiles drawn this frame and still missing, with their distance to the view centre in points.
    wanted_tiles: Vec<(f32, Job)>,
    frame_number: u64,
    pub last_error: Option<String>,
    cache_directory: Option<PathBuf>,
}

impl Default for Imagery {
    fn default() -> Self {
        let (fetched_sender, fetched_receiver) = channel();
        Imagery {
            sources: builtin(),
            active: None,
            visible: true,
            opacity: 1.0,
            offsets: AHashMap::new(),
            tiles: AHashMap::new(),
            shared: Arc::default(),
            fetched_sender,
            fetched_receiver,
            worker_count: 0,
            wanted_tiles: Vec::new(),
            frame_number: 0,
            last_error: None,
            cache_directory: dirs::cache_dir().map(|directory| directory.join(osm::program().name).join("tiles")),
        }
    }
}

fn fetch_tile(agent: &ureq::Agent, job: &Job, shared: &Shared) -> Fetched {
    let cache_is_fresh = std::fs::metadata(&job.cache_path).ok().and_then(|metadata| metadata.modified().ok()).is_some_and(|modified| SystemTime::now().duration_since(modified).unwrap_or_default() < CACHE_MAX_AGE);
    let read_cached = || std::fs::read(&job.cache_path).ok();
    if let Some(bytes) = cache_is_fresh.then(read_cached).flatten() {
        match decode_tile(&bytes) {
            image @ Fetched::Image(_) => return image,
            // a broken file would be read first for 30 days: drop it and download again
            _ => drop(std::fs::remove_file(&job.cache_path)),
        }
    }
    // the provider's connection limit, shared by all workers
    while shared.active_downloads.fetch_add(1, Ordering::SeqCst) >= job.max_connections {
        shared.active_downloads.fetch_sub(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(15));
    }
    let mut request = agent.get(&job.url);
    if let Some(token) = &job.token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let response = request.call();
    shared.active_downloads.fetch_sub(1, Ordering::SeqCst);
    match response {
        Ok(mut response) if response.status() == 200 => match response.body_mut().with_config().limit(8 << 20).read_to_vec() {
            Ok(bytes) => decode_and_cache(&job.cache_path, &bytes),
            Err(e) => read_cached().map_or(Fetched::Error(e.to_string()), |bytes| decode_tile(&bytes)),
        },
        Ok(response) if matches!(response.status().as_u16(), 204 | 404) => Fetched::None,
        Ok(response) => read_cached().map_or(Fetched::Error(format!("HTTP {}", response.status())), |bytes| decode_tile(&bytes)),
        // offline: a stale tile is better than none
        Err(e) => read_cached().map_or(Fetched::Error(e.to_string()), |bytes| decode_tile(&bytes)),
    }
}

/// Decodes a downloaded tile and caches it only if it is an image (not an error page sent as 200).
fn decode_and_cache(cache_path: &std::path::Path, bytes: &[u8]) -> Fetched {
    let decoded = decode_tile(bytes);
    if let (Fetched::Image(_), Some(directory)) = (&decoded, cache_path.parent()) {
        let _ = std::fs::create_dir_all(directory);
        let _ = std::fs::write(cache_path, bytes);
    }
    decoded
}

fn decode_tile(bytes: &[u8]) -> Fetched {
    match image::load_from_memory(bytes) {
        Ok(image) => {
            let rgba_image = image.to_rgba8();
            Fetched::Image(ColorImage::from_rgba_unmultiplied([rgba_image.width() as usize, rgba_image.height() as usize], rgba_image.as_raw()))
        }
        Err(e) => Fetched::Error(i18n::tr!("unreadable image: {error}", error = e)),
    }
}

impl Imagery {
    pub fn active_source(&self) -> Option<&Source> {
        self.active.and_then(|index| self.sources.get(index)).filter(|_| self.visible)
    }

    pub fn offset(&self, source_id: &str) -> [f64; 2] {
        self.offsets.get(source_id).copied().unwrap_or([0.0, 0.0])
    }

    fn spawn_workers(&mut self, ctx: &egui::Context) {
        while self.worker_count < 6 {
            self.worker_count += 1;
            let (shared, fetched_sender, ctx) = (self.shared.clone(), self.fetched_sender.clone(), ctx.clone());
            std::thread::spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(20)))
                    .user_agent(osm::program().user_agent())
                    .http_status_as_error(false)
                    .build()
                    .into();
                loop {
                    let job = {
                        let mut queue = shared.queue.lock().unwrap();
                        loop {
                            if let Some(job) = queue.0.pop() {
                                queue.1.insert(job.key.clone());
                                break job;
                            }
                            queue = shared.jobs_available.wait(queue).unwrap();
                        }
                    };
                    let fetched = fetch_tile(&agent, &job, &shared);
                    shared.queue.lock().unwrap().1.remove(&job.key);
                    if fetched_sender.send((job.key, fetched)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
    }

    /// Turns finished downloads into textures. Call once per frame, before drawing.
    pub fn receive(&mut self, ctx: &egui::Context) {
        self.frame_number += 1;
        let now = ctx.input(|input| input.time);
        while let Ok((key, fetched)) = self.fetched_receiver.try_recv() {
            match fetched {
                Fetched::Image(image) => {
                    let texture = ctx.load_texture(format!("tile {}/{}/{}/{}", key.0, key.1, key.2, key.3), image, TextureOptions::LINEAR);
                    self.tiles.insert(key, TileSlot::Ready(texture, self.frame_number));
                    self.last_error = None;
                }
                Fetched::None => {
                    self.tiles.insert(key, TileSlot::Missing(f64::INFINITY));
                }
                Fetched::Error(e) => {
                    self.last_error = Some(e);
                    self.tiles.insert(key, TileSlot::Missing(now));
                }
            }
        }
        if self.tiles.len() > MAX_LOADED_TILES {
            // drop the textures used least recently
            let mut ready: Vec<(u64, TileKey)> = self.tiles.iter().filter_map(|(key, slot)| if let TileSlot::Ready(_, last_used) = slot { Some((*last_used, key.clone())) } else { None }).collect();
            ready.sort_by_key(|entry| entry.0);
            for (last_used, key) in ready.into_iter().take(self.tiles.len() - MAX_LOADED_TILES / 2) {
                if last_used + 2 < self.frame_number {
                    self.tiles.remove(&key);
                }
            }
        }
    }

    /// Draws `source_index` (index into `sources`) under the data of `view`, with an opacity and the source's offset.
    pub fn draw(&mut self, ctx: &egui::Context, painter: &Painter, view: &View, source_index: usize, opacity: f32) {
        let Some(source) = self.sources.get(source_index).cloned() else { return };
        self.draw_source(ctx, painter, view, &source, opacity);
    }

    /// The same for a source that is not in `sources`, so not in the program's list either.
    pub fn draw_source(&mut self, ctx: &egui::Context, painter: &Painter, view: &View, source: &Source, opacity: f32) {
        let source_id: Arc<str> = source.id.as_str().into();
        let offset_metres = self.offset(&source.id);
        let mercator_scale = osm::mercator_scale_factor(view.center);
        let offset = [offset_metres[0] * mercator_scale, offset_metres[1] * mercator_scale];
        // tile level: pixels of the tile match physical pixels (rounded so a 125 % display does not double the tiles)
        let level = view.zoom_step as f32 / crate::view::STEPS_PER_LEVEL as f32 + view.pixels_per_point.log2();
        let z = ((level - 0.35).ceil().max(0.0) as u8).min(source.max_zoom);
        let visible = view.visible();
        let (visible, tiles_per_side) = ([visible[0] - offset[0], visible[1] - offset[1], visible[2] - offset[0], visible[3] - offset[1]], 1u32 << z);
        let tile_width = WORLD_WIDTH / tiles_per_side as f64;
        let column_at = |mercator_x: f64| (((mercator_x + WORLD_WIDTH / 2.0) / tile_width).floor().max(0.0) as u32).min(tiles_per_side - 1);
        let row_at = |mercator_y: f64| (((WORLD_WIDTH / 2.0 - mercator_y) / tile_width).floor().max(0.0) as u32).min(tiles_per_side - 1);
        let (first_x, last_x, first_y, last_y) = (column_at(visible[0]), column_at(visible[2]), row_at(visible[3]), row_at(visible[1]));
        if (last_x - first_x + 1) as u64 * (last_y - first_y + 1) as u64 > 600 {
            return;
        }
        let tint = Color32::from_white_alpha((opacity.clamp(0.0, 1.0) * 255.0) as u8);
        let now = ctx.input(|input| input.time);
        let screen_rect = |tile_box: [f64; 4]| Rect::from_two_pos(view.to_screen([tile_box[0] + offset[0], tile_box[3] + offset[1]]), view.to_screen([tile_box[2] + offset[0], tile_box[1] + offset[1]]));
        let center = view.rect.center();
        let frame_number = self.frame_number;
        for y in first_y..=last_y {
            for x in first_x..=last_x {
                let rect = screen_rect(tile_box(z, x, y));
                let key: TileKey = (source_id.clone(), z, x, y);
                // none at this zoom (404) or refused (some servers answer 400 past their zoom levels)
                let not_served = matches!(self.tiles.get(&key), Some(TileSlot::Missing(_)));
                match self.tiles.get_mut(&key) {
                    Some(TileSlot::Ready(texture, last_used)) => {
                        *last_used = frame_number;
                        painter.image(texture.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
                        continue;
                    }
                    Some(TileSlot::Missing(failed_at)) if now - *failed_at < RETRY_DELAY => {}
                    _ => {
                        let distance_to_center = (rect.center() - center).length();
                        self.wanted_tiles.push((distance_to_center, self.job(source, &source_id, z, x, y)));
                    }
                }
                // nearest loaded ancestor, scaled up; where the server gives no tile at this zoom (a source whose
                // best zoom varies by area, a custom source set too deep), the first ancestor not tried yet is
                // asked for, climbing past those it does not give either
                let mut ask_ancestor = not_served;
                for levels_up in 1..=6u8.min(z) {
                    let (ancestor_z, ancestor_x, ancestor_y) = (z - levels_up, x >> levels_up, y >> levels_up);
                    let ancestor_key: TileKey = (source_id.clone(), ancestor_z, ancestor_x, ancestor_y);
                    match self.tiles.get(&ancestor_key) {
                        None if ask_ancestor => {
                            let distance_to_center = (rect.center() - center).length();
                            self.wanted_tiles.push((distance_to_center, self.job(source, &source_id, ancestor_z, ancestor_x, ancestor_y)));
                            ask_ancestor = false;
                        }
                        _ => {}
                    }
                    if let Some(TileSlot::Ready(texture, last_used)) = self.tiles.get_mut(&ancestor_key) {
                        *last_used = frame_number;
                        let uv_size = 1.0 / (1u32 << levels_up) as f32;
                        let sub_tile_mask = (1 << levels_up) - 1;
                        let (u, v) = ((x & sub_tile_mask) as f32 * uv_size, (y & sub_tile_mask) as f32 * uv_size);
                        painter.image(texture.id(), rect, Rect::from_min_max(Pos2::new(u, v), Pos2::new(u + uv_size, v + uv_size)), tint);
                        break;
                    }
                }
            }
        }
        if !self.wanted_tiles.is_empty() {
            self.spawn_workers(ctx);
        }
    }

    fn job(&self, source: &Source, source_id: &Arc<str>, z: u8, x: u32, y: u32) -> Job {
        let cache_path = source.cache_path(self.cache_directory.as_ref(), z, x, y);
        Job { key: (source_id.clone(), z, x, y), url: tile_url(source, z, x, y), token: source.token.clone(), cache_path, max_connections: source.conns }
    }

    /// Drops the loaded tiles of a source: they are asked for again when drawn.
    pub fn forget(&mut self, source_id: &str) {
        self.tiles.retain(|key, _| *key.0 != *source_id);
    }

    /// Hands this frame's missing tiles to the workers (nearest the centre first); older requests are dropped.
    pub fn end_frame(&mut self) {
        let mut wanted_tiles = std::mem::take(&mut self.wanted_tiles);
        // farthest first: workers pop from the end
        wanted_tiles.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut queue = self.shared.queue.lock().unwrap();
        let downloading = std::mem::take(&mut queue.1);
        // sibling tiles missing on the server all ask for the same ancestor: once is enough
        let mut queued = AHashSet::new();
        queue.0 = wanted_tiles.into_iter().map(|(_, job)| job).filter(|job| !downloading.contains(&job.key) && queued.insert(job.key.clone())).collect();
        queue.1 = downloading;
        drop(queue);
        self.shared.jobs_available.notify_all();
    }

    pub fn store(&self, storage: &mut dyn eframe::Storage) {
        let active_id = self.active.and_then(|index| self.sources.get(index)).map(|source| source.id.clone()).unwrap_or_default();
        storage.set_string("imagery", format!("{active_id}\t{}\t{}", self.opacity, self.visible as u8));
        let offset_lines: Vec<String> = self.offsets.iter().filter(|(_, offset)| **offset != [0.0, 0.0]).map(|(id, offset)| format!("{id}\t{}\t{}", offset[0], offset[1])).collect();
        storage.set_string("imagery_offsets", offset_lines.join("\n"));
        let custom_lines: Vec<String> = self.sources.iter().filter(|source| source.custom).map(|source| format!("{}\t{}\t{}", source.name, source.url, source.max_zoom)).collect();
        storage.set_string("imagery_custom", custom_lines.join("\n"));
    }

    pub fn restore(&mut self, storage: &dyn eframe::Storage) {
        for line in storage.get_string("imagery_custom").unwrap_or_default().lines() {
            if let [name, url, max_zoom] = line.split('\t').collect::<Vec<_>>()[..] {
                self.add_custom(name, url, max_zoom.parse().unwrap_or(19));
            }
        }
        for line in storage.get_string("imagery_offsets").unwrap_or_default().lines() {
            if let [id, east, north] = line.split('\t').collect::<Vec<_>>()[..] {
                self.offsets.insert(id.to_string(), [east.parse().unwrap_or(0.0), north.parse().unwrap_or(0.0)]);
            }
        }
        if let Some(saved) = storage.get_string("imagery") {
            if let [id, opacity, visible] = saved.split('\t').collect::<Vec<_>>()[..] {
                self.active = self.sources.iter().position(|source| source.id == id);
                self.opacity = opacity.parse().unwrap_or(1.0);
                self.visible = visible != "0";
            }
        }
    }

    /// Colour of the shown imagery at a Mercator point, from the tile on disk at the zoom drawn now (average of
    /// 5 × 5 pixels, so one odd pixel does not decide). None when no imagery is shown or the tile is not loaded.
    pub fn colour_at(&self, view: &View, mercator: [f64; 2]) -> Option<[u8; 3]> {
        let source = self.active_source()?;
        let offset_metres = self.offset(&source.id);
        let scale = osm::mercator_scale_factor(mercator);
        let point = [mercator[0] - offset_metres[0] * scale, mercator[1] - offset_metres[1] * scale];
        let level = view.zoom_step as f32 / crate::view::STEPS_PER_LEVEL as f32 + view.pixels_per_point.log2();
        let z = ((level - 0.35).ceil().max(0.0) as u8).min(source.max_zoom);
        let tile_width = WORLD_WIDTH / (1u64 << z) as f64;
        let (column, row) = ((point[0] + WORLD_WIDTH / 2.0) / tile_width, (WORLD_WIDTH / 2.0 - point[1]) / tile_width);
        let path = self.cache_directory.as_ref()?.join(&source.id).join(z.to_string()).join((column as u32).to_string()).join((row as u32).to_string());
        let image = image::load_from_memory(&std::fs::read(path).ok()?).ok()?.to_rgb8();
        let (px, py) = ((column.fract() * image.width() as f64) as i64, (row.fract() * image.height() as f64) as i64);
        let mut sum = [0u32; 3];
        let mut count = 0;
        for dy in -2..=2 {
            for dx in -2..=2 {
                let (x, y) = (px + dx, py + dy);
                if x >= 0 && y >= 0 && (x as u32) < image.width() && (y as u32) < image.height() {
                    let pixel = image.get_pixel(x as u32, y as u32);
                    for channel in 0..3 {
                        sum[channel] += pixel[channel] as u32;
                    }
                    count += 1;
                }
            }
        }
        (count > 0).then(|| sum.map(|total| (total / count) as u8))
    }

    /// The shown imagery over a Mercator box, assembled on a thread from tiles (disk cache, else downloaded) at
    /// the zoom where the box is at most `max_side` pixels wide. The result: RGBA pixels, size, and the Mercator
    /// box they cover (whole tiles, imagery offset applied). None when no imagery is shown.
    pub fn compose_area(&self, bbox_mercator: [f64; 4], max_side: u32) -> Option<Receiver<Option<(Vec<u8>, [u32; 2], [f64; 4])>>> {
        let source = self.active_source()?.clone();
        let cache_directory = self.cache_directory.clone();
        let offset_metres = self.offset(&source.id);
        let (sender, receiver) = channel();
        std::thread::spawn(move || {
            let scale = osm::mercator_scale_factor([(bbox_mercator[0] + bbox_mercator[2]) / 2.0, (bbox_mercator[1] + bbox_mercator[3]) / 2.0]);
            let offset = [offset_metres[0] * scale, offset_metres[1] * scale];
            let side = (bbox_mercator[2] - bbox_mercator[0]).max(bbox_mercator[3] - bbox_mercator[1]).max(1.0);
            let z = ((WORLD_WIDTH * (max_side as f64 / 256.0) / side).log2().floor().max(0.0) as u8).min(source.max_zoom).min(19);
            let tiles_per_side = 1u32 << z;
            let tile_width = WORLD_WIDTH / tiles_per_side as f64;
            let column_at = |x: f64| (((x - offset[0] + WORLD_WIDTH / 2.0) / tile_width).floor().max(0.0) as u32).min(tiles_per_side - 1);
            let row_at = |y: f64| (((WORLD_WIDTH / 2.0 - (y - offset[1])) / tile_width).floor().max(0.0) as u32).min(tiles_per_side - 1);
            let (first_x, last_x, first_y, last_y) = (column_at(bbox_mercator[0]), column_at(bbox_mercator[2]), row_at(bbox_mercator[3]), row_at(bbox_mercator[1]));
            let (columns, rows) = (last_x - first_x + 1, last_y - first_y + 1);
            let mut picture = image::RgbaImage::from_pixel(columns * 256, rows * 256, image::Rgba([201, 206, 195, 255]));
            let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).user_agent(osm::program().user_agent()).http_status_as_error(false).build().into();
            let shared = Shared::default();
            let source_id: Arc<str> = source.id.as_str().into();
            let jobs: Vec<Job> = (first_y..=last_y)
                .flat_map(|y| (first_x..=last_x).map(move |x| (x, y)))
                .map(|(x, y)| Job {
                    key: (source_id.clone(), z, x, y),
                    url: tile_url(&source, z, x, y),
                    token: source.token.clone(),
                    cache_path: source.cache_path(cache_directory.as_ref(), z, x, y),
                    max_connections: source.conns,
                })
                .collect();
            // as many workers as the provider allows connections
            let fetched: Vec<(u32, u32, Fetched)> = std::thread::scope(|scope| {
                let workers: Vec<_> = jobs
                    .chunks(jobs.len().div_ceil(source.conns.clamp(1, 4)))
                    .map(|chunk| scope.spawn(|| chunk.iter().map(|job| (job.key.2, job.key.3, fetch_tile(&agent, job, &shared))).collect::<Vec<_>>()))
                    .collect();
                workers.into_iter().flat_map(|worker| worker.join().unwrap_or_default()).collect()
            });
            let to_256 = |tile: ColorImage| {
                let tile = image::RgbaImage::from_raw(tile.size[0] as u32, tile.size[1] as u32, tile.as_raw().to_vec()).unwrap();
                if tile.dimensions() == (256, 256) { tile } else { image::imageops::resize(&tile, 256, 256, image::imageops::FilterType::Triangle) }
            };
            // tiles the server did not give (none at this zoom here, out of range…), fetched once each
            let mut ancestors: AHashMap<(u8, u32, u32), Option<image::RgbaImage>> = AHashMap::new();
            for (x, y, tile) in fetched {
                let tile = match tile {
                    Fetched::Image(tile) => Some(to_256(tile)),
                    // as the 2D map does: the nearest ancestor the server has, its part enlarged
                    _ => (1..=6u8.min(z)).find_map(|levels_up| {
                        let (ancestor_z, ancestor_x, ancestor_y) = (z - levels_up, x >> levels_up, y >> levels_up);
                        let ancestor = ancestors.entry((ancestor_z, ancestor_x, ancestor_y)).or_insert_with(|| {
                            let job = Job {
                                key: (source_id.clone(), ancestor_z, ancestor_x, ancestor_y),
                                url: tile_url(&source, ancestor_z, ancestor_x, ancestor_y),
                                token: source.token.clone(),
                                cache_path: source.cache_path(cache_directory.as_ref(), ancestor_z, ancestor_x, ancestor_y),
                                max_connections: source.conns,
                            };
                            if let Fetched::Image(tile) = fetch_tile(&agent, &job, &shared) { Some(to_256(tile)) } else { None }
                        });
                        let ancestor = ancestor.as_ref()?;
                        let (part_size, mask) = (256 >> levels_up, (1u32 << levels_up) - 1);
                        let part = image::imageops::crop_imm(ancestor, (x & mask) * part_size, (y & mask) * part_size, part_size, part_size).to_image();
                        Some(image::imageops::resize(&part, 256, 256, image::imageops::FilterType::Triangle))
                    }),
                };
                if let Some(tile) = tile {
                    image::imageops::replace(&mut picture, &tile, ((x - first_x) * 256) as i64, ((y - first_y) * 256) as i64);
                }
            }
            let (min_x, max_y) = (first_x as f64 * tile_width - WORLD_WIDTH / 2.0 + offset[0], WORLD_WIDTH / 2.0 - first_y as f64 * tile_width + offset[1]);
            let covered = [min_x, max_y - rows as f64 * tile_width, min_x + columns as f64 * tile_width, max_y];
            let size = [picture.width(), picture.height()];
            let _ = sender.send(Some((picture.into_raw(), size, covered)));
        });
        Some(receiver)
    }

    /// Adds a user source; returns its index.
    pub fn add_custom(&mut self, name: &str, url: &str, max_zoom: u8) -> usize {
        let id = format!("custom.{}", name.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase());
        self.sources.retain(|source| source.id != id);
        self.sources.push(Source { id, name: name.into(), url: url.into(), max_zoom, attribution: name.into(), conns: 2, custom: true, live: false, token: None });
        self.sources.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_images_are_cached() {
        let dir = std::env::temp_dir().join(format!("casing-tile-test-{}", std::process::id()));
        let bad = dir.join("bad.png");
        assert!(matches!(decode_and_cache(&bad, b"<html>quota exceeded</html>"), Fetched::Error(_)));
        assert!(!bad.exists());
        let mut png = Vec::new();
        image::RgbaImage::new(2, 2).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let good = dir.join("good.png");
        assert!(matches!(decode_and_cache(&good, &png), Fetched::Image(_)));
        assert!(good.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_live_source_is_asked_each_time_with_its_token() {
        use std::io::{BufRead, BufReader, Write};
        let mut png = Vec::new();
        image::RgbaImage::new(2, 2).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (sender, requests) = channel();
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut connection = connection.unwrap();
                let lines: Vec<String> = BufReader::new(connection.try_clone().unwrap()).lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect();
                let _ = sender.send(lines.join("\n").to_lowercase());
                let _ = write!(connection, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", png.len());
                let _ = connection.write_all(&png);
            }
        });
        let directory = std::env::temp_dir().join(format!("casing-live-tile-test-{}", std::process::id()));
        let imagery = Imagery { cache_directory: Some(directory.clone()), ..Default::default() };
        let kept = Source { id: "map".into(), name: "map".into(), url: format!("{address}/{{z}}/{{x}}/{{y}}.png"), max_zoom: 19, attribution: String::new(), conns: 2, custom: false, live: false, token: None };
        let live = Source { id: "live".into(), live: true, token: Some("sEcret".into()), ..kept.clone() };
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
        for source in [&kept, &live] {
            for _ in 0..2 {
                let job = imagery.job(source, &source.id.as_str().into(), 3, 1, 2);
                assert!(matches!(fetch_tile(&agent, &job, &Shared::default()), Fetched::Image(_)));
            }
        }
        let authorized: Vec<bool> = requests.try_iter().map(|request| request.starts_with("get /3/1/2.png ") && request.contains("authorization: bearer secret")).collect();
        // the first source comes from the disk the second time
        assert_eq!(authorized, [false, true, true]);
        assert!(directory.join("map").exists() && !directory.join("live").exists());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn urls_and_boxes() {
        let source = Source { id: "t".into(), name: "t".into(), url: "https://{switch:a,b}.t/{z}/{x}/{-y}".into(), max_zoom: 19, attribution: String::new(), conns: 2, custom: false, live: false, token: None };
        assert_eq!(tile_url(&source, 2, 1, 0), "https://b.t/2/1/3");
        // Microsoft's documented example: tile 3/3/5 is quadkey 213
        assert_eq!(quadkey(3, 3, 5), "213");
        assert_eq!(quadkey(0, 0, 0), "");
        let wms = Source { url: "https://w?SRS={proj}&BBOX={bbox}&WIDTH={width}".into(), ..source.clone() };
        let half_world = WORLD_WIDTH / 2.0;
        assert_eq!(tile_url(&wms, 0, 0, 0), format!("https://w?SRS=EPSG:3857&BBOX={:.3},{:.3},{:.3},{:.3}&WIDTH=256", -half_world, -half_world, half_world, half_world));
        // tile 0/0/0 is the whole Mercator square
        let world_tile = tile_box(0, 0, 0);
        assert!((world_tile[0] + WORLD_WIDTH / 2.0).abs() < 1e-6 && (world_tile[3] - WORLD_WIDTH / 2.0).abs() < 1e-6);
        // Montpellier at z17
        let montpellier = osm::latlon_to_mercator(43.6119, 3.8772);
        let tile_width = WORLD_WIDTH / (1u64 << 17) as f64;
        assert_eq!((((montpellier[0] + WORLD_WIDTH / 2.0) / tile_width) as u32, ((WORLD_WIDTH / 2.0 - montpellier[1]) / tile_width) as u32), (66947, 47856));
    }
}
