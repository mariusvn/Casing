//! OpenStreetMap API 0.6: OAuth 2.0 login (PKCE, public client), download, upload, conflicts.
//! Everything here blocks: the app calls it from worker threads.

use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use osm::{DataSet, DiffEntry, Kind, ServerMark};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Each program registers it as the redirect URI of its application on the server.
pub const REDIRECT_PORT: u16 = 8113;
pub const REDIRECT: &str = "http://127.0.0.1:8113/oauth/callback";
/// The application registered on the server must allow each of them, or the login is refused.
pub const SCOPES: &str = "read_prefs write_api write_notes";

/// landleft's answers say which world they come from, and it refuses (421) a request that names another one.
const WORLD_HEADER: &str = "landleft-world";

#[derive(Clone, Debug)]
pub struct Server {
    pub name: String,
    /// Website (OAuth endpoints).
    pub web: String,
    /// API root (…/api/0.6 is appended).
    pub api: String,
    pub client_id: String,
    /// openstreetmap.org's, until a program puts there what `capabilities` read.
    pub limits: Limits,
    /// See `expecting`.
    expected: Option<ServerMark>,
    /// Shared by the copies of this `Server`: what a worker thread learns, the program knows.
    learned: Arc<Mutex<Learned>>,
}

/// What the answers of a server taught.
#[derive(Debug, Default)]
struct Learned {
    /// None: no answer yet. Some(None): it does not say its world.
    world: Option<Option<String>>,
    refused_token: Option<String>,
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
        Server { name: "openstreetmap.org".into(), web: PRODUCTION_WEB.into(), api: "https://api.openstreetmap.org".into(), client_id: client_id.into(), limits: Limits::default(), expected: None, learned: Arc::default() }
    }

    /// The development server: same software, throwaway data.
    pub fn dev(client_id: &str) -> Server {
        Server { name: i18n::tr!("OSM test server").into(), web: DEV_URL.into(), api: DEV_URL.into(), client_id: client_id.into(), limits: Limits::default(), expected: None, learned: Arc::default() }
    }

    /// A server on this machine (tests), e.g. http://127.0.0.1:9077
    pub fn local(base: &str) -> Server {
        Server { name: i18n::tr!("local server {base}", base = base), web: base.into(), api: base.into(), client_id: "local".into(), limits: Limits::default(), expected: None, learned: Arc::default() }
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
        Ok(Server { name, web, api, client_id: client_id.into(), limits: Limits::default(), expected: None, learned: Arc::default() })
    }

    /// The address of this server, the same for all its users and without any key: what its token is saved under, and
    /// what tells it from the others if it does not say its world.
    pub fn identity(&self) -> String {
        split_key(self.api.trim_end_matches('/')).0.to_string()
    }

    /// The key of a personal address: whoever has it is logged in.
    pub fn key(&self) -> Option<&str> {
        split_key(self.api.trim_end_matches('/')).1
    }

    /// What a server answered, to be shown: an address in it can hold the key of a personal one.
    fn without_key(&self, text: &str) -> String {
        match self.key() {
            Some(key) => text.replace(key, "…"),
            None => text.to_string(),
        }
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

    fn learned(&self) -> MutexGuard<'_, Learned> {
        self.learned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mark_of(&self, world: Option<String>) -> ServerMark {
        ServerMark { address: self.identity(), world }
    }

    /// This server as its last answer described it. Data is not marked with this but with its own answer.
    pub fn mark(&self) -> ServerMark {
        self.mark_of(self.learned().world.clone().flatten())
    }

    /// Whether data marked so may come from here, before asking: false only when it cannot. The server may serve another
    /// world since its last answer, or not have answered yet; `expecting` then settles it.
    pub fn may_hold(&self, mark: &ServerMark) -> bool {
        let known_world = self.learned().world.clone();
        *mark == self.mark()
            || (!self.is_openstreetmap()
                && mark.world.is_some()
                && match known_world {
                    None => true,
                    Some(None) => false,
                    Some(Some(_)) => mark.address == self.identity(),
                })
    }

    /// Whether data marked so comes from here, as far as is known now.
    pub fn seems_to_hold(&self, mark: &ServerMark) -> bool {
        *mark == self.mark() || (self.learned().world.is_none() && self.may_hold(mark))
    }

    /// The same server, for requests made on behalf of data that comes from `mark`: an error if anything else answers.
    pub fn expecting(&self, mark: Option<&ServerMark>) -> Server {
        Server { expected: mark.cloned(), ..self.clone() }
    }

    /// Once one answer is kept, the others must come from the same world.
    fn stay_with(&mut self, data: &DataSet) {
        if self.expected.is_none() {
            self.expected = data.server.clone();
        }
    }

    /// The last token this server did not recognise.
    pub fn refused_token(&self) -> Option<String> {
        self.learned().refused_token.clone()
    }

    fn with_headers<B>(&self, mut request: ureq::RequestBuilder<B>, token: Option<&str>) -> ureq::RequestBuilder<B> {
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(world) = self.expected.as_ref().and_then(|mark| mark.world.as_ref()) {
            request = request.header(WORLD_HEADER, world);
        }
        request
    }

    fn read(&self, response: ureq::http::Response<ureq::Body>, limit: u64) -> Result<Answer> {
        let is_world = |id: &&str| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
        let world = response.headers().get(WORLD_HEADER).and_then(|id| id.to_str().ok()).filter(is_world).map(str::to_ascii_lowercase);
        let status = response.status().as_u16();
        // an error may come from something in front of the server, which knows nothing of its world
        if world.is_some() || (200..300).contains(&status) {
            self.learned().world = Some(world.clone());
        }
        let text = response.into_body().with_config().limit(limit).read_to_string().context(i18n::tr!("reading the response"))?;
        Ok(Answer { status, text, mark: self.mark_of(world) })
    }

    /// The answer if it is a good one from the expected world, otherwise an error naming the failed `operation`.
    fn checked(&self, operation: &str, token: Option<&str>, mut answer: Answer) -> Result<Answer> {
        let speaks_of_worlds = answer.mark.world.is_some() || self.expected.as_ref().is_some_and(|mark| mark.world.is_some());
        if answer.status == 421 && speaks_of_worlds {
            bail!(another_world());
        }
        if let (401, Some(token)) = (answer.status, token) {
            self.learned().refused_token = Some(token.to_string());
            bail!(i18n::tr!("your login on {server} is no longer valid: log in again", server = self.name));
        }
        if !(200..300).contains(&answer.status) {
            answer.text = self.without_key(&answer.text);
        }
        let text = success_body(operation, (answer.status, answer.text))?;
        if self.expected.as_ref().is_some_and(|expected| *expected != answer.mark) {
            bail!(another_world());
        }
        Ok(Answer { text, ..answer })
    }

    fn get(&self, token: Option<&str>, operation: &str, path: &str) -> Result<Answer> {
        let response = self.with_headers(agent().get(self.url(path)), token).call()?;
        self.checked(operation, token, self.read(response, MAX_ANSWER)?)
    }
}

const MAX_ANSWER: u64 = 2_000_000_000;

struct Answer {
    status: u16,
    text: String,
    /// The server and world that gave it.
    mark: ServerMark,
}

impl Answer {
    /// Its data, tied to where it comes from, whatever the data itself says.
    fn data(self) -> Result<DataSet> {
        let mut data = osm::read_osm(&self.text)?;
        data.server = Some(self.mark);
        Ok(data)
    }
}

/// What people are told when data and server do not belong together although the address is the same.
pub fn another_world() -> &'static str {
    i18n::tr!("another world is served at this address now")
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
    let text = response.body_mut().with_config().limit(MAX_ANSWER).read_to_string().context(i18n::tr!("reading the response"))?;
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
    let response = server.with_headers(http.get(server.url("capabilities")), None).config().max_redirects(0).timeout_global(Some(Duration::from_secs(10))).build().call().context(i18n::tr!("no server answers at this address"))?;
    let status = response.status().as_u16();
    if let Some(location) = response.headers().get("location").and_then(|location| location.to_str().ok()).filter(|_| (300..400).contains(&status)) {
        bail!(i18n::tr!("this address leads to another one: {address}", address = server.without_key(location)));
    }
    let mut answer = server.read(response, 1_000_000)?;
    if !(200..300).contains(&status) {
        // a sentence of the API, not a whole web page
        answer.text = if answer.text.trim_start().starts_with('<') { String::new() } else { answer.text.chars().take(200).collect() };
    }
    parse_capabilities(&server.checked(i18n::tr!("connection"), None, answer)?.text)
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
    let json: serde_json::Value = serde_json::from_str(&server.get(Some(token), i18n::tr!("user profile"), "user/details.json")?.text)?;
    json["user"]["display_name"].as_str().map(str::to_string).ok_or_else(|| anyhow!(i18n::tr!("profile without a name")))
}

// ---------------- download ----------------

/// Data of a box [min_lon, min_lat, max_lon, max_lat].
pub fn download(server: &Server, token: Option<&str>, bbox: [f64; 4]) -> Result<DataSet> {
    if (bbox[2] - bbox[0]) * (bbox[3] - bbox[1]) > server.limits.area {
        bail!(i18n::tr!("area too large for the API (max {max_area} square degrees): zoom in", max_area = i18n::format_decimal(server.limits.area, 2)));
    }
    server.get(token, i18n::tr!("download"), &format!("map?bbox={:.7},{:.7},{:.7},{:.7}", bbox[0], bbox[1], bbox[2], bbox[3]))?.data()
}

/// One object as the server has it now; a way comes with its nodes, a relation with its members when `relation_members`.
pub fn fetch(server: &Server, token: Option<&str>, kind: Kind, id: i64, relation_members: bool) -> Result<DataSet> {
    let path = match kind {
        Kind::Node => format!("node/{id}"),
        Kind::Way => format!("way/{id}/full"),
        Kind::Relation if relation_members => format!("relation/{id}/full"),
        Kind::Relation => format!("relation/{id}"),
    };
    server.get(token, i18n::tr!("reading the object"), &path)?.data()
}

/// Several objects (ways with their nodes, relations with their members if `relation_members`), in one data set: all of
/// one world, or an error.
pub fn fetch_objects(server: &Server, token: Option<&str>, objects: &[(Kind, i64)], relation_members: bool) -> Result<DataSet> {
    let (mut data, mut server) = (DataSet::new(), server.clone());
    for &(kind, id) in objects {
        match fetch(&server, token, kind, id, relation_members) {
            Ok(object) => {
                server.stay_with(&object);
                data.merge(&object, None);
            }
            // deleted on the server: the others still come
            Err(e) if objects.len() > 1 && format!("{e:#}").contains("410") => {}
            Err(e) => return Err(e),
        }
    }
    Ok(data)
}

/// The areas of `bounds_wgs84` ([min_lon, min_lat, max_lon, max_lat] each) downloaded again, in one data set: all of one
/// world, or an error.
pub fn download_areas(server: &Server, token: Option<&str>, bounds_wgs84: &[[f64; 4]]) -> Result<DataSet> {
    let (mut data, mut server) = (DataSet::new(), server.clone());
    for &bbox in bounds_wgs84 {
        let area = download(&server, token, bbox)?;
        server.stay_with(&area);
        data.merge(&area, None);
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
    parse_history(&server.get(token, i18n::tr!("reading the history"), &format!("{}/{id}/history.json", kind.name()))?.text)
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
    let mut server = server.clone();
    let mut get = |path: String| -> Result<DataSet> {
        let objects = server.get(token, i18n::tr!("reading the objects"), &path)?.data()?;
        server.stay_with(&objects);
        Ok(objects)
    };
    let ids = |wanted: Kind| -> Vec<i64> { objects.iter().filter(|(kind, _)| *kind == wanted).map(|&(_, id)| id).collect() };
    let mut data = DataSet::new();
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

/// An .osm file from the web (remote control `/import`). It stays tied to the server it names, like a file of the disk:
/// without its mark, a private server's data would be taken for openstreetmap.org's.
pub fn fetch_url(url: &str) -> Result<DataSet> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!(i18n::tr!("only http and https addresses can be imported"));
    }
    osm::read_osm(&success_body(i18n::tr!("import"), status_and_body(agent().get(url).call()?)?)?)
}

/// Points in a full page of public GPS traces: a shorter page is the last one.
pub const TRACKPOINTS_PER_PAGE: usize = 5000;

/// One page (from 0) of the public GPS traces of a box [min_lon, min_lat, max_lon, max_lat], as GPX text.
pub fn trackpoints(server: &Server, token: Option<&str>, bbox: [f64; 4], page: usize) -> Result<String> {
    let path = format!("trackpoints?bbox={:.7},{:.7},{:.7},{:.7}&page={page}", bbox[0], bbox[1], bbox[2], bbox[3]);
    Ok(server.get(token, i18n::tr!("reading the GPS traces"), &path)?.text)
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
    let path = format!("notes.json?bbox={:.7},{:.7},{:.7},{:.7}&limit={NOTES_LIMIT}&closed={NOTES_CLOSED_DAYS}", bbox[0], bbox[1], bbox[2], bbox[3]);
    parse_notes(&server.get(token, i18n::tr!("reading the notes"), &path)?.text)
}

/// Sends a change to the notes API and reads the note it answers with.
fn post_note(server: &Server, token: &str, path: &str, parameters: &[(&str, &str)]) -> Result<Note> {
    let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(parameters).finish();
    let response = server.with_headers(agent().post(server.url(&format!("{path}?{query}"))), Some(token)).send_empty()?;
    let answer = server.read(response, MAX_ANSWER)?;
    if answer.status == 403 {
        // a token from before the program asked for the notes permission
        bail!(i18n::tr!("the server refused: log out and log in again so that {program} may change notes", program = osm::program().name));
    }
    let json: serde_json::Value = serde_json::from_str(&server.checked(i18n::tr!("changing the note"), Some(token), answer)?.text)?;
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
    /// Where that changeset is.
    pub server: ServerMark,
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
    /// Where the objects are now: they have this server's numbers.
    pub server: ServerMark,
}

/// What to upload, taken from the layer on the UI thread so the network thread needs no access to it.
pub struct Prepared {
    /// osmChange with changeset='0' everywhere, filled in once the changeset is open.
    osc_template: String,
    pub count: usize,
    /// Where its objects come from: it may go nowhere else. None: all are new, or from a file that does not say.
    origin: Option<ServerMark>,
}

const CHANGESET_PLACEHOLDER: &str = " changeset='0'";

impl Prepared {
    /// Refuses data that does not come from `server`. Data that does not say where it comes from (`Origin::Unknown`) is
    /// taken for openstreetmap.org's, as nearly all is; for a private server the program has to ask, and to write the
    /// answer in `DataSet::server`.
    pub fn new(dataset: &DataSet, server: &Server) -> Result<Prepared> {
        match dataset.origin() {
            osm::Origin::Server(origin) if !server.may_hold(origin) => return Err(wrong_server(origin, server)),
            osm::Origin::Unknown if !server.is_openstreetmap() => bail!(i18n::tr!("the server this data comes from is not known")),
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
        Ok(Prepared { osc_template: dataset.write_osc(0), count, origin: dataset.server.clone() })
    }

    fn osc(&self, changeset: u64) -> String {
        self.osc_template.replace(CHANGESET_PLACEHOLDER, &format!(" changeset='{changeset}'"))
    }
}

fn wrong_server(origin: &ServerMark, server: &Server) -> anyhow::Error {
    if origin.address == server.identity() {
        return anyhow!(another_world());
    }
    anyhow!(i18n::tr!("this data comes from {origin}: it cannot be uploaded to {server}", origin = origin.address, server = server.name))
}

/// Opens a changeset with `tags`, uploads the prepared osmChange, closes the changeset.
/// The upload is atomic on the server: on error nothing was applied. A version conflict comes back as
/// a [`Conflict`] inside the error (`err.downcast_ref::<Conflict>()`).
pub fn upload(server: &Server, token: &str, prepared: &Prepared, tags: &[(String, String)]) -> Result<Uploaded> {
    if let Some(origin) = prepared.origin.as_ref().filter(|origin| !server.may_hold(origin)) {
        return Err(wrong_server(origin, server));
    }
    let mut server = server.expecting(prepared.origin.as_ref());
    if !server.is_openstreetmap() {
        // before anything is written: is it still the server this data comes from? (some have no capabilities)
        let response = server.with_headers(agent().get(server.url("capabilities")), None).call()?;
        let answer = server.read(response, MAX_ANSWER)?;
        if answer.status == 421 || (200..300).contains(&answer.status) {
            // new objects also stay with the world that answers now
            server.expected = Some(server.checked(i18n::tr!("connection"), None, answer)?.mark);
        }
    }
    let http = agent();
    let mut changeset_xml = String::from("<osm><changeset>");
    for (key, value) in tags.iter().filter(|(_, value)| !value.trim().is_empty()) {
        changeset_xml.push_str(&format!("<tag k='{}' v='{}'/>", quick_xml::escape::escape(key.as_str()), quick_xml::escape::escape(value.trim())));
    }
    changeset_xml.push_str("</changeset></osm>");
    let create_response = server.with_headers(http.put(server.url("changeset/create")), Some(token)).content_type("text/xml; charset=utf-8").send(changeset_xml.as_bytes())?;
    let created = server.checked(i18n::tr!("opening the changeset"), Some(token), server.read(create_response, MAX_ANSWER)?)?;
    let mark = server.expected.get_or_insert(created.mark).clone();
    let id: u64 = created.text.trim().parse().context(i18n::tr!("unreadable changeset number"))?;
    let osc = prepared.osc(id);
    let unknown = |detail: String| anyhow::Error::from(Unknown { changeset: id, detail, server: mark.clone() });
    let upload_response = server.with_headers(http.post(server.url(&format!("changeset/{id}/upload"))), Some(token)).content_type("text/xml; charset=utf-8").send(osc.as_bytes());
    let answer = match upload_response.map_err(anyhow::Error::from).and_then(|response| server.read(response, MAX_ANSWER)) {
        Ok(answer) => answer,
        // the request may have reached the server before the connection broke
        Err(e) => return Err(unknown(format!("{e:#}"))),
    };
    // close in every case: an open empty changeset would linger for an hour
    let close_result = server.with_headers(http.put(server.url(&format!("changeset/{id}/close"))), Some(token)).send_empty().map_err(anyhow::Error::from).and_then(status_and_body);
    // 520 and more: Cloudflare's own, 524 when the server took too long
    if matches!(answer.status, 502..=504 | 520..=530) {
        return Err(unknown(i18n::tr!("the server answered {status}", status = answer.status)));
    }
    if answer.status == 409 {
        if let Some(conflict) = parse_conflict(&answer.text) {
            return Err(conflict.into());
        }
    }
    // an accepted upload is done, whatever else its answer says
    let answer = if (200..300).contains(&answer.status) { answer } else { server.checked(i18n::tr!("upload"), Some(token), answer)? };
    let diff = parse_diff(&answer.text).map_err(|e| unknown(i18n::tr!("unreadable answer: {error}", error = format!("{e:#}"))))?;
    if let Ok((close_status, close_text)) = close_result {
        if !(200..300).contains(&close_status) {
            // the data is uploaded; only the closing failed (the server closes it after an hour)
            eprintln!("closing changeset {id}: {close_status} {close_text}");
        }
    }
    Ok(Uploaded { changeset: id, diff, server: mark })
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
        dataset.server = Some(server.mark());
        let prepared = Prepared::new(&dataset, &server).unwrap();
        assert_eq!(prepared.count, 1);
        let osc = prepared.osc(77);
        assert!(osc.contains("changeset='77'") && !osc.contains("changeset='0'"));
    }

    /// One-thread HTTP server: changeset create answers 42, close answers 200, upload answers `upload`
    /// (status line and body), or closes the connection unanswered when it is None.
    fn mock_server(upload: Option<(&'static str, &'static str)>) -> Server {
        serve(move |request, _| {
            let (status, body) = if request.contains("/create") {
                ("200 OK", "42")
            } else if request.contains("/upload") {
                upload?
            } else {
                ("200 OK", "")
            };
            Some((status, None, body.to_string()))
        })
    }

    /// One-thread HTTP server. `answer` takes the request line and the world the request names; it gives the status
    /// line, the world that answers and the body, or None to close the connection unanswered.
    fn serve(mut answer: impl FnMut(&str, Option<&str>) -> Option<(&'static str, Option<String>, String)> + Send + 'static) -> Server {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                let mut connection = connection.unwrap();
                // read the whole request: headers, then Content-Length bytes of body
                let mut reader = BufReader::new(connection.try_clone().unwrap());
                let (mut request_line, mut header_line, mut content_length) = (String::new(), String::new(), 0usize);
                let mut world = None;
                reader.read_line(&mut request_line).unwrap();
                while reader.read_line(&mut header_line).unwrap() > 2 {
                    if let Some(value) = header_line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = value.trim().parse().unwrap();
                    }
                    if let Some(value) = header_line.to_ascii_lowercase().strip_prefix("landleft-world:") {
                        world = Some(value.trim().to_string());
                    }
                    header_line.clear();
                }
                reader.read_exact(&mut vec![0; content_length]).unwrap();
                if let Some((status, world, body)) = answer(&request_line, world.as_deref()) {
                    let world = world.map(|world| format!("Landleft-World: {world}\r\n")).unwrap_or_default();
                    write!(connection, "HTTP/1.1 {status}\r\n{world}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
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
            dataset.server = Some(server.mark());
            upload(&server, "t", &Prepared::new(&dataset, &server).unwrap(), &[("comment".into(), "test".into())]).unwrap_err()
        };
        // gateway timeout: the upload may have been applied, the changeset must be checked
        for status in ["504 Gateway Timeout", "524 A Timeout Occurred"] {
            assert_eq!(send(Some((status, ""))).downcast_ref::<Unknown>().map(|unknown| unknown.changeset), Some(42), "{status}");
        }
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

    const ONE: &str = "00000000000000000000000000000001";
    const TWO: &str = "00000000000000000000000000000002";

    /// One node of the server, moved here.
    fn changed(server: Option<ServerMark>) -> DataSet {
        let mut dataset = osm::read_osm("<osm><node id='1' version='1' lat='1' lon='1'/></osm>").unwrap();
        let mut edit = dataset.edit();
        edit.move_node(0, [10.0, 10.0]);
        edit.commit("m");
        dataset.server = server;
        dataset
    }

    type Served = Arc<Mutex<(Option<&'static str>, Vec<String>)>>;

    /// A landleft whose world can be changed: refuses a request that names another one. Also gives the requests received,
    /// as "METHOD path expected-world".
    fn landleft(world: Option<&'static str>) -> (Server, Served) {
        let served = Served::new(Mutex::new((world, Vec::new())));
        let state = served.clone();
        let server = serve(move |request, expected| {
            let mut state = state.lock().unwrap();
            let target = request.trim_end_matches(" HTTP/1.1\r\n").replace("/api/0.6/", "");
            state.1.push(format!("{target} {}", expected.unwrap_or("-")));
            let world = state.0.map(str::to_string);
            if world.is_some() && expected.is_some() && expected != state.0 {
                return Some(("421 Misdirected Request", world, "Another world is served at this address now".into()));
            }
            let body = if request.contains("/create") {
                "42"
            } else if request.contains("/upload") {
                "<diffResult><node old_id='1' new_id='1' new_version='2'/></diffResult>"
            } else {
                "<osm generator='landleft'><api/><node id='1' version='1' lat='1' lon='1'/></osm>"
            };
            Some(("200 OK", world, body.into()))
        });
        (server, served)
    }

    #[test]
    fn data_is_marked_by_its_own_answer() {
        let (server, served) = landleft(Some(ONE));
        capabilities(&server).unwrap();
        assert_eq!(server.mark().world.as_deref(), Some(ONE));
        // restarted with another world since
        served.lock().unwrap().0 = Some(TWO);
        let mark = download(&server, None, [0.0, 0.0, 0.1, 0.1]).unwrap().server.unwrap();
        assert_eq!((mark.world.as_deref(), &mark.address), (Some(TWO), &server.identity()));
        // the copies of a server learn from each other's answers
        assert_eq!(server.mark(), mark);
        // no header, or one that is not an identity: the address, as for any other server
        for world in [None, Some("a world"), Some("")] {
            served.lock().unwrap().0 = world;
            assert_eq!(download(&server, None, [0.0, 0.0, 0.1, 0.1]).unwrap().server, Some(ServerMark { address: server.identity(), world: None }));
        }
    }

    #[test]
    fn an_upload_only_reaches_the_world_of_its_data() {
        let comment = [("comment".to_string(), "test".to_string())];
        let mark = |address: &str, world: &str| Some(ServerMark { address: address.into(), world: Some(world.into()) });
        let (server, served) = landleft(Some(ONE));
        // the same world, at an address it did not have before
        let data = changed(mark("http://192.168.1.24:8080", ONE));
        let uploaded = upload(&server, "t", &Prepared::new(&data, &server).unwrap(), &comment).unwrap();
        assert_eq!((uploaded.server.world.as_deref(), &uploaded.server.address), (Some(ONE), &server.identity()));
        let requests = std::mem::take(&mut served.lock().unwrap().1);
        assert_eq!(requests, ["GET capabilities", "PUT changeset/create", "POST changeset/42/upload", "PUT changeset/42/close"].map(|request| format!("{request} {ONE}")));
        // another world at the address it had: refused before any write, and never a doubt
        let prepared = Prepared::new(&changed(mark(&server.identity(), ONE)), &server).unwrap();
        served.lock().unwrap().0 = Some(TWO);
        let error = upload(&server, "t", &prepared, &comment).unwrap_err();
        assert!(error.downcast_ref::<Unknown>().is_none() && error.to_string() == another_world(), "{error:#}");
        // something that knows nothing of worlds there now: it would not refuse by itself
        served.lock().unwrap().0 = None;
        let error = upload(&server, "t", &prepared, &comment).unwrap_err();
        assert_eq!(error.to_string(), another_world());
        assert!(served.lock().unwrap().1.iter().all(|request| request.starts_with("GET")), "{served:?}");
        // the other way round: data tied to an address where a world is served now
        let prepared = Prepared::new(&changed(Some(ServerMark { address: server.identity(), world: None })), &server).unwrap();
        served.lock().unwrap().0 = Some(ONE);
        assert_eq!(upload(&server, "t", &prepared, &comment).unwrap_err().to_string(), another_world());
        assert!(served.lock().unwrap().1.iter().all(|request| request.starts_with("GET")), "{served:?}");
    }

    #[test]
    fn a_world_changed_during_an_upload_is_no_doubt() {
        let data = osm::read_osm("<osm><node id='-1' lat='1' lon='1'/></osm>").unwrap();
        let server = serve(|request, expected| {
            let world = if request.contains("changeset/42") { TWO } else { ONE };
            // new objects name no world at first, then the one that answered
            assert_eq!(expected, (!request.contains("capabilities")).then_some(ONE));
            Some((if world == ONE { "200 OK" } else { "421 Misdirected Request" }, Some(world.into()), "42".into()))
        });
        let error = upload(&server, "t", &Prepared::new(&data, &server).unwrap(), &[]).unwrap_err();
        assert!(error.downcast_ref::<Unknown>().is_none() && error.to_string() == another_world(), "{error:#}");
    }

    #[test]
    fn downloads_never_mix_worlds() {
        // the world changes after the first answer; the server does not look at what is expected
        let changing = || {
            let mut worlds = [ONE, TWO].into_iter().cycle();
            serve(move |_, _| Some(("200 OK", worlds.next().map(str::to_string), "<osm><node id='1' version='1' lat='1' lon='1'/></osm>".into())))
        };
        let area = [0.0, 0.0, 0.1, 0.1];
        let is_refused = |result: Result<DataSet>| result.is_err_and(|e| e.to_string() == another_world());
        assert!(is_refused(download_areas(&changing(), None, &[area, area])));
        assert!(is_refused(fetch_objects(&changing(), None, &[(Kind::Node, 1), (Kind::Node, 2)], false)));
        assert!(is_refused(fetch_for_review(&changing(), None, &[(Kind::Node, 1), (Kind::Relation, 2)])));
        assert_eq!(download_areas(&changing(), None, &[area]).unwrap().server.unwrap().world.as_deref(), Some(ONE));
        // on behalf of a layer, from the first answer
        let (server, served) = landleft(Some(TWO));
        let layer = ServerMark { address: server.identity(), world: Some(ONE.into()) };
        assert!(is_refused(download_areas(&server.expecting(Some(&layer)), None, &[area])));
        assert!(history(&server.expecting(Some(&layer)), None, Kind::Node, 1).is_err_and(|e| e.to_string() == another_world()));
        assert!(served.lock().unwrap().1.iter().all(|request| request.ends_with(ONE)), "{served:?}");
    }

    #[test]
    fn what_a_server_may_hold() {
        let mark = |address: &str, world: Option<&str>| ServerMark { address: address.into(), world: world.map(str::to_string) };
        let server = || Server::private("http://a", "", "").unwrap();
        let knowing = |world: Option<&str>| {
            let server = server();
            server.learned().world = Some(world.map(str::to_string));
            server
        };
        // (what is known of the server, mark, may hold, seems to hold)
        for (server, mark, may_hold, seems_to_hold) in [
            (server(), mark("http://a", None), true, true),
            (server(), mark("http://b", None), false, false),
            (server(), mark("http://b", Some(ONE)), true, true),
            (knowing(Some(ONE)), mark("http://b", Some(ONE)), true, true),
            // it may have changed since its last answer: the next one tells
            (knowing(Some(ONE)), mark("http://a", Some(TWO)), true, false),
            (knowing(Some(ONE)), mark("http://b", Some(TWO)), false, false),
            (knowing(Some(ONE)), mark("http://a", None), false, false),
            (knowing(None), mark("http://a", Some(ONE)), false, false),
            (knowing(None), mark("http://a", None), true, true),
            (Server::production("c"), mark("http://a", Some(ONE)), false, false),
        ] {
            assert_eq!((server.may_hold(&mark), server.seems_to_hold(&mark)), (may_hold, seems_to_hold), "{mark:?} {:?}", server.learned());
        }
    }

    #[test]
    fn a_refused_login_is_remembered() {
        let server = serve(|_, _| Some(("401 Unauthorized", None, "Couldn't authenticate you".into())));
        let error = download(&server, Some("old"), [0.0, 0.0, 0.1, 0.1]).err().unwrap();
        assert!(error.to_string().contains("log in again"), "{error:#}");
        assert_eq!(server.refused_token().as_deref(), Some("old"));
        assert_eq!(server.mark().world, None);
        // without a token, it is the server that wants one
        assert!(download(&server, None, [0.0, 0.0, 0.1, 0.1]).err().unwrap().to_string().contains("401"));
    }

    #[test]
    fn imported_data_stays_tied_to_its_server() {
        let home = ServerMark { address: "http://a".into(), world: Some(ONE.into()) };
        let file = osm::write_osm(&changed(Some(home.clone())));
        let web = serve(move |_, _| Some(("200 OK", None, file.clone())));
        let data = fetch_url(&format!("{}/town.osm", web.web)).unwrap();
        assert_eq!(data.server, Some(home));
        assert!(Prepared::new(&data, &Server::production("c")).is_err());
    }

    #[test]
    fn the_key_of_a_personal_address_is_never_shown() {
        // a server that repeats the address it was asked for, then one that redirects to it
        let web = serve(|request, _| Some(("404 Not Found", None, format!("nothing at {request}"))));
        let personal = Server::private(&format!("{}/k/sEcret", web.web), "", "").unwrap();
        for error in [capabilities(&personal).err().unwrap(), download(&personal, None, [0.0, 0.0, 0.1, 0.1]).err().unwrap()] {
            let error = format!("{error:#}");
            assert!(error.contains("/k/…/api/0.6/") && !error.contains("sEcret"), "{error}");
        }
        let web = serve(|_, _| Some(("301 Moved Permanently\r\nLocation: https://host/k/sEcret/api/0.6/capabilities", None, String::new())));
        let error = format!("{:#}", capabilities(&Server::private(&format!("{}/k/sEcret", web.web), "", "").unwrap()).err().unwrap());
        assert!(error.contains("https://host/k/…/api") && !error.contains("sEcret"), "{error}");
    }

    #[test]
    fn data_only_goes_back_to_its_server() {
        let (home, other) = (Server::private("http://127.0.0.1:1", "", "").unwrap(), Server::private("http://127.0.0.1:2", "", "").unwrap());
        let (osm_org, test_server) = (Server::production("c"), Server::dev("c"));
        let prepared = Prepared::new(&changed(Some(home.mark())), &home).unwrap();
        for elsewhere in [&other, &osm_org, &test_server] {
            assert!(Prepared::new(&changed(Some(home.mark())), elsewhere).is_err());
            assert!(Prepared::new(&changed(Some(ServerMark { world: Some(ONE.into()), ..home.mark() })), elsewhere).is_ok() == (elsewhere.web == other.web), "only {} may turn out to serve that world", other.web);
        }
        assert!(Prepared::new(&changed(Some(osm_org.mark())), &home).is_err());
        // nobody said where it comes from: as every file was until now, except towards a private server
        assert!(Prepared::new(&changed(None), &home).is_err());
        assert!(Prepared::new(&changed(None), &osm_org).is_ok() && Prepared::new(&changed(None), &test_server).is_ok());
        // prepared for one, sent to the other: refused before anything leaves (nothing listens there)
        assert!(upload(&other, "t", &prepared, &[]).unwrap_err().to_string().contains("http://127.0.0.1:1"));
    }
}
