//! OpenAI-compatible HTTP LLM agent runner.

use std::collections::BTreeMap;
use std::time::Instant;

use serde_json::{Value, json};

use crate::agent::{AgentRequest, AgentResponse, AgentRunner, detect_json};
use crate::cancel::CancelToken;
use crate::error::AgentError;
use crate::model::{AgentConfig, OutputMode};

pub struct HttpLlmAgent {
    client: reqwest::Client,
}

impl HttpLlmAgent {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

impl Default for HttpLlmAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl AgentRunner for HttpLlmAgent {
    fn kind(&self) -> &'static str {
        "http_llm"
    }

    async fn execute(
        &self,
        req: AgentRequest,
        cancel: CancelToken,
    ) -> Result<AgentResponse, AgentError> {
        let AgentConfig::HttpLlm {
            endpoint,
            model,
            api_key_env,
            system_prompt,
            temperature,
            max_tokens,
            output_mode,
            max_output_bytes,
            headers,
        } = &req.agent_config
        else {
            return Err(AgentError::Execution(
                "HttpLlmAgent received non-http_llm config".into(),
            ));
        };

        let api_key = match api_key_env {
            Some(env_name) => {
                let val = req
                    .env
                    .get(env_name)
                    .cloned()
                    .or_else(|| std::env::var(env_name).ok())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AgentError::Execution(format!(
                            "missing or empty API key env var '{env_name}'"
                        ))
                    })?;
                Some(val)
            }
            None => None,
        };

        let mut messages = Vec::new();
        if let Some(sys) = system_prompt {
            messages.push(json!({ "role": "system", "content": sys }));
        }
        messages.push(json!({
            "role": "user",
            "content": req.prompt.as_deref().unwrap_or("")
        }));

        let mut body = json!({
            "model": model,
            "messages": messages,
        });
        if let Some(t) = temperature {
            body["temperature"] = json!(t);
        }
        if let Some(m) = max_tokens {
            body["max_tokens"] = json!(m);
        }

        let mut builder = self.client.post(endpoint).json(&body);
        if let Some(key) = api_key {
            builder = builder.bearer_auth(key);
        }
        for (k, v) in headers {
            builder = builder.header(k.as_str(), v.as_str());
        }

        let start = Instant::now();
        let timeout_secs = req.timeout.as_secs().max(1);
        let fut = async {
            let resp = builder
                .send()
                .await
                .map_err(|e| AgentError::Execution(e.to_string()))?;
            let status = resp.status();
            let bytes = resp
                .bytes()
                .await
                .map_err(|e| AgentError::Execution(e.to_string()))?;
            Ok::<_, AgentError>((status, bytes))
        };

        let (status, bytes) = tokio::select! {
            res = fut => res?,
            _ = tokio::time::sleep(req.timeout) => {
                return Err(AgentError::Timeout { timeout_secs });
            }
            _ = cancel.cancelled() => {
                return Err(AgentError::Cancelled);
            }
        };

        if !status.is_success() {
            let body_text = String::from_utf8_lossy(&bytes).into_owned();
            return Err(AgentError::HttpStatus {
                status: status.as_u16(),
                body: body_text,
            });
        }

        if bytes.len() > *max_output_bytes {
            return Err(AgentError::InvalidOutput(format!(
                "HTTP response body ({} bytes) exceeds max_output_bytes ({max_output_bytes})",
                bytes.len()
            )));
        }

        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|e| AgentError::InvalidOutput(format!("invalid JSON response: {e}")))?;
        let content = parsed
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c0| c0.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .ok_or_else(|| {
                AgentError::InvalidOutput(
                    "missing string at 'choices[0].message.content'".to_string(),
                )
            })?
            .to_string();

        let json_output = match output_mode {
            OutputMode::Json => {
                let v: Value = serde_json::from_str(&content).map_err(|e| {
                    AgentError::InvalidOutput(format!(
                        "output_mode is json, but content is not valid JSON: {e}"
                    ))
                })?;
                Some(v)
            }
            OutputMode::Text => detect_json(&content),
        };

        let mut metadata = BTreeMap::new();
        if let Some(m) = parsed.get("model") {
            metadata.insert("model".into(), m.clone());
        }
        if let Some(u) = parsed.get("usage") {
            metadata.insert("usage".into(), u.clone());
        }

        Ok(AgentResponse {
            output: content,
            stderr: String::new(),
            json_output,
            exit_code: 0,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentConfig, OutputMode};
    use std::collections::BTreeMap;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_server<F, Fut>(handler: F) -> String
    where
        F: FnOnce(String) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = (u16, String)> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 16384];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).to_string();
            let (status, body) = handler(req_text).await;
            let resp = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        });
        format!("http://127.0.0.1:{}/v1/chat/completions", addr.port())
    }

    fn http_cfg(endpoint: String) -> AgentConfig {
        AgentConfig::HttpLlm {
            endpoint,
            model: "test-model".into(),
            api_key_env: None,
            system_prompt: None,
            temperature: None,
            max_tokens: None,
            output_mode: OutputMode::Text,
            max_output_bytes: 1_048_576,
            headers: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn normal_text_response_and_request_headers() {
        let endpoint = spawn_mock_server(|raw| async move {
            let lower = raw.to_ascii_lowercase();
            assert!(raw.starts_with("POST /v1/chat/completions "));
            assert!(lower.contains("authorization: bearer secret-key"));
            assert!(lower.contains("x-custom: abc"));
            assert!(raw.contains("\"model\":\"test-model\""));
            assert!(raw.contains("\"role\":\"system\""));
            assert!(raw.contains("\"role\":\"user\""));
            assert!(raw.contains("\"temperature\":0.5"));
            assert!(raw.contains("\"max_tokens\":64"));
            (
                200,
                r#"{"id":"cmpl-1","model":"test-model","choices":[{"message":{"role":"assistant","content":"hello from llm"}}],"usage":{"total_tokens":12}}"#.into(),
            )
        })
        .await;

        let mut headers = BTreeMap::new();
        headers.insert("X-Custom".into(), "abc".into());
        let mut req = AgentRequest::new(
            "t1",
            AgentConfig::HttpLlm {
                endpoint,
                model: "test-model".into(),
                api_key_env: Some("TEST_KEY".into()),
                system_prompt: Some("sys".into()),
                temperature: Some(0.5),
                max_tokens: Some(64),
                output_mode: OutputMode::Text,
                max_output_bytes: 1_048_576,
                headers,
            },
        );
        req.env.insert("TEST_KEY".into(), "secret-key".into());
        req.prompt = Some("hi".into());

        let resp = HttpLlmAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp.output, "hello from llm");
        assert_eq!(resp.exit_code, 0);
        assert!(resp.metadata.contains_key("model"));
        assert!(resp.metadata.contains_key("usage"));
    }

    #[tokio::test]
    async fn api_key_env_none_omits_auth_header() {
        let endpoint = spawn_mock_server(|raw| async move {
            assert!(!raw.to_ascii_lowercase().contains("authorization:"));
            (200, r#"{"choices":[{"message":{"content":"ok"}}]}"#.into())
        })
        .await;

        let mut req = AgentRequest::new("t1", http_cfg(endpoint));
        req.prompt = Some("hi".into());
        let resp = HttpLlmAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp.output, "ok");
    }

    #[tokio::test]
    async fn timeout_returns_agent_timeout() {
        let endpoint = spawn_mock_server(|_| async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            (
                200,
                r#"{"choices":[{"message":{"content":"late"}}]}"#.into(),
            )
        })
        .await;

        let mut req = AgentRequest::new("t1", http_cfg(endpoint));
        req.timeout = Duration::from_millis(150);
        let err = HttpLlmAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Timeout { .. }), "got {err:?}");
    }

    #[tokio::test]
    async fn cancel_returns_cancelled() {
        let endpoint = spawn_mock_server(|_| async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            (
                200,
                r#"{"choices":[{"message":{"content":"late"}}]}"#.into(),
            )
        })
        .await;

        let req = AgentRequest::new("t1", http_cfg(endpoint));
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            c2.cancel();
        });
        let err = HttpLlmAgent::new().execute(req, cancel).await.unwrap_err();
        assert!(matches!(err, AgentError::Cancelled), "got {err:?}");
    }

    #[tokio::test]
    async fn http_error_statuses() {
        for status in [401u16, 429, 500] {
            let endpoint =
                spawn_mock_server(move |_| async move { (status, r#"{"error":"boom"}"#.into()) })
                    .await;
            let req = AgentRequest::new("t1", http_cfg(endpoint));
            let err = HttpLlmAgent::new()
                .execute(req, CancelToken::new())
                .await
                .unwrap_err();
            assert!(
                matches!(err, AgentError::HttpStatus { status: s, .. } if s == status),
                "expected HttpStatus({status}), got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn missing_api_key_invalid_json_and_size_limit() {
        let mut cfg = http_cfg("http://127.0.0.1:1/unused".into());
        if let AgentConfig::HttpLlm { api_key_env, .. } = &mut cfg {
            *api_key_env = Some("VERITAS_NONEXISTENT_API_KEY_12345".into());
        }
        let err = HttpLlmAgent::new()
            .execute(AgentRequest::new("t1", cfg), CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Execution(_)), "got {err:?}");

        // Missing choices[0].message.content
        let ep1 = spawn_mock_server(|_| async move { (200, r#"{"choices":[]}"#.into()) }).await;
        let err = HttpLlmAgent::new()
            .execute(AgentRequest::new("t1", http_cfg(ep1)), CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidOutput(_)), "got {err:?}");

        // OutputMode::Json violation
        let ep2 = spawn_mock_server(|_| async move {
            (
                200,
                r#"{"choices":[{"message":{"content":"not json"}}]}"#.into(),
            )
        })
        .await;
        let mut cfg2 = http_cfg(ep2);
        if let AgentConfig::HttpLlm { output_mode, .. } = &mut cfg2 {
            *output_mode = OutputMode::Json;
        }
        let err = HttpLlmAgent::new()
            .execute(AgentRequest::new("t1", cfg2), CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidOutput(_)), "got {err:?}");

        // max_output_bytes exceeded
        let ep3 = spawn_mock_server(|_| async move {
            let big = "x".repeat(500);
            (
                200,
                format!(r#"{{"choices":[{{"message":{{"content":"{big}"}}}}]}}"#),
            )
        })
        .await;
        let mut cfg3 = http_cfg(ep3);
        if let AgentConfig::HttpLlm {
            max_output_bytes, ..
        } = &mut cfg3
        {
            *max_output_bytes = 64;
        }
        let err = HttpLlmAgent::new()
            .execute(AgentRequest::new("t1", cfg3), CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidOutput(_)), "got {err:?}");
    }
}
