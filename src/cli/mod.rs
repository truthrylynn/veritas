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
use crate::budget::{BudgetLedger, BudgetPolicySpec};
use crate::cancel::CancelToken;
use crate::dag::{resolve_agent_name, validate_and_plan};
use crate::error::{ValidationError, VeritasError};
use crate::eval::EvalStore;
use crate::model::{RunStatus, Workflow};
use crate::okr::{OkrSpec, project_okrs};
use crate::orchestrator::{Orchestrator, ResumeOptions, RunOptions};
use crate::org::{CompanySpec, compile_workflow_with_org, validate_company};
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
            comment,
        } => {
            let orchestrator =
                Orchestrator::new(Arc::new(AgentRegistry::with_defaults()), Arc::new(store));
            let rec = orchestrator.decide_approval(
                &run_id,
                &task_id,
                &by,
                ApprovalDecisionKind::Approved,
                comment,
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
            let wo_store = WorkOrderStore::new(store.root_dir());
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
                                "{}\tstatus={}\tsop={}\ttitle={}",
                                wo.ticket_id,
                                wo.status.as_str(),
                                wo.sop_path.display(),
                                wo.title
                            );
                        }
                    }
                    Ok(0)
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
