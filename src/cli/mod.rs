//! clap definitions and subcommand dispatch.

pub mod init;
pub mod output;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};
use tokio::sync::mpsc;

use crate::agent::AgentRegistry;
use crate::approval::{
    ApprovalDecisionKind, ApprovalStore, AuthorityPolicySpec, apply_authority_policy,
};
use crate::artifact::ArtifactStore;
use crate::bootstrap::{CompanyPreset, bootstrap_company, render_org_chart};
use crate::briefing::{
    BriefingFormat, build_run_briefing, collect_pending_approvals, format_pending_approvals,
    format_run_briefing,
};
use crate::budget::{BudgetLedger, BudgetPolicySpec};
use crate::cancel::CancelToken;
use crate::dag::{resolve_agent_name, validate_and_plan};
use crate::error::{ValidationError, VeritasError};
use crate::eval::EvalStore;
use crate::model::{RunStatus, Workflow};
use crate::okr::{OkrSpec, project_okrs};
use crate::orchestrator::{Orchestrator, ResumeOptions, RunOptions};
use crate::org::{CompanySpec, compile_workflow_with_org, validate_company};
use crate::prompt_coach::{
    PromptRefinementInput, analyze_prompt, compile_prompt, format_prompt_analysis,
    lint_workflow_prompts,
};
use crate::store::RunStore;
use crate::work_order::{WorkOrder, WorkOrderStatus, WorkOrderStore};

#[derive(Debug, Parser)]
#[command(name = "veritas", version, about = "Lightweight agent orchestration")]
pub struct Cli {
    /// State directory
    #[arg(
        long,
        global = true,
        env = "VERITAS_STATE_DIR",
        default_value = ".veritas"
    )]
    pub state_dir: PathBuf,

    /// Increase log verbosity (-v: info, -vv: debug); logs go to stderr
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Machine-readable JSON on stdout
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a sample workflow file
    Init {
        #[arg(default_value = "veritas.workflow.json")]
        path: PathBuf,
        #[arg(long, default_value = "sample-pipeline")]
        name: String,
        #[arg(long)]
        force: bool,
    },
    /// Validate a workflow definition
    Validate {
        workflow: PathBuf,
        #[arg(long)]
        org: Option<PathBuf>,
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long)]
        budget: Option<PathBuf>,
        #[arg(long = "var", value_parser = parse_kv)]
        vars: Vec<(String, String)>,
    },
    /// Execute a workflow
    Run {
        workflow: PathBuf,
        #[arg(long)]
        org: Option<PathBuf>,
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long)]
        budget: Option<PathBuf>,
        #[arg(short, long)]
        concurrency: Option<usize>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        fail_fast: bool,
        #[arg(long = "var", value_parser = parse_kv)]
        vars: Vec<(String, String)>,
        #[arg(long)]
        run_id: Option<String>,
    },
    /// Resume a failed or cancelled run from incomplete tasks
    Resume {
        /// Run id, unique prefix, or `latest`
        run_id: String,
        #[arg(short, long)]
        concurrency: Option<usize>,
        #[arg(long)]
        fail_fast: bool,
        #[arg(long)]
        force: bool,
        #[arg(long = "var", value_parser = parse_kv)]
        vars: Vec<(String, String)>,
    },
    /// Show a run's state
    Status {
        /// Run id, unique prefix, or `latest`
        run_id: String,
        #[arg(long)]
        events: bool,
    },
    /// List recent runs
    List {
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
        #[arg(long, value_enum)]
        status: Option<StatusArg>,
    },
    /// Org-as-Code company specification commands
    Org {
        #[command(subcommand)]
        command: OrgCommand,
    },
    /// List content-addressed artifacts produced by a run
    Artifacts {
        /// Run id, unique prefix, or `latest`
        run_id: String,
    },
    /// Approve a waiting approval gate in a suspended run
    Approve {
        /// Run id, unique prefix, or `latest`
        run_id: String,
        /// Approval gate task id
        task_id: String,
        /// Approver identity (e.g. ceo@veritas.local)
        #[arg(long)]
        by: String,
        /// Optional Stage 1 TOCTOU packet hash prefix (>= 8 chars) to verify before approving
        #[arg(long)]
        packet_hash: Option<String>,
        /// Optional approval comment
        #[arg(long)]
        comment: Option<String>,
    },
    /// Reject a waiting approval gate in a suspended run
    Reject {
        /// Run id, unique prefix, or `latest`
        run_id: String,
        /// Approval gate task id
        task_id: String,
        /// Rejecting actor identity
        #[arg(long)]
        by: String,
        /// Optional rejection reason
        #[arg(long)]
        comment: Option<String>,
    },
    /// List approval gate records for a run
    Approvals {
        /// Run id, unique prefix, or `latest`
        run_id: String,
    },
    /// FinOps department budget ledger commands
    Budget {
        #[command(subcommand)]
        command: BudgetCommand,
    },
    /// Continuous role evaluation scorecard commands
    Eval {
        #[command(subcommand)]
        command: EvalCommand,
    },
    /// WorkOrder ticket management commands
    WorkOrder {
        #[command(subcommand)]
        command: WorkOrderCommand,
    },
    /// DTO Telemetry & automatic OKR projection commands
    Okr {
        #[command(subcommand)]
        command: OkrCommand,
    },
    /// Prompt Coach: 6-dimension rubric linting, selective clarification & structured compilation
    Prompt {
        #[command(subcommand)]
        command: PromptCommand,
    },
    /// 1-command Company-as-an-App workspace bootstrap
    Company {
        #[command(subcommand)]
        command: CompanyCommand,
    },
    /// Executive Briefing & Pending Approval Dossier (Minimal Explanation Packet)
    Report {
        /// Run id, unique prefix, or `latest` (omit with --pending-approvals)
        run_id: Option<String>,
        /// Show all pending approval gates across waiting runs
        #[arg(long)]
        pending_approvals: bool,
        /// Output format (terminal or markdown)
        #[arg(long, value_enum, default_value_t = ReportFormatArg::Terminal)]
        format: ReportFormatArg,
    },
    /// Launch the embedded local Veritas Control Plane GUI (127.0.0.1 loopback only)
    Ui {
        /// Loopback host to bind (127.0.0.1 or ::1; non-loopback is rejected)
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Local port to bind (0 selects an ephemeral port)
        #[arg(long, default_value_t = 8787)]
        port: u16,
        /// Optional trusted origin allowed to embed the UI in an iframe (e.g. Paseo)
        #[arg(long)]
        allow_embed_origin: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum PromptCommand {
    /// Lint a raw prompt string or all task prompts in a workflow file
    Lint {
        /// Raw prompt text, or path to a workflow file when --workflow is set
        input: String,
        /// Treat input as a workflow YAML/TOML/JSON path and lint all task prompts
        #[arg(long)]
        workflow: bool,
        /// Minimum passing score (0-100)
        #[arg(long, default_value_t = 70)]
        min_score: u8,
    },
    /// Compile a raw prompt into a structured Role-Aware Prompt Contract
    Refine {
        /// Raw user prompt
        prompt: String,
        /// Clarifying answers as KEY=VALUE (keys: goal, context, constraints, output_format, acceptance_criteria, risk_boundary)
        #[arg(long = "answer", value_parser = parse_kv)]
        answers: Vec<(String, String)>,
        /// Optional company.yaml path to inject role mission & tool boundaries
        #[arg(long)]
        org: Option<PathBuf>,
        /// Role id inside --org company spec
        #[arg(long)]
        role: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CompanyCommand {
    /// Scaffold a pre-validated Company OS workspace (company, authority, budgets, SOP, OKR)
    Init {
        /// Target directory to scaffold
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Company preset template
        #[arg(long, value_enum, default_value_t = PresetArg::Startup)]
        preset: PresetArg,
        /// Custom company display name
        #[arg(long)]
        name: Option<String>,
        /// Overwrite existing files
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PresetArg {
    Startup,
    OpsTeam,
    Engineering,
}

impl From<PresetArg> for CompanyPreset {
    fn from(p: PresetArg) -> Self {
        match p {
            PresetArg::Startup => CompanyPreset::Startup,
            PresetArg::OpsTeam => CompanyPreset::OpsTeam,
            PresetArg::Engineering => CompanyPreset::Engineering,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ReportFormatArg {
    Terminal,
    Markdown,
}

impl From<ReportFormatArg> for BriefingFormat {
    fn from(f: ReportFormatArg) -> Self {
        match f {
            ReportFormatArg::Terminal => BriefingFormat::Terminal,
            ReportFormatArg::Markdown => BriefingFormat::Markdown,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum BudgetCommand {
    /// Show current-month department spend summary
    Status,
}

#[derive(Debug, Subcommand)]
pub enum EvalCommand {
    /// Show aggregated role KPI scorecards
    Report,
}

#[derive(Debug, Subcommand)]
pub enum WorkOrderCommand {
    /// Create a new structured WorkOrder ticket
    Create {
        #[arg(long)]
        id: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        sop: PathBuf,
        #[arg(long)]
        org: Option<PathBuf>,
        #[arg(long)]
        policy: Option<PathBuf>,
        #[arg(long)]
        budget: Option<PathBuf>,
        #[arg(long)]
        requester: Option<String>,
        #[arg(long)]
        okr: Option<String>,
    },
    /// List recorded WorkOrder tickets
    List,
    /// Execute a WorkOrder in 1 command (auto-binds SOP, org, policy, budget & tracks status)
    Run {
        /// WorkOrder ticket id
        id: String,
        #[arg(short, long)]
        concurrency: Option<usize>,
        #[arg(long)]
        fail_fast: bool,
        #[arg(long = "var", value_parser = parse_kv)]
        vars: Vec<(String, String)>,
    },
    /// Resume a suspended/failed WorkOrder and synchronize ticket status
    Resume {
        /// WorkOrder ticket id
        id: String,
        #[arg(short, long)]
        concurrency: Option<usize>,
        #[arg(long)]
        fail_fast: bool,
        #[arg(long)]
        force: bool,
        #[arg(long = "var", value_parser = parse_kv)]
        vars: Vec<(String, String)>,
    },
}

#[derive(Debug, Subcommand)]
pub enum OkrCommand {
    /// Project live RunStore/EvalStore/BudgetLedger metrics onto an OKR spec
    Status { okr_file: PathBuf },
}

#[derive(Debug, Subcommand)]
pub enum OrgCommand {
    /// Validate a company.yaml / .toml / .json specification
    Validate { company: PathBuf },
    /// Render an ASCII Org Chart and optional Approval Authority Matrix
    Chart {
        company: PathBuf,
        #[arg(long)]
        policy: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum StatusArg {
    Pending,
    Running,
    WaitingApproval,
    Succeeded,
    Failed,
    Cancelled,
}

impl From<StatusArg> for RunStatus {
    fn from(s: StatusArg) -> Self {
        match s {
            StatusArg::Pending => RunStatus::Pending,
            StatusArg::Running => RunStatus::Running,
            StatusArg::WaitingApproval => RunStatus::WaitingApproval,
            StatusArg::Succeeded => RunStatus::Succeeded,
            StatusArg::Failed => RunStatus::Failed,
            StatusArg::Cancelled => RunStatus::Cancelled,
        }
    }
}

fn parse_kv(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) if !k.is_empty() => Ok((k.to_string(), v.to_string())),
        _ => Err(format!("invalid KEY=VALUE: '{s}'")),
    }
}

fn load_workflow(
    path: &Path,
    org: Option<&Path>,
    policy: Option<&Path>,
    budget: Option<&Path>,
) -> Result<Workflow, VeritasError> {
    let mut wf = Workflow::from_path(path)?;
    if let Some(org_path) = org {
        let company = CompanySpec::from_path(org_path)?;
        wf = compile_workflow_with_org(&wf, &company)?;
    }
    if let Some(policy_path) = policy {
        let authority = AuthorityPolicySpec::from_path(policy_path)?;
        wf = apply_authority_policy(&wf, &authority)?;
    }
    if let Some(budget_path) = budget {
        let budget_spec = BudgetPolicySpec::from_path(budget_path)?;
        wf.budget_policy = Some(budget_spec);
    }
    Ok(wf)
}

fn print_json(v: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(v).expect("serializable"));
}

fn exit_code_for(status: RunStatus) -> u8 {
    match status {
        RunStatus::Succeeded => 0,
        RunStatus::WaitingApproval => 4,
        RunStatus::Cancelled => 130,
        _ => 1,
    }
}

/// Executes the parsed CLI and returns the process exit code.
pub async fn execute(cli: Cli) -> Result<u8, VeritasError> {
    let store = RunStore::new(cli.state_dir.clone());
    match cli.command {
        Command::Init { path, name, force } => {
            init::write_sample(&path, &name, force)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "path": path.display().to_string(),
                    "workflow_name": name,
                }));
            } else {
                println!(
                    "Created workflow '{name}' at {}\nNext: veritas validate {0}",
                    path.display()
                );
            }
            Ok(0)
        }
        Command::Validate {
            workflow,
            org,
            policy,
            budget,
            vars,
        } => {
            let vars: BTreeMap<String, String> = vars.into_iter().collect();
            let result = load_workflow(
                &workflow,
                org.as_deref(),
                policy.as_deref(),
                budget.as_deref(),
            )
            .and_then(|wf| {
                let plan = validate_and_plan(&wf, &vars)?;
                Ok((wf, plan))
            });
            match result {
                Ok((wf, plan)) => {
                    if cli.json {
                        print_json(&serde_json::json!({
                            "valid": true,
                            "workflow_name": wf.name,
                            "task_count": plan.task_map.len(),
                            "topological_order": plan.topological_order,
                            "layers": plan.layers,
                        }));
                    } else {
                        print!("{}", output::format_validate(&wf, &plan));
                    }
                    Ok(0)
                }
                Err(e) => {
                    if cli.json && matches!(e, VeritasError::Validation(_)) {
                        print_json(&serde_json::json!({"valid": false, "error": e.to_string()}));
                    }
                    Err(e)
                }
            }
        }
        Command::Run {
            workflow: path,
            org,
            policy,
            budget,
            concurrency,
            dry_run,
            fail_fast,
            vars,
            run_id,
        } => {
            let wf = load_workflow(&path, org.as_deref(), policy.as_deref(), budget.as_deref())?;
            let vars: BTreeMap<String, String> = vars.into_iter().collect();
            let plan = validate_and_plan(&wf, &vars)?;
            let eff_concurrency = concurrency.unwrap_or(wf.defaults.concurrency);
            if eff_concurrency < 1 {
                return Err(ValidationError::InvalidConcurrency(eff_concurrency).into());
            }
            if dry_run {
                if cli.json {
                    let layers: Vec<Vec<serde_json::Value>> = plan
                        .layers
                        .iter()
                        .map(|l| {
                            l.iter()
                                .map(|id| {
                                    let t = &plan.task_map[id];
                                    let retry = t.retry.as_ref().unwrap_or(&wf.defaults.retry);
                                    serde_json::json!({
                                        "task_id": id,
                                        "agent": resolve_agent_name(&wf, t),
                                        "timeout_secs": t.timeout_secs.unwrap_or(wf.defaults.timeout_secs),
                                        "retry": retry,
                                        "depends_on": t.depends_on,
                                        "allow_failure": t.allow_failure,
                                    })
                                })
                                .collect()
                        })
                        .collect();
                    print_json(&serde_json::json!({
                        "dry_run": true,
                        "workflow_name": wf.name,
                        "task_count": plan.task_map.len(),
                        "concurrency": eff_concurrency,
                        "topological_order": plan.topological_order,
                        "layers": layers,
                    }));
                } else {
                    print!("{}", output::format_dry_run(&wf, &plan, eff_concurrency));
                }
                return Ok(0);
            }

            let base = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let base = std::fs::canonicalize(&base).unwrap_or(base);
            let orchestrator =
                Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), Arc::new(store));
            let cancel = CancelToken::new();
            spawn_signal_listener(cancel.clone());

            let (tx, mut rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    eprintln!("{}", output::format_event_line(&ev));
                }
            });
            let state = orchestrator
                .run(
                    &wf,
                    RunOptions {
                        run_id,
                        workflow_path: Some(path.clone()),
                        concurrency,
                        fail_fast: fail_fast.then_some(true),
                        vars,
                        base_working_dir: base,
                    },
                    cancel,
                    Some(tx),
                )
                .await;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), printer).await;
            let state = state?;
            let _ = WorkOrderStore::new(&cli.state_dir).sync_from_run(&state.run_id, state.status);
            if cli.json {
                print_json(&serde_json::to_value(&state).expect("serializable"));
            } else {
                print!("{}", output::format_run_summary(&state));
            }
            Ok(exit_code_for(state.status))
        }
        Command::Resume {
            run_id,
            concurrency,
            fail_fast,
            force,
            vars,
        } => {
            let vars: BTreeMap<String, String> = vars.into_iter().collect();
            let orchestrator =
                Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), Arc::new(store));
            let cancel = CancelToken::new();
            spawn_signal_listener(cancel.clone());

            let (tx, mut rx) = mpsc::unbounded_channel();
            let printer = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    eprintln!("{}", output::format_event_line(&ev));
                }
            });
            let state = orchestrator
                .resume(
                    &run_id,
                    ResumeOptions {
                        concurrency,
                        fail_fast: fail_fast.then_some(true),
                        force,
                        vars,
                        base_working_dir: None,
                    },
                    cancel,
                    Some(tx),
                )
                .await;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), printer).await;
            let state = state?;
            let _ = WorkOrderStore::new(&cli.state_dir).sync_from_run(&state.run_id, state.status);
            if cli.json {
                print_json(&serde_json::to_value(&state).expect("serializable"));
            } else {
                print!("{}", output::format_run_summary(&state));
            }
            Ok(exit_code_for(state.status))
        }
        Command::Status { run_id, events } => {
            let state = store.load_state(&run_id)?;
            let evs = if events {
                Some(store.load_events(&state.run_id)?)
            } else {
                None
            };
            if cli.json {
                let mut v = serde_json::json!({ "state": state });
                if let Some(e) = &evs {
                    v["events"] = serde_json::to_value(e).expect("serializable");
                }
                print_json(&v);
            } else {
                print!("{}", output::format_status(&state));
                if let Some(e) = &evs {
                    println!("\nEvents:");
                    print!("{}", output::format_events(e));
                }
            }
            Ok(0)
        }
        Command::List { limit, status } => {
            let runs = store.list_runs(status.map(Into::into), limit)?;
            if cli.json {
                print_json(&serde_json::json!({ "runs": runs }));
            } else if runs.is_empty() {
                println!("No runs found.");
            } else {
                print!("{}", output::format_list(&runs));
            }
            Ok(0)
        }
        Command::Org { command } => match command {
            OrgCommand::Validate { company } => {
                let result = CompanySpec::from_path(&company).and_then(|c| {
                    let summary = validate_company(&c)?;
                    Ok(summary)
                });
                match result {
                    Ok(summary) => {
                        if cli.json {
                            print_json(&serde_json::json!({
                                "valid": true,
                                "summary": summary,
                            }));
                        } else {
                            println!(
                                "Org '{}' ({}) is valid: {} department(s), {} team(s), {} role(s), {} human group(s)",
                                summary.company_name,
                                summary.company_id,
                                summary.department_count,
                                summary.team_count,
                                summary.role_count,
                                summary.human_group_count
                            );
                        }
                        Ok(0)
                    }
                    Err(e) => {
                        if cli.json && matches!(e, VeritasError::Validation(_)) {
                            print_json(
                                &serde_json::json!({"valid": false, "error": e.to_string()}),
                            );
                        }
                        Err(e)
                    }
                }
            }
            OrgCommand::Chart { company, policy } => {
                let spec = CompanySpec::from_path(&company)?;
                validate_company(&spec)?;
                let pol = match policy {
                    Some(p) => Some(AuthorityPolicySpec::from_path(&p)?),
                    None => None,
                };
                let chart = render_org_chart(&spec, pol.as_ref());
                if cli.json {
                    print_json(&serde_json::json!({
                        "company": spec.metadata,
                        "departments": spec.departments.len(),
                        "roles": spec.roles.len(),
                        "chart": chart,
                    }));
                } else {
                    print!("{chart}");
                }
                Ok(0)
            }
        },
        Command::Artifacts { run_id } => {
            let resolved = store.resolve_run_id(&run_id)?;
            let artifacts = ArtifactStore::new(store.root_dir()).load_run_index(&resolved)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "run_id": resolved,
                    "artifacts": artifacts,
                }));
            } else if artifacts.is_empty() {
                println!("No artifacts found for run '{resolved}'.");
            } else {
                for (name, a) in &artifacts {
                    println!(
                        "{name}\ttask={}\tsize={}B\tsha256={}\tpath={}",
                        a.task_id,
                        a.size_bytes,
                        &a.sha256[..12],
                        a.blob_path.display()
                    );
                }
            }
            Ok(0)
        }
        Command::Approve {
            run_id,
            task_id,
            by,
            packet_hash,
            comment,
        } => {
            let orchestrator =
                Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), Arc::new(store));
            let rec = orchestrator.decide_approval_with_hash(
                &run_id,
                &task_id,
                &by,
                ApprovalDecisionKind::Approved,
                comment,
                packet_hash.as_deref(),
            )?;
            if cli.json {
                print_json(&serde_json::to_value(&rec).expect("serializable"));
            } else {
                println!(
                    "Gate '{}' on run '{}' -> {} ({}/{} approvals)",
                    rec.gate_id,
                    rec.run_id,
                    rec.status.as_str(),
                    rec.decisions
                        .iter()
                        .filter(|d| d.decision == ApprovalDecisionKind::Approved)
                        .count(),
                    rec.required_quorum
                );
            }
            Ok(0)
        }
        Command::Reject {
            run_id,
            task_id,
            by,
            comment,
        } => {
            let orchestrator =
                Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), Arc::new(store));
            let rec = orchestrator.decide_approval(
                &run_id,
                &task_id,
                &by,
                ApprovalDecisionKind::Rejected,
                comment,
            )?;
            if cli.json {
                print_json(&serde_json::to_value(&rec).expect("serializable"));
            } else {
                println!(
                    "Gate '{}' on run '{}' -> rejected by {}",
                    rec.gate_id, rec.run_id, by
                );
            }
            Ok(0)
        }
        Command::Approvals { run_id } => {
            let resolved = store.resolve_run_id(&run_id)?;
            let records = ApprovalStore::new(store.root_dir()).load_all(&resolved)?;
            if cli.json {
                print_json(&serde_json::json!({
                    "run_id": resolved,
                    "approvals": records,
                }));
            } else if records.is_empty() {
                println!("No approval gates found for run '{resolved}'.");
            } else {
                for (gate_id, rec) in &records {
                    println!(
                        "{gate_id}\tstatus={}\tquorum={}/{}\thash={}\tsummary={}",
                        rec.status.as_str(),
                        rec.decisions
                            .iter()
                            .filter(|d| d.decision == ApprovalDecisionKind::Approved)
                            .count(),
                        rec.required_quorum,
                        &rec.packet_hash[..12.min(rec.packet_hash.len())],
                        rec.summary
                    );
                }
            }
            Ok(0)
        }
        Command::Budget { command } => match command {
            BudgetCommand::Status => {
                let summary = BudgetLedger::new(store.root_dir())
                    .summarize_current_month(chrono::Utc::now())?;
                if cli.json {
                    print_json(&serde_json::json!({ "departments": summary }));
                } else if summary.is_empty() {
                    println!("No budget ledger entries recorded for current month.");
                } else {
                    for (dept, s) in &summary {
                        println!(
                            "{dept}\tmonthly=${:.4}\tdaily=${:.4}\ttokens_in={}\ttokens_out={}\tentries={}",
                            s.monthly_spent_usd,
                            s.daily_spent_usd,
                            s.total_tokens_in,
                            s.total_tokens_out,
                            s.entries
                        );
                    }
                }
                Ok(0)
            }
        },
        Command::Eval { command } => match command {
            EvalCommand::Report => {
                let cards = EvalStore::new(store.root_dir()).scorecards()?;
                if cli.json {
                    print_json(&serde_json::json!({ "scorecards": cards }));
                } else if cards.is_empty() {
                    println!("No evaluation records found.");
                } else {
                    for c in &cards {
                        println!(
                            "{}\ttasks={}\tcompletion={:.0}%\trework={:.0}%\tavg_score={:.1}\tavg_cost=${:.4}",
                            c.role_id,
                            c.total_tasks,
                            c.completion_rate * 100.0,
                            c.rework_rate * 100.0,
                            c.avg_score,
                            c.avg_cost_per_task_usd
                        );
                    }
                }
                Ok(0)
            }
        },
        Command::WorkOrder { command } => {
            let wo_store = WorkOrderStore::new(&cli.state_dir);
            match command {
                WorkOrderCommand::Create {
                    id,
                    title,
                    sop,
                    org,
                    policy,
                    budget,
                    requester,
                    okr,
                } => {
                    let now = chrono::Utc::now();
                    let wo = WorkOrder {
                        ticket_id: id,
                        title,
                        sop_path: sop,
                        org_path: org,
                        policy_path: policy,
                        budget_path: budget,
                        requester,
                        linked_okr: okr,
                        run_id: None,
                        status: WorkOrderStatus::Open,
                        created_at: now,
                        updated_at: now,
                    };
                    let path = wo_store.save(&wo)?;
                    if cli.json {
                        print_json(&serde_json::to_value(&wo).expect("serializable"));
                    } else {
                        println!(
                            "Created WorkOrder '{}' ({}) at {}",
                            wo.ticket_id,
                            wo.title,
                            path.display()
                        );
                    }
                    Ok(0)
                }
                WorkOrderCommand::List => {
                    let list = wo_store.list()?;
                    if cli.json {
                        print_json(&serde_json::json!({ "work_orders": list }));
                    } else if list.is_empty() {
                        println!("No work orders found.");
                    } else {
                        for wo in &list {
                            println!(
                                "{}\tstatus={}\trun={}\tsop={}\ttitle={}",
                                wo.ticket_id,
                                wo.status.as_str(),
                                wo.run_id.as_deref().unwrap_or("-"),
                                wo.sop_path.display(),
                                wo.title
                            );
                        }
                    }
                    Ok(0)
                }
                WorkOrderCommand::Run {
                    id,
                    concurrency,
                    fail_fast,
                    vars,
                } => {
                    let mut wo = wo_store.load(&id)?;
                    let wf = load_workflow(
                        &wo.sop_path,
                        wo.org_path.as_deref(),
                        wo.policy_path.as_deref(),
                        wo.budget_path.as_deref(),
                    )?;
                    let vars: BTreeMap<String, String> = vars.into_iter().collect();
                    wo.status = WorkOrderStatus::InProgress;
                    wo.updated_at = chrono::Utc::now();
                    wo_store.save(&wo)?;

                    let cancel = CancelToken::new();
                    spawn_signal_listener(cancel.clone());
                    let orchestrator = Orchestrator::new(
                        Arc::new(AgentRegistry::with_defaults()),
                        Arc::new(store.clone()),
                    );
                    let (obs_tx, mut obs_rx) = mpsc::unbounded_channel();
                    let quiet_stream = cli.json;
                    let printer = tokio::spawn(async move {
                        while let Some(ev) = obs_rx.recv().await {
                            if !quiet_stream {
                                eprintln!("{}", output::format_event_line(&ev));
                            }
                        }
                    });
                    let base_working_dir = std::env::current_dir()?;
                    let state = orchestrator
                        .run(
                            &wf,
                            RunOptions {
                                vars,
                                concurrency,
                                fail_fast: if fail_fast { Some(true) } else { None },
                                run_id: None,
                                workflow_path: Some(wo.sop_path.clone()),
                                base_working_dir,
                            },
                            cancel,
                            Some(obs_tx),
                        )
                        .await;
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), printer).await;
                    let state = state?;

                    wo.run_id = Some(state.run_id.clone());
                    wo.status = match state.status {
                        RunStatus::Succeeded => WorkOrderStatus::Completed,
                        RunStatus::WaitingApproval => WorkOrderStatus::WaitingApproval,
                        RunStatus::Failed | RunStatus::Cancelled => WorkOrderStatus::Failed,
                        RunStatus::Pending | RunStatus::Running => WorkOrderStatus::InProgress,
                    };
                    wo.updated_at = chrono::Utc::now();
                    wo_store.save(&wo)?;

                    let briefing = build_run_briefing(&store, &state.run_id)?;
                    if cli.json {
                        print_json(&serde_json::json!({
                            "work_order": wo,
                            "briefing": briefing,
                        }));
                    } else {
                        println!(
                            "WorkOrder '{}' -> status={}\n",
                            wo.ticket_id,
                            wo.status.as_str()
                        );
                        print!(
                            "{}",
                            format_run_briefing(&briefing, BriefingFormat::Terminal)
                        );
                    }
                    Ok(exit_code_for(state.status))
                }
                WorkOrderCommand::Resume {
                    id,
                    concurrency,
                    fail_fast,
                    force,
                    vars,
                } => {
                    let mut wo = wo_store.load(&id)?;
                    let Some(run_id) = wo.run_id.clone() else {
                        return Err(VeritasError::Validation(ValidationError::InvalidPolicy(
                            format!("work order '{id}' has no associated run_id to resume"),
                        )));
                    };
                    let vars: BTreeMap<String, String> = vars.into_iter().collect();
                    let cancel = CancelToken::new();
                    spawn_signal_listener(cancel.clone());
                    let orchestrator = Orchestrator::new(
                        Arc::new(AgentRegistry::with_defaults()),
                        Arc::new(store.clone()),
                    );
                    let (obs_tx, mut obs_rx) = mpsc::unbounded_channel();
                    let quiet_stream = cli.json;
                    let printer = tokio::spawn(async move {
                        while let Some(ev) = obs_rx.recv().await {
                            if !quiet_stream {
                                eprintln!("{}", output::format_event_line(&ev));
                            }
                        }
                    });
                    let state = orchestrator
                        .resume(
                            &run_id,
                            ResumeOptions {
                                concurrency,
                                fail_fast: if fail_fast { Some(true) } else { None },
                                force,
                                vars,
                                base_working_dir: None,
                            },
                            cancel,
                            Some(obs_tx),
                        )
                        .await;
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), printer).await;
                    let state = state?;

                    wo.status = match state.status {
                        RunStatus::Succeeded => WorkOrderStatus::Completed,
                        RunStatus::WaitingApproval => WorkOrderStatus::WaitingApproval,
                        RunStatus::Failed | RunStatus::Cancelled => WorkOrderStatus::Failed,
                        RunStatus::Pending | RunStatus::Running => WorkOrderStatus::InProgress,
                    };
                    wo.updated_at = chrono::Utc::now();
                    wo_store.save(&wo)?;

                    let briefing = build_run_briefing(&store, &state.run_id)?;
                    if cli.json {
                        print_json(&serde_json::json!({
                            "work_order": wo,
                            "briefing": briefing,
                        }));
                    } else {
                        println!(
                            "WorkOrder '{}' resumed -> status={}\n",
                            wo.ticket_id,
                            wo.status.as_str()
                        );
                        print!(
                            "{}",
                            format_run_briefing(&briefing, BriefingFormat::Terminal)
                        );
                    }
                    Ok(exit_code_for(state.status))
                }
            }
        }
        Command::Okr { command } => match command {
            OkrCommand::Status { okr_file } => {
                let spec = OkrSpec::from_path(&okr_file)?;
                let report = project_okrs(
                    &spec,
                    &store,
                    &EvalStore::new(store.root_dir()),
                    &BudgetLedger::new(store.root_dir()),
                )?;
                if cli.json {
                    print_json(&serde_json::to_value(&report).expect("serializable"));
                } else {
                    println!(
                        "OKR Report ({})  runs={}/{}  eval_tasks={}  monthly_spend=${:.4}",
                        report.quarter,
                        report.completed_runs,
                        report.total_runs,
                        report.total_eval_tasks,
                        report.monthly_spend_usd
                    );
                    for obj in &report.objectives {
                        println!("\n[{}] {}", obj.id, obj.title);
                        for kr in &obj.key_results {
                            println!(
                                "  - {} ({}): {:.2} / {:.2}{}  [{:.0}% | {}]",
                                kr.id,
                                kr.title,
                                kr.current,
                                kr.target,
                                kr.unit,
                                kr.progress_pct,
                                if kr.on_track { "ON_TRACK" } else { "AT_RISK" }
                            );
                        }
                    }
                }
                Ok(0)
            }
        },
        Command::Prompt { command } => match command {
            PromptCommand::Lint {
                input,
                workflow,
                min_score,
            } => {
                if workflow {
                    let wf = Workflow::from_path(Path::new(&input))?;
                    let report = lint_workflow_prompts(&wf, min_score);
                    if cli.json {
                        print_json(&serde_json::to_value(&report).expect("serializable"));
                    } else {
                        println!(
                            "Workflow Prompt Lint '{}'  checked={}  avg_score={:.1}  failing={} (threshold={})",
                            report.workflow_name,
                            report.total_tasks_checked,
                            report.average_score,
                            report.failing_tasks,
                            report.min_score_threshold
                        );
                        for t in &report.tasks {
                            println!(
                                "  - {:<22} score={:>3}/100 ({}) ready={} missing=[{}]",
                                t.task_id,
                                t.score,
                                t.grade,
                                t.ready,
                                t.missing_dimensions.join(", ")
                            );
                        }
                    }
                    Ok(if report.failing_tasks == 0 { 0 } else { 1 })
                } else {
                    let analysis = analyze_prompt(&input);
                    let passed = analysis.score >= min_score && analysis.vague_terms.is_empty();
                    if cli.json {
                        print_json(&serde_json::to_value(&analysis).expect("serializable"));
                    } else {
                        print!("{}", format_prompt_analysis(&analysis));
                    }
                    Ok(if passed { 0 } else { 1 })
                }
            }
            PromptCommand::Refine {
                prompt,
                answers,
                org,
                role,
            } => {
                let mut req = PromptRefinementInput {
                    raw_prompt: prompt,
                    answers: answers.into_iter().collect(),
                    ..Default::default()
                };
                if let (Some(org_path), Some(role_id)) = (org, role) {
                    let company = CompanySpec::from_path(&org_path)?;
                    validate_company(&company)?;
                    let spec = company.roles.get(&role_id).ok_or_else(|| {
                        VeritasError::Validation(ValidationError::InvalidOrg(format!(
                            "role '{role_id}' not found in {}",
                            org_path.display()
                        )))
                    })?;
                    req = req.with_role(&role_id, spec);
                }
                let compiled = compile_prompt(&req);
                if cli.json {
                    print_json(&serde_json::to_value(&compiled).expect("serializable"));
                } else {
                    println!(
                        "Prompt Refined: user_explicit {}/100 -> {}/100 (contract_coverage={}/100, auto_defaults={})\n",
                        compiled.before_score,
                        compiled.user_explicit_score,
                        compiled.contract_coverage_score,
                        compiled.applied_defaults.len()
                    );
                    println!("{}", compiled.structured_prompt);
                }
                Ok(0)
            }
        },
        Command::Company { command } => match command {
            CompanyCommand::Init {
                dir,
                preset,
                name,
                force,
            } => {
                let res = bootstrap_company(&dir, preset.into(), name.as_deref(), force)?;
                if cli.json {
                    print_json(&serde_json::to_value(&res).expect("serializable"));
                } else {
                    println!(
                        "Bootstrapped Company '{}' (preset={}, validated={}) in {}:",
                        res.company_name,
                        res.preset.as_str(),
                        res.validated,
                        res.output_dir.display()
                    );
                    for f in &res.files {
                        println!("  - {}", f.display());
                    }
                    println!(
                        "\nNext:\n  veritas org chart {0}/company.yaml --policy {0}/authority.toml\n  veritas prompt lint {0}/sop-feature.yaml --workflow",
                        res.output_dir.display()
                    );
                }
                Ok(0)
            }
        },
        Command::Report {
            run_id,
            pending_approvals,
            format,
        } => {
            let fmt: BriefingFormat = format.into();
            if pending_approvals {
                let items = collect_pending_approvals(&store)?;
                if cli.json {
                    print_json(&serde_json::json!({ "pending_approvals": items }));
                } else {
                    print!("{}", format_pending_approvals(&items, fmt));
                }
                Ok(0)
            } else {
                let target = run_id.unwrap_or_else(|| "latest".to_string());
                let briefing = build_run_briefing(&store, &target)?;
                if cli.json {
                    print_json(&serde_json::to_value(&briefing).expect("serializable"));
                } else {
                    print!("{}", format_run_briefing(&briefing, fmt));
                }
                Ok(0)
            }
        }
        Command::Ui {
            host,
            port,
            allow_embed_origin,
        } => {
            crate::ui::serve(
                crate::ui::UiConfig {
                    state_dir: cli.state_dir.clone(),
                    host,
                    port,
                    allow_embed_origin,
                },
                cli.json,
            )
            .await?;
            Ok(0)
        }
    }
}

fn spawn_signal_listener(cancel: CancelToken) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let Ok(mut term) = signal(SignalKind::terminate()) else {
                let _ = tokio::signal::ctrl_c().await;
                cancel.cancel();
                return;
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        eprintln!("signal received, cancelling run...");
        cancel.cancel();
    });
}
