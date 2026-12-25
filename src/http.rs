use crate::agent::{AgentManager, AnalyzeRequest};
use crate::dir_summary::DirSummaryManager;
use crate::index::IndexManager;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, FromRef, Path as AxumPath, State};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;
use tokio::fs::File;
use tokio_util::io::ReaderStream;

const INDEX_HTML: &str = include_str!("../assets/index.html");
const VIEW_HTML: &str = include_str!("../assets/view.html");
const APP_CSS: &str = include_str!("../assets/app.css");
const APP_JS: &str = include_str!("../assets/app.js");
const ASSISTANT_CSS: &str = include_str!("../assets/assistant.css");
const ASSISTANT_JS: &str = include_str!("../assets/assistant.js");
const MARKED_JS: &str = include_str!("../assets/vendor/marked.min.js");
const PURIFY_JS: &str = include_str!("../assets/vendor/purify.min.js");

#[derive(Clone)]
pub struct AppState {
    pub index: Arc<IndexManager>,
    pub summaries: Arc<DirSummaryManager>,
    pub agent: Arc<AgentManager>,
}

impl FromRef<AppState> for Arc<IndexManager> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.index)
    }
}

impl FromRef<AppState> for Arc<DirSummaryManager> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.summaries)
    }
}

impl FromRef<AppState> for Arc<AgentManager> {
    fn from_ref(state: &AppState) -> Self {
        Arc::clone(&state.agent)
    }
}

struct PrecompressedAsset {
    raw: Bytes,
    gzip: Bytes,
    etag: String,
    content_type: &'static str,
    cache_control: &'static str,
}

impl PrecompressedAsset {
    fn build(raw_str: &'static str, content_type: &'static str, cache_control: &'static str) -> Self {
        let raw_bytes = raw_str.as_bytes();
        let mut hash: u64 = 0xcbf29ce484222325;
        for &b in raw_bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        let mut gz = GzEncoder::new(Vec::with_capacity(raw_bytes.len() / 3), Compression::best());
        let _ = gz.write_all(raw_bytes);
        let gz_bytes = gz.finish().unwrap_or_default();
        Self {
            raw: Bytes::from_static(raw_bytes),
            gzip: Bytes::from(gz_bytes),
            etag: format!("\"a-{hash:016x}\""),
            content_type,
            cache_control,
        }
    }

    fn serve(&self, headers: &HeaderMap) -> Response {
        if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
            if inm == self.etag {
                return (
                    StatusCode::NOT_MODIFIED,
                    [
                        (header::ETAG, self.etag.clone()),
                        (header::VARY, "Accept-Encoding".to_string()),
                    ],
                )
                    .into_response();
            }
        }
        let accepts_gzip = headers
            .get(header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.contains("gzip"))
            .unwrap_or(false);
        if accepts_gzip && !self.gzip.is_empty() {
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, self.content_type.to_string()),
                    (header::CONTENT_ENCODING, "gzip".to_string()),
                    (header::VARY, "Accept-Encoding".to_string()),
                    (header::ETAG, self.etag.clone()),
                    (header::CACHE_CONTROL, self.cache_control.to_string()),
                ],
                self.gzip.clone(),
            )
                .into_response()
        } else {
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, self.content_type.to_string()),
                    (header::VARY, "Accept-Encoding".to_string()),
                    (header::ETAG, self.etag.clone()),
                    (header::CACHE_CONTROL, self.cache_control.to_string()),
                ],
                self.raw.clone(),
            )
                .into_response()
        }
    }
}

static ASSET_HTML: OnceLock<PrecompressedAsset> = OnceLock::new();
static ASSET_VIEW_HTML: OnceLock<PrecompressedAsset> = OnceLock::new();
static ASSET_CSS: OnceLock<PrecompressedAsset> = OnceLock::new();
static ASSET_JS: OnceLock<PrecompressedAsset> = OnceLock::new();
static ASSET_ASSISTANT_CSS: OnceLock<PrecompressedAsset> = OnceLock::new();
static ASSET_ASSISTANT_JS: OnceLock<PrecompressedAsset> = OnceLock::new();
static ASSET_MARKED_JS: OnceLock<PrecompressedAsset> = OnceLock::new();
static ASSET_PURIFY_JS: OnceLock<PrecompressedAsset> = OnceLock::new();

const STATIC_SUFFIXES: &[&str] = &[
    "html", "htm", "css", "js", "mjs", "json", "txt", "md", "markdown", "png", "jpg", "jpeg",
    "gif", "svg", "webp", "ico", "woff", "woff2", "ttf", "otf", "map", "csv",
];

const CHARSET_EXPLICIT_TYPES: &[&str] = &[
    "application/javascript",
    "text/javascript",
    "application/json",
    "application/xml",
    "image/svg+xml",
];

pub fn with_utf8_charset(content_type: &str) -> String {
    if content_type.is_empty() || content_type.to_ascii_lowercase().contains("charset=") {
        return content_type.to_string();
    }
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media_type.starts_with("text/") || CHARSET_EXPLICIT_TYPES.contains(&media_type.as_str()) {
        format!("{content_type}; charset=utf-8")
    } else {
        content_type.to_string()
    }
}

pub fn is_sensitive_segment(seg: &str) -> bool {
    let lower = seg.to_ascii_lowercase();
    lower.starts_with(".viewer")
        || lower == ".git"
        || lower == ".ssh"
        || lower == ".aws"
        || lower == ".gnupg"
        || lower == ".dsh"
        || lower == ".env"
        || lower.starts_with(".env.")
        || lower.ends_with(".env")
        || lower == ".npmrc"
        || lower == ".pypirc"
        || lower == ".netrc"
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower.contains("secret")
        || lower.contains("credential")
        || lower.contains("passwd")
}

pub fn safe_resolve(canonical_root: &Path, raw_rel: &str) -> Option<PathBuf> {
    let trimmed = raw_rel.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
        return None;
    }

    let rel_path = Path::new(trimmed);
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                if let Some(s) = seg.to_str() {
                    if is_sensitive_segment(s) {
                        return None;
                    }
                }
            }
            Component::CurDir => continue,
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    let candidate = std::fs::canonicalize(canonical_root.join(rel_path)).ok()?;
    if !candidate.starts_with(canonical_root) {
        return None;
    }
    // Also verify canonicalized relative components so symlinks cannot bypass sensitive-file blocking.
    if let Ok(canon_rel) = candidate.strip_prefix(canonical_root) {
        for comp in canon_rel.components() {
            if let Component::Normal(seg) = comp {
                if let Some(s) = seg.to_str() {
                    if is_sensitive_segment(s) {
                        return None;
                    }
                }
            }
        }
    }
    Some(candidate)
}

fn check_same_origin(headers: &HeaderMap) -> bool {
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if !matches!(sfs, "same-origin" | "none") {
            return false;
        }
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if origin == "null" {
            return false;
        }
        let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let expected_http = format!("http://{host}");
        let expected_https = format!("https://{host}");
        if origin != expected_http && origin != expected_https {
            return false;
        }
    }
    true
}

fn check_api_mutation_guard(headers: &HeaderMap) -> bool {
    if !check_same_origin(headers) {
        return false;
    }
    // If request comes from a browser (has Origin or Sec-Fetch-Site), require non-simple custom header
    // so neither plain HTML forms nor sandboxed/null-origin iframes can invoke mutating endpoints.
    let is_browser =
        headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site");
    if is_browser {
        return headers
            .get("x-whv-request")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == "1")
            .unwrap_or(false);
    }
    true
}

async fn security_headers_middleware(
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let is_files_route = path.starts_with("/files/");
    let is_view_route = path.starts_with("/view/");
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static(if is_files_route { "SAMEORIGIN" } else { "DENY" }),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    let csp = if is_files_route {
        // Isolate all viewed HTML/SVG reports into an opaque null origin with zero network/API/form access.
        "sandbox allow-scripts; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'"
    } else if is_view_route {
        "default-src 'self'; img-src 'self' data:; frame-src 'self'; base-uri 'none'; frame-ancestors 'none'"
    } else {
        "default-src 'self'; base-uri 'none'; frame-ancestors 'none'"
    };
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(csp),
    );
    resp
}

async fn get_index_html(headers: HeaderMap) -> Response {
    ASSET_HTML
        .get_or_init(|| PrecompressedAsset::build(INDEX_HTML, "text/html; charset=utf-8", "no-cache"))
        .serve(&headers)
}

async fn get_view_html(headers: HeaderMap) -> Response {
    ASSET_VIEW_HTML
        .get_or_init(|| PrecompressedAsset::build(VIEW_HTML, "text/html; charset=utf-8", "no-cache"))
        .serve(&headers)
}

async fn get_app_css(headers: HeaderMap) -> Response {
    ASSET_CSS
        .get_or_init(|| {
            PrecompressedAsset::build(APP_CSS, "text/css; charset=utf-8", "public, max-age=300")
        })
        .serve(&headers)
}

async fn get_app_js(headers: HeaderMap) -> Response {
    ASSET_JS
        .get_or_init(|| {
            PrecompressedAsset::build(
                APP_JS,
                "application/javascript; charset=utf-8",
                "public, max-age=300",
            )
        })
        .serve(&headers)
}

async fn get_assistant_css(headers: HeaderMap) -> Response {
    ASSET_ASSISTANT_CSS
        .get_or_init(|| {
            PrecompressedAsset::build(
                ASSISTANT_CSS,
                "text/css; charset=utf-8",
                "public, max-age=300",
            )
        })
        .serve(&headers)
}

async fn get_assistant_js(headers: HeaderMap) -> Response {
    ASSET_ASSISTANT_JS
        .get_or_init(|| {
            PrecompressedAsset::build(
                ASSISTANT_JS,
                "application/javascript; charset=utf-8",
                "public, max-age=300",
            )
        })
        .serve(&headers)
}

async fn get_marked_js(headers: HeaderMap) -> Response {
    ASSET_MARKED_JS
        .get_or_init(|| {
            PrecompressedAsset::build(
                MARKED_JS,
                "application/javascript; charset=utf-8",
                "public, max-age=86400",
            )
        })
        .serve(&headers)
}

async fn get_purify_js(headers: HeaderMap) -> Response {
    ASSET_PURIFY_JS
        .get_or_init(|| {
            PrecompressedAsset::build(
                PURIFY_JS,
                "application/javascript; charset=utf-8",
                "public, max-age=86400",
            )
        })
        .serve(&headers)
}

async fn get_api_summaries(State(summaries): State<Arc<DirSummaryManager>>) -> Response {
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "configured": summaries.is_configured(),
            "running": summaries.is_running(),
            "summaries": summaries.get_summaries_map(),
        })),
    )
        .into_response()
}

async fn post_api_summaries_refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if !check_api_mutation_guard(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }
    let files = state.index.current_files();
    state.summaries.trigger_background_sync(files, true);
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "ok": true, "running": true })),
    )
        .into_response()
}

async fn post_api_agent_analyze(
    State(agent): State<Arc<AgentManager>>,
    headers: HeaderMap,
    Json(req): Json<AnalyzeRequest>,
) -> Response {
    if !check_api_mutation_guard(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }
    match agent.analyze(req).await {
        Ok(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Err(msg) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ResetAgentRequest {
    #[serde(default)]
    html_path: Option<String>,
}

async fn get_api_agent_history(
    State(agent): State<Arc<AgentManager>>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    let html_path = params.get("html_path").map(String::as_str);
    let view = agent.get_page_history(html_path);
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(view),
    )
        .into_response()
}

async fn post_api_agent_reset(
    State(agent): State<Arc<AgentManager>>,
    headers: HeaderMap,
    Json(req): Json<ResetAgentRequest>,
) -> Response {
    if !check_api_mutation_guard(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }
    agent.reset_page_history(req.html_path.as_deref());
    (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
}

async fn get_api_agent_job(
    State(agent): State<Arc<AgentManager>>,
    AxumPath(job_id): AxumPath<String>,
) -> Response {
    match agent.get_job(&job_id) {
        Some(view) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(view),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "job not found" })),
        )
            .into_response(),
    }
}

async fn get_api_index(
    State(mgr): State<Arc<IndexManager>>,
    headers: HeaderMap,
) -> Response {
    let snap = mgr.load_snapshot();
    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm == snap.etag {
            return (
                StatusCode::NOT_MODIFIED,
                [
                    (header::ETAG, snap.etag.clone()),
                    (header::VARY, "Accept-Encoding".to_string()),
                ],
            )
                .into_response();
        }
    }

    let accepts_gzip = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("gzip"))
        .unwrap_or(false);

    if accepts_gzip && !snap.json_gzip.is_empty() {
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()),
                (header::CONTENT_ENCODING, "gzip".to_string()),
                (header::VARY, "Accept-Encoding".to_string()),
                (header::ETAG, snap.etag.clone()),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
            snap.json_gzip.clone(),
        )
            .into_response()
    } else {
        (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8".to_string()),
                (header::VARY, "Accept-Encoding".to_string()),
                (header::ETAG, snap.etag.clone()),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
            snap.json_raw.clone(),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
struct ConfigPatch {
    collapsed_dirs: Option<Vec<String>>,
    toggle_dir: Option<String>,
    collapsed: Option<bool>,
    max_tree_depth: Option<u8>,
    sort: Option<String>,
}

async fn post_api_config(
    State(mgr): State<Arc<IndexManager>>,
    headers: HeaderMap,
    Json(patch): Json<ConfigPatch>,
) -> Response {
    if !check_api_mutation_guard(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }

    let result = mgr.update_config(|cfg| {
        if let Some(dirs) = patch.collapsed_dirs {
            cfg.collapsed_dirs = dirs;
        }
        if let (Some(dir), Some(is_collapsed)) = (patch.toggle_dir, patch.collapsed) {
            cfg.set_dir_collapsed(&dir, is_collapsed);
        }
        if let Some(depth) = patch.max_tree_depth {
            cfg.max_tree_depth = depth;
        }
        if let Some(sort) = patch.sort {
            cfg.sort = sort;
        }
    });

    match result {
        Ok(cfg) => (StatusCode::OK, Json(cfg)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save config: {e}"),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct IgnorePayload {
    ignore: String,
    #[serde(default)]
    append_rule: Option<String>,
}

async fn post_api_ignore(
    State(mgr): State<Arc<IndexManager>>,
    headers: HeaderMap,
    Json(payload): Json<IgnorePayload>,
) -> Response {
    if !check_api_mutation_guard(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }

    let result = if let Some(rule) = payload.append_rule {
        mgr.append_ignore_rule(&rule)
    } else {
        mgr.update_ignore(&payload.ignore)
            .map(|rem| (rem, payload.ignore))
    };

    match result {
        Ok((remaining, next_text)) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "remaining_files": remaining,
                "rescanning": true,
                "ignore_text": next_text,
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save .viewerignore: {e}"),
        )
            .into_response(),
    }
}

/// Backwards-compatible form POST `/ignore` -> 303 redirect to `/`.
async fn post_ignore_form(
    State(mgr): State<Arc<IndexManager>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if !check_api_mutation_guard(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }

    let mut ignore_text = String::new();
    for pair in body.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "ignore" {
                let plus_decoded = v.replace('+', " ");
                ignore_text = percent_decode_str(&plus_decoded)
                    .decode_utf8_lossy()
                    .into_owned();
                break;
            }
        }
    }

    if let Err(e) = mgr.update_ignore(&ignore_text) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save .viewerignore: {e}"),
        )
            .into_response();
    }

    (StatusCode::SEE_OTHER, [(header::LOCATION, "/")]).into_response()
}

async fn post_api_rescan(
    State(mgr): State<Arc<IndexManager>>,
    headers: HeaderMap,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if !check_api_mutation_guard(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin request rejected").into_response();
    }
    let full = params
        .get("full")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    mgr.request_rescan(full);
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "ok": true, "scanning": true, "full": full })),
    )
        .into_response()
}

async fn get_static_file(
    State(mgr): State<Arc<IndexManager>>,
    method: Method,
    headers: HeaderMap,
    AxumPath(raw_path): AxumPath<String>,
) -> Response {
    let file_path = match safe_resolve(&mgr.root, &raw_path) {
        Some(p) => p,
        None => return (StatusCode::NOT_FOUND, "file not found").into_response(),
    };

    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if !STATIC_SUFFIXES.contains(&ext.as_str()) {
        return (StatusCode::FORBIDDEN, "file type not served").into_response();
    }

    let file = match File::open(&file_path).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "file not found").into_response(),
    };

    let meta = match file.metadata().await {
        Ok(m) if m.is_file() => m,
        _ => return (StatusCode::NOT_FOUND, "file not found").into_response(),
    };

    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let etag = format!("\"f-{}-{mtime_ns}\"", meta.len());

    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm == etag {
            return (
                StatusCode::NOT_MODIFIED,
                [
                    (header::ETAG, etag),
                    (header::CACHE_CONTROL, "no-cache".to_string()),
                ],
            )
                .into_response();
        }
    }

    let guessed = mime_guess::from_path(&file_path)
        .first_or_octet_stream()
        .essence_str()
        .to_string();
    let content_type = with_utf8_charset(&guessed);

    let resp_builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, meta.len().to_string())
        .header(header::ETAG, etag)
        .header(header::CACHE_CONTROL, "no-cache");

    if method == Method::HEAD {
        return resp_builder.body(Body::empty()).unwrap();
    }

    let stream = ReaderStream::with_capacity(file, 64 * 1024);
    resp_builder
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| (StatusCode::INTERNAL_SERVER_ERROR, "stream error").into_response())
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(get_index_html))
        .route("/view/*path", get(get_view_html))
        .route("/assets/app.css", get(get_app_css))
        .route("/assets/app.js", get(get_app_js))
        .route("/assets/assistant.css", get(get_assistant_css))
        .route("/assets/assistant.js", get(get_assistant_js))
        .route("/assets/marked.min.js", get(get_marked_js))
        .route("/assets/purify.min.js", get(get_purify_js))
        .route("/api/index", get(get_api_index))
        .route("/api/config", post(post_api_config))
        .route("/api/ignore", post(post_api_ignore))
        .route("/api/rescan", post(post_api_rescan))
        .route("/api/summaries", get(get_api_summaries))
        .route("/api/summaries/refresh", post(post_api_summaries_refresh))
        .route("/api/agent/analyze", post(post_api_agent_analyze))
        .route("/api/agent/history", get(get_api_agent_history))
        .route("/api/agent/reset", post(post_api_agent_reset))
        .route("/api/agent/job/:id", get(get_api_agent_job))
        .route("/ignore", post(post_ignore_form))
        .route("/files/*path", get(get_static_file).head(get_static_file))
        .layer(DefaultBodyLimit::max(1_000_000))
        .layer(middleware::from_fn(security_headers_middleware))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_utf8_charset() {
        assert_eq!(with_utf8_charset("text/html"), "text/html; charset=utf-8");
        assert_eq!(with_utf8_charset("application/json"), "application/json; charset=utf-8");
        assert_eq!(with_utf8_charset("image/png"), "image/png");
        assert_eq!(
            with_utf8_charset("text/html; charset=utf-8"),
            "text/html; charset=utf-8"
        );
    }

    #[test]
    fn test_safe_resolve_blocks_escape_and_viewer_dotfiles() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("ok.html"), "ok").unwrap();
        std::fs::write(root.join(".viewerignore"), "secret").unwrap();

        assert!(safe_resolve(&root, "../etc/passwd").is_none());
        assert!(safe_resolve(&root, "a/../../etc/passwd").is_none());
        assert!(safe_resolve(&root, ".viewerignore").is_none());
        assert_eq!(safe_resolve(&root, "ok.html"), Some(root.join("ok.html")));
    }

    #[tokio::test]
    async fn test_http_end_to_end_api_security_and_persistence() {
        use axum::http::Request;
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        let root_dir = tempfile::tempdir().unwrap();
        let state_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path();

        std::fs::write(root.join("report.html"), "<title>精度报告</title><h1>report</h1>").unwrap();
        std::fs::create_dir_all(root.join("archive_runs/sub")).unwrap();
        std::fs::write(root.join("archive_runs/sub/a.html"), "a").unwrap();
        std::fs::write(root.join("style.css"), "body{}").unwrap();
        std::fs::write(root.join("icon.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(root.join("secret.bin"), b"secret").unwrap();
        std::fs::write(root.join("data.bin"), b"binary").unwrap();

        let mgr = IndexManager::new(
            root.to_path_buf(),
            state_dir.path().to_path_buf(),
            "127.0.0.1".to_string(),
            8001,
            2,
        );
        mgr.scan_blocking();
        let llm = crate::llm::DeepSeekClient::disabled();
        let summaries = DirSummaryManager::new(
            mgr.root.clone(),
            state_dir.path().to_path_buf(),
            llm.clone(),
        );
        let agent = AgentManager::new(
            mgr.root.clone(),
            state_dir.path().to_path_buf(),
            llm,
            Arc::clone(&summaries),
            None,
            crate::llm::AssistantBackend::Builtin,
        );
        let app = build_router(AppState {
            index: Arc::clone(&mgr),
            summaries,
            agent,
        });

        // Verify /files/* enforces opaque sandbox CSP with connect-src 'none' and form-action 'none'
        let file_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/files/report.html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(file_resp.status(), StatusCode::OK);
        let file_csp = file_resp
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(file_csp.contains("sandbox allow-scripts"));
        assert!(file_csp.contains("connect-src 'none'"));
        assert!(file_csp.contains("form-action 'none'"));
        assert!(!file_csp.contains("allow-same-origin"));

        // Verify browser POST /api/config without X-WHV-Request or with Origin: null is rejected
        let null_origin_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/config")
                    .header("origin", "null")
                    .header("host", "127.0.0.1:8001")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"max_tree_depth":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(null_origin_resp.status(), StatusCode::FORBIDDEN);

        let no_hdr_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/config")
                    .header("origin", "http://127.0.0.1:8001")
                    .header("host", "127.0.0.1:8001")
                    .header("sec-fetch-site", "same-origin")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"max_tree_depth":1}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(no_hdr_resp.status(), StatusCode::FORBIDDEN);

        // 1. GET / returns HTML shell with strict CSP
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("x-frame-options").unwrap(),
            "DENY"
        );
        assert!(resp
            .headers()
            .get("content-security-policy")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("default-src 'self'"));

        // 2. GET /api/index returns gzipped JSON + ETag
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/index")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(header::CONTENT_ENCODING).unwrap(), "gzip");
        let etag = resp.headers().get(header::ETAG).unwrap().to_str().unwrap().to_string();

        // 3. ETag 304 Not Modified
        let resp304 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/index")
                    .header(header::IF_NONE_MATCH, etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp304.status(), StatusCode::NOT_MODIFIED);

        // 4. GET /files/* UTF-8 charset, binary MIME, 403 secret.bin, 404 traversal
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/files/report.html").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(header::CONTENT_TYPE).unwrap(), "text/html; charset=utf-8");
        let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(std::str::from_utf8(&body_bytes).unwrap().contains("精度报告"));

        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/files/icon.png").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(header::CONTENT_TYPE).unwrap(), "image/png");

        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/files/secret.bin").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/files/data.bin").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/files/%2e%2e/report.html").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        // 5. POST /api/config persists collapsed_dirs to disk and rejects cross-origin
        let csrf_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/config")
                    .header("sec-fetch-site", "cross-site")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"max_tree_depth":3}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_resp.status(), StatusCode::FORBIDDEN);

        let cfg_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/config")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"toggle_dir":"docs","collapsed":true,"max_tree_depth":2}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cfg_resp.status(), StatusCode::OK);
        let reloaded = crate::config::load_config(state_dir.path(), root);
        assert!(reloaded.collapsed_dirs.contains(&"docs".to_string()));

        // 6. POST /ignore backwards-compatible form endpoint filters immediately
        let ig_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/ignore")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from("ignore=report.html%0A"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ig_resp.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            std::fs::read_to_string(root.join(".viewerignore")).unwrap(),
            "report.html\n"
        );
        let snap = mgr.load_snapshot();
        assert!(!snap.entries.iter().any(|e| e.rel_path == "report.html"));
    }
}
