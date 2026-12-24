//! Subprocess JSON-RPC 2.0 (stdio) agent runner.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::agent::process::{
    Captured, ProcessGroupGuard, configure_process_group, kill_process_group, read_limited,
};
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
            env,
            ..
        } = &req.agent_config
        else {
            return Err(AgentError::Execution(
                "SubprocessJsonRpcAgent received non-subprocess_jsonrpc config".into(),
            ));
        };

        let prompt = req.prompt.clone().unwrap_or_default();
        let final_args: Vec<String> = args
            .iter()
            .chain(req.extra_args.iter())
            .map(|a| a.replace("{{prompt}}", &prompt))
            .collect();

        let mut env_map: BTreeMap<String, String> = env.clone();
        env_map.extend(req.env.clone());
        env_map.insert("VERITAS_RUN_ID".into(), req.run_id.clone());
        env_map.insert("VERITAS_WORKFLOW_NAME".into(), req.workflow_name.clone());
        env_map.insert("VERITAS_TASK_ID".into(), req.task_id.clone());
        env_map.insert("VERITAS_ATTEMPT".into(), req.attempt.to_string());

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

        let mut cmd = Command::new(command);
        cmd.args(&final_args);
        cmd.current_dir(&req.working_dir);
        cmd.envs(&env_map);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        cmd.kill_on_drop(true);
        configure_process_group(&mut cmd);

        let start = Instant::now();
        let mut child = cmd.spawn().map_err(|source| AgentError::SpawnFailed {
            command: command.clone(),
            source,
        })?;
        let mut pg_guard = ProcessGroupGuard::new(child.id());

        let mut stdin = child.stdin.take().expect("stdin piped");
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        let max_bytes = *max_output_bytes;
        let err_buf = Arc::new(Mutex::new(Captured::default()));
        let mut stderr_task = tokio::spawn(read_limited(stderr, max_bytes, err_buf.clone()));

        let stdin_task: tokio::task::JoinHandle<std::io::Result<()>> = tokio::spawn(async move {
            stdin.write_all(&line_bytes).await?;
            stdin.flush().await?;
            stdin.shutdown().await?;
            Ok(())
        });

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
                    let n = match read_res {
                        Ok(n) => n,
                        Err(e) => {
                            stdin_task.abort();
                            kill_process_group(&mut child, &mut pg_guard).await;
                            stderr_task.abort();
                            return Err(AgentError::Execution(format!("stdout read error: {e}")));
                        }
                    };
                    if n == 0 {
                        break None;
                    }
                    total_bytes += n;
                    if total_bytes > max_bytes {
                        stdin_task.abort();
                        kill_process_group(&mut child, &mut pg_guard).await;
                        stderr_task.abort();
                        return Err(AgentError::InvalidOutput(format!(
                            "JSON-RPC stdout exceeded max_output_bytes ({max_bytes})"
                        )));
                    }
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let val: Value = match serde_json::from_str(trimmed) {
                        Ok(v) => v,
                        Err(e) => {
                            stdin_task.abort();
                            kill_process_group(&mut child, &mut pg_guard).await;
                            stderr_task.abort();
                            return Err(AgentError::InvalidOutput(format!(
                                "invalid JSON-RPC line '{trimmed}': {e}"
                            )));
                        }
                    };
                    // Ignore notifications (no id or null id)
                    let is_match = val.get("id").and_then(|v| v.as_i64()) == Some(1);
                    if is_match {
                        break Some(val);
                    }
                }
                _ = &mut sleep => {
                    stdin_task.abort();
                    kill_process_group(&mut child, &mut pg_guard).await;
                    stderr_task.abort();
                    return Err(AgentError::Timeout { timeout_secs });
                }
                _ = cancel.cancelled() => {
                    stdin_task.abort();
                    kill_process_group(&mut child, &mut pg_guard).await;
                    stderr_task.abort();
                    return Err(AgentError::Cancelled);
                }
            }
        };

        let Some(resp) = response_val else {
            let status = match child.wait().await {
                Ok(s) => s,
                Err(e) => {
                    stdin_task.abort();
                    kill_process_group(&mut child, &mut pg_guard).await;
                    stderr_task.abort();
                    return Err(AgentError::Execution(e.to_string()));
                }
            };
            if tokio::time::timeout(Duration::from_secs(2), &mut stderr_task)
                .await
                .is_err()
            {
                pg_guard.kill_group();
                stderr_task.abort();
            }
            pg_guard.disarm();
            let stderr_text = {
                let g = err_buf.lock().unwrap();
                String::from_utf8_lossy(&g.data).into_owned()
            };
            let code = status.code().unwrap_or(-1);
            if !status.success() {
                stdin_task.abort();
                return Err(AgentError::NonZeroExit {
                    code,
                    stdout: String::new(),
                    stderr: stderr_text,
                });
            }
            if let Ok(Ok(Err(e))) =
                tokio::time::timeout(Duration::from_millis(200), stdin_task).await
                && e.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(AgentError::Execution(format!("failed to write stdin: {e}")));
            }
            return Err(AgentError::InvalidOutput(
                "subprocess exited without returning a JSON-RPC response".into(),
            ));
        };

        stdin_task.abort();

        // Give child a short grace period to exit cleanly, then kill process group if still running.
        if tokio::time::timeout(GRACE_EXIT, child.wait())
            .await
            .is_err()
        {
            kill_process_group(&mut child, &mut pg_guard).await;
        } else {
            if tokio::time::timeout(Duration::from_secs(2), &mut stderr_task)
                .await
                .is_err()
            {
                pg_guard.kill_group();
                stderr_task.abort();
            }
            pg_guard.disarm();
        }
        if !stderr_task.is_finished()
            && tokio::time::timeout(Duration::from_secs(2), &mut stderr_task)
                .await
                .is_err()
        {
            stderr_task.abort();
        }

        let (stderr_text, err_trunc) = {
            let g = err_buf.lock().unwrap();
            (String::from_utf8_lossy(&g.data).into_owned(), g.truncated)
        };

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

        let mut metadata = BTreeMap::new();
        if err_trunc {
            metadata.insert("stderr_truncated".to_string(), Value::Bool(true));
        }

        Ok(AgentResponse {
            output,
            stderr: stderr_text,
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

    #[cfg(unix)]
    fn pid_is_alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    #[cfg(unix)]
    async fn wait_for_pidfile(path: &std::path::Path) -> u32 {
        for _ in 0..100 {
            if let Ok(content) = std::fs::read_to_string(path)
                && let Ok(pid) = content.trim().parse::<u32>()
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("pidfile {} was not populated in time", path.display());
    }

    #[cfg(unix)]
    async fn assert_pid_gone_within_200ms(pid: u32) {
        for _ in 0..10 {
            if !pid_is_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        panic!("grandchild pid {pid} is still alive after 200ms");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grandchild_cleaned_up_on_timeout_cancel_and_grace_exit() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Timeout
        let pidfile1 = tmp.path().join("rpc-timeout.pid");
        let script1 = format!("sleep 30 & echo $! > '{}'; wait", pidfile1.display());
        let mut req1 = AgentRequest::new("t1", rpc_cfg(&script1, OutputMode::Text));
        req1.timeout = Duration::from_millis(300);
        let err1 = SubprocessJsonRpcAgent::new()
            .execute(req1, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err1, AgentError::Timeout { .. }), "got {err1:?}");
        let pid1 = wait_for_pidfile(&pidfile1).await;
        assert_pid_gone_within_200ms(pid1).await;

        // 2. CancelToken
        let pidfile2 = tmp.path().join("rpc-cancel.pid");
        let script2 = format!("sleep 30 & echo $! > '{}'; wait", pidfile2.display());
        let req2 = AgentRequest::new("t1", rpc_cfg(&script2, OutputMode::Text));
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        let handle2 =
            tokio::spawn(async move { SubprocessJsonRpcAgent::new().execute(req2, c2).await });
        let pid2 = wait_for_pidfile(&pidfile2).await;
        cancel.cancel();
        let err2 = handle2.await.unwrap().unwrap_err();
        assert!(matches!(err2, AgentError::Cancelled), "got {err2:?}");
        assert_pid_gone_within_200ms(pid2).await;

        // 3. GRACE_EXIT exceeded
        let pidfile3 = tmp.path().join("rpc-grace.pid");
        let script3 = format!(
            r#"read line; sleep 30 & echo $! > '{}'; echo '{{"jsonrpc":"2.0","id":1,"result":"ok"}}'; wait"#,
            pidfile3.display()
        );
        let req3 = AgentRequest::new("t1", rpc_cfg(&script3, OutputMode::Text));
        let resp3 = SubprocessJsonRpcAgent::new()
            .execute(req3, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp3.output, "ok");
        let pid3 = wait_for_pidfile(&pidfile3).await;
        assert_pid_gone_within_200ms(pid3).await;
    }

    #[tokio::test]
    async fn prompt_placeholder_substituted_in_args_and_extra_args() {
        let cfg = AgentConfig::SubprocessJsonRpc {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                r#"read line; printf '{"jsonrpc":"2.0","id":1,"result":"%s|%s"}\n' '{{prompt}}' "$1""#
                    .into(),
                "--".into(),
            ],
            method: "task/execute".into(),
            working_dir: None,
            output_mode: OutputMode::Text,
            max_output_bytes: 1_048_576,
            env: BTreeMap::new(),
        };

        let mut req = AgentRequest::new("t1", cfg.clone());
        req.prompt = Some("hello".into());
        req.extra_args = vec!["extra-{{prompt}}".into()];
        let resp = SubprocessJsonRpcAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp.output, "hello|extra-hello");

        // prompt: None -> substituted with empty string
        let mut req_none = AgentRequest::new("t1", cfg);
        req_none.prompt = None;
        req_none.extra_args = vec!["extra-{{prompt}}".into()];
        let resp_none = SubprocessJsonRpcAgent::new()
            .execute(req_none, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp_none.output, "|extra-");
    }

    #[tokio::test]
    async fn large_stderr_drained_and_truncation_boundary_checked() {
        let mk_cfg = |script: &str, max_bytes: usize| AgentConfig::SubprocessJsonRpc {
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            method: "task/execute".into(),
            working_dir: None,
            output_mode: OutputMode::Text,
            max_output_bytes: max_bytes,
            env: BTreeMap::new(),
        };

        // 200KB stderr with max_output_bytes = 1024 -> no deadlock, truncated == true
        let s_200k = r#"read line; head -c 204800 /dev/zero | tr '\0' 'e' >&2; echo '{"jsonrpc":"2.0","id":1,"result":"ok"}'"#;
        let mut req = AgentRequest::new("t1", mk_cfg(s_200k, 1024));
        req.timeout = Duration::from_secs(5);
        let resp = SubprocessJsonRpcAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp.output, "ok");
        assert_eq!(resp.stderr.len(), 1024);
        assert_eq!(
            resp.metadata.get("stderr_truncated"),
            Some(&Value::Bool(true))
        );

        // Exact boundary: 1024 bytes -> stderr_truncated NOT set
        let s_exact = r#"read line; head -c 1024 /dev/zero | tr '\0' 'e' >&2; echo '{"jsonrpc":"2.0","id":1,"result":"ok"}'"#;
        let mut req_exact = AgentRequest::new("t1", mk_cfg(s_exact, 1024));
        req_exact.timeout = Duration::from_secs(5);
        let resp_exact = SubprocessJsonRpcAgent::new()
            .execute(req_exact, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp_exact.stderr.len(), 1024);
        assert!(!resp_exact.metadata.contains_key("stderr_truncated"));

        // Boundary + 1: 1025 bytes -> stderr_truncated == true
        let s_plus1 = r#"read line; head -c 1025 /dev/zero | tr '\0' 'e' >&2; echo '{"jsonrpc":"2.0","id":1,"result":"ok"}'"#;
        let mut req_plus1 = AgentRequest::new("t1", mk_cfg(s_plus1, 1024));
        req_plus1.timeout = Duration::from_secs(5);
        let resp_plus1 = SubprocessJsonRpcAgent::new()
            .execute(req_plus1, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp_plus1.stderr.len(), 1024);
        assert_eq!(
            resp_plus1.metadata.get("stderr_truncated"),
            Some(&Value::Bool(true))
        );
    }

    #[tokio::test]
    async fn large_stdin_concurrent_response_broken_pipe_and_timeout_cancel() {
        let large_prompt = "a".repeat(512 * 1024);

        // 1. Normal response with 512KB prompt
        let mut req1 = AgentRequest::new(
            "t1",
            rpc_cfg(
                r#"cat >/dev/null; echo '{"jsonrpc":"2.0","id":1,"result":"ok"}'"#,
                OutputMode::Text,
            ),
        );
        req1.prompt = Some(large_prompt.clone());
        req1.timeout = Duration::from_secs(5);
        let resp1 = SubprocessJsonRpcAgent::new()
            .execute(req1, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp1.output, "ok");

        // 2. Child ignores stdin and replies immediately (BrokenPipe on stdin write) -> normal response wins
        let mut req2 = AgentRequest::new(
            "t1",
            rpc_cfg(
                r#"echo '{"jsonrpc":"2.0","id":1,"result":"fast"}'"#,
                OutputMode::Text,
            ),
        );
        req2.prompt = Some(large_prompt.clone());
        req2.timeout = Duration::from_secs(5);
        let resp2 = SubprocessJsonRpcAgent::new()
            .execute(req2, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(resp2.output, "fast");

        // 3. Child blocks without reading stdin (sleep 10) -> Timeout within ~200ms
        let mut req3 = AgentRequest::new("t1", rpc_cfg("sleep 10", OutputMode::Text));
        req3.prompt = Some(large_prompt.clone());
        req3.timeout = Duration::from_millis(200);
        let t3 = Instant::now();
        let err3 = SubprocessJsonRpcAgent::new()
            .execute(req3, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err3, AgentError::Timeout { .. }), "got {err3:?}");
        assert!(
            t3.elapsed() < Duration::from_secs(2),
            "timeout took too long: {:?}",
            t3.elapsed()
        );

        // 4. Child blocks without reading stdin (sleep 10) -> Cancelled within ~200ms
        let mut req4 = AgentRequest::new("t1", rpc_cfg("sleep 10", OutputMode::Text));
        req4.prompt = Some(large_prompt);
        let cancel = CancelToken::new();
        let c4 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c4.cancel();
        });
        let t4 = Instant::now();
        let err4 = SubprocessJsonRpcAgent::new()
            .execute(req4, cancel)
            .await
            .unwrap_err();
        assert!(matches!(err4, AgentError::Cancelled), "got {err4:?}");
        assert!(
            t4.elapsed() < Duration::from_secs(2),
            "cancel took too long: {:?}",
            t4.elapsed()
        );
    }
}
