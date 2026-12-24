//! Automated Security, CSP, Static DOM XSS Lint, and Control Plane API tests for `veritas ui`.

use std::collections::HashMap;

use veritas::{
    ApprovalRecord, ApprovalStore, HttpRequest, UiState, handle_http_request,
    validate_loopback_host,
};

fn base_headers(port: u16) -> HashMap<String, String> {
    let mut h = HashMap::new();
    h.insert("host".into(), format!("127.0.0.1:{port}"));
    h
}

fn post_headers(port: u16, token: &str) -> HashMap<String, String> {
    let mut h = base_headers(port);
    h.insert("origin".into(), format!("http://127.0.0.1:{port}"));
    h.insert("content-type".into(), "application/json".into());
    h.insert("x-veritas-token".into(), token.to_string());
    h
}

#[test]
fn static_assets_contain_zero_inner_html_and_zero_inline_scripts() {
    let html = include_str!("../src/ui/static/index.html");
    let js = include_str!("../src/ui/static/app.js");

    for forbidden in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
    ] {
        assert!(
            !js.contains(forbidden),
            "app.js must not contain forbidden DOM XSS sink '{forbidden}'"
        );
    }

    assert!(
        !html.contains("<style"),
        "index.html must not contain inline <style>"
    );
    assert!(
        !html.contains("onclick="),
        "index.html must not contain inline onclick="
    );
    assert!(html.contains("<script src=\"/app.js\"></script>"));
    assert!(html.contains("meta name=\"veritas-token\""));
}

#[test]
fn non_loopback_host_is_rejected_fail_closed() {
    assert!(validate_loopback_host("127.0.0.1").is_ok());
    assert!(validate_loopback_host("::1").is_ok());
    assert!(validate_loopback_host("localhost").is_ok());
    assert!(validate_loopback_host("0.0.0.0").is_err());
    assert!(validate_loopback_host("192.168.1.10").is_err());
}

#[tokio::test]
async fn dns_rebinding_csrf_csp_and_tier2_approval_invariants() {
    let tmp = tempfile::tempdir().unwrap();
    let port = 8787u16;
    let state = UiState::new(tmp.path().to_path_buf(), port, None);

    // 1. Strict CSP & security headers on GET /
    let resp = handle_http_request(
        HttpRequest {
            method: "GET".into(),
            path: "/".into(),
            headers: base_headers(port),
            body: Vec::new(),
        },
        &state,
    )
    .await;
    assert_eq!(resp.status, 200);
    let csp = resp
        .headers
        .iter()
        .find(|(k, _)| k == "Content-Security-Policy")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(csp.contains("script-src 'self'"));
    assert!(!csp.contains("unsafe-inline"));
    assert!(!csp.contains("unsafe-eval"));
    assert!(
        resp.headers
            .iter()
            .all(|(k, _)| k != "Access-Control-Allow-Origin"),
        "wildcard CORS must never be emitted"
    );
    let html_body = String::from_utf8(resp.body).unwrap();
    assert!(html_body.contains(&state.session_token));

    // 2. DNS Rebinding: bad Host header -> 403
    let mut bad_host = HashMap::new();
    bad_host.insert("host".into(), "evil.attacker.com:8787".into());
    let r = handle_http_request(
        HttpRequest {
            method: "GET".into(),
            path: "/api/v1/overview".into(),
            headers: bad_host,
            body: Vec::new(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 403);

    // 3. CSRF: bad Origin -> 403; missing token -> 401
    let mut bad_origin = post_headers(port, &state.session_token);
    bad_origin.insert("origin".into(), "https://evil.example".into());
    let r = handle_http_request(
        HttpRequest {
            method: "POST".into(),
            path: "/api/v1/prompt/analyze".into(),
            headers: bad_origin,
            body: br#"{"prompt":"test"}"#.to_vec(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 403);

    let mut no_token = post_headers(port, "");
    no_token.remove("x-veritas-token");
    let r = handle_http_request(
        HttpRequest {
            method: "POST".into(),
            path: "/api/v1/prompt/analyze".into(),
            headers: no_token,
            body: br#"{"prompt":"test"}"#.to_vec(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 401);

    // 4. Valid Prompt Coach API works
    let r = handle_http_request(
        HttpRequest {
            method: "POST".into(),
            path: "/api/v1/prompt/analyze".into(),
            headers: post_headers(port, &state.session_token),
            body: r#"{"prompt":"적당히 알아서 만들어줘"}"#.as_bytes().to_vec(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 200);

    // 5. Tier 2 High-Risk Approval: empty comment -> 400; wrong packet_hash -> 409
    let run_id = "ui-run-tier2";
    // Create minimal RunState + ApprovalRecord
    let mut rec = ApprovalRecord::new(
        run_id,
        "prod_gate",
        Some("tier2-exec-release".into()),
        "Deploy to production".into(),
        vec!["human:exec-board".into()],
        1,
        &serde_json::json!({"target": "production"}),
    );
    rec.risk_level = Some("high".into());
    rec.allowed_approvers = vec!["ceo@veritas.local".into()];
    ApprovalStore::new(tmp.path()).save(&rec).unwrap();
    // Persist minimal valid RunState via RunStore so decide_approval_with_hash loads cleanly
    let run_store = veritas::RunStore::new(tmp.path());
    let mut tasks = std::collections::BTreeMap::new();
    let mut gate_task = veritas::TaskState::new("prod_gate", "approval_gate", false);
    gate_task.status = veritas::TaskStatus::WaitingApproval;
    tasks.insert("prod_gate".to_string(), gate_task);
    let run_state = veritas::RunState {
        run_id: run_id.to_string(),
        workflow_name: "release".to_string(),
        workflow_path: None,
        status: veritas::RunStatus::WaitingApproval,
        started_at: chrono::Utc::now(),
        finished_at: None,
        duration_ms: None,
        concurrency: 1,
        fail_fast: false,
        vars: std::collections::BTreeMap::new(),
        task_order: vec!["prod_gate".to_string()],
        tasks,
    };
    run_store.save_state(&run_state).unwrap();
    std::fs::write(
        tmp.path().join("runs").join(run_id).join("events.jsonl"),
        "",
    )
    .unwrap();

    // Empty comment -> 400
    let r = handle_http_request(
        HttpRequest {
            method: "POST".into(),
            path: format!("/api/v1/approvals/{run_id}/prod_gate/decide"),
            headers: post_headers(port, &state.session_token),
            body: serde_json::to_vec(&serde_json::json!({
                "actor": "ceo@veritas.local",
                "decision": "approved",
                "comment": "   ",
                "packet_hash": &rec.packet_hash[..12]
            }))
            .unwrap(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 400);

    // Wrong packet_hash -> 409 Conflict
    let r = handle_http_request(
        HttpRequest {
            method: "POST".into(),
            path: format!("/api/v1/approvals/{run_id}/prod_gate/decide"),
            headers: post_headers(port, &state.session_token),
            body: serde_json::to_vec(&serde_json::json!({
                "actor": "ceo@veritas.local",
                "decision": "approved",
                "comment": "Reviewed diff",
                "packet_hash": "00000000deadbeef"
            }))
            .unwrap(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 409);

    // Valid Tier 2 approval -> 200 OK
    let r = handle_http_request(
        HttpRequest {
            method: "POST".into(),
            path: format!("/api/v1/approvals/{run_id}/prod_gate/decide"),
            headers: post_headers(port, &state.session_token),
            body: serde_json::to_vec(&serde_json::json!({
                "actor": "ceo@veritas.local",
                "decision": "approved",
                "comment": "Verified production release",
                "packet_hash": &rec.packet_hash[..12]
            }))
            .unwrap(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 200);

    // Replay same approval -> 409 Conflict
    let r = handle_http_request(
        HttpRequest {
            method: "POST".into(),
            path: format!("/api/v1/approvals/{run_id}/prod_gate/decide"),
            headers: post_headers(port, &state.session_token),
            body: serde_json::to_vec(&serde_json::json!({
                "actor": "ceo@veritas.local",
                "decision": "approved",
                "comment": "Replay attempt",
                "packet_hash": &rec.packet_hash[..12]
            }))
            .unwrap(),
        },
        &state,
    )
    .await;
    assert_eq!(r.status, 409);
}
