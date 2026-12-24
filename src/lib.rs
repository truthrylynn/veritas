//! `veritas` — lightweight agent orchestration library and CLI.

pub mod agent;
pub mod approval;
pub mod artifact;
pub mod bootstrap;
pub mod briefing;
pub mod budget;
pub mod cancel;
pub mod cli;
pub mod dag;
#[cfg(feature = "desktop")]
pub mod desktop;
pub mod error;
pub mod eval;
pub mod event;
pub mod model;
pub mod okr;
pub mod orchestrator;
pub mod org;
pub mod prompt_coach;
pub mod store;
pub mod template;
pub mod ui;
pub mod work_order;

pub use agent::{
    AgentRegistry, AgentRequest, AgentResponse, AgentRunner, HttpLlmAgent, SubprocessJsonRpcAgent,
};
pub use approval::{
    ApprovalDecisionKind, ApprovalMode, ApprovalPolicyRule, ApprovalRecord, ApprovalStatus,
    ApprovalStore, AuthorityPolicySpec, SignerDecision, apply_authority_policy,
};
pub use artifact::{ArtifactRef, ArtifactSpec, ArtifactStore, sha256_hex};
pub use bootstrap::{BootstrapResult, CompanyPreset, bootstrap_company, render_org_chart};
pub use briefing::{
    ApprovalDossierItem, BriefingFormat, RunBriefing, TaskProgressItem, build_run_briefing,
    collect_pending_approvals, format_pending_approvals, format_run_briefing,
};
pub use budget::{
    BudgetCheckOutcome, BudgetLedger, BudgetPolicySpec, CostEntry, DepartmentBudgetCap,
    DepartmentSpendSummary,
};
pub use cancel::CancelToken;
pub use error::{AgentError, StoreError, TemplateError, ValidationError, VeritasError};
pub use eval::{EvalRecord, EvalStore, RoleScorecard};
pub use event::{EventBus, EventEnvelope, EventSink, RunEvent};
pub use model::*;
pub use okr::{
    KeyResultSpec, KeyResultStatus, KpiMetricKind, ObjectiveSpec, ObjectiveStatus, OkrReport,
    OkrSpec, project_okrs,
};
pub use orchestrator::{Orchestrator, ResumeOptions, RunOptions};
pub use org::{CompanySpec, OrgSummary, RaciBinding, compile_workflow_with_org, validate_company};
pub use prompt_coach::{
    ClarifyingQuestion, CompiledPrompt, DimensionScore, MAX_CLARIFYING_QUESTIONS, PromptAnalysis,
    PromptDimension, PromptRefinementInput, TaskPromptLint, WorkflowPromptLintReport,
    analyze_prompt, compile_prompt, format_prompt_analysis, lint_workflow_prompts,
};
pub use store::RunStore;
pub use ui::{
    HttpRequest, HttpResponse, UiConfig, UiState, handle_http_request, validate_loopback_host,
};
pub use work_order::{WorkOrder, WorkOrderStatus, WorkOrderStore};
