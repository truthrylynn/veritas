use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use veritas::agent::AgentRegistry;
use veritas::{
    AgentConfig, AgentError, AgentRequest, AgentResponse, AgentRunner, CancelToken, HttpLlmAgent,
    LlmProvider, Orchestrator, OutputMode, RunOptions, RunStatus, RunStore, ValidationError,
    Workflow,
};

/// Read a full HTTP request (headers + Content-Length body) from the socket.
async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&data).to_string();
        if let Some(idx) = text.find("\r\n\r\n") {
            let head = text[..idx].to_ascii_lowercase();
            let len = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if data.len() >= idx + 4 + len {
                break;
            }
        }
    }
    String::from_utf8_lossy(&data).to_string()
}

/// One-shot server returning a fixed JSON body; passes raw request to `check`.
async fn spawn_json_server(check: impl FnOnce(String) + Send + 'static, body: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let raw = read_request(&mut sock).await;
        check(raw);
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });
    format!("http://127.0.0.1:{port}/v1/messages")
}

fn anthropic_cfg(endpoint: String) -> AgentConfig {
    AgentConfig::HttpLlm {
        endpoint,
        model: "claude-test".into(),
        api_key_env: Some("ANTHROPIC_TEST_KEY".into()),
        system_prompt: Some("be brief".into()),
        temperature: Some(0.25),
        max_tokens: Some(256),
        output_mode: OutputMode::Text,
        max_output_bytes: 1_048_576,
        headers: BTreeMap::new(),
        provider: LlmProvider::Anthropic,
        anthropic_version: None,
    }
}

#[tokio::test]
async fn anthropic_request_shape_and_response_parsing() {
    let endpoint = spawn_json_server(
        |raw| {
            let lower = raw.to_ascii_lowercase();
            assert!(lower.contains("x-api-key: sk-ant-test"), "{raw}");
            assert!(lower.contains("anthropic-version: 2023-06-01"), "{raw}");
            assert!(!lower.contains("authorization:"), "{raw}");
            let body: Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(body["model"], "claude-test");
            assert_eq!(body["max_tokens"], 256);
            assert_eq!(body["system"], "be brief");
            assert_eq!(body["temperature"], 0.25);
            assert_eq!(body["messages"][0]["role"], "user");
            assert_eq!(body["messages"][0]["content"], "hello");
            assert!(
                body["messages"].as_array().unwrap().len() == 1,
                "system must be top-level, not in messages"
            );
        },
        json!({
            "id": "msg_1",
            "model": "claude-test",
            "content": [
                {"type": "text", "text": "Hello, "},
                {"type": "tool_use", "id": "x", "name": "n", "input": {}},
                {"type": "text", "text": "world"}
            ],
            "usage": {"input_tokens": 3, "output_tokens": 2}
        })
        .to_string(),
    )
    .await;

    let mut req = AgentRequest::new("t1", anthropic_cfg(endpoint));
    req.env
        .insert("ANTHROPIC_TEST_KEY".into(), "sk-ant-test".into());
    req.prompt = Some("hello".into());
    let resp = HttpLlmAgent::new()
        .execute(req, CancelToken::new())
        .await
        .unwrap();
    assert_eq!(resp.output, "Hello, world");
    assert!(resp.metadata.contains_key("model"));
    assert!(resp.metadata.contains_key("usage"));
}

#[tokio::test]
async fn anthropic_custom_version_and_default_max_tokens() {
    let endpoint = spawn_json_server(
        |raw| {
            let lower = raw.to_ascii_lowercase();
            assert!(lower.contains("anthropic-version: 2024-01-01"), "{raw}");
            let body: Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).unwrap()).unwrap();
            assert_eq!(body["max_tokens"], 1024);
            assert!(body.get("system").is_none());
            assert!(body.get("temperature").is_none());
        },
        json!({"content": [{"type": "text", "text": "ok"}]}).to_string(),
    )
    .await;
    let mut cfg = anthropic_cfg(endpoint);
    if let AgentConfig::HttpLlm {
        system_prompt,
        temperature,
        max_tokens,
        anthropic_version,
        ..
    } = &mut cfg
    {
        *system_prompt = None;
        *temperature = None;
        *max_tokens = None;
        *anthropic_version = Some("2024-01-01".into());
    }
    let mut req = AgentRequest::new("t1", cfg);
    req.env.insert("ANTHROPIC_TEST_KEY".into(), "k".into());
    req.prompt = Some("p".into());
    let resp = HttpLlmAgent::new()
        .execute(req, CancelToken::new())
        .await
        .unwrap();
    assert_eq!(resp.output, "ok");
}

#[tokio::test]
async fn anthropic_response_without_text_is_invalid_output() {
    let endpoint = spawn_json_server(
        |_| {},
        json!({"content": [{"type": "tool_use", "id": "x"}]}).to_string(),
    )
    .await;
    let mut req = AgentRequest::new("t1", anthropic_cfg(endpoint));
    req.env.insert("ANTHROPIC_TEST_KEY".into(), "k".into());
    let err = HttpLlmAgent::new()
        .execute(req, CancelToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::InvalidOutput(_)), "{err:?}");
}

#[tokio::test]
async fn anthropic_provider_deserializes_and_openai_is_default() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "p",
        "agents": {
            "a": {"type": "http_llm", "endpoint": "http://x", "model": "m",
                  "provider": "anthropic", "anthropic_version": "2023-06-01"},
            "o": {"type": "http_llm", "endpoint": "http://x", "model": "m"}
        },
        "tasks": [{"id": "t", "agent": "a"}]
    }))
    .unwrap();
    assert!(matches!(
        wf.agents["a"],
        AgentConfig::HttpLlm {
            provider: LlmProvider::Anthropic,
            ..
        }
    ));
    assert!(matches!(
        wf.agents["o"],
        AgentConfig::HttpLlm {
            provider: LlmProvider::OpenAi,
            ..
        }
    ));
}

#[tokio::test]
async fn streaming_body_exceeding_max_output_bytes_is_blocked_early() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<bool>();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let _ = read_request(&mut sock).await;
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        sock.write_all(head.as_bytes()).await.unwrap();
        // Send many 1 KiB chunks slowly; the client must abort well before the end.
        let chunk = "a".repeat(1024);
        let mut aborted = false;
        for _ in 0..200 {
            let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
            if sock.write_all(frame.as_bytes()).await.is_err() {
                aborted = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = done_tx.send(aborted);
    });

    let cfg = AgentConfig::HttpLlm {
        endpoint: format!("http://127.0.0.1:{port}/v1/chat/completions"),
        model: "m".into(),
        api_key_env: None,
        system_prompt: None,
        temperature: None,
        max_tokens: None,
        output_mode: OutputMode::Text,
        max_output_bytes: 2048,
        headers: BTreeMap::new(),
        provider: LlmProvider::OpenAi,
        anthropic_version: None,
    };
    let mut req = AgentRequest::new("t1", cfg);
    req.prompt = Some("hi".into());
    let started = std::time::Instant::now();
    let err = HttpLlmAgent::new()
        .execute(req, CancelToken::new())
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::InvalidOutput(_)), "{err:?}");
    // 200 chunks * 20ms = 4s if fully consumed; early abort must be far faster.
    assert!(started.elapsed() < Duration::from_secs(2));
    // Server observes the closed connection (write failure) shortly after.
    let aborted = tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(aborted, "server should see connection dropped by client");
}

struct EchoRunner;

#[async_trait::async_trait]
impl AgentRunner for EchoRunner {
    fn kind(&self) -> &'static str {
        "echo_custom"
    }
    async fn execute(
        &self,
        req: AgentRequest,
        _cancel: CancelToken,
    ) -> Result<AgentResponse, AgentError> {
        let AgentConfig::Custom { kind, config } = &req.agent_config else {
            return Err(AgentError::Execution("not custom".into()));
        };
        assert_eq!(kind, "echo_custom");
        let greeting = config["greeting"].as_str().unwrap_or("none");
        Ok(AgentResponse {
            output: format!("{greeting}:{}", req.prompt.as_deref().unwrap_or("")),
            stderr: String::new(),
            json_output: None,
            exit_code: 0,
            duration_ms: 0,
            metadata: BTreeMap::new(),
        })
    }
}

fn custom_workflow(kind: &str) -> Workflow {
    serde_json::from_value(json!({
        "name": "custom",
        "defaults": {"agent": "c"},
        "agents": {"c": {"type": "custom", "kind": kind, "config": {"greeting": "yo"}}},
        "tasks": [{"id": "a", "prompt": "x"}]
    }))
    .unwrap()
}

#[test]
fn custom_config_kind_and_output_mode() {
    let wf = custom_workflow("echo_custom");
    assert_eq!(wf.agents["c"].kind(), "echo_custom");
    assert_eq!(wf.agents["c"].output_mode(), OutputMode::Text);
}

#[test]
fn custom_config_defaults_config_to_null() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "c",
        "defaults": {"agent": "c"},
        "agents": {"c": {"type": "custom", "kind": "k"}},
        "tasks": [{"id": "a"}]
    }))
    .unwrap();
    assert!(matches!(wf.agents["c"], AgentConfig::Custom { .. }));
}

#[tokio::test]
async fn custom_empty_kind_is_rejected_by_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path().join(".veritas")));
    let orch = Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), store);
    let err = orch
        .run(
            &custom_workflow("  "),
            RunOptions {
                base_working_dir: tmp.path().to_path_buf(),
                ..Default::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .map(|_| ())
        .unwrap_err();
    let text = format!("{err:?}");
    assert!(text.contains("kind"), "{text}");
    let _ = ValidationError::EmptyTasks; // type is public
}

#[tokio::test]
async fn custom_runner_registered_and_executed_by_orchestrator() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path().join(".veritas")));
    let mut reg = AgentRegistry::with_defaults();
    reg.register(Arc::new(EchoRunner));
    let orch = Orchestrator::new(Arc::new(reg), store);
    let st = orch
        .run(
            &custom_workflow("echo_custom"),
            RunOptions {
                base_working_dir: tmp.path().to_path_buf(),
                ..Default::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded);
    assert_eq!(st.tasks["a"].output_preview.as_deref(), Some("yo:x"));
}
