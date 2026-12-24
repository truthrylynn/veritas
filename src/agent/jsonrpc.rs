//! Subprocess JSON-RPC 2.0 (stdio) agent runner.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::agent::{AgentRequest, AgentResponse, AgentRunner, detect_json};
use crate::cancel::CancelToken;
use crate::error::AgentError;
use crate::model::{AgentConfig, OutputMode};

const GRACE_EXIT: Duration = Duration::from_millis(500);

pub struct SubprocessJsonRpcAgent;

impl SubprocessJsonRpcAgent {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SubprocessJsonRpcAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl AgentRunner for SubprocessJsonRpcAgent {
    fn kind(&self) -> &'static str {
        "subprocess_jsonrpc"
    }

    async fn execute(
        &self,
        req: AgentRequest,
        cancel: CancelToken,
    ) -> Result<AgentResponse, AgentError> {
        let AgentConfig::SubprocessJsonRpc {
            command,
            args,
            method,
            output_mode,
            max_output_bytes,
            ..
        } = &req.agent_config
        else {
            return Err(AgentError::Execution(
                "SubprocessJsonRpcAgent received non-subprocess_jsonrpc config".into(),
            ));
        };

        let mut cmd = Command::new(command);
        cmd.args(args);
        cmd.args(&req.extra_args);
        cmd.current_dir(&req.working_dir);
        cmd.envs(&req.env);
        cmd.env("VERITAS_RUN_ID", &req.run_id);
        cmd.env("VERITAS_WORKFLOW_NAME", &req.workflow_name);
        cmd.env("VERITAS_TASK_ID", &req.task_id);
        cmd.env("VERITAS_ATTEMPT", req.attempt.to_string());
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);

        let start = Instant::now();
        let mut child = cmd.spawn().map_err(|source| AgentError::SpawnFailed {
            command: command.clone(),
            source,
        })?;

        let mut stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        let max_bytes = *max_output_bytes;
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut r = stderr.take(max_bytes as u64);
            let _ = r.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).into_owned()
        });

        let rpc_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": {
                "run_id": req.run_id,
                "workflow_name": req.workflow_name,
                "task_id": req.task_id,
                "attempt": req.attempt,
                "prompt": req.prompt,
                "upstream": req.upstream,
            }
        });
        let mut line_bytes = serde_json::to_vec(&rpc_req)
            .map_err(|e| AgentError::Execution(format!("failed to serialize request: {e}")))?;
        line_bytes.push(b'\n');
        stdin
            .write_all(&line_bytes)
            .await
            .map_err(|e| AgentError::Execution(format!("failed to write stdin: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| AgentError::Execution(format!("failed to flush stdin: {e}")))?;
        drop(stdin);

        let mut reader = BufReader::new(stdout);
        let timeout_secs = req.timeout.as_secs().max(1);
        let sleep = tokio::time::sleep(req.timeout);
        tokio::pin!(sleep);

        let mut total_bytes: usize = 0;
        let mut line = String::new();
        let response_val: Option<Value> = loop {
            line.clear();
            tokio::select! {
                read_res = reader.read_line(&mut line) => {
                    let n = read_res.map_err(|e| AgentError::Execution(format!("stdout read error: {e}")))?;
                    if n == 0 {
                        break None;
                    }
                    total_bytes += n;
                    if total_bytes > max_bytes {
                        let _ = child.kill().await;
                        let _ = child.wait().await;
                        return Err(AgentError::InvalidOutput(format!(
                            "JSON-RPC stdout exceeded max_output_bytes ({max_bytes})"
                        )));
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let val: Value = serde_json::from_str(trimmed).map_err(|e| {
                        AgentError::InvalidOutput(format!("invalid JSON-RPC line '{trimmed}': {e}"))
                    })?;
                    // Ignore notifications (no id or null id)
                    let is_match = val.get("id").and_then(|v| v.as_i64()) == Some(1);
                    if is_match {
                        break Some(val);
                    }
                }
                _ = &mut sleep => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(AgentError::Timeout { timeout_secs });
                }
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(AgentError::Cancelled);
                }
            }
        };

        let Some(resp) = response_val else {
            let status = child
                .wait()
                .await
                .map_err(|e| AgentError::Execution(e.to_string()))?;
            let stderr_text = stderr_task.await.unwrap_or_default();
            let code = status.code().unwrap_or(-1);
            if !status.success() {
                return Err(AgentError::NonZeroExit {
                    code,
                    stdout: String::new(),
                    stderr: stderr_text,
                });
            }
            return Err(AgentError::InvalidOutput(
                "subprocess exited without returning a JSON-RPC response".into(),
            ));
        };

        // Give child a short grace period to exit cleanly, then kill if still running.
        if tokio::time::timeout(GRACE_EXIT, child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        let stderr_text = stderr_task.await.unwrap_or_default();

        if let Some(err_obj) = resp.get("error") {
            let code = err_obj
                .get("code")
                .and_then(|c| c.as_i64())
                .unwrap_or(-32000);
            let message = err_obj
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown JSON-RPC error")
                .to_string();
            return Err(AgentError::JsonRpc { code, message });
        }

        let Some(result) = resp.get("result") else {
            return Err(AgentError::InvalidOutput(
                "JSON-RPC response missing both 'result' and 'error'".into(),
            ));
        };

        let (output, json_output) = match result {
            Value::String(s) => {
                let json_out = match output_mode {
                    OutputMode::Json => {
                        let v: Value = serde_json::from_str(s).map_err(|e| {
                            AgentError::InvalidOutput(format!(
                                "output_mode is json, but result string is not valid JSON: {e}"
                            ))
                        })?;
                        Some(v)
                    }
                    OutputMode::Text => detect_json(s),
                };
                (s.clone(), json_out)
            }
            other => {
                let text = serde_json::to_string(other)
                    .map_err(|e| AgentError::InvalidOutput(e.to_string()))?;
                let json_out = match output_mode {
                    OutputMode::Json => Some(other.clone()),
                    OutputMode::Text => {
                        if other.is_object() || other.is_array() {
                            Some(other.clone())
                        } else {
                            None
                        }
                    }
                };
                (text, json_out)
            }
        };

        Ok(AgentResponse {
            output,
            stderr: stderr_text,
            json_output,
            exit_code: 0,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: BTreeMap::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentConfig, OutputMode};
    use std::collections::BTreeMap;
    use std::time::Duration;

    fn rpc_cfg(script: &str, output_mode: OutputMode) -> AgentConfig {
        AgentConfig::SubprocessJsonRpc {
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            method: "task/execute".into(),
            working_dir: None,
            output_mode,
            max_output_bytes: 1_048_576,
            env: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn normal_text_response() {
        let script = r#"read line; echo "$line" | grep -q '"method":"task/execute"' && echo '{"jsonrpc":"2.0","id":1,"result":"rpc-ok"}'"#;
        let mut req = AgentRequest::new("t1", rpc_cfg(script, OutputMode::Text));
        req.prompt = Some("hello".into());
        let resp = SubprocessJsonRpcAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp.output, "rpc-ok");
        assert_eq!(resp.exit_code, 0);
    }

    #[tokio::test]
    async fn json_object_result_and_notification_skip() {
        let script = concat!(
            r#"read line; "#,
            r#"echo '{"jsonrpc":"2.0","method":"log","params":{"msg":"working"}}'; "#,
            r#"echo '{"jsonrpc":"2.0","id":1,"result":{"status":"ready","count":3}}'"#
        );
        let req = AgentRequest::new("t1", rpc_cfg(script, OutputMode::Json));
        let resp = SubprocessJsonRpcAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(
            resp.json_output,
            Some(serde_json::json!({"status": "ready", "count": 3}))
        );
    }

    #[tokio::test]
    async fn veritas_env_vars_and_working_dir_forwarded() {
        let tmp = tempfile::tempdir().unwrap();
        let script = r#"read line; printf '{"jsonrpc":"2.0","id":1,"result":"%s:%s:%s:%s"}\n' "$VERITAS_RUN_ID" "$VERITAS_TASK_ID" "$VERITAS_ATTEMPT" "$(pwd -P)""#;
        let mut req = AgentRequest::new("taskA", rpc_cfg(script, OutputMode::Text));
        req.run_id = "runX".into();
        req.attempt = 2;
        req.working_dir = tmp.path().to_path_buf();
        let resp = SubprocessJsonRpcAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        let canon = std::fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(resp.output, format!("runX:taskA:2:{}", canon.display()));
    }

    #[tokio::test]
    async fn timeout_and_cancel_kill_process() {
        let mut req = AgentRequest::new("t1", rpc_cfg("sleep 10", OutputMode::Text));
        req.timeout = Duration::from_millis(150);
        let err = SubprocessJsonRpcAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Timeout { .. }), "got {err:?}");

        let req2 = AgentRequest::new("t1", rpc_cfg("sleep 10", OutputMode::Text));
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            c2.cancel();
        });
        let err2 = SubprocessJsonRpcAgent::new()
            .execute(req2, cancel)
            .await
            .unwrap_err();
        assert!(matches!(err2, AgentError::Cancelled), "got {err2:?}");
    }

    #[tokio::test]
    async fn error_cases_jsonrpc_exit_eof_spawn_and_json_mode() {
        // JSON-RPC error object
        let s_err = r#"read line; echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"Method not found"}}'"#;
        let err = SubprocessJsonRpcAgent::new()
            .execute(
                AgentRequest::new("t1", rpc_cfg(s_err, OutputMode::Text)),
                CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::JsonRpc { code: -32601, ref message } if message == "Method not found"),
            "got {err:?}"
        );

        // Non-zero exit without response
        let err = SubprocessJsonRpcAgent::new()
            .execute(
                AgentRequest::new("t1", rpc_cfg("exit 2", OutputMode::Text)),
                CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::NonZeroExit { code: 2, .. }),
            "got {err:?}"
        );

        // EOF with exit 0 and no response
        let err = SubprocessJsonRpcAgent::new()
            .execute(
                AgentRequest::new("t1", rpc_cfg("true", OutputMode::Text)),
                CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidOutput(_)), "got {err:?}");

        // Spawn failed
        let bad_cfg = AgentConfig::SubprocessJsonRpc {
            command: "/nonexistent_veritas_binary_xyz".into(),
            args: vec![],
            method: "task/execute".into(),
            working_dir: None,
            output_mode: OutputMode::Text,
            max_output_bytes: 1_048_576,
            env: BTreeMap::new(),
        };
        let err = SubprocessJsonRpcAgent::new()
            .execute(AgentRequest::new("t1", bad_cfg), CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::SpawnFailed { .. }), "got {err:?}");

        // OutputMode::Json with non-json string result
        let s_str = r#"read line; echo '{"jsonrpc":"2.0","id":1,"result":"plain text"}'"#;
        let err = SubprocessJsonRpcAgent::new()
            .execute(
                AgentRequest::new("t1", rpc_cfg(s_str, OutputMode::Json)),
                CancelToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::InvalidOutput(_)), "got {err:?}");
    }
}
