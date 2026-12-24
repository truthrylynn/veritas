use std::sync::Arc;

use chrono::Utc;
use veritas::{
    AgentRegistry, BudgetLedger, BudgetPolicySpec, CancelToken, EvalStore, Orchestrator,
    RunOptions, RunStatus, RunStore, TaskStatus, Workflow, WorkflowFormat,
};

#[tokio::test]
async fn budget_circuit_breaker_blocks_over_cap_task_and_records_evals() {
    let budget = BudgetPolicySpec::from_str_with_format(
        r#"
version = "1"
[global]
hard_stop_on_exhaustion = true
warn_threshold_ratio = 0.50

[[departments]]
department_id = "dept-engineering"
monthly_cap_usd = 10.0
max_per_run_usd = 1.0
"#,
        WorkflowFormat::Toml,
    )
    .unwrap();

    let mut wf = Workflow::from_yaml_str(
        r#"
version: "2"
name: "budget-test"
owner_department: "dept-engineering"
agents:
  m: { type: "mock", output: "ok" }
tasks:
  - id: "cheap_step"
    agent: "m"
    estimated_cost_usd: 0.60
  - id: "expensive_step"
    agent: "m"
    depends_on: ["cheap_step"]
    estimated_cost_usd: 0.60
  - id: "downstream"
    agent: "m"
    depends_on: ["expensive_step"]
"#,
    )
    .unwrap();
    wf.budget_policy = Some(budget);

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path()));
    let orch = Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), store.clone());

    let state = orch
        .run(
            &wf,
            RunOptions {
                run_id: Some("budget-run-1".into()),
                ..RunOptions::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();

    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.tasks["cheap_step"].status, TaskStatus::Succeeded);
    assert_eq!(state.tasks["expensive_step"].status, TaskStatus::Failed);
    assert!(
        state.tasks["expensive_step"]
            .error
            .as_deref()
            .unwrap_or("")
            .contains("budget blocked")
    );
    assert_eq!(state.tasks["downstream"].status, TaskStatus::Skipped);

    let summary = BudgetLedger::new(tmp.path())
        .summarize_current_month(Utc::now())
        .unwrap();
    assert!((summary["dept-engineering"].monthly_spent_usd - 0.60).abs() < 1e-6);

    let cards = EvalStore::new(tmp.path()).scorecards().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].total_tasks, 1);
    assert!((cards[0].avg_score - 100.0).abs() < 1e-6);
}
