//! End-to-end integration tests for the 10-round debate deliverables:
//! 1. Company Bootstrap & Org Chart (`src/bootstrap.rs`)
//! 2. Prompt Coach 6-dimension linter & Role-Aware compiler (`src/prompt_coach.rs`)
//! 3. Executive Briefing & Pending Approval Dossier (`src/briefing.rs`)

use std::collections::BTreeMap;
use std::sync::Arc;

use veritas::{
    AgentRegistry, ApprovalDecisionKind, AuthorityPolicySpec, BriefingFormat, BudgetPolicySpec,
    CancelToken, CompanyPreset, CompanySpec, Orchestrator, PromptRefinementInput, ResumeOptions,
    RunOptions, RunStatus, RunStore, Workflow, analyze_prompt, apply_authority_policy,
    bootstrap_company, build_run_briefing, collect_pending_approvals, compile_prompt,
    compile_workflow_with_org, format_pending_approvals, format_run_briefing,
    lint_workflow_prompts, render_org_chart,
};

#[tokio::test]
async fn end_to_end_bootstrap_prompt_coach_and_executive_briefing() {
    let tmp = tempfile::tempdir().unwrap();
    let company_dir = tmp.path().join("acme-ops");
    let state_dir = tmp.path().join(".veritas");

    // 1. Bootstrap a complete Company OS workspace in 1 call (Perspective 3)
    let boot = bootstrap_company(
        &company_dir,
        CompanyPreset::OpsTeam,
        Some("Acme Ops"),
        false,
    )
    .expect("bootstrap should self-validate");
    assert!(boot.validated);
    assert_eq!(boot.files.len(), 5);

    let company = CompanySpec::from_path(&company_dir.join("company.yaml")).unwrap();
    let policy = AuthorityPolicySpec::from_path(&company_dir.join("authority.toml")).unwrap();
    let budget = BudgetPolicySpec::from_path(&company_dir.join("budgets.toml")).unwrap();
    let chart = render_org_chart(&company, Some(&policy));
    assert!(chart.contains("Acme Ops"));
    assert!(chart.contains("tier1-lead-review"));

    // 2. Lint workflow prompts & refine a vague prompt with role context (Perspective 2)
    let raw_wf = Workflow::from_path(&company_dir.join("sop-feature.yaml")).unwrap();
    let lint = lint_workflow_prompts(&raw_wf, 70);
    assert_eq!(lint.total_tasks_checked, 3);
    assert_eq!(lint.failing_tasks, 0, "bootstrapped SOP prompts must pass");

    let vague = analyze_prompt("적당히 기능 하나 만들어줘");
    assert!(!vague.ready_to_execute);
    assert_eq!(vague.clarifying_questions.len(), 3);

    let planner = company.roles.get("role-planner").unwrap();
    let mut answers = BTreeMap::new();
    answers.insert("goal".into(), "신규 보고서 커맨드를 구현한다.".into());
    let refined = compile_prompt(
        &PromptRefinementInput {
            raw_prompt: "보고서 만들어줘".into(),
            answers,
            ..Default::default()
        }
        .with_role("role-planner", planner),
    );
    assert!(refined.contract_coverage_score >= 90);
    assert!(refined.user_explicit_score < refined.contract_coverage_score);
    assert!(
        refined
            .structured_prompt
            .contains("Lead Planner & Architect")
    );

    // 3. Run bootstrapped SOP -> suspends at Tier 1 approval gate -> check Briefing & Dossier (Perspective 1 & 3)
    let mut wf = compile_workflow_with_org(&raw_wf, &company).unwrap();
    wf = apply_authority_policy(&wf, &policy).unwrap();
    wf.budget_policy = Some(budget);

    let store = Arc::new(RunStore::new(&state_dir));
    let orch = Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), store.clone());
    let suspended = orch
        .run(&wf, RunOptions::default(), CancelToken::new(), None)
        .await
        .expect("run should suspend cleanly");
    assert_eq!(suspended.status, RunStatus::WaitingApproval);

    let pending = collect_pending_approvals(&store).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].gate_id, "lead_approval_gate");
    assert!(pending[0].approve_command.contains("veritas approve"));

    let dossier_md = format_pending_approvals(&pending, BriefingFormat::Markdown);
    assert!(dossier_md.contains("TOCTOU 해시"));

    let mid_briefing = build_run_briefing(&store, &suspended.run_id).unwrap();
    assert_eq!(mid_briefing.tasks_waiting_approval, 1);
    assert!(mid_briefing.next_action.contains("veritas approve"));

    // 4. Approve gate & resume -> full completion briefing
    orch.decide_approval(
        &suspended.run_id,
        "lead_approval_gate",
        "lead@acme-ops.local",
        ApprovalDecisionKind::Approved,
        Some("LGTM".into()),
    )
    .unwrap();

    let completed = orch
        .resume(
            &suspended.run_id,
            ResumeOptions::default(),
            CancelToken::new(),
            None,
        )
        .await
        .expect("resume should succeed");
    assert_eq!(completed.status, RunStatus::Succeeded);

    let final_briefing = build_run_briefing(&store, &completed.run_id).unwrap();
    assert_eq!(final_briefing.progress_pct, 100);
    assert_eq!(final_briefing.tasks_failed, 0);
    assert!(!final_briefing.artifacts.is_empty());

    let md = format_run_briefing(&final_briefing, BriefingFormat::Markdown);
    assert!(md.contains("Veritas 브리핑"));
    assert!(md.contains("sha256:"));
}
