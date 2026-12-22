//! OpenStreetMap API 0.6: OAuth 2.0 login (PKCE, public client), download, upload, conflicts.
//! Everything here blocks: the app calls it from worker threads.

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use osm::{DataSet, DiffEntry, Kind};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Each program registers it as the redirect URI of its application on the server.
pub const REDIRECT_PORT: u16 = 8113;
pub const REDIRECT: &str = "http://127.0.0.1:8113/oauth/callback";
/// The application registered on the server must allow each of them, or the login is refused.
pub const SCOPES: &str = "read_prefs write_api write_notes";

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub name: String,
    /// Website (OAuth endpoints).
    pub web: String,
    /// API root (…/api/0.6 is appended).
    pub api: String,
    pub client_id: String,
    /// openstreetmap.org's, until a program puts there what `capabilities` read.
    pub limits: Limits,
}

/// What a server accepts at once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Area of one download, in square degrees.
    pub area: f64,
    pub way_nodes: usize,
    /// Objects in one changeset.
    pub changes: usize,
}

impl Default for Limits {
    /// openstreetmap.org's.
    fn default() -> Limits {
        Limits { area: 0.25, way_nodes: 2000, changes: 10_000 }
    }
}

/// A personal address ("http://host/k/<key>") as the server's own address and the key, which is a secret.
fn split_key(root: &str) -> (&str, Option<&str>) {
    match root.rsplit_once('/').and_then(|(before, key)| Some((before.strip_suffix("/k")?, key))) {
        Some((server, key)) => (server, Some(key)),
        None => (root, None),
    }
}

/// A text from a server or a web page, short enough to be shown and without the characters that disguise it.
fn plain_text(text: &str) -> String {
    let is_shown = |c: &char| !c.is_control() && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    text.chars().filter(is_shown).take(60).collect::<String>().trim().to_string()
}

const PRODUCTION_WEB: &str = "https://www.openstreetmap.org";
const DEV_URL: &str = "https://master.apis.dev.openstreetmap.org";

impl Server {
    /// openstreetmap.org, with the client id the program is registered under there.
    pub fn production(client_id: &str) -> Server {
        Server { name: "openstreetmap.org".into(), web: PRODUCTION_WEB.into(), api: "https://api.openstreetmap.org".into(), client_id: client_id.into(), limits: Limits::default() }
    }

    /// The development server: same software, throwaway data.
    pub fn dev(client_id: &str) -> Server {
        Server { name: i18n::tr!("OSM test server").into(), web: DEV_URL.into(), api: DEV_URL.into(), client_id: client_id.into(), limits: Limits::default() }
    }

    /// A server on this machine (tests), e.g. http://127.0.0.1:9077
    pub fn local(base: &str) -> Server {
        Server { name: i18n::tr!("local server {base}", base = base), web: base.into(), api: base.into(), client_id: "local".into(), limits: Limits::default() }
    }

    /// Someone's own server (landleft or another), at an address typed or copied: "http://host:8080", with or without
    /// "/api" or "/api/0.6" after it, or a personal address "http://host:8080/k/<key>/api". `client_id`: "" for
    /// landleft's. `name` only comes with the address, never instead of it: anyone can give any name.
    pub fn private(address: &str, client_id: &str, name: &str) -> Result<Server> {
        let (scheme, rest) = address.trim().split_once("://").unwrap_or_default();
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            bail!(i18n::tr!("the address must start with http:// or https://"));
        }
        let read = || {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            // nothing else is let through ("@" above all), so that no other reader of this address sees another host in it
            let (host, port) = match host.strip_prefix('[') {
                Some(ipv6) => {
                    let (ipv6, port) = ipv6.split_once(']')?;
                    (format!("[{}]", ipv6.parse::<std::net::Ipv6Addr>().ok()?), port)
                }
                None => {
                    let (host, port) = host.split_at(host.find(':').unwrap_or(host.len()));
                    let is_name = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
                    let host = is_name.then(|| host.to_ascii_lowercase())?;
                    // one server, not two; and Windows loses two seconds on "localhost" at each request, trying IPv6 first
                    (if host == "localhost" && scheme == "http" { "127.0.0.1".to_string() } else { host }, port)
                }
            };
            let port = match port.strip_prefix(':') {
                Some(port) if port.bytes().all(|byte| byte.is_ascii_digit()) => Some(port.parse::<u16>().ok().filter(|&port| port != 0)?),
                None if port.is_empty() => None,
                _ => return None,
            };
            let port = port.filter(|&port| port != if scheme == "http" { 80 } else { 443 }).map(|port| format!(":{port}")).unwrap_or_default();
            let path = path.trim_end_matches('/');
            let is_plain = |part: &str| !part.is_empty() && part != "." && part != ".." && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '~'));
            if !path.is_empty() && !path.split('/').all(is_plain) {
                return None;
            }
            let root = if path.is_empty() { format!("{host}{port}") } else { format!("{host}{port}/{path}") };
            let root = root.strip_suffix("/api/0.6").or(root.strip_suffix("/api")).unwrap_or(&root);
            Some(format!("{scheme}://{root}"))
        };
        let api = read().ok_or_else(|| anyhow!(i18n::tr!("this is not the address of a server")))?;
        let web = split_key(&api).0.to_string();
        let shown_address = web.split("://").nth(1).unwrap_or_default();
        let name = match plain_text(name) {
            name if name.is_empty() => shown_address.to_string(),
            name => format!("{name} ({shown_address})"),
        };
        let client_id = if client_id.trim().is_empty() { "local" } else { client_id.trim() };
        Ok(Server { name, web, api, client_id: client_id.into(), limits: Limits::default() })
    }

    /// What tells this server from the others: its address, the same for all its users and without any key. Kept with
    /// the data that comes from it (`osm::DataSet::server`).
    pub fn identity(&self) -> String {
        split_key(self.api.trim_end_matches('/')).0.to_string()
    }

    /// The key of a personal address: whoever has it is logged in.
    pub fn key(&self) -> Option<&str> {
        split_key(self.api.trim_end_matches('/')).1
    }

    /// openstreetmap.org or its test server.
    pub fn is_openstreetmap(&self) -> bool {
        self.web == PRODUCTION_WEB || self.web == DEV_URL
    }

    /// Where a browser shows "changeset/7" or "way/5/history". A private server may have no website: its API answers.
    pub fn page(&self, path: &str) -> String {
        let web = self.web.trim_end_matches('/');
        if self.is_openstreetmap() { format!("{web}/{path}") } else { format!("{web}/api/0.6/{path}") }
    }

    /// Only loopback hosts: automated runs may upload there and nowhere else.
    pub fn is_local(&self) -> bool {
        let host_of = |url: &str| url.split("://").nth(1).unwrap_or("").split(['/', ':']).next().unwrap_or("").to_string();
        // "http://127.0.0.1:80@example.org" leads to example.org
        [&self.web, &self.api].iter().all(|url| !url.contains('@') && matches!(host_of(url).as_str(), "127.0.0.1" | "localhost" | "[::1]"))
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/0.6/{path}", self.api.trim_end_matches('/'))
    }
}

fn agent() -> ureq::Agent {
    let program = osm::program();
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .user_agent(format!("{}/{}", program.name, program.version))
        .timeout_global(Some(Duration::from_secs(180)))
        .build()
        .into()
}

fn status_and_body(mut response: ureq::http::Response<ureq::Body>) -> Result<(u16, String)> {
    let status = response.status().as_u16();
    let text = response.body_mut().with_config().limit(2_000_000_000).read_to_string().context(i18n::tr!("reading the response"))?;
    Ok((status, text))
}

/// The body of a 2xx response, otherwise an error naming the failed `operation`.
fn success_body(operation: &str, (status, text): (u16, String)) -> Result<String> {
    if (200..300).contains(&status) {
        Ok(text)
    } else {
        bail!(i18n::tr!("{operation}: the server answered {status} — {body}", operation = operation, status = status, body = text.trim()))
    }
}

// ---------------- about the server ----------------

#[derive(Clone, Debug, PartialEq)]
pub struct Capabilities {
    /// The program that answers, "" if it does not say.
    pub generator: String,
    pub limits: Limits,
}

/// Asks a server what it is: an error if there is no OSM API 0.6 at its address.
pub fn capabilities(server: &Server) -> Result<Capabilities> {
    // not redirected: the address must be the server's own, or its data would be taken for another's
    let http = agent();
    let response = http.get(server.url("capabilities")).config().max_redirects(0).timeout_global(Some(Duration::from_secs(10))).build().call().context(i18n::tr!("no server answers at this address"))?;
    let status = response.status().as_u16();
    if let Some(location) = response.headers().get("location").and_then(|location| location.to_str().ok()).filter(|_| (300..400).contains(&status)) {
        bail!(i18n::tr!("this address leads to another one: {address}", address = location));
    }
    let text = response.into_body().with_config().limit(1_000_000).read_to_string().context(i18n::tr!("reading the response"))?;
    if !(200..300).contains(&status) {
        // a sentence of the API, not a whole web page
        let reason = if text.trim_start().starts_with('<') { String::new() } else { text.chars().take(200).collect() };
        success_body(i18n::tr!("connection"), (status, reason))?;
    }
    parse_capabilities(&text)
}

/// A missing or absurd limit is replaced by openstreetmap.org's.
fn parse_capabilities(text: &str) -> Result<Capabilities> {
    let not_an_api = || anyhow!(i18n::tr!("no OSM API answers at this address"));
    let mut reader = quick_xml::Reader::from_str(text);
    let mut capabilities = Capabilities { generator: String::new(), limits: Limits::default() };
    let (mut in_osm, mut has_api) = (false, false);
    loop {
        let event = reader.read_event().map_err(|_| not_an_api())?;
        let element = match &event {
            quick_xml::events::Event::Empty(element) | quick_xml::events::Event::Start(element) => element,
            quick_xml::events::Event::Eof => break,
            _ => continue,
        };
        let value = |name: &str| {
            let attribute = element.attributes().flatten().find(|attribute| attribute.key.as_ref() == name)?;
            Some(attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok()?.into_owned())
        };
        let number = |name: &str| value(name).and_then(|value| value.trim().parse::<f64>().ok());
        let limits = &mut capabilities.limits;
        match element.name().as_ref() {
            "osm" => {
                in_osm = true;
                capabilities.generator = plain_text(&value("generator").unwrap_or_default());
            }
            _ if !in_osm => return Err(not_an_api()),
            "api" => has_api = true,
            "version" if number("minimum").is_some_and(|minimum| minimum > 0.6) || number("maximum").is_some_and(|maximum| maximum < 0.6) => {
                bail!(i18n::tr!("this server does not have the version 0.6 of the API"));
            }
            // no more than the whole world
            "area" => limits.area = number("maximum").filter(|&area| area > 0.0 && area.is_finite()).unwrap_or(limits.area).min(360.0 * 180.0),
            "waynodes" => limits.way_nodes = value("maximum").and_then(|count| count.trim().parse().ok()).filter(|&count| count >= 2).unwrap_or(limits.way_nodes),
            "changesets" => limits.changes = value("maximum_elements").and_then(|count| count.trim().parse().ok()).filter(|&count| count >= 1).unwrap_or(limits.changes),
            _ => {}
        }
    }
    if has_api { Ok(capabilities) } else { Err(not_an_api()) }
}

/// Data the server sent, tied to it.
fn read_data(server: &Server, text: &str) -> Result<DataSet> {
    let mut data = osm::read_osm(text)?;
    data.server = Some(server.identity());
    Ok(data)
}

/// To gather what several calls answer.
fn no_data_yet(server: &Server) -> DataSet {
    let mut data = DataSet::new();
    data.server = Some(server.identity());
    data
}

// ---------------- OAuth 2.0 ----------------

fn random_base64(byte_count: usize) -> Result<String> {
    let mut random_bytes = vec![0u8; byte_count];
    getrandom::fill(&mut random_bytes).map_err(|e| anyhow!("random source unavailable: {e}"))?;
    Ok(B64.encode(random_bytes))
}

/// PKCE S256 challenge of a verifier (RFC 7636).
pub fn pkce_challenge(verifier: &str) -> String {
    B64.encode(Sha256::digest(verifier.as_bytes()))
}

fn query_param(query: &str, key: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == key).map(|(_, value)| value.into_owned())
}

/// Browser login: opens the authorization page with `open`, waits for the redirect on 127.0.0.1:8113,
/// trades the code for a token. Gives up after 5 minutes or when `cancel` is set.
pub fn login(server: &Server, open: impl FnOnce(&str), cancel: &AtomicBool) -> Result<String> {
    let program_name = osm::program().name;
    let verifier = random_base64(48)?;
    let state = random_base64(16)?;
    let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT))
        .with_context(|| i18n::tr!("port {port} is already in use: close the other program using it and try again", port = REDIRECT_PORT))?;
    listener.set_nonblocking(true)?;
    let authorize_url = format!(
        "{}/oauth2/authorize?{}",
        server.web.trim_end_matches('/'),
        form_urlencoded::Serializer::new(String::new())
            .append_pair("response_type", "code")
            .append_pair("client_id", &server.client_id)
            .append_pair("redirect_uri", REDIRECT)
            .append_pair("scope", SCOPES)
            .append_pair("code_challenge", &pkce_challenge(&verifier))
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .finish()
    );
    open(&authorize_url);
    let deadline = Instant::now() + Duration::from_secs(300);
    let code = loop {
        if cancel.load(Ordering::Relaxed) {
            bail!(i18n::tr!("login cancelled"));
        }
        if Instant::now() > deadline {
            bail!(i18n::tr!("no answer from the browser after 5 minutes"));
        }
        let mut stream = match listener.accept() {
            Ok((connection, _)) => connection,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line)?;
        let request_target = line.split_whitespace().nth(1).unwrap_or("");
        let Some(query) = request_target.strip_prefix("/oauth/callback?") else {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        };
        let reply = |stream: &mut std::net::TcpStream, message_html: &str| {
            let html = format!("<!doctype html><meta charset=utf-8><title>{program_name}</title><body style='font:16px system-ui;padding:40px'>{message_html}");
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len());
        };
        if query_param(query, "state").as_deref() != Some(state.as_str()) {
            reply(&mut stream, &i18n::tr!("<p>Unexpected answer (invalid state). Log in again from {program}.</p>", program = program_name));
            bail!(i18n::tr!("invalid authorization answer (state)"));
        }
        if let Some(error) = query_param(query, "error") {
            reply(&mut stream, i18n::tr!("<p>Login refused. You can close this tab.</p>"));
            bail!(i18n::tr!("authorization refused: {error}", error = error));
        }
        match query_param(query, "code") {
            Some(authorization_code) => {
                reply(&mut stream, &i18n::tr!("<p><b>{program} is logged in.</b> You can close this tab.</p>", program = program_name));
                break authorization_code;
            }
            None => bail!(i18n::tr!("authorization answer without a code")),
        }
    };
    let token_response = agent()
        .post(format!("{}/oauth2/token", server.web.trim_end_matches('/')))
        .send_form([
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", REDIRECT),
            ("client_id", server.client_id.as_str()),
            ("code_verifier", verifier.as_str()),
        ])?;
    let json: serde_json::Value = serde_json::from_str(&success_body(i18n::tr!("getting the token"), status_and_body(token_response)?)?)?;
    json["access_token"].as_str().map(str::to_string).ok_or_else(|| anyhow!(i18n::tr!("answer without access_token")))
}

/// Token kept in the system keychain (Credential Manager / Keychain), one per server.
pub mod token {
    use super::*;

    fn entry(server: &Server) -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(osm::program().name, &server.identity())?)
    }

    pub fn load(server: &Server) -> Option<String> {
        entry(server).ok()?.get_password().ok()
    }

    pub fn save(server: &Server, token: &str) -> Result<()> {
        entry(server)?.set_password(token).context(i18n::tr!("saving the token in the system keychain"))
    }

    pub fn forget(server: &Server) {
        if let Ok(keychain_entry) = entry(server) {
            let _ = keychain_entry.delete_credential();
        }
    }
}

pub fn user_name(server: &Server, token: &str) -> Result<String> {
    let response = agent().get(server.url("user/details.json")).header("Authorization", format!("Bearer {token}")).call()?;
    let json: serde_json::Value = serde_json::from_str(&success_body(i18n::tr!("user profile"), status_and_body(response)?)?)?;
    json["user"]["display_name"].as_str().map(str::to_string).ok_or_else(|| anyhow!(i18n::tr!("profile without a name")))
}

// ---------------- download ----------------

/// Data of a box [min_lon, min_lat, max_lon, max_lat].
pub fn download(server: &Server, token: Option<&str>, bbox: [f64; 4]) -> Result<DataSet> {
    if (bbox[2] - bbox[0]) * (bbox[3] - bbox[1]) > server.limits.area {
        bail!(i18n::tr!("area too large for the API (max {max_area} square degrees): zoom in", max_area = i18n::format_decimal(server.limits.area, 2)));
    }
    let url = server.url(&format!("map?bbox={:.7},{:.7},{:.7},{:.7}", bbox[0], bbox[1], bbox[2], bbox[3]));
    let mut request = agent().get(url);
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    let text = success_body(i18n::tr!("download"), status_and_body(request.call()?)?)?;
    read_data(server, &text)
}

/// One object as the server has it now; a way comes with its nodes, a relation with its members when `relation_members`.
pub fn fetch(server: &Server, token: Option<&str>, kind: Kind, id: i64, relation_members: bool) -> Result<DataSet> {
    let path = match kind {
        Kind::Node => format!("node/{id}"),
        Kind::Way => format!("way/{id}/full"),
        Kind::Relation if relation_members => format!("relation/{id}/full"),
        Kind::Relation => format!("relation/{id}"),
    };
    let mut request = agent().get(server.url(&path));
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    read_data(server, &success_body(i18n::tr!("reading the object"), status_and_body(request.call()?)?)?)
}

/// Several objects (ways with their nodes, relations with their members if `relation_members`), in one data set.
pub fn fetch_objects(server: &Server, token: Option<&str>, objects: &[(Kind, i64)], relation_members: bool) -> Result<DataSet> {
    let mut data = no_data_yet(server);
    for &(kind, id) in objects {
        match fetch(server, token, kind, id, relation_members) {
            Ok(object) => {
                data.merge(&object, None);
            }
            // deleted on the server: the others still come
            Err(e) if objects.len() > 1 && format!("{e:#}").contains("410") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(data)
}

/// The areas of `bounds_wgs84` ([min_lon, min_lat, max_lon, max_lat] each) downloaded again, in one data set.
pub fn download_areas(server: &Server, token: Option<&str>, bounds_wgs84: &[[f64; 4]]) -> Result<DataSet> {
    let mut data = no_data_yet(server);
    for &bbox in bounds_wgs84 {
        data.merge(&download(server, token, bbox)?, None);
    }
    Ok(data)
}

/// One version of an object, as the history API gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryVersion {
    pub version: u32,
    pub timestamp: String,
    pub user: String,
    pub changeset: i64,
    /// false: this version deleted the object.
    pub visible: bool,
    pub tags: Vec<(String, String)>,
    /// Position, node ids or members, compared between versions.
    pub geometry: String,
    /// Node count or member count, for ways and relations.
    pub size: usize,
}

/// Every version of an object, oldest first.
pub fn history(server: &Server, token: Option<&str>, kind: Kind, id: i64) -> Result<Vec<HistoryVersion>> {
    let mut request = agent().get(server.url(&format!("{}/{id}/history.json", kind.name())));
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    parse_history(&success_body(i18n::tr!("reading the history"), status_and_body(request.call()?)?)?)
}

fn parse_history(text: &str) -> Result<Vec<HistoryVersion>> {
    let json: serde_json::Value = serde_json::from_str(text)?;
    let elements = json["elements"].as_array().ok_or_else(|| anyhow!("history without elements"))?;
    let mut versions: Vec<HistoryVersion> = elements
        .iter()
        .map(|element| {
            let mut tags: Vec<(String, String)> =
                element["tags"].as_object().map(|tags| tags.iter().map(|(key, value)| (key.clone(), value.as_str().unwrap_or_default().to_string())).collect()).unwrap_or_default();
            tags.sort();
            let (geometry, size) = if let Some(nodes) = element["nodes"].as_array() {
                (nodes.iter().map(|node| node.to_string()).collect::<Vec<_>>().join(","), nodes.len())
            } else if let Some(members) = element["members"].as_array() {
                (members.iter().map(|member| format!("{}{}:{}", member["type"].as_str().unwrap_or("?"), member["ref"], member["role"].as_str().unwrap_or(""))).collect::<Vec<_>>().join(","), members.len())
            } else {
                (format!("{},{}", element["lat"], element["lon"]), 0)
            };
            HistoryVersion {
                version: element["version"].as_u64().unwrap_or(0) as u32,
                timestamp: element["timestamp"].as_str().unwrap_or_default().replace('T', " ").trim_end_matches('Z').to_string(),
                user: element["user"].as_str().unwrap_or_default().to_string(),
                changeset: element["changeset"].as_i64().unwrap_or(0),
                visible: element["visible"].as_bool().unwrap_or(true),
                tags,
                geometry,
                size,
            }
        })
        .collect();
    versions.sort_by_key(|version| version.version);
    Ok(versions)
}

/// Ways fetched one by one with their nodes for the pre-upload review; past this, their node counts are not checked.
const REVIEW_FULL_WAYS: usize = 100;

/// The server's current state of `objects`, for `osm::review`: nodes and relations in batches, ways with their
/// nodes (up to `REVIEW_FULL_WAYS`). Objects deleted on the server are missing from the result.
pub fn fetch_for_review(server: &Server, token: Option<&str>, objects: &[(Kind, i64)]) -> Result<DataSet> {
    let get = |path: String| -> Result<DataSet> {
        let mut request = agent().get(server.url(&path));
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        read_data(server, &success_body(i18n::tr!("reading the objects"), status_and_body(request.call()?)?)?)
    };
    let ids = |wanted: Kind| -> Vec<i64> { objects.iter().filter(|(kind, _)| *kind == wanted).map(|&(_, id)| id).collect() };
    let mut data = no_data_yet(server);
    for (kind, plural) in [(Kind::Node, "nodes"), (Kind::Relation, "relations")] {
        for batch in ids(kind).chunks(200) {
            let list: Vec<String> = batch.iter().map(i64::to_string).collect();
            data.merge(&get(format!("{plural}?{plural}={}", list.join(",")))?, None);
        }
    }
    let way_ids = ids(Kind::Way);
    if way_ids.len() <= REVIEW_FULL_WAYS {
        for id in way_ids {
            match get(format!("way/{id}/full")) {
                Ok(way) => {
                    data.merge(&way, None);
                }
                // deleted on the server: the review reports it missing
                Err(e) if format!("{e:#}").contains("410") => {}
                Err(e) => return Err(e),
            }
        }
    } else {
        for batch in way_ids.chunks(200) {
            let list: Vec<String> = batch.iter().map(i64::to_string).collect();
            data.merge(&get(format!("ways?ways={}", list.join(",")))?, None);
        }
    }
    Ok(data)
}

/// An .osm file from the web (remote control `/import`). Whatever server it says it comes from, anyone may have written it.
pub fn fetch_url(url: &str) -> Result<DataSet> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!(i18n::tr!("only http and https addresses can be imported"));
    }
    let mut data = osm::read_osm(&success_body(i18n::tr!("import"), status_and_body(agent().get(url).call()?)?)?)?;
    data.server = None;
    Ok(data)
}

/// Points in a full page of public GPS traces: a shorter page is the last one.
pub const TRACKPOINTS_PER_PAGE: usize = 5000;

/// One page (from 0) of the public GPS traces of a box [min_lon, min_lat, max_lon, max_lat], as GPX text.
pub fn trackpoints(server: &Server, token: Option<&str>, bbox: [f64; 4], page: usize) -> Result<String> {
    let url = server.url(&format!("trackpoints?bbox={:.7},{:.7},{:.7},{:.7}&page={page}", bbox[0], bbox[1], bbox[2], bbox[3]));
    let mut request = agent().get(url);
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    success_body(i18n::tr!("reading the GPS traces"), status_and_body(request.call()?)?)
}

// ---------------- notes ----------------

/// One entry of a note's thread; the first one is the note itself.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteComment {
    /// Empty for an anonymous author.
    pub user: String,
    pub date: String,
    /// "opened", "commented", "closed", "reopened" or "hidden".
    pub action: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub id: i64,
    pub lat: f64,
    pub lon: f64,
    pub open: bool,
    pub comments: Vec<NoteComment>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoteAction {
    Comment,
    Close,
    Reopen,
}

/// Most notes asked for in one call.
const NOTES_LIMIT: usize = 1000;
/// Closed notes are listed for this many days after they were closed, as on the website.
const NOTES_CLOSED_DAYS: usize = 7;

/// A note as the API writes it: a GeoJSON feature.
fn parse_note(feature: &serde_json::Value) -> Option<Note> {
    let properties = &feature["properties"];
    let coordinates = feature["geometry"]["coordinates"].as_array()?;
    let comments = properties["comments"].as_array().map(Vec::as_slice).unwrap_or_default();
    let text_of = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
    Some(Note {
        id: properties["id"].as_i64()?,
        lon: coordinates.first()?.as_f64()?,
        lat: coordinates.get(1)?.as_f64()?,
        open: properties["status"].as_str() == Some("open"),
        comments: comments
            .iter()
            .map(|comment| NoteComment { user: text_of(&comment["user"]), date: text_of(&comment["date"]), action: text_of(&comment["action"]), text: text_of(&comment["text"]) })
            .collect(),
    })
}

fn parse_notes(text: &str) -> Result<Vec<Note>> {
    let json: serde_json::Value = serde_json::from_str(text)?;
    let features = json["features"].as_array().ok_or_else(|| anyhow!("notes without features"))?;
    Ok(features.iter().filter_map(parse_note).collect())
}

/// The notes of a box [min_lon, min_lat, max_lon, max_lat]: the open ones and those closed lately.
pub fn notes(server: &Server, token: Option<&str>, bbox: [f64; 4]) -> Result<Vec<Note>> {
    let url = server.url(&format!("notes.json?bbox={:.7},{:.7},{:.7},{:.7}&limit={NOTES_LIMIT}&closed={NOTES_CLOSED_DAYS}", bbox[0], bbox[1], bbox[2], bbox[3]));
    let mut request = agent().get(url);
    if let Some(token) = token {
        request = request.header("Authorization", format!("Bearer {token}"));
    }
    parse_notes(&success_body(i18n::tr!("reading the notes"), status_and_body(request.call()?)?)?)
}

/// Sends a change to the notes API and reads the note it answers with.
fn post_note(server: &Server, token: &str, path: &str, parameters: &[(&str, &str)]) -> Result<Note> {
    let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(parameters).finish();
    let response = agent().post(server.url(&format!("{path}?{query}"))).header("Authorization", format!("Bearer {token}")).send_empty()?;
    let (status, text) = status_and_body(response)?;
    if status == 403 {
        // a token from before the program asked for the notes permission
        bail!(i18n::tr!("the server refused: log out and log in again so that {program} may change notes", program = osm::program().name));
    }
    let json: serde_json::Value = serde_json::from_str(&success_body(i18n::tr!("changing the note"), (status, text))?)?;
    parse_note(&json).ok_or_else(|| anyhow!("note without id or position"))
}

/// Adds `text` to the thread of a note, closing or reopening it with `action`. Returns the note as it is now.
pub fn change_note(server: &Server, token: &str, id: i64, action: NoteAction, text: &str) -> Result<Note> {
    let action_path = match action {
        NoteAction::Comment => "comment",
        NoteAction::Close => "close",
        NoteAction::Reopen => "reopen",
    };
    post_note(server, token, &format!("notes/{id}/{action_path}.json"), &[("text", text)])
}

pub fn create_note(server: &Server, token: &str, lat: f64, lon: f64, text: &str) -> Result<Note> {
    post_note(server, token, "notes.json", &[("lat", &format!("{lat:.7}")), ("lon", &format!("{lon:.7}")), ("text", text)])
}

// ---------------- upload ----------------

/// The server refused the upload because an object changed there meanwhile (HTTP 409).
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    pub kind: Kind,
    pub id: i64,
    pub message: String,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        let text = i18n::tr!("conflict on {kind} {id}: {message}", kind = self.kind.name(), id = self.id, message = self.message);
        formatter.write_str(&text)
    }
}

impl std::error::Error for Conflict {}

/// The upload may or may not have been applied (connection lost, gateway timeout). Uploading the same
/// changes again could create everything twice: check the changeset on the website first.
#[derive(Debug, Clone, PartialEq)]
pub struct Unknown {
    pub changeset: u64,
    pub detail: String,
}

impl std::fmt::Display for Unknown {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        let text = i18n::tr!("unknown result for changeset {changeset} ({detail})", changeset = self.changeset, detail = self.detail);
        formatter.write_str(&text)
    }
}

impl std::error::Error for Unknown {}

/// "Version mismatch: Provided 2, server had: 3 of Node 1234"
fn parse_conflict(text: &str) -> Option<Conflict> {
    let tail = text.rsplit(" of ").next()?;
    let mut words = tail.split_whitespace();
    let kind = match words.next()?.to_lowercase().as_str() {
        "node" => Kind::Node,
        "way" => Kind::Way,
        "relation" => Kind::Relation,
        _ => return None,
    };
    let id = words.next()?.trim_end_matches(['.', ',']).parse().ok()?;
    Some(Conflict { kind, id, message: text.trim().to_string() })
}

fn parse_diff(text: &str) -> Result<Vec<DiffEntry>> {
    let mut reader = quick_xml::Reader::from_str(text);
    let mut entries = Vec::new();
    loop {
        match reader.read_event()? {
            quick_xml::events::Event::Empty(element) | quick_xml::events::Event::Start(element) => {
                let kind = match element.name().as_ref() {
                    "node" => Kind::Node,
                    "way" => Kind::Way,
                    "relation" => Kind::Relation,
                    _ => continue,
                };
                let (mut old_id, mut new_id, mut new_version) = (None, None, None);
                for attribute in element.attributes() {
                    let attribute = attribute?;
                    let value = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0)?;
                    match attribute.key.as_ref() {
                        "old_id" => old_id = value.parse::<i64>().ok(),
                        "new_id" => new_id = value.parse::<i64>().ok(),
                        "new_version" => new_version = value.parse::<u32>().ok(),
                        _ => {}
                    }
                }
                let old_id = old_id.ok_or_else(|| anyhow!("diffResult without old_id"))?;
                entries.push(DiffEntry { kind, old_id, new: new_id.zip(new_version) });
            }
            quick_xml::events::Event::Eof => break,
            _ => {}
        }
    }
    Ok(entries)
}

#[derive(Debug)]
pub struct Uploaded {
    pub changeset: u64,
    pub diff: Vec<DiffEntry>,
}

/// What to upload, taken from the layer on the UI thread so the network thread needs no access to it.
pub struct Prepared {
    /// osmChange with changeset='0' everywhere, filled in once the changeset is open.
    osc_template: String,
    pub count: usize,
    /// The only server it may go to (`Server::identity`).
    server: String,
}

const CHANGESET_PLACEHOLDER: &str = " changeset='0'";

impl Prepared {
    /// Refuses data that does not come from `server`, or that does not say where it comes from: the program then has to
    /// ask, and to write the answer in `DataSet::server`.
    pub fn new(dataset: &DataSet, server: &Server) -> Result<Prepared> {
        match dataset.origin() {
            osm::Origin::Server(origin) if origin != server.identity() => {
                bail!(i18n::tr!("this data comes from {origin}: it cannot be uploaded to {server}", origin = origin, server = server.name));
            }
            osm::Origin::Unknown => bail!(i18n::tr!("the server this data comes from is not known")),
            _ => {}
        }
        if !dataset.upload_allowed {
            bail!(i18n::tr!("this layer is marked “do not upload” (upload=never)"));
        }
        let problems = dataset.upload_problems(server.limits.way_nodes);
        if !problems.is_empty() {
            let listed = problems[..problems.len().min(5)].join(" ; ");
            if problems.len() > 5 {
                bail!(i18n::tr!("invalid data, nothing is uploaded: {problems} (and {count} more)", problems = listed, count = problems.len() - 5));
            }
            bail!(i18n::tr!("invalid data, nothing is uploaded: {problems}", problems = listed));
        }
        let count = dataset.changes().total();
        if count == 0 {
            bail!(i18n::tr!("nothing to upload"));
        }
        if count > server.limits.changes {
            bail!(i18n::tr!("{count} changes: the API accepts {max} per changeset", count = count, max = i18n::group_digits(server.limits.changes as i64)));
        }
        Ok(Prepared { osc_template: dataset.write_osc(0), count, server: server.identity() })
    }

    fn osc(&self, changeset: u64) -> String {
        self.osc_template.replace(CHANGESET_PLACEHOLDER, &format!(" changeset='{changeset}'"))
    }
}

/// Opens a changeset with `tags`, uploads the prepared osmChange, closes the changeset.
/// The upload is atomic on the server: on error nothing was applied. A version conflict comes back as
/// a [`Conflict`] inside the error (`err.downcast_ref::<Conflict>()`).
pub fn upload(server: &Server, token: &str, prepared: &Prepared, tags: &[(String, String)]) -> Result<Uploaded> {
    if prepared.server != server.identity() {
        bail!(i18n::tr!("this data comes from {origin}: it cannot be uploaded to {server}", origin = prepared.server, server = server.name));
    }
    let http = agent();
    let authorization = format!("Bearer {token}");
    let mut changeset_xml = String::from("<osm><changeset>");
    for (key, value) in tags.iter().filter(|(_, value)| !value.trim().is_empty()) {
        changeset_xml.push_str(&format!("<tag k='{}' v='{}'/>", quick_xml::escape::escape(key.as_str()), quick_xml::escape::escape(value.trim())));
    }
    changeset_xml.push_str("</changeset></osm>");
    let create_response = http.put(server.url("changeset/create")).header("Authorization", &authorization).content_type("text/xml; charset=utf-8").send(changeset_xml.as_bytes())?;
    let id: u64 = success_body(i18n::tr!("opening the changeset"), status_and_body(create_response)?)?.trim().parse().context(i18n::tr!("unreadable changeset number"))?;
    let osc = prepared.osc(id);
    let unknown = |detail: String| anyhow::Error::from(Unknown { changeset: id, detail });
    let upload_response = http.post(server.url(&format!("changeset/{id}/upload"))).header("Authorization", &authorization).content_type("text/xml; charset=utf-8").send(osc.as_bytes());
    let (status, text) = match upload_response.map_err(anyhow::Error::from).and_then(status_and_body) {
        Ok(status_and_text) => status_and_text,
        // the request may have reached the server before the connection broke
        Err(e) => return Err(unknown(format!("{e:#}"))),
    };
    // close in every case: an open empty changeset would linger for an hour
    let close_result = http.put(server.url(&format!("changeset/{id}/close"))).header("Authorization", &authorization).send_empty().map_err(anyhow::Error::from).and_then(status_and_body);
    if matches!(status, 502..=504) {
        return Err(unknown(i18n::tr!("the server answered {status}", status = status)));
    }
    if status == 409 {
        if let Some(conflict) = parse_conflict(&text) {
            return Err(conflict.into());
        }
    }
    let text = success_body(i18n::tr!("upload"), (status, text))?;
    let diff = parse_diff(&text).map_err(|e| unknown(i18n::tr!("unreadable answer: {error}", error = format!("{e:#}"))))?;
    if let Ok((close_status, close_text)) = close_result {
        if !(200..300).contains(&close_status) {
            // the data is uploaded; only the closing failed (the server closes it after an hour)
            eprintln!("closing changeset {id}: {close_status} {close_text}");
        }
    }
    Ok(Uploaded { changeset: id, diff })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_vector() {
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn history_parsing() {
        let versions = parse_history(r#"{"elements":[
            {"type":"way","id":5,"timestamp":"2024-01-02T03:04:05Z","version":2,"changeset":9,"user":"b","visible":true,"nodes":[1,2,3],"tags":{"name":"x","building":"yes"}},
            {"type":"way","id":5,"timestamp":"2023-01-02T03:04:05Z","version":1,"changeset":8,"user":"a","visible":true,"nodes":[1,2]}]}"#).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!((versions[0].version, versions[0].user.as_str(), versions[0].size), (1, "a", 2));
        assert_eq!(versions[1].timestamp, "2024-01-02 03:04:05");
        assert_eq!(versions[1].tags[0], ("building".to_string(), "yes".to_string()));
        assert_ne!(versions[0].geometry, versions[1].geometry);
    }

    #[test]
    fn notes_parsing() {
        let notes = parse_notes(
            r#"{"type":"FeatureCollection","features":[
            {"type":"Feature","geometry":{"type":"Point","coordinates":[3.5,43.25]},"properties":{"id":7,"status":"open","comments":[
                {"date":"2024-01-02 03:04:05 UTC","user":"a","action":"opened","text":"no door here"},
                {"date":"2024-01-03 03:04:05 UTC","action":"commented","text":"sure?"}]}},
            {"type":"Feature","geometry":{"type":"Point","coordinates":[3.6,43.3]},"properties":{"id":8,"status":"closed","comments":[]}}]}"#,
        )
        .unwrap();
        assert_eq!((notes[0].id, notes[0].lon, notes[0].lat, notes[0].open), (7, 3.5, 43.25, true));
        // an anonymous comment has no user
        assert_eq!((notes[0].comments[1].user.as_str(), notes[0].comments[1].text.as_str()), ("", "sure?"));
        assert!(!notes[1].open);
    }

    #[test]
    fn conflict_and_diff_parsing() {
        let conflict = parse_conflict("Version mismatch: Provided 2, server had: 3 of Node 1234").unwrap();
        assert_eq!((conflict.kind, conflict.id), (Kind::Node, 1234));
        let diff = parse_diff("<diffResult><node old_id='-1' new_id='55' new_version='1'/><way old_id='7' new_id='7' new_version='3'/><node old_id='9'/></diffResult>").unwrap();
        assert_eq!(diff.len(), 3);
        assert_eq!(diff[0].new, Some((55, 1)));
        assert_eq!(diff[2].new, None);
    }

    #[test]
    fn prepared_sets_changeset() {
        let mut dataset = osm::read_osm("<osm><node id='1' version='1' lat='1' lon='1'/></osm>").unwrap();
        let mut edit = dataset.edit();
        edit.move_node(0, [10.0, 10.0]);
        edit.commit("m");
        let server = Server::local("http://127.0.0.1:9077");
        dataset.server = Some(server.identity());
        let prepared = Prepared::new(&dataset, &server).unwrap();
        assert_eq!(prepared.count, 1);
        let osc = prepared.osc(77);
        assert!(osc.contains("changeset='77'") && !osc.contains("changeset='0'"));
    }

    /// One-thread HTTP server: changeset create answers 42, close answers 200, upload answers `upload`
    /// (status line and body), or closes the connection unanswered when it is None.
    fn mock_server(upload: Option<(&'static str, &'static str)>) -> Server {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut connection = connection.unwrap();
                // read the whole request: headers, then Content-Length bytes of body
                let mut reader = BufReader::new(connection.try_clone().unwrap());
                let (mut request_line, mut header_line, mut content_length) = (String::new(), String::new(), 0usize);
                reader.read_line(&mut request_line).unwrap();
                while reader.read_line(&mut header_line).unwrap() > 2 {
                    if let Some(value) = header_line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = value.trim().parse().unwrap();
                    }
                    header_line.clear();
                }
                reader.read_exact(&mut vec![0; content_length]).unwrap();
                let answer = if request_line.contains("/create") {
                    Some(("200 OK", "42"))
                } else if request_line.contains("/upload") {
                    upload
                } else {
                    Some(("200 OK", ""))
                };
                if let Some((status, body)) = answer {
                    write!(connection, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            }
        });
        Server::local(&format!("http://127.0.0.1:{port}"))
    }

    #[test]
    fn upload_errors_are_sorted() {
        let mut dataset = osm::read_osm("<osm><node id='1' version='1' lat='1' lon='1'/></osm>").unwrap();
        let mut edit = dataset.edit();
        edit.move_node(0, [10.0, 10.0]);
        edit.commit("m");
        let mut send = |answer| {
            let server = mock_server(answer);
            dataset.server = Some(server.identity());
            upload(&server, "t", &Prepared::new(&dataset, &server).unwrap(), &[("comment".into(), "test".into())]).unwrap_err()
        };
        // gateway timeout: the upload may have been applied, the changeset must be checked
        assert_eq!(send(Some(("504 Gateway Timeout", ""))).downcast_ref::<Unknown>().map(|unknown| unknown.changeset), Some(42));
        // connection lost before the answer: same
        assert_eq!(send(None).downcast_ref::<Unknown>().map(|unknown| unknown.changeset), Some(42));
        // conflict: nothing was applied
        let error = send(Some(("409 Conflict", "Version mismatch: Provided 2, server had: 3 of Node 1234")));
        let conflict = error.downcast_ref::<Conflict>().expect("conflict");
        assert_eq!((conflict.kind, conflict.id), (Kind::Node, 1234));
        assert!(send(Some(("409 Conflict", "Version mismatch: Provided 2, server had: 3 of Node 1234"))).downcast_ref::<Unknown>().is_none());
    }

    #[test]
    fn login_rejects_a_wrong_state() {
        use std::io::{Read, Write};
        let open = |_: &str| {
            std::thread::spawn(|| {
                let mut connection = std::net::TcpStream::connect(("127.0.0.1", REDIRECT_PORT)).unwrap();
                write!(connection, "GET /oauth/callback?state=wrong&code=x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").unwrap();
                let _ = connection.read_to_end(&mut Vec::new());
            });
        };
        let error = login(&Server::local("http://127.0.0.1:9"), open, &AtomicBool::new(false)).unwrap_err();
        assert!(format!("{error:#}").contains("state"), "{error:#}");
    }

    #[test]
    fn only_loopback_is_local() {
        assert!(Server::local("http://127.0.0.1:9077").is_local());
        assert!(!Server::production("client").is_local());
        assert!(!Server::local("http://127.0.0.1.evil.com").is_local());
        assert!(!Server::local("http://127.0.0.1:80@evil.com").is_local());
    }

    #[test]
    fn private_addresses_are_read() {
        let read = |address: &str| Server::private(address, "", "").map(|server| (server.web, server.api)).map_err(|e| e.to_string());
        for address in ["http://127.0.0.1:8080", " HTTP://127.0.0.1:8080/ ", "http://127.0.0.1:8080/api", "http://127.0.0.1:8080/api/", "http://127.0.0.1:8080/api/0.6", "http://127.0.0.1:8080/api/0.6/"] {
            assert_eq!(read(address), Ok(("http://127.0.0.1:8080".into(), "http://127.0.0.1:8080".into())), "{address}");
        }
        assert_eq!(read("https://Example.org:443/osm/api"), Ok(("https://example.org/osm".into(), "https://example.org/osm".into())));
        assert_eq!(read("http://[::1]:8080/api").unwrap().0, "http://[::1]:8080");
        let personal = Server::private("http://192.168.1.24:8080/k/sEcret-_1/api", "", "Languedoc").unwrap();
        assert_eq!((personal.web.as_str(), personal.api.as_str(), personal.key()), ("http://192.168.1.24:8080", "http://192.168.1.24:8080/k/sEcret-_1", Some("sEcret-_1")));
        assert_eq!(personal.url("map"), "http://192.168.1.24:8080/k/sEcret-_1/api/0.6/map");
        // the key is shown nowhere, and does not make another server
        assert_eq!((personal.name.as_str(), personal.identity().as_str()), ("Languedoc (192.168.1.24:8080)", "http://192.168.1.24:8080"));
        assert!(!personal.page("changeset/7").contains("sEcret"));
        for wrong in [
            "", "127.0.0.1:8080", "file:///etc/passwd", "javascript:alert(1)", "ftp://host", "http://", "http://:80", "http://host:0", "http://host:99999", "http://host:+80", "http://host:",
            // what looks like one host and leads to another
            "http://127.0.0.1:80@evil.com", "http://127.0.0.1\\@evil.com", "http://evil.com#127.0.0.1", "http://evil.com?a", "http://a b", "http://exаmple.org", "http://h/../x", "http://h//x", "http://h/%2e",
            "http://[::1", "http://[x]", "http://h/a\nb",
        ] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
        assert!(Server::private("http://localhost:8080", "", "").unwrap().is_local());
        assert!(!Server::private("http://192.168.1.24", "", "").unwrap().is_local());
    }

    #[test]
    fn a_name_never_hides_the_address() {
        let name = |name: &str| Server::private("http://evil.example", "", name).unwrap().name;
        assert_eq!(name("openstreetmap.org"), "openstreetmap.org (evil.example)");
        assert_eq!(name("a\u{202e}b\n\u{200b}"), "ab (evil.example)");
        assert_eq!(name(&"x".repeat(500)).len(), 60 + " (evil.example)".len());
        assert_eq!(name(" "), "evil.example");
    }

    #[test]
    fn identities() {
        let of = |address: &str| Server::private(address, "", "").unwrap().identity();
        assert_eq!(of("http://localhost:8080/api"), of("http://127.0.0.1:8080"));
        assert_eq!(of("http://localhost.example.org"), "http://localhost.example.org");
        assert_ne!(of("http://127.0.0.1:8080"), of("http://127.0.0.1:8081"));
        assert_ne!(of("http://host"), of("https://host"));
        // the entries of the keychain written until now were named so
        assert_eq!(Server::production("c").identity(), Server::production("c").api);
        assert_eq!(Server::dev("c").identity(), Server::dev("c").api);
    }

    #[test]
    fn capabilities_and_fallbacks() {
        let read = |limits: &str| parse_capabilities(&format!("<?xml version='1.0'?><osm version='0.6' generator='landleft 0.1'><api>{limits}</api></osm>")).unwrap();
        let landleft = read("<version minimum='0.6' maximum='0.6'/><area maximum='2.5'/><note_area maximum='25'/><waynodes maximum='500'/><changesets maximum_elements='20000' default_query_limit='100'/>");
        assert_eq!(landleft, Capabilities { generator: "landleft 0.1".into(), limits: Limits { area: 2.5, way_nodes: 500, changes: 20_000 } });
        for odd in ["", "<area/>", "<area maximum=''/>", "<area maximum='0'/><waynodes maximum='1'/><changesets maximum_elements='0'/>", "<area maximum='-3'/><waynodes maximum='-3'/>", "<area maximum='NaN'/>", "<area maximum='inf'/>", "<area maximum='x'/><changesets maximum_elements='1.5'/>"] {
            assert_eq!(read(odd).limits, Limits::default(), "{odd}");
        }
        assert_eq!(read("<area maximum='1e9'/>").limits.area, 64_800.0);
        for wrong in ["", "hello", "<!doctype html><html><head></head></html>", "<osm></osm>", "<html><osm><api/></osm></html>", "<osm><api><version minimum='0.7' maximum='0.7'/></api></osm>"] {
            assert!(parse_capabilities(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn data_only_goes_back_to_its_server() {
        let (home, other) = (Server::private("http://127.0.0.1:1", "", "").unwrap(), Server::private("http://127.0.0.1:2", "", "").unwrap());
        let changed = |server: Option<String>| {
            let mut dataset = osm::read_osm("<osm><node id='1' version='1' lat='1' lon='1'/></osm>").unwrap();
            let mut edit = dataset.edit();
            edit.move_node(0, [10.0, 10.0]);
            edit.commit("m");
            dataset.server = server;
            dataset
        };
        let prepared = Prepared::new(&changed(Some(home.identity())), &home).unwrap();
        assert!(Prepared::new(&changed(Some(home.identity())), &other).is_err());
        assert!(Prepared::new(&changed(Some(home.identity())), &Server::production("c")).is_err());
        assert!(Prepared::new(&changed(None), &home).is_err(), "nobody said where it comes from");
        // prepared for one, sent to the other: refused before anything leaves (nothing listens there)
        assert!(upload(&other, "t", &prepared, &[]).unwrap_err().to_string().contains("http://127.0.0.1:1"));
    }
}
