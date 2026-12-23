//! Deterministic mock agent for tests and dry experimentation.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::cancel::CancelToken;
use crate::error::AgentError;
use crate::model::AgentConfig;

use super::{AgentRequest, AgentResponse, AgentRunner, detect_json};

#[derive(Debug, Clone)]
pub enum MockResult {
    Success {
        output: String,
        stderr: String,
    },
    NonZeroExit {
        code: i32,
        stdout: String,
        stderr: String,
    },
    Timeout,
    Error(String),
    /// Blocks until cancelled (or timed out).
    Hang,
}

#[derive(Debug, Clone)]
pub struct MockOutcome {
    pub delay_ms: u64,
    pub result: MockResult,
}

impl MockOutcome {
    pub fn ok(output: impl Into<String>) -> Self {
        Self {
            delay_ms: 0,
            result: MockResult::Success {
                output: output.into(),
                stderr: String::new(),
            },
        }
    }
    pub fn fail(code: i32, stderr: impl Into<String>) -> Self {
        Self {
            delay_ms: 0,
            result: MockResult::NonZeroExit {
                code,
                stdout: String::new(),
                stderr: stderr.into(),
            },
        }
    }
    pub fn error(msg: impl Into<String>) -> Self {
        Self {
            delay_ms: 0,
            result: MockResult::Error(msg.into()),
        }
    }
    pub fn timeout() -> Self {
        Self {
            delay_ms: 0,
            result: MockResult::Timeout,
        }
    }
    pub fn hang() -> Self {
        Self {
            delay_ms: 0,
            result: MockResult::Hang,
        }
    }
    pub fn with_delay(mut self, ms: u64) -> Self {
        self.delay_ms = ms;
        self
    }
}

pub type MockHandler = Arc<dyn Fn(&AgentRequest) -> MockOutcome + Send + Sync>;

#[derive(Default)]
pub struct MockAgent {
    outcomes: Mutex<HashMap<String, VecDeque<MockOutcome>>>,
    handler: Option<MockHandler>,
    recorded: Mutex<Vec<AgentRequest>>,
    current: AtomicUsize,
    max_seen: AtomicUsize,
}

struct ConcurrencyGuard<'a>(&'a AtomicUsize);
impl Drop for ConcurrencyGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl MockAgent {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues outcomes for a task; one is popped per attempt.
    pub fn with_task_outcomes(self, task_id: &str, outcomes: Vec<MockOutcome>) -> Self {
        self.outcomes
            .lock()
            .unwrap()
            .insert(task_id.to_string(), outcomes.into());
        self
    }

    pub fn with_handler(
        mut self,
        handler: Arc<dyn Fn(&AgentRequest) -> MockOutcome + Send + Sync>,
    ) -> Self {
        self.handler = Some(handler);
        self
    }

    pub fn recorded_requests(&self) -> Vec<AgentRequest> {
        self.recorded.lock().unwrap().clone()
    }

    pub fn max_concurrent_observed(&self) -> usize {
        self.max_seen.load(Ordering::SeqCst)
    }

    fn pick(&self, req: &AgentRequest) -> Result<MockOutcome, AgentError> {
        if let Some(q) = self.outcomes.lock().unwrap().get_mut(&req.task_id)
            && let Some(o) = q.pop_front()
        {
            return Ok(o);
        }
        if let Some(h) = &self.handler {
            return Ok(h(req));
        }
        match &req.agent_config {
            AgentConfig::Mock {
                output,
                stderr,
                exit_code,
                delay_ms,
                fail_times,
            } => {
                let result = if req.attempt <= *fail_times {
                    MockResult::NonZeroExit {
                        code: if *exit_code != 0 { *exit_code } else { 1 },
                        stdout: output.clone(),
                        stderr: stderr.clone(),
                    }
                } else if *exit_code != 0 {
                    MockResult::NonZeroExit {
                        code: *exit_code,
                        stdout: output.clone(),
                        stderr: stderr.clone(),
                    }
                } else {
                    MockResult::Success {
                        output: output.clone(),
                        stderr: stderr.clone(),
                    }
                };
                Ok(MockOutcome {
                    delay_ms: *delay_ms,
                    result,
                })
            }
            _ => Err(AgentError::Execution(
                "mock agent has no scripted outcome and config is not 'mock'".into(),
            )),
        }
    }
}

#[async_trait::async_trait]
impl AgentRunner for MockAgent {
    fn kind(&self) -> &'static str {
        "mock"
    }

    async fn execute(
        &self,
        req: AgentRequest,
        cancel: CancelToken,
    ) -> Result<AgentResponse, AgentError> {
        let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        let _guard = ConcurrencyGuard(&self.current);
        self.max_seen.fetch_max(now, Ordering::SeqCst);
        self.recorded.lock().unwrap().push(req.clone());

        let started = std::time::Instant::now();
        let timeout_err = AgentError::Timeout {
            timeout_secs: req.timeout.as_secs_f64().ceil() as u64,
        };
        let outcome = self.pick(&req)?;

        if outcome.delay_ms > 0 || matches!(outcome.result, MockResult::Hang) {
            let delay = if matches!(outcome.result, MockResult::Hang) {
                Duration::MAX
            } else {
                Duration::from_millis(outcome.delay_ms)
            };
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = tokio::time::sleep(req.timeout) => return Err(timeout_err),
                _ = cancel.cancelled() => return Err(AgentError::Cancelled),
            }
        }
        if cancel.is_cancelled() {
            return Err(AgentError::Cancelled);
        }

        match outcome.result {
            MockResult::Success { output, stderr } => Ok(AgentResponse {
                json_output: detect_json(&output),
                output,
                stderr,
                exit_code: 0,
                duration_ms: started.elapsed().as_millis() as u64,
                metadata: Default::default(),
            }),
            MockResult::NonZeroExit {
                code,
                stdout,
                stderr,
            } => Err(AgentError::NonZeroExit {
                code,
                stdout,
                stderr,
            }),
            MockResult::Timeout => Err(timeout_err),
            MockResult::Error(m) => Err(AgentError::Execution(m)),
            MockResult::Hang => Err(AgentError::Cancelled),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_cfg(output: &str, exit_code: i32, delay_ms: u64, fail_times: u32) -> AgentConfig {
        AgentConfig::Mock {
            output: output.into(),
            stderr: "err".into(),
            exit_code,
            delay_ms,
            fail_times,
        }
    }

    #[tokio::test]
    async fn declarative_success_and_json() {
        let m = MockAgent::new();
        let r = m
            .execute(
                AgentRequest::new("t", mock_cfg("{\"a\":1}", 0, 0, 0)),
                CancelToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(r.output, "{\"a\":1}");
        assert_eq!(r.stderr, "err");
        assert!(r.json_output.is_some());
        assert_eq!(m.recorded_requests().len(), 1);
    }

    #[tokio::test]
    async fn declarative_fail_times_and_exit_code() {
        let m = MockAgent::new();
        let mut req = AgentRequest::new("t", mock_cfg("o", 0, 0, 2));
        for attempt in 1..=3 {
            req.attempt = attempt;
            let r = m.execute(req.clone(), CancelToken::new()).await;
            if attempt <= 2 {
                assert!(matches!(r, Err(AgentError::NonZeroExit { code: 1, .. })));
            } else {
                assert!(r.is_ok());
            }
        }
        let r = m
            .execute(
                AgentRequest::new("t", mock_cfg("o", 5, 0, 0)),
                CancelToken::new(),
            )
            .await;
        assert!(matches!(r, Err(AgentError::NonZeroExit { code: 5, .. })));
    }

    #[tokio::test]
    async fn scripted_outcomes_pop_in_order_then_fall_back() {
        let m = MockAgent::new().with_task_outcomes(
            "t",
            vec![MockOutcome::fail(3, "x"), MockOutcome::ok("fine")],
        );
        let req = AgentRequest::new("t", mock_cfg("cfg", 0, 0, 0));
        assert!(matches!(
            m.execute(req.clone(), CancelToken::new()).await,
            Err(AgentError::NonZeroExit { code: 3, .. })
        ));
        assert_eq!(
            m.execute(req.clone(), CancelToken::new())
                .await
                .unwrap()
                .output,
            "fine"
        );
        assert_eq!(
            m.execute(req, CancelToken::new()).await.unwrap().output,
            "cfg"
        );
    }

    #[tokio::test]
    async fn handler_mode_and_timeout_outcome() {
        let m = MockAgent::new().with_handler(Arc::new(|r| {
            if r.task_id == "slow" {
                MockOutcome::timeout()
            } else {
                MockOutcome::ok(format!("hi {}", r.task_id))
            }
        }));
        let cfg = mock_cfg("", 0, 0, 0);
        assert_eq!(
            m.execute(AgentRequest::new("a", cfg.clone()), CancelToken::new())
                .await
                .unwrap()
                .output,
            "hi a"
        );
        assert!(matches!(
            m.execute(AgentRequest::new("slow", cfg), CancelToken::new())
                .await,
            Err(AgentError::Timeout { .. })
        ));
    }

    #[tokio::test]
    async fn delay_respects_cancel_and_timeout() {
        let m = MockAgent::new();
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            c2.cancel();
        });
        let r = m
            .execute(AgentRequest::new("t", mock_cfg("o", 0, 5_000, 0)), cancel)
            .await;
        assert!(matches!(r, Err(AgentError::Cancelled)));

        let mut req = AgentRequest::new("t", mock_cfg("o", 0, 5_000, 0));
        req.timeout = Duration::from_millis(30);
        assert!(matches!(
            m.execute(req, CancelToken::new()).await,
            Err(AgentError::Timeout { .. })
        ));
    }

    #[tokio::test]
    async fn max_concurrency_is_measured() {
        let m = Arc::new(MockAgent::new());
        let mut hs = Vec::new();
        for i in 0..3 {
            let m = m.clone();
            hs.push(tokio::spawn(async move {
                m.execute(
                    AgentRequest::new(&format!("t{i}"), mock_cfg("o", 0, 50, 0)),
                    CancelToken::new(),
                )
                .await
                .unwrap();
            }));
        }
        for h in hs {
            h.await.unwrap();
        }
        assert_eq!(m.max_concurrent_observed(), 3);
    }

    #[tokio::test]
    async fn non_mock_config_without_script_errors() {
        let m = MockAgent::new();
        let cfg = AgentConfig::Process {
            command: "x".into(),
            args: vec![],
            env: Default::default(),
            working_dir: None,
            stdin_template: None,
            output_mode: Default::default(),
            max_output_bytes: 10,
        };
        assert!(matches!(
            m.execute(AgentRequest::new("t", cfg), CancelToken::new())
                .await,
            Err(AgentError::Execution(_))
        ));
    }
}
