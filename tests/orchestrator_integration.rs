use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use veritas::agent::{AgentRegistry, MockAgent, MockOutcome};
use veritas::{
    CancelToken, Orchestrator, RunEvent, RunOptions, RunState, RunStatus, RunStore, TaskStatus,
    Workflow,
};

fn workflow(v: serde_json::Value) -> Workflow {
    serde_json::from_value(v).expect("valid workflow json")
}

struct Harness {
    _tmp: tempfile::TempDir,
    store: Arc<RunStore>,
    orch: Orchestrator,
}

fn harness(mock: Option<Arc<MockAgent>>) -> Harness {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path().join(".veritas")));
    let mut reg = AgentRegistry::with_defaults();
    if let Some(m) = mock {
        reg.register(m);
    }
    let orch = Orchestrator::new(Arc::new(reg), store.clone());
    Harness {
        _tmp: tmp,
        store,
        orch,
    }
}

fn opts(h: &Harness) -> RunOptions {
    RunOptions {
        base_working_dir: h._tmp.path().to_path_buf(),
        ..Default::default()
    }
}

fn events_of(h: &Harness, st: &RunState) -> Vec<RunEvent> {
    h.store
        .load_events(&st.run_id)
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect()
}

fn mock_wf(tasks: serde_json::Value, defaults: serde_json::Value) -> Workflow {
    workflow(json!({
        "name": "t",
        "defaults": defaults,
        "agents": {
            "m": {"type": "mock", "output": "ok"},
            "bad": {"type": "mock", "exit_code": 1, "stderr": "boom"}
        },
        "tasks": tasks
    }))
}

#[tokio::test]
async fn test_diamond_dag_parallel_execution_and_context_passing() {
    let mock = Arc::new(MockAgent::new());
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "diamond",
        "vars": {"who": "w"},
        "defaults": {"agent": "m", "concurrency": 4},
        "agents": {"m": {"type": "mock", "output": "x", "delay_ms": 100}},
        "tasks": [
            {"id": "a", "agent": "m"},
            {"id": "b", "depends_on": ["a"]},
            {"id": "c", "depends_on": ["a"]},
            {"id": "d", "depends_on": ["b", "c"],
             "prompt": "{{vars.who}}:{{tasks.b.output}}+{{tasks.c.output}}+{{tasks.a.output}}"}
        ]
    }));
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded);
    assert!(st.tasks.values().all(|t| t.status == TaskStatus::Succeeded));
    assert_eq!(st.task_order, vec!["a", "b", "c", "d"]);
    // b and c ran in parallel.
    assert_eq!(mock.max_concurrent_observed(), 2);
    let reqs = mock.recorded_requests();
    let d = reqs.iter().find(|r| r.task_id == "d").unwrap();
    assert_eq!(d.prompt.as_deref(), Some("w:x+x+x"));
    assert_eq!(d.upstream.len(), 3);
    // d started after b and c finished.
    let evs = events_of(&h, &st);
    let pos = |pred: &dyn Fn(&RunEvent) -> bool| evs.iter().position(pred).unwrap();
    let d_start =
        pos(&|e| matches!(e, RunEvent::TaskAttemptStarted { task_id, .. } if task_id == "d"));
    let b_done = pos(&|e| matches!(e, RunEvent::TaskSucceeded { task_id, .. } if task_id == "b"));
    let c_done = pos(&|e| matches!(e, RunEvent::TaskSucceeded { task_id, .. } if task_id == "c"));
    assert!(d_start > b_done && d_start > c_done);
    // persisted state matches
    let loaded = h.store.load_state("latest").unwrap();
    assert_eq!(loaded.status, RunStatus::Succeeded);
    assert!(loaded.tasks["d"].stdout_path.as_ref().unwrap().exists());
}

#[tokio::test]
async fn test_concurrency_limit_enforced() {
    let mock = Arc::new(MockAgent::new());
    let h = harness(Some(mock.clone()));
    let tasks: Vec<_> = (0..6).map(|i| json!({"id": format!("t{i}")})).collect();
    let wf = workflow(json!({
        "name": "c",
        "defaults": {"agent": "m", "concurrency": 2},
        "agents": {"m": {"type": "mock", "output": "o", "delay_ms": 50}},
        "tasks": tasks
    }));
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded);
    assert_eq!(st.concurrency, 2);
    assert_eq!(mock.max_concurrent_observed(), 2);

    // CLI-style override down to 1.
    let mock2 = Arc::new(MockAgent::new());
    let h2 = harness(Some(mock2.clone()));
    let mut o = opts(&h2);
    o.concurrency = Some(1);
    h2.orch.run(&wf, o, CancelToken::new(), None).await.unwrap();
    assert_eq!(mock2.max_concurrent_observed(), 1);
}

#[tokio::test]
async fn test_retry_succeeds_after_transient_failures() {
    let h = harness(None);
    let wf = mock_wf(
        json!([{"id": "flaky", "agent": "flaky"}]),
        json!({"retry": {"max_attempts": 3, "backoff_ms": 1}}),
    );
    let mut wf = wf;
    wf.agents.insert(
        "flaky".into(),
        serde_json::from_value(json!({"type": "mock", "output": "done", "fail_times": 2})).unwrap(),
    );
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded);
    let t = &st.tasks["flaky"];
    assert_eq!(t.attempts.len(), 3);
    assert!(!t.attempts[0].succeeded && !t.attempts[1].succeeded && t.attempts[2].succeeded);
    let evs = events_of(&h, &st);
    let failed = evs
        .iter()
        .filter(|e| {
            matches!(
                e,
                RunEvent::TaskAttemptFailed {
                    will_retry: true,
                    next_backoff_ms: Some(_),
                    ..
                }
            )
        })
        .count();
    let ok = evs
        .iter()
        .filter(|e| matches!(e, RunEvent::TaskSucceeded { .. }))
        .count();
    assert_eq!(failed, 2);
    assert_eq!(ok, 1);
    // Exponential backoff reported deterministically: 1ms then 2ms.
    let backoffs: Vec<u64> = evs
        .iter()
        .filter_map(|e| match e {
            RunEvent::TaskAttemptFailed {
                next_backoff_ms: Some(b),
                ..
            } => Some(*b),
            _ => None,
        })
        .collect();
    assert_eq!(backoffs, vec![1, 2]);
}

#[tokio::test]
async fn test_failure_propagates_skip_to_descendants_while_independent_branch_continues() {
    let h = harness(None);
    let wf = mock_wf(
        json!([
            {"id": "a1", "agent": "bad"},
            {"id": "a2", "depends_on": ["a1"]},
            {"id": "a3", "depends_on": ["a2"]},
            {"id": "b1"},
            {"id": "b2", "depends_on": ["b1"]}
        ]),
        json!({"agent": "m"}),
    );
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Failed);
    assert_eq!(st.tasks["a1"].status, TaskStatus::Failed);
    assert_eq!(st.tasks["a1"].exit_code, Some(1));
    assert_eq!(st.tasks["a2"].status, TaskStatus::Skipped);
    assert_eq!(st.tasks["a3"].status, TaskStatus::Skipped);
    assert_eq!(st.tasks["b1"].status, TaskStatus::Succeeded);
    assert_eq!(st.tasks["b2"].status, TaskStatus::Succeeded);
    let evs = events_of(&h, &st);
    assert_eq!(
        evs.iter()
            .filter(|e| matches!(e, RunEvent::TaskSkipped { .. }))
            .count(),
        2
    );
    match evs.last().unwrap() {
        RunEvent::RunFinished {
            status,
            succeeded,
            failed,
            skipped,
            ..
        } => {
            assert_eq!(*status, RunStatus::Failed);
            assert_eq!((*succeeded, *failed, *skipped), (2, 1, 2));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn test_fail_fast_cancels_remaining_tasks() {
    let h = harness(None);
    let wf = mock_wf(
        json!([
            {"id": "boom", "agent": "bad"},
            {"id": "slow", "agent": "slow"},
            {"id": "later", "depends_on": ["slow"]},
            {"id": "queued"}
        ]),
        json!({"agent": "m", "concurrency": 2, "fail_fast": true}),
    );
    let mut wf = wf;
    wf.agents.insert(
        "slow".into(),
        serde_json::from_value(json!({"type": "mock", "delay_ms": 10000})).unwrap(),
    );
    let started = std::time::Instant::now();
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(st.status, RunStatus::Failed);
    assert_eq!(st.tasks["boom"].status, TaskStatus::Failed);
    assert_eq!(st.tasks["slow"].status, TaskStatus::Cancelled);
    assert_eq!(st.tasks["later"].status, TaskStatus::Cancelled);
    assert_eq!(st.tasks["queued"].status, TaskStatus::Cancelled);
    let evs = events_of(&h, &st);
    assert!(
        evs.iter().any(
            |e| matches!(e, RunEvent::RunCancelling { reason } if reason.contains("fail_fast"))
        )
    );
}

#[tokio::test]
async fn test_allow_failure_does_not_fail_run() {
    let h = harness(None);
    let wf = mock_wf(
        json!([
            {"id": "opt", "agent": "bad", "allow_failure": true},
            {"id": "after", "depends_on": ["opt"]},
            {"id": "other"}
        ]),
        json!({"agent": "m"}),
    );
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded);
    assert_eq!(st.tasks["opt"].status, TaskStatus::Failed);
    assert!(st.tasks["opt"].allow_failure);
    assert_eq!(st.tasks["after"].status, TaskStatus::Succeeded);
    assert_eq!(st.tasks["other"].status, TaskStatus::Succeeded);
}

#[tokio::test]
async fn test_external_cancellation_persists_cancelled_state() {
    let h = harness(None);
    let mut wf = mock_wf(
        json!([
            {"id": "running", "agent": "slow"},
            {"id": "next", "depends_on": ["running"]},
            {"id": "also_next", "depends_on": ["next"]}
        ]),
        json!({"agent": "m"}),
    );
    wf.agents.insert(
        "slow".into(),
        serde_json::from_value(json!({"type": "mock", "delay_ms": 10000})).unwrap(),
    );
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        c2.cancel();
    });
    let st = h
        .orch
        .run(&wf, opts(&h), cancel.clone(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Cancelled, "{:#?}", st.tasks);
    assert_eq!(st.tasks["running"].status, TaskStatus::Cancelled);
    assert_eq!(st.tasks["next"].status, TaskStatus::Cancelled);
    assert_eq!(st.tasks["also_next"].status, TaskStatus::Cancelled);

    let loaded = h.store.load_state(&st.run_id).unwrap();
    assert_eq!(loaded.status, RunStatus::Cancelled);
    assert!(loaded.finished_at.is_some());
    let evs = events_of(&h, &st);
    assert!(
        evs.iter()
            .any(|e| matches!(e, RunEvent::RunCancelling { .. }))
    );
    assert!(matches!(
        evs.last().unwrap(),
        RunEvent::RunFinished {
            status: RunStatus::Cancelled,
            ..
        }
    ));
    // seq is strictly increasing in the persisted log
    let seqs: Vec<u64> = h
        .store
        .load_events(&st.run_id)
        .unwrap()
        .iter()
        .map(|e| e.seq)
        .collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
}

#[tokio::test]
async fn test_process_agent_end_to_end_pipeline() {
    let h = harness(None);
    let wf = workflow(json!({
        "name": "proc",
        "vars": {"topic": "veritas"},
        "defaults": {"agent": "sh", "timeout_secs": 30},
        "agents": {"sh": {"type": "process", "command": "sh", "args": ["-c"]}},
        "tasks": [
            {"id": "gather",
             "args": ["printf '{\"project\":\"%s\",\"n\":[1,2]}' \"{{vars.topic}}\""]},
            {"id": "use", "depends_on": ["gather"],
             "args": ["echo \"p={{tasks.gather.json.project}} n1={{tasks.gather.json.n.1}}\""],
             "env": {"WHO": "{{task.id}}"}},
            {"id": "sum", "depends_on": ["use", "gather"],
             "prompt": "[{{tasks.use.output}}] run={{run.id}}",
             "args": ["cat; echo; echo \"$WHO\" \"$VERITAS_TASK_ID\""],
             "env": {"WHO": "me"}}
        ]
    }));
    let mut o = opts(&h);
    o.run_id = Some("e2e-run".into());
    let st = h.orch.run(&wf, o, CancelToken::new(), None).await.unwrap();
    assert_eq!(st.status, RunStatus::Succeeded, "{:?}", st.tasks);
    assert_eq!(st.run_id, "e2e-run");
    let gather = std::fs::read_to_string(st.tasks["gather"].stdout_path.as_ref().unwrap()).unwrap();
    assert!(gather.contains("\"project\":\"veritas\""));
    assert_eq!(
        st.tasks["use"].output_preview.as_deref(),
        Some("p=veritas n1=2\n")
    );
    let sum = std::fs::read_to_string(st.tasks["sum"].stdout_path.as_ref().unwrap()).unwrap();
    assert!(sum.contains("[p=veritas n1=2] run=e2e-run"), "{sum}");
    assert!(sum.contains("me sum"), "{sum}");
}

#[tokio::test]
async fn process_retry_and_timeout_with_real_processes() {
    let h = harness(None);
    let wf = workflow(json!({
        "name": "p",
        "defaults": {"agent": "sh", "retry": {"max_attempts": 2, "backoff_ms": 1}},
        "agents": {"sh": {"type": "process", "command": "sh", "args": ["-c"]}},
        "tasks": [
            {"id": "slow", "args": ["sleep 5"], "timeout_secs": 1,
             "retry": {"max_attempts": 2, "backoff_ms": 1, "retry_on": ["timeout"]}}
        ]
    }));
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Failed);
    assert_eq!(st.tasks["slow"].attempts.len(), 2);
    assert!(
        st.tasks["slow"]
            .error
            .as_ref()
            .unwrap()
            .contains("timed out")
    );
}

#[tokio::test]
async fn observer_receives_every_persisted_event_and_validation_errors_surface() {
    let h = harness(None);
    let wf = mock_wf(json!([{"id": "a"}]), json!({"agent": "m"}));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), Some(tx))
        .await
        .unwrap();
    let mut seen = 0;
    while rx.try_recv().is_ok() {
        seen += 1;
    }
    assert_eq!(seen, h.store.load_events(&st.run_id).unwrap().len());

    let bad = mock_wf(
        json!([{"id": "a", "depends_on": ["a"]}]),
        json!({"agent": "m"}),
    );
    let err = h
        .orch
        .run(&bad, opts(&h), CancelToken::new(), None)
        .await
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);

    let mut o = opts(&h);
    o.vars = BTreeMap::new();
    o.concurrency = Some(0);
    let err = h
        .orch
        .run(&wf, o, CancelToken::new(), None)
        .await
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);
}

#[tokio::test]
async fn missing_upstream_output_from_allowed_failure_fails_task() {
    let h = harness(None);
    let wf = mock_wf(
        json!([
            {"id": "opt", "agent": "bad", "allow_failure": true},
            {"id": "needs", "depends_on": ["opt"], "prompt": "{{tasks.opt.output}}"}
        ]),
        json!({"agent": "m"}),
    );
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.tasks["needs"].status, TaskStatus::Failed);
    assert!(
        st.tasks["needs"]
            .error
            .as_ref()
            .unwrap()
            .contains("missing upstream")
    );
    assert_eq!(st.status, RunStatus::Failed);
}

#[tokio::test]
async fn scripted_mock_outcomes_drive_retries() {
    let mock = Arc::new(MockAgent::new().with_task_outcomes(
        "t",
        vec![
            MockOutcome::timeout(),
            MockOutcome::error("x"),
            MockOutcome::ok("fin"),
        ],
    ));
    let h = harness(Some(mock.clone()));
    let wf = mock_wf(
        json!([{"id": "t"}]),
        json!({"agent": "m", "retry": {"max_attempts": 3, "backoff_ms": 1}}),
    );
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded);
    assert_eq!(st.tasks["t"].attempts.len(), 3);
    let attempts: Vec<u32> = mock.recorded_requests().iter().map(|r| r.attempt).collect();
    assert_eq!(attempts, vec![1, 2, 3]);
}

#[tokio::test]
async fn resume_from_failed_task_restores_upstream_and_appends_events() {
    let mock = Arc::new(
        MockAgent::new()
            .with_task_outcomes("a", vec![MockOutcome::ok(r#"{"val":"ok"}"#)])
            .with_task_outcomes(
                "b",
                vec![MockOutcome::error("boom"), MockOutcome::ok("b-fixed")],
            ),
    );
    let h = harness(Some(mock.clone()));
    let wf = mock_wf(
        json!([
            {"id": "a"},
            {"id": "b", "depends_on": ["a"], "prompt": "{{tasks.a.output}}|{{tasks.a.json.val}}|{{tasks.a.exit_code}}"},
            {"id": "c", "depends_on": ["b"], "prompt": "{{tasks.a.json.val}}->{{tasks.b.output}}"},
            {"id": "d", "depends_on": ["a"]}
        ]),
        json!({"agent": "m"}),
    );
    let st1 = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st1.status, RunStatus::Failed);
    assert_eq!(st1.tasks["a"].status, TaskStatus::Succeeded);
    assert_eq!(st1.tasks["d"].status, TaskStatus::Succeeded);
    assert_eq!(st1.tasks["b"].status, TaskStatus::Failed);
    assert_eq!(st1.tasks["c"].status, TaskStatus::Skipped);

    let last_seq_1 = h
        .store
        .load_events(&st1.run_id)
        .unwrap()
        .last()
        .unwrap()
        .seq;
    // Clear recorded requests by creating a fresh MockAgent? Instead check count after resume.
    let before_count = mock.recorded_requests().len();
    let st2 = h
        .orch
        .resume(
            &st1.run_id,
            veritas::ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st2.status, RunStatus::Succeeded);
    let new_reqs = &mock.recorded_requests()[before_count..];
    let ran_ids: Vec<&str> = new_reqs.iter().map(|r| r.task_id.as_str()).collect();
    assert!(!ran_ids.contains(&"a"));
    assert!(!ran_ids.contains(&"d"));
    assert!(ran_ids.contains(&"b"));
    assert!(ran_ids.contains(&"c"));
    let b_req = new_reqs.iter().find(|r| r.task_id == "b").unwrap();
    assert_eq!(b_req.prompt.as_deref(), Some(r#"{"val":"ok"}|ok|0"#));
    let c_req = new_reqs.iter().find(|r| r.task_id == "c").unwrap();
    assert_eq!(c_req.prompt.as_deref(), Some("ok->b-fixed"));

    let evs = h.store.load_events(&st1.run_id).unwrap();
    assert!(evs.windows(2).all(|w| w[0].seq < w[1].seq));
    assert!(
        evs.iter()
            .any(|e| e.seq > last_seq_1 && matches!(e.event, RunEvent::RunResumed { .. }))
    );
}

#[tokio::test]
async fn resume_cancelled_run_and_idempotent_succeeded_run() {
    let mock = Arc::new(MockAgent::new());
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "c",
        "defaults": {"agent": "m", "concurrency": 1},
        "agents": {
            "m": {"type": "mock", "output": "ok", "delay_ms": 150}
        },
        "tasks": [
            {"id": "a"},
            {"id": "b", "depends_on": ["a"]},
            {"id": "c", "depends_on": ["b"]}
        ]
    }));
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        c2.cancel();
    });
    let st1 = h.orch.run(&wf, opts(&h), cancel, None).await.unwrap();
    assert_eq!(st1.status, RunStatus::Cancelled);

    let st2 = h
        .orch
        .resume(
            &st1.run_id,
            veritas::ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st2.status, RunStatus::Succeeded);

    // Idempotent no-op on already succeeded run
    let before = mock.recorded_requests().len();
    let st3 = h
        .orch
        .resume(
            &st2.run_id,
            veritas::ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st3.status, RunStatus::Succeeded);
    assert_eq!(mock.recorded_requests().len(), before);
}

#[tokio::test]
async fn resume_edge_cases_overrides_allow_failure_pending_and_errors() {
    let mock = Arc::new(
        MockAgent::new()
            .with_task_outcomes(
                "a",
                vec![MockOutcome::error("fail-a"), MockOutcome::ok("ok-a")],
            )
            .with_task_outcomes(
                "b",
                vec![MockOutcome::error("fail-b"), MockOutcome::ok("ok-b")],
            ),
    );
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "edge",
        "vars": {"mode": "bad"},
        "defaults": {"agent": "m"},
        "agents": {"m": {"type": "mock", "output": "ok"}},
        "tasks": [
            {"id": "a", "allow_failure": true, "prompt": "{{vars.mode}}"},
            {"id": "b", "prompt": "{{vars.mode}}"}
        ]
    }));
    let st1 = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st1.status, RunStatus::Failed);

    let mut ro = veritas::ResumeOptions {
        concurrency: Some(1),
        fail_fast: Some(true),
        ..Default::default()
    };
    ro.vars.insert("mode".into(), "fixed".into());
    let st2 = h
        .orch
        .resume(&st1.run_id, ro, CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st2.status, RunStatus::Succeeded);
    assert_eq!(st2.concurrency, 1);
    assert!(st2.fail_fast);
    assert_eq!(st2.tasks["a"].status, TaskStatus::Succeeded);
    assert_eq!(st2.tasks["b"].status, TaskStatus::Succeeded);
    assert!(
        mock.recorded_requests()
            .iter()
            .rev()
            .take(2)
            .all(|r| r.prompt.as_deref() == Some("fixed"))
    );

    // Pending task in Failed run_state
    let mut pending_state = st2.clone();
    pending_state.run_id = "pending-run".into();
    pending_state.status = RunStatus::Failed;
    pending_state.tasks.get_mut("b").unwrap().status = TaskStatus::Pending;
    h.store.init_run(&wf, &pending_state).unwrap();
    h.store
        .save_task_output("pending-run", "a", "ok-a", "")
        .unwrap();
    let st_p = h
        .orch
        .resume(
            "pending-run",
            veritas::ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st_p.status, RunStatus::Succeeded);

    // Running state cannot be resumed
    let mut running_state = st2.clone();
    running_state.run_id = "running-run".into();
    running_state.status = RunStatus::Running;
    h.store.init_run(&wf, &running_state).unwrap();
    let err = h
        .orch
        .resume(
            "running-run",
            veritas::ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);
    let msg = err.to_string();
    assert!(
        msg.contains("running") && msg.contains("--force"),
        "unexpected error message: {msg}"
    );

    // Missing stdout for Succeeded task
    let mut missing_out_state = st2.clone();
    missing_out_state.run_id = "missing-out".into();
    missing_out_state.status = RunStatus::Failed;
    missing_out_state.tasks.get_mut("b").unwrap().status = TaskStatus::Failed;
    h.store.init_run(&wf, &missing_out_state).unwrap();
    let err = h
        .orch
        .resume(
            "missing-out",
            veritas::ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.exit_code(), 3);
}

#[tokio::test]
async fn http_llm_and_jsonrpc_end_to_end_with_retries_and_templates() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let call_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cc = call_count.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let cc = cc.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let _ = sock.read(&mut buf).await;
                let n = cc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (status, body) = if n == 0 {
                    (503, r#"{"error":"busy"}"#.to_string())
                } else {
                    (
                        200,
                        r#"{"choices":[{"message":{"content":"{\"summary\":\"done\",\"score\":9}"}}]}"#
                            .to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let h = harness(None);
    let wf = workflow(json!({
        "name": "ext-agents",
        "vars": {"port": port.to_string(), "topic": "rust"},
        "agents": {
            "llm": {
                "type": "http_llm",
                "endpoint": "http://127.0.0.1:{{vars.port}}/v1/chat/completions",
                "model": "test-model",
                "system_prompt": "Topic: {{vars.topic}}",
                "headers": {"X-Trace": "{{run.id}}"},
                "output_mode": "json"
            },
            "rpc": {
                "type": "subprocess_jsonrpc",
                "command": "sh",
                "args": ["-c", "read line; printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":\"got:%s\"}\\n' \"$VERITAS_TASK_ID\""],
                "output_mode": "text"
            }
        },
        "tasks": [
            {
                "id": "llm",
                "agent": "llm",
                "prompt": "summarize",
                "retry": {"max_attempts": 2, "backoff_ms": 1}
            },
            {
                "id": "rpc",
                "agent": "rpc",
                "depends_on": ["llm"],
                "prompt": "{{tasks.llm.json.summary}}"
            }
        ]
    }));

    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded, "{:?}", st.tasks);
    assert_eq!(st.tasks["llm"].attempts.len(), 2);
    assert_eq!(st.tasks["rpc"].output_preview.as_deref(), Some("got:rpc"));
}

#[tokio::test]
async fn test_backoff_releases_permit_and_prevents_hol_blocking() {
    let mock = Arc::new(MockAgent::new());
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "backoff-permit-hol",
        "defaults": {"concurrency": 1},
        "agents": {
            "flaky": {
                "type": "mock",
                "output": "recovered",
                "fail_times": 1,
                "delay_ms": 0
            },
            "bg": {
                "type": "mock",
                "output": "bg-ok",
                "delay_ms": 80
            }
        },
        "tasks": [
            {
                "id": "flaky",
                "agent": "flaky",
                "retry": {
                    "max_attempts": 2,
                    "backoff_ms": 300,
                    "max_backoff_ms": 300,
                    "backoff_multiplier": 1.0
                }
            },
            {"id": "b1", "agent": "bg"},
            {"id": "b2", "agent": "bg"},
            {"id": "b3", "agent": "bg"}
        ]
    }));

    let clock = std::time::Instant::now();
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    let elapsed_ms = clock.elapsed().as_millis();
    eprintln!(
        "[perf] scenario=A(concurrency=1) elapsed_ms={elapsed_ms} max_concurrent={}",
        mock.max_concurrent_observed()
    );

    assert_eq!(st.status, RunStatus::Succeeded);
    assert_eq!(mock.max_concurrent_observed(), 1);
    assert!(
        elapsed_ms < 450,
        "expected backoff to release permit and finish in < 450ms, took {elapsed_ms}ms"
    );

    let evs = events_of(&h, &st);
    let pos = |pred: &dyn Fn(&RunEvent) -> bool| evs.iter().position(pred).unwrap();
    let flaky_fail_1 = pos(&|e| {
        matches!(
            e,
            RunEvent::TaskAttemptFailed {
                task_id,
                attempt: 1,
                will_retry: true,
                ..
            } if task_id == "flaky"
        )
    });
    let flaky_start_2 = pos(&|e| {
        matches!(
            e,
            RunEvent::TaskAttemptStarted {
                task_id,
                attempt: 2,
                ..
            } if task_id == "flaky"
        )
    });
    for bg_id in ["b1", "b2", "b3"] {
        let bg_done =
            pos(&|e| matches!(e, RunEvent::TaskSucceeded { task_id, .. } if task_id == bg_id));
        assert!(
            bg_done > flaky_fail_1 && bg_done < flaky_start_2,
            "expected {bg_id} to complete during flaky backoff (flaky_fail_1={flaky_fail_1}, bg_done={bg_done}, flaky_start_2={flaky_start_2})"
        );
    }
}

#[tokio::test]
async fn test_backoff_reacquire_waits_for_permit_and_respects_concurrency() {
    let mock = Arc::new(MockAgent::new());
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "backoff-reacquire-contention",
        "defaults": {"concurrency": 1},
        "agents": {
            "flaky": {
                "type": "mock",
                "output": "ok",
                "fail_times": 1,
                "delay_ms": 0
            },
            "long_job": {
                "type": "mock",
                "output": "long-ok",
                "delay_ms": 250
            }
        },
        "tasks": [
            {
                "id": "flaky",
                "agent": "flaky",
                "retry": {
                    "max_attempts": 2,
                    "backoff_ms": 50,
                    "max_backoff_ms": 50,
                    "backoff_multiplier": 1.0
                }
            },
            {"id": "long_job", "agent": "long_job"}
        ]
    }));

    let clock = std::time::Instant::now();
    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    let elapsed_ms = clock.elapsed().as_millis();
    assert_eq!(st.status, RunStatus::Succeeded);
    assert_eq!(mock.max_concurrent_observed(), 1);
    assert!(
        elapsed_ms >= 250,
        "expected total time >= 250ms while waiting for long_job, took {elapsed_ms}ms"
    );

    let evs = events_of(&h, &st);
    let pos = |pred: &dyn Fn(&RunEvent) -> bool| evs.iter().position(pred).unwrap();
    let long_start = pos(&|e| {
        matches!(
            e,
            RunEvent::TaskAttemptStarted {
                task_id,
                attempt: 1,
                ..
            } if task_id == "long_job"
        )
    });
    let flaky_start_2 = pos(&|e| {
        matches!(
            e,
            RunEvent::TaskAttemptStarted {
                task_id,
                attempt: 2,
                ..
            } if task_id == "flaky"
        )
    });
    assert!(
        flaky_start_2 > long_start,
        "flaky attempt 2 ({flaky_start_2}) must start after long_job starts ({long_start})"
    );
}

#[tokio::test]
async fn test_backoff_zero_ms_reacquires_permit() {
    let mock = Arc::new(MockAgent::new());
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "backoff-zero",
        "defaults": {"concurrency": 1},
        "agents": {
            "flaky": {
                "type": "mock",
                "output": "ok",
                "fail_times": 1,
                "delay_ms": 0
            }
        },
        "tasks": [
            {
                "id": "flaky",
                "agent": "flaky",
                "retry": {
                    "max_attempts": 2,
                    "backoff_ms": 0,
                    "max_backoff_ms": 0,
                    "backoff_multiplier": 1.0
                }
            }
        ]
    }));

    let st = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st.status, RunStatus::Succeeded);
    assert_eq!(st.tasks["flaky"].attempts.len(), 2);
}

#[tokio::test]
async fn test_cancel_during_retry_backoff_and_reacquire() {
    // B3: cancel while sleeping in retry backoff
    let h = harness(None);
    let wf_sleep = workflow(json!({
        "name": "cancel-backoff",
        "defaults": {"concurrency": 1},
        "agents": {
            "flaky": {"type": "mock", "output": "ok", "fail_times": 1, "delay_ms": 0}
        },
        "tasks": [{
            "id": "flaky",
            "agent": "flaky",
            "retry": {"max_attempts": 2, "backoff_ms": 10000, "max_backoff_ms": 10000}
        }]
    }));
    let cancel1 = CancelToken::new();
    let c1 = cancel1.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        c1.cancel();
    });
    let t0 = std::time::Instant::now();
    let st1 = h
        .orch
        .run(&wf_sleep, opts(&h), cancel1, None)
        .await
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(2));
    assert_eq!(st1.status, RunStatus::Cancelled);
    assert_eq!(st1.tasks["flaky"].status, TaskStatus::Cancelled);

    // B4: cancel while waiting to reacquire permit held by long_job
    let h2 = harness(None);
    let wf_reacquire = workflow(json!({
        "name": "cancel-reacquire",
        "defaults": {"concurrency": 1},
        "agents": {
            "flaky": {"type": "mock", "output": "ok", "fail_times": 1, "delay_ms": 0},
            "long_job": {"type": "mock", "output": "ok", "delay_ms": 10000}
        },
        "tasks": [
            {
                "id": "flaky",
                "agent": "flaky",
                "retry": {"max_attempts": 2, "backoff_ms": 20, "max_backoff_ms": 20}
            },
            {"id": "long_job", "agent": "long_job"}
        ]
    }));
    let cancel2 = CancelToken::new();
    let c2 = cancel2.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        c2.cancel();
    });
    let t1 = std::time::Instant::now();
    let st2 = h2
        .orch
        .run(&wf_reacquire, opts(&h2), cancel2, None)
        .await
        .unwrap();
    assert!(t1.elapsed() < Duration::from_secs(2));
    assert_eq!(st2.status, RunStatus::Cancelled);
    assert_eq!(st2.tasks["flaky"].status, TaskStatus::Cancelled);
    assert_eq!(st2.tasks["long_job"].status, TaskStatus::Cancelled);
}

#[tokio::test]
async fn test_resume_preserves_and_merges_cli_vars() {
    let mock = Arc::new(MockAgent::new().with_task_outcomes(
        "step2",
        vec![MockOutcome::fail(1, "fail-once"), MockOutcome::ok("ok")],
    ));
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "resume-vars",
        "vars": {"a": "wf", "b": "wf"},
        "agents": {
            "m": {"type": "mock", "output": "ok"}
        },
        "tasks": [
            {"id": "step1", "agent": "m", "prompt": "{{vars.env_name}}:{{vars.a}}:{{vars.b}}"},
            {
                "id": "step2",
                "agent": "m",
                "depends_on": ["step1"],
                "prompt": "{{vars.env_name}}:{{vars.a}}:{{vars.b}}:{{vars.c}}"
            }
        ]
    }));

    // E5: missing required var fails validate_and_plan with exit_code 2
    let mut missing_opts = opts(&h);
    missing_opts.vars.insert("env_name".into(), "prod".into());
    let mut wf_missing = wf.clone();
    wf_missing.tasks.push(
        serde_json::from_value(json!({"id": "step3", "agent": "m", "prompt": "{{vars.missing}}"}))
            .unwrap(),
    );
    let err = h
        .orch
        .run(&wf_missing, missing_opts, CancelToken::new(), None)
        .await
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);

    // N4 + N5: Run 1 with env_name=prod, b=run, c=run -> step1 succeeds, step2 fails
    let mut run_opts = opts(&h);
    run_opts.vars.insert("env_name".into(), "prod".into());
    run_opts.vars.insert("b".into(), "run".into());
    run_opts.vars.insert("c".into(), "run".into());
    let st1 = h
        .orch
        .run(&wf, run_opts, CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st1.status, RunStatus::Failed);
    assert_eq!(st1.tasks["step1"].status, TaskStatus::Succeeded);
    assert_eq!(st1.tasks["step2"].status, TaskStatus::Failed);
    assert_eq!(st1.vars.get("env_name").map(String::as_str), Some("prod"));

    // Resume without env_name or b, overriding c=resume and adding d=resume
    let mut res_opts = veritas::ResumeOptions {
        base_working_dir: Some(h._tmp.path().to_path_buf()),
        ..Default::default()
    };
    res_opts.vars.insert("c".into(), "resume".into());
    res_opts.vars.insert("d".into(), "resume".into());
    let st2 = h
        .orch
        .resume(&st1.run_id, res_opts, CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st2.status, RunStatus::Succeeded);
    assert_eq!(st2.vars.get("a").map(String::as_str), Some("wf"));
    assert_eq!(st2.vars.get("b").map(String::as_str), Some("run"));
    assert_eq!(st2.vars.get("c").map(String::as_str), Some("resume"));
    assert_eq!(st2.vars.get("d").map(String::as_str), Some("resume"));

    let reqs = mock.recorded_requests();
    let step2_req = reqs
        .iter()
        .rev()
        .find(|r| r.task_id == "step2")
        .expect("step2 request");
    assert_eq!(step2_req.prompt.as_deref(), Some("prod:wf:run:resume"));
}

#[tokio::test]
async fn test_resume_accumulates_duration_ms() {
    let mock = Arc::new(MockAgent::new().with_task_outcomes(
        "b",
        vec![
            MockOutcome::fail(1, "fail-1").with_delay(85),
            MockOutcome::fail(1, "fail-2").with_delay(85),
            MockOutcome::ok("ok").with_delay(85),
        ],
    ));
    let h = harness(Some(mock));
    let wf = workflow(json!({
        "name": "resume-duration",
        "agents": {
            "slow_ok": {"type": "mock", "output": "ok", "delay_ms": 85}
        },
        "tasks": [
            {"id": "a", "agent": "slow_ok"},
            {"id": "b", "agent": "slow_ok", "depends_on": ["a"]}
        ]
    }));

    // Run 1 fails at b (>= 85ms)
    let st1 = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(st1.status, RunStatus::Failed);
    let d1 = st1.duration_ms.expect("d1");
    assert!(d1 >= 80, "expected d1 >= 80, got {d1}");

    // Resume 1 fails again at b (>= 85ms)
    let st2 = h
        .orch
        .resume(
            &st1.run_id,
            veritas::ResumeOptions {
                base_working_dir: Some(h._tmp.path().to_path_buf()),
                ..Default::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st2.status, RunStatus::Failed);
    let d2 = st2.duration_ms.expect("d2");
    assert!(d2 >= d1 + 80, "expected d2 ({d2}) >= d1 ({d1}) + 80");

    // Resume 2 succeeds (>= 85ms)
    let st3 = h
        .orch
        .resume(
            &st1.run_id,
            veritas::ResumeOptions {
                base_working_dir: Some(h._tmp.path().to_path_buf()),
                ..Default::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st3.status, RunStatus::Succeeded);
    let d3 = st3.duration_ms.expect("d3");
    assert!(d3 >= d2 + 80, "expected d3 ({d3}) >= d2 ({d2}) + 80");

    let evs = events_of(&h, &st3);
    let last_finished = evs
        .iter()
        .rev()
        .find_map(|e| match e {
            RunEvent::RunFinished { duration_ms, .. } => Some(*duration_ms),
            _ => None,
        })
        .expect("RunFinished event");
    assert_eq!(last_finished, d3);
}

#[tokio::test]
async fn test_resume_force_recovers_stale_running_run() {
    let mock = Arc::new(MockAgent::new());
    let h = harness(Some(mock.clone()));
    let wf = workflow(json!({
        "name": "force-running",
        "agents": {"m": {"type": "mock", "output": "ok"}},
        "tasks": [
            {"id": "a", "agent": "m"},
            {"id": "b", "agent": "m", "depends_on": ["a"]},
            {"id": "c", "agent": "m", "depends_on": ["b"]}
        ]
    }));

    // Run to completion first to get a valid base state & outputs
    let base = h
        .orch
        .run(&wf, opts(&h), CancelToken::new(), None)
        .await
        .unwrap();
    assert_eq!(base.status, RunStatus::Succeeded);

    // N2: Simulate crash while a=Succeeded, b=Running, c=Pending
    let mut stale = base.clone();
    stale.run_id = "stale-running-n2".into();
    stale.status = RunStatus::Running;
    stale.finished_at = None;
    stale.duration_ms = None;
    stale.tasks.get_mut("b").unwrap().status = TaskStatus::Running;
    stale.tasks.get_mut("b").unwrap().finished_at = None;
    stale.tasks.get_mut("c").unwrap().status = TaskStatus::Pending;
    stale.tasks.get_mut("c").unwrap().finished_at = None;
    h.store.init_run(&wf, &stale).unwrap();
    h.store
        .save_task_output("stale-running-n2", "a", "ok-a", "")
        .unwrap();

    let count_before = mock.recorded_requests().len();
    let recovered = h
        .orch
        .resume(
            "stale-running-n2",
            veritas::ResumeOptions {
                force: true,
                base_working_dir: Some(h._tmp.path().to_path_buf()),
                ..Default::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(recovered.status, RunStatus::Succeeded);
    assert!(
        recovered
            .tasks
            .values()
            .all(|t| t.status == TaskStatus::Succeeded)
    );

    // Only b and c should have been executed (a reused)
    let new_reqs: Vec<_> = mock
        .recorded_requests()
        .into_iter()
        .skip(count_before)
        .map(|r| r.task_id)
        .collect();
    assert_eq!(new_reqs, vec!["b", "c"]);

    let evs = events_of(&h, &recovered);
    assert!(evs.iter().any(|e| matches!(
        e,
        RunEvent::RunResumed {
            reused_tasks: 1,
            remaining_tasks: 2,
            ..
        }
    )));

    // B7: Stale Running run where duration_ms == None and all tasks already Succeeded
    let mut all_done_stale = base;
    all_done_stale.run_id = "stale-running-b7".into();
    all_done_stale.status = RunStatus::Running;
    all_done_stale.finished_at = None;
    all_done_stale.duration_ms = None;
    h.store.init_run(&wf, &all_done_stale).unwrap();
    for id in ["a", "b", "c"] {
        h.store
            .save_task_output("stale-running-b7", id, "ok", "")
            .unwrap();
    }
    let count_before_b7 = mock.recorded_requests().len();
    let recovered_b7 = h
        .orch
        .resume(
            "stale-running-b7",
            veritas::ResumeOptions {
                force: true,
                base_working_dir: Some(h._tmp.path().to_path_buf()),
                ..Default::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(recovered_b7.status, RunStatus::Succeeded);
    assert!(recovered_b7.finished_at.is_some());
    assert!(recovered_b7.duration_ms.is_some());
    assert_eq!(mock.recorded_requests().len(), count_before_b7);
}
