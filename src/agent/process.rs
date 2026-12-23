//! Process-based agent runner (local CLIs, shell scripts).

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::cancel::CancelToken;
use crate::error::AgentError;
use crate::model::{AgentConfig, OutputMode};

use super::{AgentRequest, AgentResponse, AgentRunner, detect_json};

#[derive(Debug, Default, Clone)]
pub struct ProcessAgent;

impl ProcessAgent {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Default)]
pub(crate) struct Captured {
    pub(crate) data: Vec<u8>,
    pub(crate) truncated: bool,
}

pub(crate) async fn read_limited<R: AsyncRead + Unpin>(
    mut r: R,
    limit: usize,
    buf: Arc<Mutex<Captured>>,
) {
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut g = buf.lock().unwrap();
                let room = limit.saturating_sub(g.data.len());
                if n > room {
                    g.truncated = true;
                }
                g.data.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
    }
}

pub(crate) fn configure_process_group(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

pub(crate) struct ProcessGroupGuard {
    pgid: Option<u32>,
}

impl ProcessGroupGuard {
    pub(crate) fn new(pgid: Option<u32>) -> Self {
        Self { pgid }
    }

    pub(crate) fn disarm(&mut self) {
        self.pgid = None;
    }

    pub(crate) fn kill_group(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.pgid
            && pid > 0
            && let Ok(pgid) = libc::pid_t::try_from(pid)
        {
            // SAFETY: pgid is a positive pid_t representing the child's own process group
            // configured via Command::process_group(0). ESRCH is safely ignored.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_group();
    }
}

pub(crate) async fn kill_process_group(
    child: &mut tokio::process::Child,
    guard: &mut ProcessGroupGuard,
) {
    guard.kill_group();
    let _ = child.kill().await;
    let _ = child.wait().await;
    guard.disarm();
}

#[async_trait::async_trait]
impl AgentRunner for ProcessAgent {
    fn kind(&self) -> &'static str {
        "process"
    }

    async fn execute(
        &self,
        req: AgentRequest,
        cancel: CancelToken,
    ) -> Result<AgentResponse, AgentError> {
        let AgentConfig::Process {
            command,
            args,
            env,
            stdin_template,
            output_mode,
            max_output_bytes,
            ..
        } = &req.agent_config
        else {
            return Err(AgentError::Execution(
                "ProcessAgent requires a 'process' agent config".into(),
            ));
        };
        let started = Instant::now();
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

        let mut cmd = tokio::process::Command::new(command);
        cmd.args(&final_args)
            .current_dir(&req.working_dir)
            .envs(&env_map)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        configure_process_group(&mut cmd);
        let mut child = cmd.spawn().map_err(|source| AgentError::SpawnFailed {
            command: command.clone(),
            source,
        })?;
        let mut pg_guard = ProcessGroupGuard::new(child.id());

        // stdin: stdin_template wins, else prompt; always close for EOF.
        let stdin_payload = stdin_template.clone().or_else(|| req.prompt.clone());
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                if let Some(p) = stdin_payload {
                    let _ = stdin.write_all(p.as_bytes()).await;
                }
                let _ = stdin.shutdown().await;
                drop(stdin);
            });
        }

        let out_buf = Arc::new(Mutex::new(Captured::default()));
        let err_buf = Arc::new(Mutex::new(Captured::default()));
        let mut out_task = child
            .stdout
            .take()
            .map(|s| tokio::spawn(read_limited(s, *max_output_bytes, out_buf.clone())));
        let mut err_task = child
            .stderr
            .take()
            .map(|s| tokio::spawn(read_limited(s, *max_output_bytes, err_buf.clone())));
        let abort_readers = |o: &Option<tokio::task::JoinHandle<()>>,
                             e: &Option<tokio::task::JoinHandle<()>>| {
            if let Some(h) = o {
                h.abort();
            }
            if let Some(h) = e {
                h.abort();
            }
        };

        let status = tokio::select! {
            res = child.wait() => match res {
                Ok(s) => s,
                Err(e) => {
                    kill_process_group(&mut child, &mut pg_guard).await;
                    abort_readers(&out_task, &err_task);
                    return Err(AgentError::Execution(format!("failed to wait for process: {e}")));
                }
            },
            _ = tokio::time::sleep(req.timeout) => {
                kill_process_group(&mut child, &mut pg_guard).await;
                abort_readers(&out_task, &err_task);
                return Err(AgentError::Timeout { timeout_secs: req.timeout.as_secs_f64().ceil() as u64 });
            }
            _ = cancel.cancelled() => {
                kill_process_group(&mut child, &mut pg_guard).await;
                abort_readers(&out_task, &err_task);
                return Err(AgentError::Cancelled);
            }
        };

        // Wait briefly for pipes to drain (background grandchildren may hold them open).
        let drain_res = tokio::time::timeout(Duration::from_secs(2), async {
            if let Some(h) = &mut out_task {
                let _ = h.await;
            }
            if let Some(h) = &mut err_task {
                let _ = h.await;
            }
        })
        .await;
        if drain_res.is_err() {
            pg_guard.kill_group();
            abort_readers(&out_task, &err_task);
        }
        pg_guard.disarm();

        let (stdout_bytes, out_trunc) = {
            let g = out_buf.lock().unwrap();
            (g.data.clone(), g.truncated)
        };
        let (stderr_bytes, err_trunc) = {
            let g = err_buf.lock().unwrap();
            (g.data.clone(), g.truncated)
        };
        let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
        let code = status.code().unwrap_or(-1);

        if code != 0 {
            return Err(AgentError::NonZeroExit {
                code,
                stdout,
                stderr,
            });
        }
        let json_output = match output_mode {
            OutputMode::Json => Some(serde_json::from_str(&stdout).map_err(|e| {
                AgentError::InvalidOutput(format!("stdout is not valid JSON: {e}"))
            })?),
            OutputMode::Text => detect_json(&stdout),
        };
        let mut metadata = BTreeMap::new();
        if out_trunc {
            metadata.insert(
                "stdout_truncated".to_string(),
                serde_json::Value::Bool(true),
            );
        }
        if err_trunc {
            metadata.insert(
                "stderr_truncated".to_string(),
                serde_json::Value::Bool(true),
            );
        }
        Ok(AgentResponse {
            output: stdout,
            stderr,
            json_output,
            exit_code: code,
            duration_ms: started.elapsed().as_millis() as u64,
            metadata,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(command: &str, args: &[&str], mode: OutputMode, max: usize) -> AgentConfig {
        AgentConfig::Process {
            command: command.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            env: Default::default(),
            working_dir: None,
            stdin_template: None,
            output_mode: mode,
            max_output_bytes: max,
        }
    }

    fn sh(script: &str) -> AgentRequest {
        AgentRequest::new("t", cfg("sh", &["-c", script], OutputMode::Text, 1 << 20))
    }

    #[tokio::test]
    async fn captures_stdout_stderr_and_exit_code() {
        let r = ProcessAgent::new()
            .execute(sh("echo out; echo err 1>&2"), CancelToken::new())
            .await
            .unwrap();
        assert_eq!(r.output, "out\n");
        assert_eq!(r.stderr, "err\n");
        assert_eq!(r.exit_code, 0);
        assert!(r.json_output.is_none());

        let e = ProcessAgent::new()
            .execute(sh("echo o; echo e 1>&2; exit 3"), CancelToken::new())
            .await
            .unwrap_err();
        match e {
            AgentError::NonZeroExit {
                code,
                stdout,
                stderr,
            } => {
                assert_eq!(code, 3);
                assert_eq!(stdout, "o\n");
                assert_eq!(stderr, "e\n");
            }
            other => panic!("{other}"),
        }
    }

    #[tokio::test]
    async fn prompt_via_stdin_and_arg_substitution() {
        let mut req = sh("cat");
        req.prompt = Some("hello prompt".into());
        let r = ProcessAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(r.output, "hello prompt");

        let mut req = AgentRequest::new("t", cfg("sh", &["-c"], OutputMode::Text, 1 << 20));
        req.extra_args = vec!["printf '%s' '{{prompt}}'".into()];
        req.prompt = Some("P".into());
        let r = ProcessAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(r.output, "P");
    }

    #[tokio::test]
    async fn stdin_template_overrides_prompt() {
        let mut c = cfg("cat", &[], OutputMode::Text, 1 << 20);
        if let AgentConfig::Process { stdin_template, .. } = &mut c {
            *stdin_template = Some("from-template".into());
        }
        let mut req = AgentRequest::new("t", c);
        req.prompt = Some("ignored".into());
        let r = ProcessAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(r.output, "from-template");
    }

    #[tokio::test]
    async fn veritas_env_and_custom_env() {
        let mut req = sh(
            "printf '%s|%s|%s|%s|%s' \"$VERITAS_RUN_ID\" \"$VERITAS_WORKFLOW_NAME\" \"$VERITAS_TASK_ID\" \"$VERITAS_ATTEMPT\" \"$FOO\"",
        );
        req.attempt = 2;
        req.env.insert("FOO".into(), "bar".into());
        let r = ProcessAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(r.output, "run|wf|t|2|bar");
    }

    #[tokio::test]
    async fn json_mode_parses_or_rejects() {
        let ok = AgentRequest::new(
            "t",
            cfg("sh", &["-c", "echo '{\"a\":1}'"], OutputMode::Json, 1 << 20),
        );
        let r = ProcessAgent::new()
            .execute(ok, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(r.json_output.unwrap()["a"], 1);

        let bad = AgentRequest::new(
            "t",
            cfg("sh", &["-c", "echo nope"], OutputMode::Json, 1 << 20),
        );
        let e = ProcessAgent::new()
            .execute(bad, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, AgentError::InvalidOutput(_)));

        // text mode: best-effort JSON
        let r = ProcessAgent::new()
            .execute(sh("echo '[1,2]'"), CancelToken::new())
            .await
            .unwrap();
        assert!(r.json_output.is_some());
    }

    #[tokio::test]
    async fn timeout_kills_process() {
        let mut req = AgentRequest::new("t", cfg("sleep", &["5"], OutputMode::Text, 1024));
        req.timeout = Duration::from_millis(200);
        let t = Instant::now();
        let e = ProcessAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(e, AgentError::Timeout { .. }), "{e}");
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn cancel_kills_process() {
        let req = AgentRequest::new("t", cfg("sleep", &["5"], OutputMode::Text, 1024));
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c2.cancel();
        });
        let t = Instant::now();
        let e = ProcessAgent::new().execute(req, cancel).await.unwrap_err();
        assert!(matches!(e, AgentError::Cancelled));
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn output_is_truncated_without_hanging() {
        let req = AgentRequest::new(
            "t",
            cfg(
                "sh",
                &["-c", "yes abcdefghij | head -c 200000"],
                OutputMode::Text,
                1000,
            ),
        );
        let r = ProcessAgent::new()
            .execute(req, CancelToken::new())
            .await
            .unwrap();
        assert_eq!(r.output.len(), 1000);
        assert_eq!(
            r.metadata.get("stdout_truncated"),
            Some(&serde_json::Value::Bool(true))
        );
    }

    #[tokio::test]
    async fn spawn_failure_and_wrong_config() {
        let req = AgentRequest::new(
            "t",
            cfg("definitely-not-a-command-xyz", &[], OutputMode::Text, 10),
        );
        assert!(matches!(
            ProcessAgent::new().execute(req, CancelToken::new()).await,
            Err(AgentError::SpawnFailed { .. })
        ));
        let req = AgentRequest::new(
            "t",
            AgentConfig::Mock {
                output: String::new(),
                stderr: String::new(),
                exit_code: 0,
                delay_ms: 0,
                fail_times: 0,
            },
        );
        assert!(matches!(
            ProcessAgent::new().execute(req, CancelToken::new()).await,
            Err(AgentError::Execution(_))
        ));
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
        // Clean up leaked test process before failing the assertion.
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        panic!("grandchild pid {pid} is still alive after 200ms");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn grandchild_cleaned_up_on_timeout_cancel_and_abort() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Timeout
        let pidfile1 = tmp.path().join("timeout.pid");
        let script1 = format!("sleep 30 & echo $! > '{}'; wait", pidfile1.display());
        let mut req1 = sh(&script1);
        req1.timeout = Duration::from_millis(300);
        let err1 = ProcessAgent::new()
            .execute(req1, CancelToken::new())
            .await
            .unwrap_err();
        assert!(matches!(err1, AgentError::Timeout { .. }), "got {err1:?}");
        let pid1 = wait_for_pidfile(&pidfile1).await;
        assert_pid_gone_within_200ms(pid1).await;

        // 2. CancelToken
        let pidfile2 = tmp.path().join("cancel.pid");
        let script2 = format!("sleep 30 & echo $! > '{}'; wait", pidfile2.display());
        let req2 = sh(&script2);
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        let handle2 = tokio::spawn(async move { ProcessAgent::new().execute(req2, c2).await });
        let pid2 = wait_for_pidfile(&pidfile2).await;
        cancel.cancel();
        let err2 = handle2.await.unwrap().unwrap_err();
        assert!(matches!(err2, AgentError::Cancelled), "got {err2:?}");
        assert_pid_gone_within_200ms(pid2).await;

        // 3. Future abort (Drop)
        let pidfile3 = tmp.path().join("abort.pid");
        let script3 = format!("sleep 30 & echo $! > '{}'; wait", pidfile3.display());
        let req3 = sh(&script3);
        let handle3 =
            tokio::spawn(
                async move { ProcessAgent::new().execute(req3, CancelToken::new()).await },
            );
        let pid3 = wait_for_pidfile(&pidfile3).await;
        handle3.abort();
        let _ = handle3.await;
        assert_pid_gone_within_200ms(pid3).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn already_exited_child_returns_non_zero_exit_without_esrch_panic() {
        let err = ProcessAgent::new()
            .execute(sh("exit 2"), CancelToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::NonZeroExit { code: 2, .. }),
            "got {err:?}"
        );
    }
}
