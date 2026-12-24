use std::path::PathBuf;
use std::sync::Arc;

use veritas::{
    AgentRegistry, ApprovalDecisionKind, ApprovalStatus, ApprovalStore, AuthorityPolicySpec,
    CancelToken, CompanySpec, Orchestrator, ResumeOptions, RunOptions, RunStatus, RunStore,
    TaskStatus, Workflow, apply_authority_policy, compile_workflow_with_org,
};

#[tokio::test]
async fn approval_gate_suspends_then_resumes_after_quorum_approval() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let company = CompanySpec::from_path(&manifest_dir.join("examples/company.yaml")).unwrap();
    let policy =
        AuthorityPolicySpec::from_path(&manifest_dir.join("examples/authority.toml")).unwrap();
    let raw = Workflow::from_path(&manifest_dir.join("examples/sop-approval.yaml")).unwrap();
    let wf = compile_workflow_with_org(&raw, &company).unwrap();
    let wf = apply_authority_policy(&wf, &policy).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path()));
    let orch = Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), store.clone());

    // 1. Initial run: draft_rfc + tier0 auto gate succeed, then suspend at rfc_review_gate
    let state = orch
        .run(
            &wf,
            RunOptions {
                run_id: Some("gate-run-1".into()),
                base_working_dir: manifest_dir.clone(),
                ..RunOptions::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();

    assert_eq!(state.status, RunStatus::WaitingApproval);
    assert_eq!(state.tasks["draft_rfc"].status, TaskStatus::Succeeded);
    assert_eq!(state.tasks["lint_auto_gate"].status, TaskStatus::Succeeded);
    assert_eq!(
        state.tasks["rfc_review_gate"].status,
        TaskStatus::WaitingApproval
    );
    assert_eq!(state.tasks["implement"].status, TaskStatus::Pending);

    let approval_store = ApprovalStore::new(tmp.path());
    let rec = approval_store
        .load("gate-run-1", "rfc_review_gate")
        .unwrap();
    assert_eq!(rec.status, ApprovalStatus::Pending);
    assert!(rec.summary.contains("RFC 승인 요청"));

    // 2. Human approves gate
    let updated = orch
        .decide_approval(
            "gate-run-1",
            "rfc_review_gate",
            "lead@veritas.local",
            ApprovalDecisionKind::Approved,
            Some("LGTM".into()),
        )
        .unwrap();
    assert_eq!(updated.status, ApprovalStatus::Approved);

    // 3. Resume runs downstream `implement` and finishes Succeeded
    let resumed = orch
        .resume(
            "gate-run-1",
            ResumeOptions {
                base_working_dir: Some(manifest_dir),
                ..ResumeOptions::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();

    assert_eq!(resumed.status, RunStatus::Succeeded);
    assert_eq!(
        resumed.tasks["rfc_review_gate"].status,
        TaskStatus::Succeeded
    );
    assert_eq!(resumed.tasks["implement"].status, TaskStatus::Succeeded);
}

#[tokio::test]
async fn rejected_approval_gate_fails_run_and_skips_downstream_on_resume() {
    let wf = Workflow::from_yaml_str(
        r#"
version: "2"
name: "reject-test"
agents:
  m: { type: "mock", output: "ok" }
tasks:
  - id: "prep"
    agent: "m"
  - id: "gate"
    kind: "approval_gate"
    depends_on: ["prep"]
    approval_quorum: 1
  - id: "deploy"
    agent: "m"
    depends_on: ["gate"]
"#,
    )
    .unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path()));
    let orch = Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), store.clone());

    let state = orch
        .run(
            &wf,
            RunOptions {
                run_id: Some("reject-run-1".into()),
                ..RunOptions::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(state.status, RunStatus::WaitingApproval);

    let rejected = orch
        .decide_approval(
            "reject-run-1",
            "gate",
            "ceo@veritas.local",
            ApprovalDecisionKind::Rejected,
            Some("too risky".into()),
        )
        .unwrap();
    assert_eq!(rejected.status, ApprovalStatus::Rejected);

    let resumed = orch
        .resume(
            "reject-run-1",
            ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(resumed.status, RunStatus::Failed);
    assert_eq!(resumed.tasks["gate"].status, TaskStatus::Failed);
    assert_eq!(resumed.tasks["deploy"].status, TaskStatus::Skipped);
}
