// freepi-proxy: OpenAI-compatible endpoint over free-pi's free models.
//
// Talks directly to https://api.freepi.ai/v1 (OpenAI-compatible wire format) using
// the sign-in token from ~/.free-pi/agent/credentials.json - no node subprocess.
//
//   GET  /v1/models              -> all models from the live catalog (free flag on each)
//   POST /v1/chat/completions    -> forwarded to the backend (stream or not)
//
// Env:
//   PORT               default 8088
//   HOST               default 0.0.0.0 (LAN); set 127.0.0.1 for loopback only
//   OPENAI_COMPAT_KEY  optional; if set, clients must send `Authorization: Bearer <key>`
//   MAX_CONCURRENT     default 3 - free-pi allows 4 concurrent sessions per account,
//                      leave one slot for your own CLI session.
//
// Stateless by design: each request forwards the client's full messages[]. Send an
// `X-Conversation-Id` header to give the backend a stable session id for a thread
// (it maps to the backend's x-session-id, which the 4-slot limit is keyed on).

use axum::extract::State;
use axum::http::{header::AUTHORIZATION, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{Stream, TryStreamExt};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::sync::Semaphore;

const BACKEND: &str = "https://api.freepi.ai";
const CLIENT_VERSION: &str = "0.6.30";
const FALLBACK_MODEL: &str = "glm-5.3-flash";

#[derive(Clone)]
struct AppState {
    http: reqwest::Client,
    catalog: Arc<Vec<ModelInfo>>,
    sem: Arc<Semaphore>,
    key: Option<Arc<String>>,
    // The backend counts distinct recent x-session-ids against the per-account
    // 4-session limit, AND allows only one in-flight request per session id.
    // So: a small rotating pool - concurrent requests land on different ids
    // (no per-session 429) while total ids stay under the slot limit.
    session_pool: Arc<Vec<String>>,
    pool_idx: Arc<std::sync::atomic::AtomicUsize>,
    log_path: Arc<PathBuf>,
}

/// Append a timestamped line to the log file and stdout.
fn log_line(state: &AppState, msg: &str) {
    let ts = humantime::format_rfc3339_seconds(std::time::SystemTime::now());
    let line = format!("[{ts}] {msg}");
    println!("{line}");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&*state.log_path) {
        use std::io::Write;
        let _ = writeln!(f, "{line}");
    }
}

fn snippet(bytes: &[u8], max: usize) -> String {
    let s = String::from_utf8_lossy(&bytes[..bytes.len().min(max)]);
    s.replace('\n', " \\n ")
}

// ---------------------------------------------------------------- token
/// Read the free-pi sign-in JWT from ~/.free-pi/agent/credentials.json ({token, issuer}).
/// Re-read on every request so a CLI-side re-login is picked up without a restart.
fn read_jwt() -> Option<String> {
    let path = dirs_home()?.join(".free-pi/agent/credentials.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    v.get("token")?.as_str().map(|s| s.to_string())
}

fn dirs_home() -> Option<std::path::PathBuf> {
    // Linux/macOS set HOME; native Windows sets USERPROFILE (Git Bash sets both)
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(std::path::PathBuf::from)
}

// ---------------------------------------------------------------- catalog
/// All models from the backend's public /client-version endpoint, keeping the
/// free flag so the default model can still prefer a free one.
#[derive(Clone)]
struct ModelInfo {
    id: String,
    free: bool,
}

async fn fetch_models(http: &reqwest::Client) -> Vec<ModelInfo> {
    match http.get(format!("{BACKEND}/client-version")).send().await {
        Ok(res) if res.status().is_success() => match res.json::<Value>().await {
            Ok(v) => {
                let models: Vec<ModelInfo> = v["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| {
                                let id = m["id"].as_str()?.to_string();
                                Some(ModelInfo { id, free: m["free"] == json!(true) })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !models.is_empty() {
                    return models;
                }
            }
            Err(e) => eprintln!("[warn] catalog parse failed: {e}"),
        },
        Ok(res) => eprintln!("[warn] catalog fetch status {}", res.status()),
        Err(e) => eprintln!("[warn] catalog fetch failed: {e}"),
    }
    eprintln!("[warn] falling back to {FALLBACK_MODEL} only");
    vec![ModelInfo { id: FALLBACK_MODEL.to_string(), free: true }]
}

// ---------------------------------------------------------------- handlers
fn auth_ok(state: &AppState, headers: &HeaderMap) -> bool {
    match &state.key {
        None => true,
        Some(expected) => headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == format!("Bearer {expected}")),
    }
}

async fn models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    log_line(&state, "GET /v1/models");
    if !auth_ok(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "bad bearer token"}}))).into_response();
    }
    Json(json!({
        "object": "list",
        "data": state.catalog.iter().map(|m| json!({
            "id": m.id, "object": "model", "owned_by": "free-pi", "free": m.free
        })).collect::<Vec<_>>()
    })).into_response()
}

async fn chat(State(state): State<AppState>, headers: HeaderMap, body: Json<Value>) -> Response {
    if !auth_ok(&state, &headers) {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"message": "bad bearer token"}}))).into_response();
    }

    let Some(token) = read_jwt() else {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": {"message":
            "no free-pi token in ~/.free-pi/agent/credentials.json - run free-pi-cli once to sign in"}}))).into_response();
    };

    let messages = body.0.get("messages").cloned().unwrap_or(Value::Null);
    if !messages.is_array() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": {"message": "messages[] required"}}))).into_response();
    }

    // log every request BEFORE validation, so client misconfigurations show up too
    let stream = body.0.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let msg_count = body.0.get("messages").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0);
    let tool_count = body.0.get("tools").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0);
    log_line(&state, &format!(
        "POST /v1/chat/completions model={} stream={stream} msgs={msg_count} tools={tool_count}",
        body.0.get("model").and_then(|m| m.as_str()).unwrap_or("(default)")
    ));

    // model: accept bare id or "<any-provider>/<id>" (opencode sends provider-prefixed ids)
    let requested = body.0.get("model").and_then(|m| m.as_str()).unwrap_or("");
    let wanted = requested.rsplit('/').next().unwrap_or("").to_string();
    // default = first free model (fall back to the first model in the catalog)
    let wanted = if wanted.is_empty() {
        state.catalog.iter().find(|m| m.free)
            .or_else(|| state.catalog.first())
            .map(|m| m.id.clone())
            .unwrap_or_default()
    } else { wanted };
    if !state.catalog.iter().any(|m| m.id == wanted) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": {"message":
            format!("unknown model '{}'. Available models: {}", requested,
                state.catalog.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(", "))}})))
        .into_response();
    }

    // stable backend session per conversation thread; rotate a small pool otherwise
    let session_id = headers
        .get("x-conversation-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| {
            let i = state.pool_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            state.session_pool[i % state.session_pool.len()].clone()
        });

    // stay under the backend's 4-sessions-per-account limit
    let _permit = match state.sem.try_acquire() {
        Ok(p) => p,
        Err(_) => return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": {"message":
            format!("proxy busy: max {} concurrent backend call(s)", state.sem.available_permits() + 1)}})))
        .into_response(),
    };

    // forward the client body as-is (tools, tool_choice, temperature, ...);
    // only override the model with the resolved id. The backend converts the
    // models' native DSML tool-call markup into proper OpenAI tool_calls when
    // `tools` is present.
    // Strip image parts from message content: free-pi rejects image input on this
    // account ("image input is not available"), so replace them with a placeholder
    // instead of letting the request fail. Pure-text clients are unaffected.
    let mut payload = body.0.clone();
    let mut dropped_images = 0usize;
    if let Some(msgs) = payload["messages"].as_array_mut() {
        for msg in msgs.iter_mut() {
            let Some(parts) = msg.get("content").and_then(|c| c.as_array()).cloned() else { continue };
            if parts.iter().any(|p| p["type"] == json!("image_url") || p["type"] == json!("image")) {
                dropped_images += parts.iter()
                    .filter(|p| p["type"] == json!("image_url") || p["type"] == json!("image")).count();
                let kept: Vec<Value> = parts.iter().filter(|p| {
                    p["type"] != json!("image_url") && p["type"] != json!("image")
                }).cloned().collect();
                let mut new_parts = kept;
                if new_parts.is_empty() || new_parts.iter().all(|p| p["type"] != json!("text")) {
                    new_parts.push(json!({"type": "text", "text":
                        "[image removed: this backend does not support image input]"}));
                }
                msg["content"] = Value::Array(new_parts);
            }
        }
    }
    if dropped_images > 0 {
        log_line(&state, &format!("stripped {dropped_images} image part(s) from request (image input not supported)"));
    }
    payload["model"] = json!(wanted);

    let res = state
        .http
        .post(format!("{BACKEND}/v1/chat/completions"))
        .bearer_auth(&token)
        .header("x-client-version", CLIENT_VERSION)
        .header("x-session-id", &session_id)
        .json(&payload)
        .send()
        .await;

    match res {
        Err(e) => {
            log_line(&state, &format!("upstream ERROR: {e}"));
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": {"message": format!("backend request failed: {e}")}})),
            ).into_response()
        }
        Ok(up) => {
            let status = StatusCode::from_u16(up.status().as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            if stream {
                // pass the backend's SSE stream straight through, logging its first bytes
                let byte_stream = up.bytes_stream().map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::Other, e)
                });
                let tee = LogStream {
                    inner: byte_stream,
                    buf: Vec::new(),
                    total: 0,
                    state: state.clone(),
                    label: format!("stream {status} model={wanted} session={session_id}"),
                };
                Response::builder()
                    .status(status)
                    .header("content-type", "text/event-stream")
                    .header("cache-control", "no-cache")
                    .body(axum::body::Body::from_stream(tee))
                    .unwrap()
            } else {
                let ct = up
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/json")
                    .to_string();
                let bytes = up.bytes().await.unwrap_or_default();
                if status.is_success() {
                    let reply = serde_json::from_slice::<Value>(&bytes)
                        .ok()
                        .and_then(|v| v["choices"][0]["message"]["content"].as_str().map(|s| s.to_string()))
                        .unwrap_or_default();
                    log_line(&state, &format!(
                        "reply {status} model={wanted} session={session_id}: {}",
                        snippet(reply.as_bytes(), 300)
                    ));
                } else {
                    log_line(&state, &format!(
                        "upstream {status} model={wanted} session={session_id}: {}",
                        snippet(&bytes, 400)
                    ));
                }
                Response::builder()
                    .status(status)
                    .header("content-type", ct)
                    .body(axum::body::Body::from(bytes))
                    .unwrap()
            }
        }
    }
}

/// Stream wrapper: passes bytes through untouched, logs the first 1 KiB and
/// the total size when the upstream stream ends.
struct LogStream<S> {
    inner: S,
    buf: Vec<u8>,
    total: usize,
    state: AppState,
    label: String,
}

impl<S> Stream for LogStream<S>
where
    S: Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Unpin,
{
    type Item = Result<axum::body::Bytes, std::io::Error>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                self.total += chunk.len();
                if self.buf.len() < 1024 {
                    let take = (1024 - self.buf.len()).min(chunk.len());
                    self.buf.extend_from_slice(&chunk[..take]);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(e))) => {
                log_line(&self.state, &format!("{}: stream ERROR: {e}", self.label));
                Poll::Ready(Some(Err(e)))
            }
            Poll::Ready(None) => {
                log_line(&self.state, &format!(
                    "{}: done total={}B first-bytes: {}",
                    self.label, self.total, snippet(&self.buf, 300)
                ));
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

// ---------------------------------------------------------------- main
#[tokio::main]
async fn main() {
    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8789);
    let max_conc: usize = std::env::var("MAX_CONCURRENT").ok().and_then(|p| p.parse().ok()).unwrap_or(3);
    let log_path = std::env::var("FREEPI_PROXY_LOG").map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("freepi-proxy.log"));

    if read_jwt().is_none() {
        eprintln!("No free-pi token in ~/.free-pi/agent/credentials.json - run free-pi-cli once to sign in.");
        std::process::exit(1);
    }

    let http = reqwest::Client::new();
    let catalog = fetch_models(&http).await;
    let free_count = catalog.iter().filter(|m| m.free).count();
    println!("[catalog] {} model(s), {} free: {}", catalog.len(), free_count,
        catalog.iter().map(|m| if m.free { m.id.clone() } else { format!("{} (premium)", m.id) })
            .collect::<Vec<_>>().join(", "));

    let state = AppState {
        http,
        catalog: Arc::new(catalog),
        sem: Arc::new(Semaphore::new(max_conc)),
        key: std::env::var("OPENAI_COMPAT_KEY").ok().map(Arc::from),
        session_pool: Arc::new((0..3).map(|_| uuid::Uuid::new_v4().to_string()).collect()),
        pool_idx: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        log_path: Arc::new(log_path.clone()),
    };
    println!("[log] writing to {}", log_path.display());

    let app = Router::new()
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await.unwrap();
    let lan = if host == "0.0.0.0" {
        local_ip_hint()
    } else {
        None
    };
    let mut urls = format!("http://127.0.0.1:{port}/v1");
    if let Some(ip) = lan {
        urls = format!("{urls} and http://{ip}:{port}/v1");
    }
    println!(
        "freepi-proxy: free-pi on {urls} (auth {})",
        if state.key.is_some() { "on" } else { "OFF" }
    );
    if host != "127.0.0.1" && state.key.is_none() {
        eprintln!("[warn] listening on the LAN with NO auth - anyone on this network can spend your free-pi allowance.");
        eprintln!("       set OPENAI_COMPAT_KEY=<secret> and have clients send: Authorization: Bearer <secret>");
    }
    axum::serve(listener, app).await.unwrap();
}

/// First site-local IPv4 address, for the startup banner (best effort).
fn local_ip_hint() -> Option<String> {
    // cheap trick: a UDP "connect" picks a route without sending packets
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.168.0.1:1").ok()?;
    s.local_addr().ok().map(|a| a.ip().to_string())
}
