use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use veritas::{
    AgentRegistry, ArtifactStore, CancelToken, CompanySpec, Orchestrator, RunOptions, RunStatus,
    RunStore, Workflow, compile_workflow_with_org, dag::validate_and_plan,
};

#[tokio::test]
async fn org_compiled_workflow_runs_with_content_addressed_artifacts() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let company = CompanySpec::from_path(&manifest_dir.join("examples/company.yaml")).unwrap();
    let raw_wf = Workflow::from_path(&manifest_dir.join("examples/sop-feature.yaml")).unwrap();
    let compiled = compile_workflow_with_org(&raw_wf, &company).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(RunStore::new(tmp.path()));
    let orch = Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), store.clone());

    let state = orch
        .run(
            &compiled,
            RunOptions {
                run_id: Some("org-art-run-1".into()),
                base_working_dir: manifest_dir,
                ..RunOptions::default()
            },
            CancelToken::new(),
            None,
        )
        .await
        .unwrap();

    assert_eq!(state.status, RunStatus::Succeeded);

    let art_store = ArtifactStore::new(tmp.path());
    let idx = art_store.load_run_index("org-art-run-1").unwrap();
    assert!(idx.contains_key("rfc_doc"));
    assert!(idx.contains_key("impl_report"));
    assert_eq!(idx["rfc_doc"].task_id, "draft_rfc");
    assert_eq!(idx["impl_report"].task_id, "implement");

    let (impl_out, _) = store
        .load_task_output("org-art-run-1", "implement")
        .unwrap();
    assert!(impl_out.contains("role-engineer"));
    assert!(impl_out.contains("dept-engineering"));
    assert!(impl_out.contains("RFC-001"));

    let (ci_out, _) = store
        .load_task_output("org-art-run-1", "verify_ci")
        .unwrap();
    assert!(ci_out.contains(&idx["rfc_doc"].sha256));
    assert!(ci_out.contains(&idx["impl_report"].blob_path.display().to_string()));
}

#[test]
fn non_ancestor_artifact_ref_is_rejected_statically() {
    let wf_yaml = r#"
version: "2"
name: "bad-artifact-ref"
agents:
  m: { type: "mock", output: "ok" }
tasks:
  - id: "a"
    agent: "m"
    produces: [{ name: "doc_a" }]
  - id: "b"
    agent: "m"
    prompt: "read {{artifacts.doc_a.path}}"
"#;
    let wf = Workflow::from_yaml_str(wf_yaml).unwrap();
    let err = validate_and_plan(&wf, &BTreeMap::new())
        .unwrap_err()
        .to_string();
    assert!(err.contains("not an upstream dependency"), "got: {err}");
}
