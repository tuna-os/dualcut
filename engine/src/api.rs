//! File-backed agent API. The project file on disk is the bus between the
//! HTTP surface and whatever holds the file open (the editor app watches
//! mtime, so agent writes appear live). Serving and editing share no
//! memory — every request reads/writes the file.

use crate::document::Project;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tiny_http::{Header, Method, Response, Server};

/// Responses every route answers with: JSON body, status, content type.
pub type JsonResponse = Response<std::io::Cursor<Vec<u8>>>;

fn json_response(status: u16, body: String) -> JsonResponse {
    Response::from_string(body)
        .with_status_code(status)
        .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
}

/// The `{"error":…}` envelope both servers use for every failure.
fn error_response(status: u16, e: &anyhow::Error) -> JsonResponse {
    json_response(status, format!(r#"{{"error":{:?}}}"#, e.to_string()))
}

/// Leave a short-lived marker next to the project's cache dir so the GUI's
/// mtime-poll reload can tell "an agent just wrote this via the HTTP API"
/// apart from "a human edited the file directly" for the Edit History
/// panel. Best-effort: a write that fails here still succeeded at its
/// actual job (the project file itself), so errors are swallowed.
fn touch_agent_marker(path: &Path, summary: &str) {
    let Some(dir) = path.parent() else { return };
    let cache = dir.join(".dualcut-cache");
    if std::fs::create_dir_all(&cache).is_err() {
        return;
    }
    let at_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let body = serde_json::json!({"summary": summary, "at_unix_ms": at_unix_ms}).to_string();
    let _ = std::fs::write(cache.join("agent-edit.json"), body);
}

/// Why a request must not reach a route, if it must not.
///
/// Binding to 127.0.0.1 keeps other machines out, not the user's own
/// browser. A web page can send a request to a loopback port, and a POST
/// with a text body needs no CORS preflight, so the write lands even
/// though the page cannot read the answer. A page can read answers too
/// once its hostname is re-pointed at 127.0.0.1 (DNS rebinding).
///
/// Browsers put `Origin` on every cross-site POST, and a rebound page's
/// `Host` still names its own domain. curl, scripts and agents send
/// neither. This API serves no pages, so there is no same-origin page to
/// let through.
pub fn cross_site_refusal(host: Option<&str>, origin: Option<&str>) -> Option<&'static str> {
    if origin.is_some() {
        return Some("requests from a web page (Origin header) are not accepted");
    }
    match host {
        Some(host) if !is_localhost_or_ip(host) => Some("Host must be localhost or an IP address"),
        _ => None,
    }
}

/// `localhost` or an IP literal, with or without a port. An IP literal
/// has no name to re-point, so it cannot be rebound; any other name can.
fn is_localhost_or_ip(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        return rest
            .split_once(']')
            .is_some_and(|(addr, _port)| addr.parse::<std::net::Ipv6Addr>().is_ok());
    }
    let name = host.rsplit_once(':').map_or(host, |(name, _port)| name);
    name.eq_ignore_ascii_case("localhost") || name.parse::<std::net::Ipv4Addr>().is_ok()
}

/// The 403 for a request `cross_site_refusal` turns away, or `None` to
/// carry on. Both servers call this before they read the body.
pub fn refuse_cross_site(request: &tiny_http::Request) -> Option<JsonResponse> {
    let header = |name: &'static str| {
        request.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
    };
    cross_site_refusal(header("Host"), header("Origin"))
        .map(|why| json_response(403, serde_json::json!({ "error": why }).to_string()))
}

/// Name of the file, inside the project's `.dualcut-cache` folder, that
/// holds the bearer token for the running server.
pub const TOKEN_FILE: &str = "api-token";

/// A fresh random token (64 hex characters from the OS random source).
pub fn generate_token() -> Result<String> {
    use std::io::Read;
    let mut raw = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut raw))
        .context("reading random bytes for the API token")?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

/// Write `token` to `<project dir>/.dualcut-cache/api-token`, readable by
/// the owner only (mode 0600). A stale file from an earlier run is
/// removed first so the new file never inherits looser permissions.
pub fn write_token_file(project_path: &Path, token: &str) -> Result<PathBuf> {
    let dir = project_path.parent().unwrap_or_else(|| Path::new(".")).join(".dualcut-cache");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = dir.join(TOKEN_FILE);
    let _ = std::fs::remove_file(&file);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    use std::io::Write;
    opts.open(&file)
        .and_then(|mut f| f.write_all(token.as_bytes()))
        .with_context(|| format!("writing {}", file.display()))?;
    Ok(file)
}

/// Compare without stopping at the first differing byte.
fn tokens_equal(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Why a request is refused for its `Authorization` header, or `None`
/// when it carries `Bearer <token>`.
pub fn authorization_refusal(header: Option<&str>, token: &str) -> Option<&'static str> {
    let sent = header.and_then(|h| h.strip_prefix("Bearer "));
    match sent {
        Some(t) if tokens_equal(t.trim(), token) => None,
        _ => Some(
            "missing or wrong API token: send `Authorization: Bearer <contents of .dualcut-cache/api-token>`",
        ),
    }
}

/// The 401 for a request without the right token, or `None` to carry on.
pub fn refuse_unauthorized(request: &tiny_http::Request, token: &str) -> Option<JsonResponse> {
    let header =
        request.headers().iter().find(|h| h.field.equiv("Authorization")).map(|h| h.value.as_str());
    authorization_refusal(header, token).map(|why| {
        json_response(401, serde_json::json!({ "error": why }).to_string())
            .with_header(Header::from_bytes("WWW-Authenticate", "Bearer").unwrap())
    })
}

/// Where a server keeps the project between requests. The shared routes
/// in [`serve_api`] see the project only through this seam, so both
/// servers answer them the same way.
pub trait ProjectStore {
    /// The current project.
    fn load(&self) -> Result<Project>;
    /// Replace the project. `summary` names the edit for the app's Edit
    /// History. An error here is a server error (`500`).
    fn save(&self, project: &Project, summary: &str) -> Result<()>;
}

/// The project file on disk is the store: every request reads it and
/// every write replaces it, so the app holding the file sees agent edits
/// live (the `preview` app).
pub struct FileStore {
    pub path: PathBuf,
}

impl ProjectStore for FileStore {
    fn load(&self) -> Result<Project> {
        Project::from_json(&std::fs::read_to_string(&self.path)?)
            .with_context(|| format!("loading {}", self.path.display()))
    }

    fn save(&self, project: &Project, summary: &str) -> Result<()> {
        std::fs::write(&self.path, project.to_json())
            .with_context(|| format!("saving {}", self.path.display()))?;
        touch_agent_marker(&self.path, summary);
        Ok(())
    }
}

/// The project is held in memory; a save also writes it to `path`, and
/// memory changes only once that write succeeded (the headless `serve`
/// bin).
pub struct MemoryStore {
    project: std::sync::Mutex<Project>,
    path: PathBuf,
}

impl MemoryStore {
    pub fn new(project: Project, path: PathBuf) -> Self {
        Self { project: std::sync::Mutex::new(project), path }
    }
}

impl ProjectStore for MemoryStore {
    fn load(&self) -> Result<Project> {
        Ok(self.project.lock().unwrap().clone())
    }

    fn save(&self, project: &Project, _summary: &str) -> Result<()> {
        let mut held = self.project.lock().unwrap();
        std::fs::write(&self.path, project.to_json())
            .with_context(|| format!("saving {}", self.path.display()))?;
        *held = project.clone();
        Ok(())
    }
}

/// Answer requests on `server` until it closes. Each request is first
/// checked by [`refuse_cross_site`] and [`refuse_unauthorized`] (the
/// bearer `token`), then offered to `extra` (the routes
/// only one server has), then to the routes both servers share:
/// `GET/POST /project`, `POST /script`, `GET /status` and the `404`.
pub fn serve_api<S: ProjectStore>(
    server: &Server,
    store: &S,
    token: &str,
    extra: impl Fn(&S, &Method, &str, &str) -> Option<JsonResponse>,
) {
    for mut request in server.incoming_requests() {
        if let Some(refusal) = refuse_cross_site(&request) {
            let _ = request.respond(refusal);
            continue;
        }
        if let Some(refusal) = refuse_unauthorized(&request, token) {
            let _ = request.respond(refusal);
            continue;
        }
        let url = request.url().to_string();
        let method = request.method().clone();
        let mut body = String::new();
        let _ = request.as_reader().read_to_string(&mut body);

        let response = extra(store, &method, &url, &body)
            .unwrap_or_else(|| shared_route(store, &method, &url, &body));
        let _ = request.respond(response);
    }
}

fn shared_route(store: &dyn ProjectStore, method: &Method, url: &str, body: &str) -> JsonResponse {
    let ok = || json_response(200, r#"{"ok":true}"#.into());
    match (method, url) {
        (Method::Get, "/project") => match store.load() {
            Ok(p) => json_response(200, p.to_json()),
            Err(e) => error_response(500, &e),
        },
        (Method::Post, "/project") => match Project::from_json(body) {
            Ok(project) => match store.save(&project, "Replaced project (agent)") {
                Ok(()) => ok(),
                Err(e) => error_response(500, &e),
            },
            Err(e) => error_response(400, &e),
        },
        #[cfg(feature = "scripting")]
        (Method::Post, "/script") => {
            match store.load().and_then(|p| crate::scripting::run_script(body, &p)) {
                Ok(edited) => match store.save(&edited, "Ran script (agent)") {
                    Ok(()) => ok(),
                    Err(e) => error_response(500, &e),
                },
                Err(e) => error_response(400, &e),
            }
        }
        #[cfg(not(feature = "scripting"))]
        (Method::Post, "/script") => {
            json_response(501, r#"{"error":"engine built without the scripting feature"}"#.into())
        }
        (Method::Get, "/status") => match store.load() {
            Ok(p) => json_response(
                200,
                serde_json::json!({
                    "engine": "dualcut",
                    "version": env!("CARGO_PKG_VERSION"),
                    "project": p.meta.title,
                    "duration": p.duration(),
                    "scenes": p.scenes.len(),
                })
                .to_string(),
            ),
            Err(e) => error_response(500, &e),
        },
        _ => json_response(404, r#"{"error":"not found"}"#.into()),
    }
}

/// Apply one editing op (`{"op": ...}`, see AGENTS.md → `/op`) to `p` and
/// return its success body. Ops with nontrivial math, so agents don't have
/// to reimplement offset/animation splitting. `base_dir` resolves the
/// clip's media for `remove_silence`. The caller validates and saves.
#[cfg_attr(not(feature = "preview"), allow(unused_variables))]
pub fn apply_op(
    p: &mut Project,
    req: &serde_json::Value,
    base_dir: &Path,
) -> Result<serde_json::Value> {
    let op = req["op"].as_str().unwrap_or_default();
    let id = req["id"].as_str().unwrap_or_default();
    Ok(match op {
        "split" => {
            let at = req["at"].as_f64().context("'at' (seconds) required")?;
            let new_id = crate::document::split_clip(p, id, at)?;
            serde_json::json!({"ok": true, "new_id": new_id})
        }
        "ripple_delete" => {
            crate::document::ripple_delete(p, id)?;
            serde_json::json!({"ok": true})
        }
        "detach_audio" => {
            let new_id =
                crate::document::detach_audio(p, id).context("clip is not a video clip")?;
            serde_json::json!({"ok": true, "new_id": new_id})
        }
        "move_to_lane" => {
            let lane = req["lane"].as_u64().context("'lane' required")? as usize;
            let at = req["at"].as_f64().context("'at' (seconds) required")?;
            crate::document::move_clip_to_lane(p, id, lane, at)?;
            serde_json::json!({"ok": true})
        }
        // Detect + splice out silent stretches of the clip's own media
        // (#46). threshold_db/min_duration optional (default -40.0 dBFS /
        // 0.5s).
        #[cfg(feature = "preview")]
        "remove_silence" => {
            let threshold_db = req["threshold_db"].as_f64().unwrap_or(-40.0);
            let min_duration = req["min_duration"].as_f64().unwrap_or(0.5);
            let clip = crate::document::find_clip(p, id).context("no such clip")?;
            let src = match &clip.element {
                crate::document::Element::Video { src, .. }
                | crate::document::Element::Audio { src, .. } => src.clone(),
                _ => anyhow::bail!("clip {id:?} has no media"),
            };
            let uri = crate::media::resolve(&src, base_dir).context("resolving media path")?;
            let ranges = crate::silence::detect_silence_in_uri(&uri, threshold_db, min_duration)?;
            let removed = crate::document::remove_silence(p, id, &ranges)?;
            serde_json::json!({"ok": true, "removed": removed})
        }
        other => anyhow::bail!(
            "unknown op {other:?} (split, ripple_delete, detach_audio, move_to_lane, remove_silence)"
        ),
    })
}

/// Serve the agent API for `path` on 127.0.0.1:`port`, blocking forever.
/// Spawn on a thread to run alongside a UI.
pub fn serve_file_api(path: PathBuf, port: u16) -> Result<()> {
    let server = Server::http(("127.0.0.1", port))
        .map_err(|e| anyhow::anyhow!("binding 127.0.0.1:{port}: {e}"))?;
    let token = generate_token()?;
    let token_file = write_token_file(&path, &token)?;
    println!(
        "agent API on http://127.0.0.1:{port} (project: {}; token in {})",
        path.display(),
        token_file.display()
    );
    let base_dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let store = FileStore { path };

    serve_api(&server, &store, &token, |store, method, url, body| {
        if (method, url) != (&Method::Post, "/op") {
            return None;
        }
        let result = store.load().and_then(|mut p| {
            let req: serde_json::Value = serde_json::from_str(body)?;
            let result = apply_op(&mut p, &req, &base_dir)?;
            p.validate()?;
            let op = req["op"].as_str().unwrap_or_default();
            let id = req["id"].as_str().unwrap_or_default();
            store.save(&p, &format!("{op} {id} (agent)"))?;
            Ok(result)
        });
        Some(match result {
            Ok(v) => json_response(200, v.to_string()),
            Err(e) => error_response(400, &e),
        })
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::{Clip, Element, Meta, Project, Scene};
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn test_project() -> Project {
        Project {
            meta: Meta { title: "api-test".into(), width: 320, height: 180, fps: 25 },
            library: Vec::new(),
            defs: Default::default(),
            scenes: vec![Scene {
                id: "s1".into(),
                name: String::new(),
                duration: 2.0,
                transition: None,
                layers: vec![Clip {
                    id: "c1".into(),
                    start: 0.0,
                    duration: 2.0,
                    element: Element::Test {},
                    transform: Default::default(),
                    animations: Vec::new(),
                    effects: Vec::new(),
                }],
            }],
            overlays: Vec::new(),
            scene_lanes: Vec::new(),
        }
    }

    /// Spawn the file-backed server against a fresh temp project file on
    /// a dedicated port (one per test to avoid cross-test collisions --
    /// each test keeps its server thread running for the process
    /// lifetime, harmless since the whole binary exits once `cargo test`
    /// finishes) and wait until it's actually accepting connections
    /// before returning.
    fn spawn_server(port: u16) -> PathBuf {
        let path = fresh_project_file(port);
        let server_path = path.clone();
        std::thread::spawn(move || {
            let _ = serve_file_api(server_path, port);
        });
        wait_for(port);
        path
    }

    /// As `spawn_server`, for the store the headless `serve` bin uses,
    /// with only the shared routes on top.
    fn spawn_memory_server(port: u16) -> PathBuf {
        let path = fresh_project_file(port);
        let store = MemoryStore::new(test_project(), path.clone());
        let server = Server::http(("127.0.0.1", port)).expect("bind");
        let token = generate_token().unwrap();
        write_token_file(&path, &token).unwrap();
        std::thread::spawn(move || serve_api(&server, &store, &token, |_, _, _, _| None));
        wait_for(port);
        path
    }

    fn fresh_project_file(port: u16) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dualcut-api-test-{port}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("project.json");
        std::fs::write(&path, test_project().to_json()).unwrap();
        path
    }

    fn wait_for(port: u16) {
        for _ in 0..50 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Minimal hand-rolled HTTP/1.1 client -- no test-only dependency
    /// needed for requests this simple. Returns (status, body).
    fn http(port: u16, method: &str, path: &str, body: &str) -> (u16, String) {
        let headers = format!("Host: 127.0.0.1\r\nAuthorization: Bearer {}\r\n", token_for(port));
        http_with_headers(port, method, path, &headers, body)
    }

    /// The token the server on `port` wrote for its owner.
    fn token_for(port: u16) -> String {
        let file = std::env::temp_dir()
            .join(format!("dualcut-api-test-{port}/.dualcut-cache/{TOKEN_FILE}"));
        for _ in 0..50 {
            if let Ok(t) = std::fs::read_to_string(&file) {
                return t;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("no token file at {}", file.display());
    }

    /// As `http`, with the caller's own header lines (each ending `\r\n`)
    /// in place of the default `Host`.
    fn http_with_headers(
        port: u16,
        method: &str,
        path: &str,
        headers: &str,
        body: &str,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let request = format!(
            "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let (head, rest) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (status, rest.to_string())
    }

    #[test]
    fn caller_without_the_token_is_refused_and_cannot_replace_the_project() {
        for (port, memory) in [(18491, false), (18492, true)] {
            let path = if memory { spawn_memory_server(port) } else { spawn_server(port) };
            let before = std::fs::read_to_string(&path).unwrap();
            let mut edited = test_project();
            edited.meta.title = "hijacked".into();
            let token = token_for(port);
            let bad = format!("Host: 127.0.0.1\r\nAuthorization: Bearer {}x\r\n", token);
            for headers in [
                "Host: 127.0.0.1\r\n",
                bad.as_str(),
                "Host: 127.0.0.1\r\nAuthorization: Basic abc\r\n",
            ] {
                let (status, body) =
                    http_with_headers(port, "POST", "/project", headers, &edited.to_json());
                assert_eq!(status, 401, "{body}");
                let (status, body) = http_with_headers(port, "GET", "/project", headers, "");
                assert_eq!(status, 401);
                assert!(!body.contains("api-test"), "leaked project: {body}");
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
            let (status, _) = http(port, "GET", "/status", "");
            assert_eq!(status, 200);
        }
    }

    #[cfg(unix)]
    #[test]
    fn token_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join("dualcut-api-token-mode");
        std::fs::create_dir_all(&dir).unwrap();
        let file = write_token_file(&dir.join("p.json"), "abc").unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(generate_token().unwrap().len(), 64);
    }

    #[test]
    fn authorization_refusal_wants_an_exact_bearer_token() {
        assert!(authorization_refusal(Some("Bearer t0k"), "t0k").is_none());
        assert!(authorization_refusal(Some("Bearer t0"), "t0k").is_some());
        assert!(authorization_refusal(Some("t0k"), "t0k").is_some());
        assert!(authorization_refusal(None, "t0k").is_some());
    }

    #[test]
    fn status_reports_project_metadata() {
        let port = 18391;
        spawn_server(port);
        let (status, body) = http(port, "GET", "/status", "");
        assert_eq!(status, 200);
        assert!(body.contains(r#""engine":"dualcut""#));
        assert!(body.contains(r#""project":"api-test""#));
        assert!(body.contains(r#""scenes":1"#));
    }

    #[test]
    fn get_project_returns_the_file_contents_as_json() {
        let port = 18392;
        let path = spawn_server(port);
        let (status, body) = http(port, "GET", "/project", "");
        assert_eq!(status, 200);
        let on_disk = std::fs::read_to_string(&path).unwrap();
        let returned = Project::from_json(&body).expect("valid project json");
        let expected = Project::from_json(&on_disk).unwrap();
        assert_eq!(returned.meta.title, expected.meta.title);
    }

    #[test]
    fn post_project_replaces_the_file_and_leaves_an_agent_marker() {
        let port = 18393;
        let path = spawn_server(port);
        let mut edited = test_project();
        edited.meta.title = "renamed".into();
        let (status, _) = http(port, "POST", "/project", &edited.to_json());
        assert_eq!(status, 200);
        let on_disk = Project::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk.meta.title, "renamed");
        let marker = path.parent().unwrap().join(".dualcut-cache").join("agent-edit.json");
        assert!(marker.exists(), "expected an agent-edit marker after a write");
    }

    #[test]
    fn post_project_with_invalid_json_returns_400_and_leaves_file_untouched() {
        let port = 18394;
        let path = spawn_server(port);
        let before = std::fs::read_to_string(&path).unwrap();
        let (status, body) = http(port, "POST", "/project", "{not valid json");
        assert_eq!(status, 400);
        assert!(body.contains("error"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn op_split_mutates_the_project_and_returns_a_new_id() {
        let port = 18395;
        let path = spawn_server(port);
        let (status, body) = http(port, "POST", "/op", r#"{"op":"split","id":"c1","at":1.0}"#);
        assert_eq!(status, 200, "response body: {body}");
        assert!(body.contains(r#""ok":true"#));
        assert!(body.contains("new_id"));
        let on_disk = Project::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk.scenes[0].layers.len(), 2, "split should produce two clips");
    }

    #[test]
    fn op_unknown_returns_400_with_a_helpful_message() {
        let port = 18396;
        spawn_server(port);
        let (status, body) = http(port, "POST", "/op", r#"{"op":"not-a-real-op","id":"c1"}"#);
        assert_eq!(status, 400);
        assert!(body.contains("unknown op"));
    }

    #[test]
    fn op_missing_clip_id_returns_400_not_500() {
        let port = 18397;
        spawn_server(port);
        let (status, _) =
            http(port, "POST", "/op", r#"{"op":"ripple_delete","id":"does-not-exist"}"#);
        assert_eq!(status, 400);
    }

    #[test]
    fn unknown_route_returns_404() {
        let port = 18398;
        spawn_server(port);
        let (status, body) = http(port, "GET", "/nope", "");
        assert_eq!(status, 404);
        assert!(body.contains("not found"));
    }

    /// What a web page can send without a preflight: a POST with a text
    /// body. The browser adds `Origin`; the write must not land.
    #[test]
    fn post_from_a_web_page_is_refused_and_leaves_file_untouched() {
        let port = 18399;
        let path = spawn_server(port);
        let before = std::fs::read_to_string(&path).unwrap();
        let mut edited = test_project();
        edited.meta.title = "from-a-web-page".into();
        let headers = format!(
            "Host: 127.0.0.1:{port}\r\nOrigin: https://example.com\r\nContent-Type: text/plain\r\n"
        );
        let (status, body) =
            http_with_headers(port, "POST", "/project", &headers, &edited.to_json());
        assert_eq!(status, 403, "response body: {body}");
        assert!(body.contains("error"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let marker = path.parent().unwrap().join(".dualcut-cache").join("agent-edit.json");
        assert!(!marker.exists(), "a refused request must not count as an agent edit");
    }

    /// A page whose hostname was re-pointed at 127.0.0.1 is same-origin
    /// with the API as far as its browser can tell, so it sends no
    /// `Origin` on a GET -- but its `Host` still names the page's domain.
    #[test]
    fn get_under_a_foreign_hostname_is_refused() {
        let port = 18400;
        spawn_server(port);
        let headers = format!("Host: rebound.example.com:{port}\r\n");
        let (status, body) = http_with_headers(port, "GET", "/project", &headers, "");
        assert_eq!(status, 403, "response body: {body}");
        assert!(!body.contains("api-test"), "the project must not be disclosed: {body}");
    }

    /// The contract both servers share, run against the in-memory store.
    #[test]
    fn memory_store_answers_the_shared_routes() {
        let port = 18401;
        let path = spawn_memory_server(port);

        let (status, body) = http(port, "GET", "/status", "");
        assert_eq!(status, 200, "response body: {body}");
        assert!(body.contains(r#""project":"api-test""#));

        let before = std::fs::read_to_string(&path).unwrap();
        let (status, body) = http(port, "POST", "/project", "{not valid json");
        assert_eq!(status, 400);
        assert!(body.contains("error"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

        let mut edited = test_project();
        edited.meta.title = "renamed".into();
        let (status, _) = http(port, "POST", "/project", &edited.to_json());
        assert_eq!(status, 200);
        let on_disk = Project::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk.meta.title, "renamed");
        let (_, body) = http(port, "GET", "/project", "");
        assert_eq!(Project::from_json(&body).unwrap().meta.title, "renamed");

        let (status, body) = http(port, "GET", "/nope", "");
        assert_eq!(status, 404);
        assert!(body.contains("not found"));

        let headers = format!("Host: 127.0.0.1:{port}\r\nOrigin: https://example.com\r\n");
        let (status, _) =
            http_with_headers(port, "POST", "/project", &headers, &test_project().to_json());
        assert_eq!(status, 403);
        let on_disk = Project::from_json(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk.meta.title, "renamed");
    }

    /// A save that fails (here: the project's directory is gone) answers
    /// `500` with the envelope, keeps the held project, and the server
    /// keeps answering. The headless `serve` bin used to exit instead.
    #[test]
    fn memory_store_failed_save_returns_500_and_keeps_serving() {
        let port = 18402;
        let path = spawn_memory_server(port);
        // Removing the directory also removes the token file, so read it first.
        let headers =
            format!("Host: 127.0.0.1\r\nAuthorization: Bearer {}\r\n", token_for(port));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();

        let mut edited = test_project();
        edited.meta.title = "unsaved".into();
        let (status, body) =
            http_with_headers(port, "POST", "/project", &headers, &edited.to_json());
        assert_eq!(status, 500, "response body: {body}");
        assert!(body.contains(r#""error":"#));

        let (status, body) = http_with_headers(port, "GET", "/status", &headers, "");
        assert_eq!(status, 200, "server should keep answering: {body}");
        assert!(body.contains(r#""project":"api-test""#), "held project must not change: {body}");
    }

    #[test]
    fn apply_op_runs_without_a_socket() {
        let mut p = test_project();
        let req = serde_json::json!({"op": "split", "id": "c1", "at": 1.0});
        let result = apply_op(&mut p, &req, Path::new(".")).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(p.scenes[0].layers.len(), 2);
        let err = apply_op(&mut p, &serde_json::json!({"op": "nope"}), Path::new(".")).unwrap_err();
        assert!(err.to_string().contains("unknown op"));
    }

    #[test]
    fn cross_site_refusal_allows_local_clients_only() {
        for host in [
            None,
            Some("localhost"),
            Some("LocalHost:7357"),
            Some("127.0.0.1"),
            Some("127.0.0.1:7357"),
            Some("[::1]:7357"),
            Some("10.0.2.2:7357"),
        ] {
            assert_eq!(cross_site_refusal(host, None), None, "host {host:?} should be served");
        }
        for host in [
            "",
            "example.com",
            "example.com:7357",
            "localhost.example.com:7357",
            "127.0.0.1.example.com",
            "[::1",
            "[example.com]:7357",
        ] {
            assert!(
                cross_site_refusal(Some(host), None).is_some(),
                "host {host:?} should be refused"
            );
        }
        for origin in ["https://example.com", "http://localhost:3000", "null"] {
            assert!(
                cross_site_refusal(Some("127.0.0.1:7357"), Some(origin)).is_some(),
                "origin {origin:?} should be refused"
            );
        }
    }
}
