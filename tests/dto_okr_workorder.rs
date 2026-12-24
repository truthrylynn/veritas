use std::path::PathBuf;
use std::sync::Arc;

use veritas::{
    AgentRegistry, BudgetLedger, CancelToken, CompanySpec, EvalStore, OkrSpec, Orchestrator,
    RunOptions, RunStatus, RunStore, Workflow, compile_workflow_with_org, project_okrs,
};

#[tokio::test]
async fn okr_projects_live_metrics_from_runs_and_evals() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let company = CompanySpec::from_path(&manifest_dir.join("examples/company.yaml")).unwrap();
    let raw = Workflow::from_path(&manifest_dir.join("examples/sop-feature.yaml")).unwrap();
    let compiled = compile_workflow_with_org(&raw, &company).unwrap();
    let okr_spec = OkrSpec::from_path(&manifest_dir.join("examples/okr-2026-q4.yaml")).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path()));
    let orch = Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), store.clone());

    let state = orch
        .run(
            &compiled,
            RunOptions {
                run_id: Some("okr-run-1".into()),
                base_working_dir: manifest_dir,
                ..RunOptions::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(state.status, RunStatus::Succeeded);

    let report = project_okrs(
        &okr_spec,
        &store,
        &EvalStore::new(tmp.path()),
        &BudgetLedger::new(tmp.path()),
    )
    .unwrap();

    assert_eq!(report.quarter, "2026-Q4");
    assert_eq!(report.completed_runs, 1);
    assert_eq!(report.total_eval_tasks, 3);
    assert_eq!(report.objectives.len(), 1);
    assert!(
        report.objectives[0]
            .key_results
            .iter()
            .all(|kr| kr.on_track)
    );
}
