//! Run events, durable sink abstraction and the event bus.

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

use crate::error::StoreError;
use crate::model::{RunId, RunStatus, TaskId};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub seq: u64,
    pub timestamp: DateTime<Utc>,
    pub run_id: RunId,
    pub event: RunEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    RunStarted {
        workflow_name: String,
        total_tasks: usize,
        concurrency: usize,
        fail_fast: bool,
    },
    RunResumed {
        workflow_name: String,
        total_tasks: usize,
        reused_tasks: usize,
        remaining_tasks: usize,
        concurrency: usize,
        fail_fast: bool,
    },
    RunCancelling {
        reason: String,
    },
    RunFinished {
        status: RunStatus,
        duration_ms: u64,
        succeeded: usize,
        failed: usize,
        skipped: usize,
        cancelled: usize,
    },
    TaskQueued {
        task_id: TaskId,
    },
    TaskAttemptStarted {
        task_id: TaskId,
        attempt: u32,
        max_attempts: u32,
        agent: String,
    },
    TaskAttemptFailed {
        task_id: TaskId,
        attempt: u32,
        error: String,
        will_retry: bool,
        next_backoff_ms: Option<u64>,
    },
    TaskSucceeded {
        task_id: TaskId,
        attempt: u32,
        exit_code: i32,
        duration_ms: u64,
    },
    TaskFailed {
        task_id: TaskId,
        attempts: u32,
        error: String,
        allow_failure: bool,
    },
    TaskSkipped {
        task_id: TaskId,
        reason: String,
    },
    TaskCancelled {
        task_id: TaskId,
        reason: String,
    },
    ApprovalRequested {
        task_id: TaskId,
        policy_id: Option<String>,
        packet_hash: String,
        required_quorum: u32,
    },
    ApprovalDecided {
        task_id: TaskId,
        actor: String,
        decision: String,
        comment: Option<String>,
        quorum_met: bool,
    },
    RunSuspended {
        reason: String,
        waiting_tasks: Vec<TaskId>,
    },
    BudgetWarning {
        department_id: String,
        spent_usd: f64,
        cap_usd: f64,
        ratio: f64,
    },
    BudgetBlocked {
        task_id: TaskId,
        department_id: String,
        reason: String,
    },
    CostRecorded {
        task_id: TaskId,
        department_id: String,
        tokens_in: u64,
        tokens_out: u64,
        cost_usd: f64,
    },
}

/// Durable event destination (flushed before live delivery).
pub trait EventSink: Send + Sync {
    fn append_event(&self, envelope: &EventEnvelope) -> Result<(), StoreError>;
}

pub struct EventBus {
    run_id: RunId,
    seq: Mutex<u64>,
    sink: Option<Arc<dyn EventSink>>,
    tx: broadcast::Sender<EventEnvelope>,
    observer: Option<mpsc::UnboundedSender<EventEnvelope>>,
}

impl EventBus {
    pub fn new(run_id: impl Into<RunId>, sink: Option<Arc<dyn EventSink>>) -> Self {
        Self::with_initial_seq(run_id, sink, 0)
    }

    pub fn with_initial_seq(
        run_id: impl Into<RunId>,
        sink: Option<Arc<dyn EventSink>>,
        initial_seq: u64,
    ) -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            run_id: run_id.into(),
            seq: Mutex::new(initial_seq),
            sink,
            tx,
            observer: None,
        }
    }

    /// Adds a lossless (unbounded) observer channel.
    pub fn with_observer(mut self, observer: mpsc::UnboundedSender<EventEnvelope>) -> Self {
        self.observer = Some(observer);
        self
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EventEnvelope> {
        self.tx.subscribe()
    }

    /// Assigns a sequence number, persists to the sink, then fans out to live listeners.
    pub fn publish(&self, event: RunEvent) -> Result<EventEnvelope, StoreError> {
        let mut seq = self.seq.lock().unwrap_or_else(|e| e.into_inner());
        *seq += 1;
        let envelope = EventEnvelope {
            seq: *seq,
            timestamp: Utc::now(),
            run_id: self.run_id.clone(),
            event,
        };
        if let Some(sink) = &self.sink {
            sink.append_event(&envelope)?;
        }
        if let Some(obs) = &self.observer {
            let _ = obs.send(envelope.clone());
        }
        let _ = self.tx.send(envelope.clone());
        Ok(envelope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingSink(Mutex<Vec<u64>>);
    impl EventSink for RecordingSink {
        fn append_event(&self, e: &EventEnvelope) -> Result<(), StoreError> {
            self.0.lock().unwrap().push(e.seq);
            Ok(())
        }
    }

    struct FailingSink;
    impl EventSink for FailingSink {
        fn append_event(&self, _: &EventEnvelope) -> Result<(), StoreError> {
            Err(StoreError::RunNotFound("x".into()))
        }
    }

    fn ev(id: &str) -> RunEvent {
        RunEvent::TaskQueued { task_id: id.into() }
    }

    #[test]
    fn seq_is_monotonic_and_sink_gets_every_event_first() {
        let sink = Arc::new(RecordingSink(Mutex::new(vec![])));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let bus = EventBus::new("r", Some(sink.clone())).with_observer(tx);
        let mut live = bus.subscribe();
        for i in 0..5 {
            let e = bus.publish(ev(&format!("t{i}"))).unwrap();
            assert_eq!(e.seq, i + 1);
            assert_eq!(e.run_id, "r");
        }
        assert_eq!(*sink.0.lock().unwrap(), vec![1, 2, 3, 4, 5]);
        for i in 1..=5 {
            assert_eq!(rx.try_recv().unwrap().seq, i);
            assert_eq!(live.try_recv().unwrap().seq, i);
        }
    }

    #[test]
    fn sink_failure_blocks_live_delivery() {
        let bus = EventBus::new("r", Some(Arc::new(FailingSink)));
        let mut live = bus.subscribe();
        assert!(bus.publish(ev("a")).is_err());
        assert!(live.try_recv().is_err());
    }

    #[test]
    fn event_serde_is_tagged_snake_case() {
        let e = RunEvent::TaskAttemptFailed {
            task_id: "a".into(),
            attempt: 1,
            error: "x".into(),
            will_retry: true,
            next_backoff_ms: Some(10),
        };
        let s = serde_json::to_string(&e).unwrap();
        assert!(s.contains("\"type\":\"task_attempt_failed\""));
        let back: RunEvent = serde_json::from_str(&s).unwrap();
        assert!(matches!(
            back,
            RunEvent::TaskAttemptFailed { attempt: 1, .. }
        ));
    }

    #[test]
    fn works_without_sink() {
        let bus = EventBus::new("r", None);
        assert_eq!(bus.publish(ev("a")).unwrap().seq, 1);
    }
}
