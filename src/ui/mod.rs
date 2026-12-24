//! Zero-Dependency Local Web GUI & Control Plane Adapter (`veritas ui`) (L4).
//!
//! Security & Architecture Invariants (4-Bot 10-Round Consensus):
//! - Loopback-only binding (`127.0.0.1` / `::1`; non-loopback rejected Fail-Closed)
//! - DNS Rebinding protection: strict `Host` header whitelist (`403` otherwise)
//! - CSRF 4-layer defense on mutating requests: `Origin`, `Sec-Fetch-Site`,
//!   `Content-Type: application/json`, and CSPRNG per-session `X-Veritas-Token`
//! - Strict CSP (`script-src 'self'`, zero `'unsafe-inline'`, zero external CDNs)
//! - All mutations delegate strictly to L1/L2 domain APIs (zero direct `.veritas/` writes)

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::agent::AgentRegistry;
use crate::approval::{ApprovalDecisionKind, ApprovalStore};
use crate::bootstrap::{CompanyPreset, bootstrap_company};
use crate::briefing::{build_run_briefing, collect_pending_approvals};
use crate::budget::BudgetLedger;
use crate::cancel::CancelToken;
use crate::error::{ValidationError, VeritasError};
use crate::eval::EvalStore;
use crate::orchestrator::{Orchestrator, ResumeOptions};
use crate::prompt_coach::{PromptRefinementInput, analyze_prompt, compile_prompt};
use crate::store::RunStore;
use crate::work_order::WorkOrderStore;

const INDEX_HTML_TEMPLATE: &str = include_str!("static/index.html");
const APP_CSS: &str = include_str!("static/app.css");
const APP_JS: &str = include_str!("static/app.js");

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024; // 1 MiB

#[derive(Debug, Clone)]
pub struct UiConfig {
    pub state_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub allow_embed_origin: Option<String>,
}

#[derive(Clone)]
pub struct UiState {
    pub state_dir: PathBuf,
    pub store: Arc<RunStore>,
    pub orchestrator: Arc<Orchestrator>,
    pub session_token: String,
    pub allowed_port: u16,
    pub allow_embed_origin: Option<String>,
}

impl UiState {
    pub fn new(state_dir: PathBuf, allowed_port: u16, allow_embed_origin: Option<String>) -> Self {
        let store = Arc::new(RunStore::new(state_dir.clone()));
        let orchestrator = Arc::new(Orchestrator::new(
            Arc::new(AgentRegistry::with_defaults()),
            store.clone(),
        ));
        // 256-bit CSPRNG hex token via two v4 UUIDs.
        let session_token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        Self {
            state_dir,
            store,
            orchestrator,
            session_token,
            allowed_port,
            allow_embed_origin,
        }
    }

    fn csp_header(&self) -> String {
        let frame_ancestors = match &self.allow_embed_origin {
            Some(origin) if !origin.trim().is_empty() => format!("'self' {}", origin.trim()),
            _ => "'none'".to_string(),
        };
        format!(
            "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'self'; frame-ancestors {frame_ancestors}"
        )
    }
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub content_type: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    fn with_security_headers(mut self, state: &UiState) -> Self {
        self.headers
            .push(("Content-Security-Policy".into(), state.csp_header()));
        self.headers
            .push(("X-Content-Type-Options".into(), "nosniff".into()));
        self.headers
            .push(("Referrer-Policy".into(), "no-referrer".into()));
        if state.allow_embed_origin.is_none() {
            self.headers.push(("X-Frame-Options".into(), "DENY".into()));
        }
        self.headers
            .push(("Cache-Control".into(), "no-store".into()));
        self
    }

    fn json(status: u16, reason: &'static str, val: &serde_json::Value) -> Self {
        Self {
            status,
            reason,
            content_type: "application/json; charset=utf-8",
            headers: Vec::new(),
            body: serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec()),
        }
    }

    fn error(status: u16, reason: &'static str, msg: impl Into<String>) -> Self {
        Self::json(status, reason, &serde_json::json!({ "error": msg.into() }))
    }

    fn text(status: u16, reason: &'static str, content_type: &'static str, body: String) -> Self {
        Self {
            status,
            reason,
            content_type,
            headers: Vec::new(),
            body: body.into_bytes(),
        }
    }

    fn to_http_bytes(&self) -> Vec<u8> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.status,
            self.reason,
            self.content_type,
            self.body.len()
        );
        for (k, v) in &self.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_allowed_host(host: &str, port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}")
        || h == format!("localhost:{port}")
        || h == format!("[::1]:{port}")
}

fn is_allowed_origin(origin: &str, port: u16) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    o == format!("http://127.0.0.1:{port}")
        || o == format!("http://localhost:{port}")
        || o == format!("http://[::1]:{port}")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Pure in-memory HTTP request dispatcher (supports direct unit & security integration tests).
pub async fn handle_http_request(req: HttpRequest, state: &UiState) -> HttpResponse {
    // 1. DNS Rebinding protection: strict Host header whitelist.
    let Some(host) = req.headers.get("host") else {
        return HttpResponse::error(403, "Forbidden", "missing Host header")
            .with_security_headers(state);
    };
    if !is_allowed_host(host, state.allowed_port) {
        return HttpResponse::error(403, "Forbidden", format!("disallowed Host '{host}'"))
            .with_security_headers(state);
    }

    // Reject Transfer-Encoding (smuggling defense).
    if req.headers.contains_key("transfer-encoding") {
        return HttpResponse::error(400, "Bad Request", "Transfer-Encoding is not supported")
            .with_security_headers(state);
    }

    // 2. Mutating request 4-layer CSRF defense.
    let is_mutating = matches!(req.method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE");
    if is_mutating {
        if let Some(sec_fetch) = req.headers.get("sec-fetch-site")
            && sec_fetch.eq_ignore_ascii_case("cross-site")
        {
            return HttpResponse::error(403, "Forbidden", "cross-site request blocked")
                .with_security_headers(state);
        }
        if let Some(origin) = req.headers.get("origin")
            && !is_allowed_origin(origin, state.allowed_port)
        {
            return HttpResponse::error(403, "Forbidden", format!("disallowed Origin '{origin}'"))
                .with_security_headers(state);
        }
        let ctype = req
            .headers
            .get("content-type")
            .map(String::as_str)
            .unwrap_or("");
        if !ctype.to_ascii_lowercase().starts_with("application/json") {
            return HttpResponse::error(
                415,
                "Unsupported Media Type",
                "Content-Type must be application/json",
            )
            .with_security_headers(state);
        }
        let supplied = req
            .headers
            .get("x-veritas-token")
            .map(String::as_str)
            .unwrap_or("");
        if !constant_time_eq(supplied.as_bytes(), state.session_token.as_bytes()) {
            return HttpResponse::error(401, "Unauthorized", "missing or invalid X-Veritas-Token")
                .with_security_headers(state);
        }
    }

    let path = req.path.split('?').next().unwrap_or(&req.path);
    let resp = dispatch_route(&req.method, path, &req.body, state).await;
    resp.with_security_headers(state)
}

#[derive(Deserialize)]
struct DecideApprovalPayload {
    actor: String,
    decision: ApprovalDecisionKind,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    packet_hash: Option<String>,
}

#[derive(Deserialize)]
struct PromptAnalyzePayload {
    prompt: String,
}

#[derive(Deserialize)]
struct PromptCompilePayload {
    prompt: String,
    #[serde(default)]
    answers: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct BootstrapPayload {
    dir: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    preset: Option<String>,
}

async fn dispatch_route(method: &str, path: &str, body: &[u8], state: &UiState) -> HttpResponse {
    // Static SPA assets (strictly separated, zero inline script/style).
    if method == "GET" {
        match path {
            "/" | "/index.html" => {
                let html = INDEX_HTML_TEMPLATE.replace("{{VERITAS_TOKEN}}", &state.session_token);
                return HttpResponse::text(200, "OK", "text/html; charset=utf-8", html);
            }
            "/app.css" => {
                return HttpResponse::text(
                    200,
                    "OK",
                    "text/css; charset=utf-8",
                    APP_CSS.to_string(),
                );
            }
            "/app.js" => {
                return HttpResponse::text(
                    200,
                    "OK",
                    "application/javascript; charset=utf-8",
                    APP_JS.to_string(),
                );
            }
            "/api/v1/health" => {
                return HttpResponse::json(
                    200,
                    "OK",
                    &serde_json::json!({
                        "status": "ok",
                        "state_dir": state.state_dir.display().to_string(),
                    }),
                );
            }
            "/api/v1/overview" => return handle_overview(state),
            "/api/v1/approvals/pending" => match collect_pending_approvals(&state.store) {
                Ok(items) => {
                    return HttpResponse::json(
                        200,
                        "OK",
                        &serde_json::json!({ "pending_approvals": items }),
                    );
                }
                Err(e) => return map_error(e),
            },
            "/api/v1/runs" => match state.store.list_runs(None, 50) {
                Ok(runs) => {
                    return HttpResponse::json(200, "OK", &serde_json::json!({ "runs": runs }));
                }
                Err(e) => return map_error(VeritasError::Store(e)),
            },
            "/api/v1/work-orders" => match WorkOrderStore::new(&state.state_dir).list() {
                Ok(list) => {
                    return HttpResponse::json(
                        200,
                        "OK",
                        &serde_json::json!({ "work_orders": list }),
                    );
                }
                Err(e) => return map_error(VeritasError::Store(e)),
            },
            _ => {}
        }

        // GET /api/v1/runs/{id}/briefing
        if let Some(rest) = path.strip_prefix("/api/v1/runs/")
            && let Some(run_id_raw) = rest.strip_suffix("/briefing")
        {
            let run_id = percent_decode(run_id_raw);
            return match build_run_briefing(&state.store, &run_id) {
                Ok(b) => {
                    HttpResponse::json(200, "OK", &serde_json::to_value(&b).unwrap_or_default())
                }
                Err(e) => map_error(e),
            };
        }
    }

    if method == "POST" {
        match path {
            "/api/v1/prompt/analyze" => {
                let Ok(p) = serde_json::from_slice::<PromptAnalyzePayload>(body) else {
                    return HttpResponse::error(400, "Bad Request", "invalid JSON payload");
                };
                let analysis = analyze_prompt(&p.prompt);
                return HttpResponse::json(
                    200,
                    "OK",
                    &serde_json::to_value(&analysis).unwrap_or_default(),
                );
            }
            "/api/v1/prompt/compile" => {
                let Ok(p) = serde_json::from_slice::<PromptCompilePayload>(body) else {
                    return HttpResponse::error(400, "Bad Request", "invalid JSON payload");
                };
                let compiled = compile_prompt(&PromptRefinementInput {
                    raw_prompt: p.prompt,
                    answers: p.answers,
                    ..Default::default()
                });
                return HttpResponse::json(
                    200,
                    "OK",
                    &serde_json::to_value(&compiled).unwrap_or_default(),
                );
            }
            "/api/v1/company/bootstrap" => {
                let Ok(p) = serde_json::from_slice::<BootstrapPayload>(body) else {
                    return HttpResponse::error(400, "Bad Request", "invalid JSON payload");
                };
                let preset = match p.preset.as_deref().unwrap_or("ops-team") {
                    "startup" => CompanyPreset::Startup,
                    "engineering" => CompanyPreset::Engineering,
                    _ => CompanyPreset::OpsTeam,
                };
                return match bootstrap_company(
                    PathBuf::from(&p.dir).as_path(),
                    preset,
                    p.name.as_deref(),
                    false,
                ) {
                    Ok(res) => HttpResponse::json(
                        200,
                        "OK",
                        &serde_json::to_value(&res).unwrap_or_default(),
                    ),
                    Err(e) => map_error(e),
                };
            }
            _ => {}
        }

        // POST /api/v1/approvals/{run_id}/{gate_id}/decide
        if let Some(rest) = path.strip_prefix("/api/v1/approvals/")
            && let Some(inner) = rest.strip_suffix("/decide")
            && let Some((run_raw, gate_raw)) = inner.split_once('/')
        {
            let run_id = percent_decode(run_raw);
            let gate_id = percent_decode(gate_raw);
            let Ok(payload) = serde_json::from_slice::<DecideApprovalPayload>(body) else {
                return HttpResponse::error(400, "Bad Request", "invalid approval decision JSON");
            };
            // Server-side CFF enforcement: high-risk / multi-signer approvals require non-empty comment & packet_hash.
            if let Ok(resolved) = state.store.resolve_run_id(&run_id)
                && let Ok(existing) = ApprovalStore::new(&state.state_dir).load(&resolved, &gate_id)
                && payload.decision == ApprovalDecisionKind::Approved
                && (existing.risk_level.as_deref() == Some("high") || existing.required_quorum >= 2)
            {
                if payload
                    .comment
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    return HttpResponse::error(
                        400,
                        "Bad Request",
                        "Tier 2 / High-Risk approval requires a non-empty review comment",
                    );
                }
                if payload
                    .packet_hash
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .len()
                    < 8
                {
                    return HttpResponse::error(
                        400,
                        "Bad Request",
                        "Tier 2 / High-Risk approval requires packet_hash (>= 8 chars)",
                    );
                }
            }
            return match state.orchestrator.decide_approval_with_hash(
                &run_id,
                &gate_id,
                &payload.actor,
                payload.decision,
                payload.comment,
                payload.packet_hash.as_deref(),
            ) {
                Ok(rec) => {
                    HttpResponse::json(200, "OK", &serde_json::to_value(&rec).unwrap_or_default())
                }
                Err(e) => map_error(e),
            };
        }

        // POST /api/v1/runs/{run_id}/resume
        if let Some(rest) = path.strip_prefix("/api/v1/runs/")
            && let Some(run_raw) = rest.strip_suffix("/resume")
        {
            let run_id = percent_decode(run_raw);
            return match state
                .orchestrator
                .resume(&run_id, ResumeOptions::default(), CancelToken::new(), None)
                .await
            {
                Ok(st) => {
                    let _ =
                        WorkOrderStore::new(&state.state_dir).sync_from_run(&st.run_id, st.status);
                    HttpResponse::json(200, "OK", &serde_json::to_value(&st).unwrap_or_default())
                }
                Err(e) => map_error(e),
            };
        }
    }

    HttpResponse::error(404, "Not Found", format!("no route for {method} {path}"))
}

fn handle_overview(state: &UiState) -> HttpResponse {
    let runs = state.store.list_runs(None, 25).unwrap_or_default();
    let total_runs = runs.len();
    let succeeded_runs = runs
        .iter()
        .filter(|r| r.status == crate::model::RunStatus::Succeeded)
        .count();
    let pending_approvals = collect_pending_approvals(&state.store).unwrap_or_default();
    let work_orders = WorkOrderStore::new(&state.state_dir)
        .list()
        .unwrap_or_default();
    let departments = BudgetLedger::new(&state.state_dir)
        .summarize_current_month(chrono::Utc::now())
        .unwrap_or_default();
    let monthly_spend_usd: f64 = departments.values().map(|d| d.monthly_spent_usd).sum();
    let scorecards = EvalStore::new(&state.state_dir)
        .scorecards()
        .unwrap_or_default();

    HttpResponse::json(
        200,
        "OK",
        &serde_json::json!({
            "state_dir": state.state_dir.display().to_string(),
            "total_runs": total_runs,
            "succeeded_runs": succeeded_runs,
            "monthly_spend_usd": monthly_spend_usd,
            "pending_approvals": pending_approvals,
            "recent_runs": runs,
            "work_orders": work_orders,
            "governance": {
                "departments": departments,
                "scorecards": scorecards,
            }
        }),
    )
}

fn map_error(err: VeritasError) -> HttpResponse {
    let msg = err.to_string();
    match &err {
        VeritasError::Validation(ValidationError::InvalidPolicy(m)) => {
            if m.contains("TOCTOU") || m.contains("already") {
                HttpResponse::error(409, "Conflict", msg)
            } else if m.contains("RBAC") || m.contains("SoD") {
                HttpResponse::error(403, "Forbidden", msg)
            } else {
                HttpResponse::error(400, "Bad Request", msg)
            }
        }
        VeritasError::Validation(_) => HttpResponse::error(400, "Bad Request", msg),
        VeritasError::Store(crate::error::StoreError::RunNotFound(_)) => {
            HttpResponse::error(404, "Not Found", msg)
        }
        _ => HttpResponse::error(500, "Internal Server Error", msg),
    }
}

#[derive(Debug, Serialize)]
pub struct UiStartupInfo {
    pub url: String,
    pub host: String,
    pub port: u16,
    pub state_dir: String,
}

/// Validates loopback-only host binding (Fail-Closed against `0.0.0.0` exposure).
pub fn validate_loopback_host(host: &str) -> Result<IpAddr, VeritasError> {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    }
    let ip: IpAddr = trimmed.parse().map_err(|_| {
        VeritasError::Validation(ValidationError::InvalidPolicy(format!(
            "invalid UI host '{host}'; must be a loopback address (127.0.0.1 or ::1)"
        )))
    })?;
    if !ip.is_loopback() {
        return Err(VeritasError::Validation(ValidationError::InvalidPolicy(
            format!("refusing to bind non-loopback host '{host}'; use 127.0.0.1 or ::1"),
        )));
    }
    Ok(ip)
}

/// Starts the local embedded HTTP/1.1 GUI server until Ctrl+C.
pub async fn serve(config: UiConfig, json_handshake: bool) -> Result<(), VeritasError> {
    let ip = validate_loopback_host(&config.host)?;
    let addr = SocketAddr::new(ip, config.port);
    let listener = TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    let port = local_addr.port();

    let state = Arc::new(UiState::new(
        config.state_dir.clone(),
        port,
        config.allow_embed_origin.clone(),
    ));
    let url = format!("http://127.0.0.1:{port}");

    if json_handshake {
        let info = UiStartupInfo {
            url: url.clone(),
            host: local_addr.ip().to_string(),
            port,
            state_dir: config.state_dir.display().to_string(),
        };
        println!("{}", serde_json::to_string(&info).unwrap_or_default());
    } else {
        println!(
            "Veritas Control Plane GUI listening at {url}\nState dir: {}\nPress Ctrl+C to stop.",
            config.state_dir.display()
        );
    }

    loop {
        tokio::select! {
            res = listener.accept() => {
                if let Ok((stream, _)) = res {
                    let st = state.clone();
                    tokio::spawn(async move {
                        let _ = handle_connection(stream, st).await;
                    });
                }
            }
            _ = tokio::signal::ctrl_c() => {
                break;
            }
        }
    }
    Ok(())
}

async fn handle_connection(mut stream: TcpStream, state: Arc<UiState>) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read_res = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk)).await;
        let Ok(Ok(n)) = read_res else {
            return Ok(());
        };
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            let resp =
                HttpResponse::error(431, "Request Header Fields Too Large", "headers > 16KiB")
                    .with_security_headers(&state);
            stream.write_all(&resp.to_http_bytes()).await?;
            return Ok(());
        }
    };

    let header_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        return Ok(());
    };
    let mut parts = req_line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return Ok(());
    };

    let mut headers = HashMap::new();
    for line in lines.take(64) {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if content_len > MAX_BODY_BYTES {
        let resp = HttpResponse::error(413, "Payload Too Large", "body > 1MiB")
            .with_security_headers(&state);
        stream.write_all(&resp.to_http_bytes()).await?;
        return Ok(());
    }

    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_len {
        let read_res = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk)).await;
        let Ok(Ok(n)) = read_res else {
            return Ok(());
        };
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
        if body.len() > MAX_BODY_BYTES {
            let resp = HttpResponse::error(413, "Payload Too Large", "body > 1MiB")
                .with_security_headers(&state);
            stream.write_all(&resp.to_http_bytes()).await?;
            return Ok(());
        }
    }
    body.truncate(content_len);

    let req = HttpRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers,
        body,
    };
    let resp = handle_http_request(req, &state).await;
    stream.write_all(&resp.to_http_bytes()).await?;
    stream.flush().await
}
