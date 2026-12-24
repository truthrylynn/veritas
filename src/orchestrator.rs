//! DAG scheduler: concurrency limit, retries, timeouts, failure propagation, cancellation.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinSet;

use crate::agent::{AgentRegistry, AgentRequest, AgentResponse, detect_json};
use crate::approval::{ApprovalDecisionKind, ApprovalRecord, ApprovalStatus, ApprovalStore};
use crate::artifact::{ArtifactRef, ArtifactStore};
use crate::budget::{BudgetCheckOutcome, BudgetLedger, CostEntry};
use crate::cancel::CancelToken;
use crate::dag::{ExecutionPlan, resolve_agent_name, validate_and_plan};
use crate::error::{AgentError, TemplateError, ValidationError, VeritasError};
use crate::eval::{EvalRecord, EvalStore};
use crate::event::{EventBus, EventEnvelope, EventSink, RunEvent};
use crate::model::{
    AgentConfig, AttemptRecord, OutputMode, RetryCondition, RetryPolicy, RunId, RunState,
    RunStatus, TaskId, TaskKind, TaskOutput, TaskState, TaskStatus, Workflow, generate_run_id,
};
use crate::store::RunStore;
use crate::template::{TemplateContext, render_template};

/// Grace period for running tasks to stop after cancellation.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
const PREVIEW_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub run_id: Option<RunId>,
    pub workflow_path: Option<PathBuf>,
    pub concurrency: Option<usize>,
    pub fail_fast: Option<bool>,
    pub vars: BTreeMap<String, String>,
    pub base_working_dir: PathBuf,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            run_id: None,
            workflow_path: None,
            concurrency: None,
            fail_fast: None,
            vars: BTreeMap::new(),
            base_working_dir: PathBuf::from("."),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ResumeOptions {
    pub concurrency: Option<usize>,
    pub fail_fast: Option<bool>,
    pub force: bool,
    pub vars: BTreeMap<String, String>,
    pub base_working_dir: Option<PathBuf>,
}

pub struct Orchestrator {
    registry: Arc<AgentRegistry>,
    store: Arc<RunStore>,
}

/// Deterministic exponential backoff after `failed_attempt` (1-based) failed.
pub fn compute_backoff_ms(policy: &RetryPolicy, failed_attempt: u32) -> u64 {
    let exp = failed_attempt.saturating_sub(1) as i32;
    let raw = (policy.backoff_ms as f64) * policy.backoff_multiplier.powi(exp);
    (raw.round() as u64).min(policy.max_backoff_ms)
}

struct TaskJob {
    bus: Arc<EventBus>,
    registry: Arc<AgentRegistry>,
    run_id: RunId,
    workflow_name: String,
    task_id: TaskId,
    agent_name: String,
    agent_config: AgentConfig,
    prompt: Option<String>,
    extra_args: Vec<String>,
    env: BTreeMap<String, String>,
    working_dir: PathBuf,
    timeout: Duration,
    retry: RetryPolicy,
    upstream: BTreeMap<TaskId, TaskOutput>,
}

enum TaskOutcome {
    Success(AgentResponse),
    Failed {
        error: String,
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    Cancelled,
}

struct TaskResult {
    task_id: TaskId,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    attempts: Vec<AttemptRecord>,
    outcome: TaskOutcome,
}

fn retry_condition(e: &AgentError) -> Option<RetryCondition> {
    match e {
        AgentError::Timeout { .. } => Some(RetryCondition::Timeout),
        AgentError::NonZeroExit { .. } => Some(RetryCondition::NonZeroExit),
        AgentError::SpawnFailed { .. }
        | AgentError::Execution(_)
        | AgentError::RunnerNotFound(_)
        | AgentError::JsonRpc { .. } => Some(RetryCondition::ExecutionError),
        AgentError::HttpStatus { status, .. } => {
            if *status == 429 || *status >= 500 {
                Some(RetryCondition::ExecutionError)
            } else {
                None
            }
        }
        AgentError::InvalidOutput(_) => Some(RetryCondition::InvalidOutput),
        AgentError::Cancelled => None,
    }
}

fn preview(s: &str) -> String {
    if s.len() <= PREVIEW_BYTES {
        return s.to_string();
    }
    let mut end = PREVIEW_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn publish_quiet(bus: &EventBus, ev: RunEvent) {
    if let Err(e) = bus.publish(ev) {
        tracing::warn!("failed to publish event: {e}");
    }
}

async fn run_task(
    job: Result<TaskJob, (String, String)>,
    task_id: TaskId,
    cancel: CancelToken,
    permit: OwnedSemaphorePermit,
    semaphore: Arc<Semaphore>,
) -> TaskResult {
    let mut permit = Some(permit);
    let started_at = Utc::now();
    let job = match job {
        Ok(j) => j,
        Err((_, error)) => {
            return TaskResult {
                task_id,
                started_at,
                finished_at: Utc::now(),
                attempts: Vec::new(),
                outcome: TaskOutcome::Failed {
                    error,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                },
            };
        }
    };
    let max_attempts = job.retry.max_attempts.max(1);
    let mut attempts: Vec<AttemptRecord> = Vec::new();

    let finish = |attempts: Vec<AttemptRecord>, outcome: TaskOutcome| TaskResult {
        task_id: job.task_id.clone(),
        started_at,
        finished_at: Utc::now(),
        attempts,
        outcome,
    };

    for attempt in 1..=max_attempts {
        if cancel.is_cancelled() {
            return finish(attempts, TaskOutcome::Cancelled);
        }
        publish_quiet(
            &job.bus,
            RunEvent::TaskAttemptStarted {
                task_id: job.task_id.clone(),
                attempt,
                max_attempts,
                agent: job.agent_name.clone(),
            },
        );
        let a_start = Utc::now();
        let a_clock = Instant::now();
        let result = match job.registry.get(job.agent_config.kind()) {
            None => Err(AgentError::RunnerNotFound(
                job.agent_config.kind().to_string(),
            )),
            Some(runner) => {
                let req = AgentRequest {
                    run_id: job.run_id.clone(),
                    workflow_name: job.workflow_name.clone(),
                    task_id: job.task_id.clone(),
                    attempt,
                    agent_name: job.agent_name.clone(),
                    agent_config: job.agent_config.clone(),
                    prompt: job.prompt.clone(),
                    extra_args: job.extra_args.clone(),
                    env: job.env.clone(),
                    working_dir: job.working_dir.clone(),
                    timeout: job.timeout,
                    upstream: job.upstream.clone(),
                };
                runner.execute(req, cancel.clone()).await
            }
        };
        let duration_ms = a_clock.elapsed().as_millis() as u64;
        match result {
            Ok(resp) => {
                attempts.push(AttemptRecord {
                    attempt,
                    started_at: a_start,
                    finished_at: Utc::now(),
                    duration_ms,
                    exit_code: Some(resp.exit_code),
                    succeeded: true,
                    error: None,
                });
                return finish(attempts, TaskOutcome::Success(resp));
            }
            Err(AgentError::Cancelled) => {
                attempts.push(AttemptRecord {
                    attempt,
                    started_at: a_start,
                    finished_at: Utc::now(),
                    duration_ms,
                    exit_code: None,
                    succeeded: false,
                    error: Some("cancelled".into()),
                });
                return finish(attempts, TaskOutcome::Cancelled);
            }
            Err(e) => {
                let exit_code = match &e {
                    AgentError::NonZeroExit { code, .. } => Some(*code),
                    _ => None,
                };
                let error = e.to_string();
                attempts.push(AttemptRecord {
                    attempt,
                    started_at: a_start,
                    finished_at: Utc::now(),
                    duration_ms,
                    exit_code,
                    succeeded: false,
                    error: Some(error.clone()),
                });
                let retryable =
                    retry_condition(&e).is_some_and(|c| job.retry.retry_on.contains(&c));
                let will_retry = retryable && attempt < max_attempts && !cancel.is_cancelled();
                let backoff = will_retry.then(|| compute_backoff_ms(&job.retry, attempt));
                publish_quiet(
                    &job.bus,
                    RunEvent::TaskAttemptFailed {
                        task_id: job.task_id.clone(),
                        attempt,
                        error: error.clone(),
                        will_retry,
                        next_backoff_ms: backoff,
                    },
                );
                if !will_retry {
                    let (stdout, stderr) = match e {
                        AgentError::NonZeroExit { stdout, stderr, .. } => (stdout, stderr),
                        _ => (String::new(), String::new()),
                    };
                    return finish(
                        attempts,
                        TaskOutcome::Failed {
                            error,
                            exit_code,
                            stdout,
                            stderr,
                        },
                    );
                }
                drop(permit.take());
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(backoff.unwrap_or(0))) => {}
                    _ = cancel.cancelled() => return finish(attempts, TaskOutcome::Cancelled),
                }
                tokio::select! {
                    acquired = semaphore.clone().acquire_owned() => {
                        match acquired {
                            Ok(p) => permit = Some(p),
                            Err(_) => return finish(attempts, TaskOutcome::Cancelled),
                        }
                    }
                    _ = cancel.cancelled() => return finish(attempts, TaskOutcome::Cancelled),
                }
            }
        }
    }
    unreachable!("attempt loop always returns")
}

struct Engine {
    workflow: Workflow,
    vars: BTreeMap<String, String>,
    base_dir: PathBuf,
    registry: Arc<AgentRegistry>,
    store: Arc<RunStore>,
    artifact_store: ArtifactStore,
    approval_store: ApprovalStore,
    budget_ledger: BudgetLedger,
    reserved_budgets: HashMap<TaskId, (String, f64)>,
    eval_store: EvalStore,
    bus: Arc<EventBus>,
    plan: ExecutionPlan,
    state: RunState,
    remaining: HashMap<TaskId, usize>,
    ready: VecDeque<TaskId>,
    outputs: HashMap<TaskId, TaskOutput>,
    artifacts: BTreeMap<String, ArtifactRef>,
    running_ids: HashMap<tokio::task::Id, TaskId>,
    cancelling: bool,
    fail_fast_reason: Option<String>,
    grace_deadline: Option<tokio::time::Instant>,
}

impl Engine {
    fn emit(&self, ev: RunEvent) -> Result<(), VeritasError> {
        self.bus.publish(ev)?;
        Ok(())
    }

    fn save(&self) -> Result<(), VeritasError> {
        self.store.save_state(&self.state)?;
        Ok(())
    }

    fn task_mut(&mut self, id: &str) -> &mut TaskState {
        self.state.tasks.get_mut(id).expect("task state exists")
    }

    fn queue(&mut self, id: &TaskId) -> Result<(), VeritasError> {
        self.ready.push_back(id.clone());
        self.emit(RunEvent::TaskQueued {
            task_id: id.clone(),
        })
    }

    fn begin_cancel(&mut self, reason: &str) -> Result<(), VeritasError> {
        if self.cancelling {
            return Ok(());
        }
        self.cancelling = true;
        self.grace_deadline = Some(tokio::time::Instant::now() + SHUTDOWN_GRACE);
        self.emit(RunEvent::RunCancelling {
            reason: reason.to_string(),
        })?;
        self.ready.clear();
        let order = self.state.task_order.clone();
        for id in order {
            if self.state.tasks[&id].status == TaskStatus::Pending {
                let now = Utc::now();
                let t = self.task_mut(&id);
                t.status = TaskStatus::Cancelled;
                t.finished_at = Some(now);
                t.skip_reason = Some(reason.to_string());
                self.emit(RunEvent::TaskCancelled {
                    task_id: id.clone(),
                    reason: reason.to_string(),
                })?;
            }
        }
        self.save()
    }

    fn dispatch(
        &mut self,
        id: TaskId,
        permit: OwnedSemaphorePermit,
        semaphore: &Arc<Semaphore>,
        join_set: &mut JoinSet<TaskResult>,
        cancel: &CancelToken,
    ) -> Result<(), VeritasError> {
        let upstream: BTreeMap<TaskId, TaskOutput> = self.plan.ancestors[&id]
            .iter()
            .filter_map(|a| self.outputs.get(a).map(|o| (a.clone(), o.clone())))
            .collect();

        if self.plan.task_map[&id].kind == TaskKind::ApprovalGate {
            drop(permit);
            let spec = self.plan.task_map[&id].clone();
            let now = Utc::now();
            if spec.auto_approve {
                let t = self.task_mut(&id);
                t.status = TaskStatus::Succeeded;
                t.started_at = Some(now);
                t.finished_at = Some(now);
                t.duration_ms = Some(0);
                t.exit_code = Some(0);
                t.output_preview = Some("auto-approved".into());
                self.save()?;
                self.emit(RunEvent::TaskSucceeded {
                    task_id: id.clone(),
                    attempt: 1,
                    exit_code: 0,
                    duration_ms: 0,
                })?;
                self.outputs.insert(
                    id.clone(),
                    TaskOutput {
                        output: "auto-approved".into(),
                        stderr: String::new(),
                        json_output: None,
                        exit_code: 0,
                    },
                );
                self.release_dependents(&id)?;
                return Ok(());
            }

            let ctx = TemplateContext {
                workflow_name: &self.workflow.name,
                run_id: &self.state.run_id,
                task_id: &id,
                vars: &self.vars,
                upstream: &upstream,
                artifacts: &self.artifacts,
            };
            let summary = match &spec.approval_summary {
                Some(tmpl) => render_template(tmpl, &ctx)?,
                None => format!("Approval required for gate '{id}'"),
            };
            let packet_payload = serde_json::json!({
                "run_id": self.state.run_id,
                "workflow_name": self.workflow.name,
                "task_id": id,
                "policy_id": spec.policy_ref,
                "summary": summary,
                "artifacts": self.artifacts,
            });
            let mut record = ApprovalRecord::new(
                &self.state.run_id,
                &id,
                spec.policy_ref.clone(),
                summary.clone(),
                spec.approver_groups.clone(),
                spec.approval_quorum.unwrap_or(1),
                &packet_payload,
            );
            record.allowed_approvers = spec.allowed_approvers.clone();
            record.requester = spec.approval_requester.clone();
            record.risk_level = spec.approval_risk_level.clone();
            if let Some(secs) = spec.approval_timeout_secs {
                record.expires_at = Some(now + chrono::Duration::seconds(secs as i64));
            }
            for (name, art) in &self.artifacts {
                record
                    .artifact_hashes
                    .insert(name.clone(), art.sha256.clone());
            }
            self.approval_store.save(&record)?;
            {
                let t = self.task_mut(&id);
                t.status = TaskStatus::WaitingApproval;
                t.started_at = Some(now);
                t.skip_reason = Some(summary);
            }
            self.save()?;
            self.emit(RunEvent::ApprovalRequested {
                task_id: id,
                policy_id: record.policy_id,
                packet_hash: record.packet_hash,
                required_quorum: record.required_quorum,
            })?;
            return Ok(());
        }

        // Pre-flight department budget guard (Fail-Closed + Two-Phase Reservation).
        if let Some(ref policy) = self.workflow.budget_policy {
            let spec = &self.plan.task_map[&id];
            let dept = spec
                .env
                .get("VERITAS_DEPT_ID")
                .cloned()
                .or_else(|| self.workflow.owner_department.clone())
                .unwrap_or_else(|| "<unassigned>".to_string());
            let est = spec.estimated_cost_usd.unwrap_or(0.0);
            match self.budget_ledger.reserve_preflight(
                policy,
                &dept,
                &self.state.run_id,
                est,
                Utc::now(),
            )? {
                BudgetCheckOutcome::Ok => {
                    if est > 0.0 {
                        self.reserved_budgets.insert(id.clone(), (dept, est));
                    }
                }
                BudgetCheckOutcome::SoftLimitWarning {
                    department_id,
                    spent_usd,
                    cap_usd,
                    ratio,
                } => {
                    if est > 0.0 {
                        self.reserved_budgets.insert(id.clone(), (dept, est));
                    }
                    self.emit(RunEvent::BudgetWarning {
                        department_id,
                        spent_usd,
                        cap_usd,
                        ratio,
                    })?;
                }
                BudgetCheckOutcome::HardLimitExceeded {
                    department_id,
                    reason,
                } => {
                    drop(permit);
                    let now = Utc::now();
                    let allow_failure = self.state.tasks[&id].allow_failure;
                    let err_msg = format!("budget blocked [{department_id}]: {reason}");
                    {
                        let t = self.task_mut(&id);
                        t.status = TaskStatus::Failed;
                        t.started_at = Some(now);
                        t.finished_at = Some(now);
                        t.duration_ms = Some(0);
                        t.error = Some(err_msg.clone());
                    }
                    self.save()?;
                    self.emit(RunEvent::BudgetBlocked {
                        task_id: id.clone(),
                        department_id,
                        reason,
                    })?;
                    self.emit(RunEvent::TaskFailed {
                        task_id: id.clone(),
                        attempts: 0,
                        error: err_msg.clone(),
                        allow_failure,
                    })?;
                    if allow_failure {
                        self.release_dependents(&id)?;
                    } else {
                        self.skip_descendants(&id)?;
                        if self.state.fail_fast {
                            self.fail_fast_reason =
                                Some(format!("fail-fast triggered by task '{id}'"));
                            cancel.cancel();
                            self.begin_cancel(&format!("fail-fast triggered by task '{id}'"))?;
                        }
                    }
                    return Ok(());
                }
            }
        }

        let job = self
            .build_job(&id, upstream)
            .map_err(|e| (id.clone(), e.to_string()));
        {
            let t = self.task_mut(&id);
            t.status = TaskStatus::Running;
            t.started_at = Some(Utc::now());
        }
        self.save()?;
        let handle = join_set.spawn(run_task(
            job,
            id.clone(),
            cancel.clone(),
            permit,
            semaphore.clone(),
        ));
        self.running_ids.insert(handle.id(), id);
        Ok(())
    }

    fn build_job(
        &self,
        id: &TaskId,
        upstream: BTreeMap<TaskId, TaskOutput>,
    ) -> Result<TaskJob, TemplateError> {
        let wf = &self.workflow;
        let spec = &self.plan.task_map[id];
        let agent_name = self.state.tasks[id].agent.clone();
        let mut agent_config = wf.agents[&agent_name].clone();
        let ctx = TemplateContext {
            workflow_name: &wf.name,
            run_id: &self.state.run_id,
            task_id: id,
            vars: &self.vars,
            upstream: &upstream,
            artifacts: &self.artifacts,
        };
        let render = |s: &String| render_template(s, &ctx);

        let prompt = spec.prompt.as_ref().map(render).transpose()?;
        let extra_args = spec
            .args
            .iter()
            .flatten()
            .map(render)
            .collect::<Result<Vec<_>, _>>()?;

        let mut env: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in &wf.defaults.env {
            env.insert(k.clone(), render(v)?);
        }
        let mut agent_wd = None;
        match &mut agent_config {
            AgentConfig::Process {
                args,
                stdin_template,
                env: agent_env,
                working_dir,
                ..
            } => {
                *args = args.iter().map(render).collect::<Result<Vec<_>, _>>()?;
                if let Some(s) = stdin_template.as_ref() {
                    *stdin_template = Some(render(s)?);
                }
                for (k, v) in agent_env.iter() {
                    env.insert(k.clone(), render(v)?);
                }
                agent_wd = working_dir.clone();
            }
            AgentConfig::HttpLlm {
                endpoint,
                system_prompt,
                headers,
                ..
            } => {
                *endpoint = render(endpoint)?;
                if let Some(sp) = system_prompt.as_ref() {
                    *system_prompt = Some(render(sp)?);
                }
                let mut rendered_headers = BTreeMap::new();
                for (k, v) in headers.iter() {
                    rendered_headers.insert(k.clone(), render(v)?);
                }
                *headers = rendered_headers;
            }
            AgentConfig::SubprocessJsonRpc {
                args,
                env: agent_env,
                working_dir,
                ..
            } => {
                *args = args.iter().map(render).collect::<Result<Vec<_>, _>>()?;
                for (k, v) in agent_env.iter() {
                    env.insert(k.clone(), render(v)?);
                }
                agent_wd = working_dir.clone();
            }
            AgentConfig::Mock { .. } | AgentConfig::Custom { .. } => {}
        }
        for (k, v) in &spec.env {
            env.insert(k.clone(), render(v)?);
        }

        let wd = spec
            .working_dir
            .clone()
            .or(agent_wd)
            .or_else(|| wf.defaults.working_dir.clone());
        let working_dir = match wd {
            Some(p) if p.is_absolute() => p,
            Some(p) => self.base_dir.join(p),
            None => self.base_dir.clone(),
        };

        Ok(TaskJob {
            bus: self.bus.clone(),
            registry: self.registry.clone(),
            run_id: self.state.run_id.clone(),
            workflow_name: wf.name.clone(),
            task_id: id.clone(),
            agent_name,
            agent_config,
            prompt,
            extra_args,
            env,
            working_dir,
            timeout: Duration::from_secs(spec.timeout_secs.unwrap_or(wf.defaults.timeout_secs)),
            retry: spec
                .retry
                .clone()
                .unwrap_or_else(|| wf.defaults.retry.clone()),
            upstream,
        })
    }

    fn release_dependents(&mut self, id: &TaskId) -> Result<(), VeritasError> {
        if self.cancelling {
            return Ok(());
        }
        let children = self.plan.dependents[id].clone();
        for c in children {
            let rem = self.remaining.get_mut(&c).expect("remaining exists");
            *rem = rem.saturating_sub(1);
            if *rem == 0 && self.state.tasks[&c].status == TaskStatus::Pending {
                self.queue(&c)?;
            }
        }
        Ok(())
    }

    fn skip_descendants(&mut self, failed: &TaskId) -> Result<(), VeritasError> {
        let mut seen: HashSet<TaskId> = HashSet::new();
        let mut stack: Vec<TaskId> = self.plan.dependents[failed].clone();
        let mut order: Vec<TaskId> = Vec::new();
        while let Some(n) = stack.pop() {
            if seen.insert(n.clone()) {
                stack.extend(self.plan.dependents[&n].iter().cloned());
                order.push(n);
            }
        }
        // Report in topological order for deterministic logs.
        let topo = self.plan.topological_order.clone();
        order.sort_by_key(|n| topo.iter().position(|x| x == n));
        for n in order {
            if self.state.tasks[&n].status == TaskStatus::Pending {
                let reason = format!("upstream task '{failed}' failed");
                let now = Utc::now();
                let t = self.task_mut(&n);
                t.status = TaskStatus::Skipped;
                t.skip_reason = Some(reason.clone());
                t.finished_at = Some(now);
                self.ready.retain(|r| r != &n);
                self.emit(RunEvent::TaskSkipped {
                    task_id: n.clone(),
                    reason,
                })?;
            }
        }
        Ok(())
    }

    fn handle_result(&mut self, res: TaskResult, cancel: &CancelToken) -> Result<(), VeritasError> {
        let id = res.task_id.clone();
        let attempts_n = res.attempts.len() as u32;
        let duration_ms = (res.finished_at - res.started_at).num_milliseconds().max(0) as u64;
        let run_id = self.state.run_id.clone();
        {
            let t = self.task_mut(&id);
            t.started_at = Some(res.started_at);
            t.finished_at = Some(res.finished_at);
            t.duration_ms = Some(duration_ms);
            t.attempts = res.attempts;
        }
        match res.outcome {
            TaskOutcome::Success(resp) => {
                let (op, ep) =
                    self.store
                        .save_task_output(&run_id, &id, &resp.output, &resp.stderr)?;
                let t = self.task_mut(&id);
                t.status = TaskStatus::Succeeded;
                t.output_preview = Some(preview(&resp.output));
                t.stdout_path = Some(op);
                t.stderr_path = Some(ep);
                t.exit_code = Some(resp.exit_code);
                self.emit(RunEvent::TaskSucceeded {
                    task_id: id.clone(),
                    attempt: attempts_n,
                    exit_code: resp.exit_code,
                    duration_ms,
                })?;
                self.outputs.insert(
                    id.clone(),
                    TaskOutput {
                        output: resp.output.clone(),
                        stderr: resp.stderr,
                        json_output: resp.json_output,
                        exit_code: resp.exit_code,
                    },
                );
                let produces = self.plan.task_map[&id].produces.clone();
                for art_spec in &produces {
                    let art_ref =
                        self.artifact_store
                            .put(&run_id, &id, art_spec, resp.output.as_bytes())?;
                    self.artifacts.insert(art_spec.name.clone(), art_ref);
                }
                let spec = &self.plan.task_map[&id];
                let tokens_in = resp
                    .metadata
                    .get("tokens_in")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let tokens_out = resp
                    .metadata
                    .get("tokens_out")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let cost_usd = resp
                    .metadata
                    .get("cost_usd")
                    .and_then(|v| v.as_f64())
                    .or(spec.estimated_cost_usd)
                    .unwrap_or(0.0);
                let dept_id = spec
                    .env
                    .get("VERITAS_DEPT_ID")
                    .cloned()
                    .or_else(|| self.workflow.owner_department.clone());
                let role_id = spec
                    .role
                    .clone()
                    .or_else(|| spec.env.get("VERITAS_ROLE_ID").cloned())
                    .unwrap_or_else(|| self.state.tasks[&id].agent.clone());
                if let Some((rdept, rest)) = self.reserved_budgets.remove(&id) {
                    self.budget_ledger.release_reservation(&rdept, rest);
                }
                if let Some(ref dept) = dept_id
                    && (cost_usd > 0.0 || tokens_in > 0 || tokens_out > 0)
                {
                    self.budget_ledger.record(&CostEntry {
                        timestamp: Utc::now(),
                        department_id: dept.clone(),
                        run_id: run_id.clone(),
                        task_id: id.clone(),
                        role_id: role_id.clone(),
                        tokens_in,
                        tokens_out,
                        cost_usd,
                    })?;
                    self.emit(RunEvent::CostRecorded {
                        task_id: id.clone(),
                        department_id: dept.clone(),
                        tokens_in,
                        tokens_out,
                        cost_usd,
                    })?;
                }
                self.eval_store.record(&EvalRecord {
                    timestamp: Utc::now(),
                    run_id: run_id.clone(),
                    task_id: id.clone(),
                    role_id,
                    department_id: dept_id,
                    succeeded: true,
                    attempts: attempts_n.max(1),
                    duration_ms,
                    cost_usd,
                    score: EvalRecord::compute_score(true, attempts_n.max(1)),
                })?;
                self.release_dependents(&id)?;
            }
            TaskOutcome::Failed {
                error,
                exit_code,
                stdout,
                stderr,
            } => {
                let (op, ep) = self
                    .store
                    .save_task_output(&run_id, &id, &stdout, &stderr)?;
                let allow_failure = self.state.tasks[&id].allow_failure;
                let t = self.task_mut(&id);
                t.status = TaskStatus::Failed;
                t.error = Some(error.clone());
                t.exit_code = exit_code;
                t.output_preview = Some(preview(&stdout));
                t.stdout_path = Some(op);
                t.stderr_path = Some(ep);
                self.emit(RunEvent::TaskFailed {
                    task_id: id.clone(),
                    attempts: attempts_n,
                    error,
                    allow_failure,
                })?;
                if allow_failure {
                    self.release_dependents(&id)?;
                } else {
                    self.skip_descendants(&id)?;
                    if self.state.fail_fast && !self.cancelling {
                        let reason = format!("fail_fast triggered by task '{id}'");
                        self.fail_fast_reason = Some(reason.clone());
                        self.begin_cancel(&reason)?;
                        cancel.cancel();
                    }
                }
            }
            TaskOutcome::Cancelled => {
                // A task only reports Cancelled after the token fired; make sure the run notices
                // even if this result is observed before the cancel branch of the select.
                self.begin_cancel("cancellation requested")?;
                let t = self.task_mut(&id);
                t.status = TaskStatus::Cancelled;
                t.skip_reason = Some("cancelled while running".into());
                self.emit(RunEvent::TaskCancelled {
                    task_id: id.clone(),
                    reason: "cancelled while running".into(),
                })?;
            }
        }
        self.save()
    }

    fn fail_unknown_join(&mut self, id: TaskId, error: String) -> Result<(), VeritasError> {
        let now = Utc::now();
        self.handle_result(
            TaskResult {
                task_id: id.clone(),
                started_at: self.state.tasks[&id].started_at.unwrap_or(now),
                finished_at: now,
                attempts: Vec::new(),
                outcome: TaskOutcome::Failed {
                    error,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                },
            },
            &CancelToken::new(),
        )
    }
    async fn execute(
        mut self,
        concurrency: usize,
        cancel: CancelToken,
        clock: Instant,
        prior_duration_ms: u64,
    ) -> Result<RunState, VeritasError> {
        // Internal token: fail_fast must not cancel the caller's token.
        let token = CancelToken::new();
        let bridge = {
            let (ext, int) = (cancel.clone(), token.clone());
            tokio::spawn(async move {
                ext.cancelled().await;
                int.cancel();
            })
        };

        let roots: Vec<TaskId> = self
            .plan
            .topological_order
            .iter()
            .filter(|i| {
                self.state.tasks[*i].status == TaskStatus::Pending && self.remaining[*i] == 0
            })
            .cloned()
            .collect();
        for r in roots {
            self.queue(&r)?;
        }

        let semaphore = Arc::new(Semaphore::new(concurrency));
        let mut join_set: JoinSet<TaskResult> = JoinSet::new();

        let loop_result: Result<(), VeritasError> = async {
            loop {
                while !self.cancelling && !self.ready.is_empty() {
                    let Ok(permit) = semaphore.clone().try_acquire_owned() else {
                        break;
                    };
                    let id = self.ready.pop_front().expect("non-empty");
                    self.dispatch(id, permit, &semaphore, &mut join_set, &token)?;
                }
                if join_set.is_empty() && (self.cancelling || self.ready.is_empty()) {
                    break;
                }
                let grace = self.grace_deadline;
                tokio::select! {
                    permit = semaphore.clone().acquire_owned(), if !self.cancelling && !self.ready.is_empty() => {
                        if let Ok(permit) = permit {
                            let id = self.ready.pop_front().expect("non-empty");
                            self.dispatch(id, permit, &semaphore, &mut join_set, &token)?;
                        }
                    }
                    joined = join_set.join_next() => {
                        match joined {
                            None => {}
                            Some(Ok(res)) => self.handle_result(res, &token)?,
                            Some(Err(e)) if e.is_cancelled() => {}
                            Some(Err(e)) => {
                                if let Some(id) = self.running_ids.get(&e.id()).cloned() {
                                    self.fail_unknown_join(id, format!("task panicked: {e}"))?;
                                }
                            }
                        }
                    }
                    _ = token.cancelled(), if !self.cancelling => {
                        self.begin_cancel("cancellation requested")?;
                    }
                    _ = tokio::time::sleep_until(grace.unwrap_or_else(tokio::time::Instant::now)), if grace.is_some() => {
                        join_set.abort_all();
                        while join_set.join_next().await.is_some() {}
                        let running: Vec<TaskId> = self.state.tasks.values()
                            .filter(|t| t.status == TaskStatus::Running)
                            .map(|t| t.task_id.clone())
                            .collect();
                        for id in running {
                            let now = Utc::now();
                            let t = self.task_mut(&id);
                            t.status = TaskStatus::Cancelled;
                            t.finished_at = Some(now);
                            t.skip_reason = Some("aborted after shutdown grace period".into());
                            self.emit(RunEvent::TaskCancelled {
                                task_id: id,
                                reason: "aborted after shutdown grace period".into(),
                            })?;
                        }
                        self.save()?;
                        break;
                    }
                }
            }
            Ok(())
        }
        .await;
        bridge.abort();
        loop_result?;
        if token.is_cancelled() && !self.cancelling {
            self.begin_cancel("cancellation requested")?;
        }

        // If any approval gates are awaiting human decision, suspend gracefully without skipping pending descendants.
        let waiting_tasks: Vec<TaskId> = self
            .state
            .task_order
            .iter()
            .filter(|i| self.state.tasks[*i].status == TaskStatus::WaitingApproval)
            .cloned()
            .collect();
        if !waiting_tasks.is_empty() && !self.cancelling {
            let duration_ms = prior_duration_ms.saturating_add(clock.elapsed().as_millis() as u64);
            self.state.status = RunStatus::WaitingApproval;
            self.state.duration_ms = Some(duration_ms);
            self.save()?;
            self.emit(RunEvent::RunSuspended {
                reason: "waiting for human approval".into(),
                waiting_tasks,
            })?;
            return Ok(self.state);
        }

        // Sweep tasks that never ran.
        let leftover: Vec<TaskId> = self
            .state
            .task_order
            .iter()
            .filter(|i| self.state.tasks[*i].status == TaskStatus::Pending)
            .cloned()
            .collect();
        for id in leftover {
            let (status, reason) = if self.cancelling {
                (TaskStatus::Cancelled, "run cancelled".to_string())
            } else {
                (TaskStatus::Skipped, "unsatisfied dependencies".to_string())
            };
            let t = self.task_mut(&id);
            t.status = status;
            t.skip_reason = Some(reason.clone());
            let ev = if status == TaskStatus::Cancelled {
                RunEvent::TaskCancelled {
                    task_id: id,
                    reason,
                }
            } else {
                RunEvent::TaskSkipped {
                    task_id: id,
                    reason,
                }
            };
            self.emit(ev)?;
        }

        let any_hard_failure = self
            .state
            .tasks
            .values()
            .any(|t| t.status == TaskStatus::Failed && !t.allow_failure);
        self.state.status = if self.cancelling && self.fail_fast_reason.is_none() {
            RunStatus::Cancelled
        } else if any_hard_failure {
            RunStatus::Failed
        } else {
            RunStatus::Succeeded
        };
        let duration_ms = prior_duration_ms.saturating_add(clock.elapsed().as_millis() as u64);
        self.state.finished_at = Some(Utc::now());
        self.state.duration_ms = Some(duration_ms);
        self.save()?;
        self.emit(RunEvent::RunFinished {
            status: self.state.status,
            duration_ms,
            succeeded: self.state.count_status(TaskStatus::Succeeded),
            failed: self.state.count_status(TaskStatus::Failed),
            skipped: self.state.count_status(TaskStatus::Skipped),
            cancelled: self.state.count_status(TaskStatus::Cancelled),
        })?;
        Ok(self.state)
    }
}

impl Orchestrator {
    pub fn new(registry: Arc<AgentRegistry>, store: Arc<RunStore>) -> Self {
        Self { registry, store }
    }

    /// Records an approval or rejection decision on a suspended `ApprovalGate` task.
    pub fn decide_approval(
        &self,
        run_id_or_prefix: &str,
        gate_id: &str,
        actor: &str,
        decision: ApprovalDecisionKind,
        comment: Option<String>,
    ) -> Result<ApprovalRecord, VeritasError> {
        self.decide_approval_with_hash(run_id_or_prefix, gate_id, actor, decision, comment, None)
    }

    /// Records an approval or rejection decision with optional Stage 1 TOCTOU `packet_hash` check,
    /// RBAC/SoD validation, SLA expiry check, and optimistic CAS locking.
    pub fn decide_approval_with_hash(
        &self,
        run_id_or_prefix: &str,
        gate_id: &str,
        actor: &str,
        decision: ApprovalDecisionKind,
        comment: Option<String>,
        expected_packet_hash: Option<&str>,
    ) -> Result<ApprovalRecord, VeritasError> {
        let run_id = self.store.resolve_run_id(run_id_or_prefix)?;
        let approval_store = ApprovalStore::new(self.store.root_dir());
        let mut record = approval_store.load(&run_id, gate_id)?;
        let expected_version = record.version;
        let quorum_met = record.apply_decision_checked(
            actor,
            decision,
            comment.clone(),
            expected_packet_hash,
        )?;
        approval_store.save_cas(&record, expected_version)?;

        let last_seq = self
            .store
            .load_events(&run_id)?
            .last()
            .map(|e| e.seq)
            .unwrap_or(0);
        let sink: Arc<dyn EventSink> = self.store.clone();
        let bus = EventBus::with_initial_seq(run_id.clone(), Some(sink), last_seq);
        bus.publish(RunEvent::ApprovalDecided {
            task_id: gate_id.to_string(),
            actor: actor.to_string(),
            decision: decision.as_str().to_string(),
            comment: comment.clone(),
            quorum_met,
        })?;

        let mut state = self.store.load_state(&run_id)?;
        if let Some(t) = state.tasks.get_mut(gate_id) {
            match record.status {
                ApprovalStatus::Approved => {
                    t.status = TaskStatus::Succeeded;
                    t.finished_at = Some(Utc::now());
                    t.exit_code = Some(0);
                    t.skip_reason = None;
                    t.output_preview = Some(format!("approved by {actor}"));
                }
                ApprovalStatus::Rejected | ApprovalStatus::Expired => {
                    t.status = TaskStatus::Failed;
                    t.finished_at = Some(Utc::now());
                    t.skip_reason = None;
                    t.error = Some(match comment {
                        Some(c) if !c.is_empty() => format!("rejected by {actor}: {c}"),
                        _ => format!("rejected by {actor}"),
                    });
                }
                ApprovalStatus::Pending => {}
            }
            self.store.save_state(&state)?;
        }

        Ok(record)
    }

    pub async fn resume(
        &self,
        run_id_or_prefix: &str,
        options: ResumeOptions,
        cancel: CancelToken,
        event_tx_observer: Option<mpsc::UnboundedSender<EventEnvelope>>,
    ) -> Result<RunState, VeritasError> {
        let run_id = self.store.resolve_run_id(run_id_or_prefix)?;
        let prev_state = self.store.load_state(&run_id)?;
        if prev_state.status == RunStatus::Running && !options.force {
            return Err(ValidationError::CannotResume {
                run_id,
                reason: "run is currently in 'running' state (pass --force to resume anyway)"
                    .into(),
            }
            .into());
        }
        let workflow = self.store.load_workflow(&run_id)?;
        let mut override_vars = prev_state.vars.clone();
        override_vars.extend(options.vars.clone());
        let plan = validate_and_plan(&workflow, &override_vars)?;
        let concurrency = options.concurrency.unwrap_or(prev_state.concurrency);
        if concurrency < 1 {
            return Err(ValidationError::InvalidConcurrency(concurrency).into());
        }
        let fail_fast = options.fail_fast.unwrap_or(prev_state.fail_fast);

        let all_succeeded = prev_state.status == RunStatus::Succeeded
            && plan.topological_order.iter().all(|id| {
                prev_state
                    .tasks
                    .get(id)
                    .is_some_and(|t| t.status == TaskStatus::Succeeded)
            });
        if all_succeeded {
            return Ok(prev_state);
        }

        let mut vars = workflow.vars.clone();
        vars.extend(override_vars);

        let mut outputs: HashMap<TaskId, TaskOutput> = HashMap::new();
        let mut tasks = BTreeMap::new();
        let mut succeeded_set: HashSet<TaskId> = HashSet::new();

        let approval_store = ApprovalStore::new(self.store.root_dir());
        let approvals = approval_store.load_all(&run_id)?;
        let live_artifacts = ArtifactStore::new(self.store.root_dir()).load_run_index(&run_id)?;

        for id in &plan.topological_order {
            let spec = &plan.task_map[id];
            let agent = if spec.kind == TaskKind::ApprovalGate {
                "approval_gate"
            } else {
                resolve_agent_name(&workflow, spec).unwrap_or_default()
            };
            if let Some(prev_task) = prev_state.tasks.get(id)
                && prev_task.status == TaskStatus::Succeeded
            {
                if spec.kind == TaskKind::ApprovalGate {
                    // Stage 2 TOCTOU verification: ensure upstream artifacts did not change after approval.
                    if let Some(rec) = approvals.get(id)
                        && rec.status == ApprovalStatus::Approved
                    {
                        rec.verify_artifacts(&live_artifacts)?;
                    }
                    outputs.insert(
                        id.clone(),
                        TaskOutput {
                            output: prev_task
                                .output_preview
                                .clone()
                                .unwrap_or_else(|| "approved".into()),
                            stderr: String::new(),
                            json_output: None,
                            exit_code: 0,
                        },
                    );
                } else {
                    let (stdout, stderr) = self.store.load_task_output(&run_id, id)?;
                    let output_mode = workflow
                        .agents
                        .get(agent)
                        .map(AgentConfig::output_mode)
                        .unwrap_or(OutputMode::Text);
                    let json_output = match output_mode {
                        OutputMode::Json => Some(serde_json::from_str(&stdout).map_err(|e| {
                            VeritasError::Agent(AgentError::InvalidOutput(format!(
                                "stored output for task '{id}' is not valid JSON: {e}"
                            )))
                        })?),
                        OutputMode::Text => detect_json(&stdout),
                    };
                    outputs.insert(
                        id.clone(),
                        TaskOutput {
                            output: stdout,
                            stderr,
                            json_output,
                            exit_code: prev_task.exit_code.unwrap_or(0),
                        },
                    );
                }
                succeeded_set.insert(id.clone());
                tasks.insert(id.clone(), prev_task.clone());
            } else if let Some(prev_task) = prev_state.tasks.get(id)
                && prev_task.status == TaskStatus::WaitingApproval
            {
                tasks.insert(id.clone(), prev_task.clone());
            } else if spec.kind == TaskKind::ApprovalGate
                && approvals
                    .get(id)
                    .is_some_and(|a| a.status == ApprovalStatus::Rejected)
                && let Some(prev_task) = prev_state.tasks.get(id)
            {
                tasks.insert(id.clone(), prev_task.clone());
            } else {
                tasks.insert(id.clone(), TaskState::new(id, agent, spec.allow_failure));
            }
        }

        let remaining: HashMap<TaskId, usize> = plan
            .dependencies
            .iter()
            .map(|(k, deps)| {
                let count = if succeeded_set.contains(k) {
                    0
                } else {
                    deps.iter().filter(|d| !succeeded_set.contains(*d)).count()
                };
                (k.clone(), count)
            })
            .collect();

        let last_seq = self
            .store
            .load_events(&run_id)?
            .last()
            .map(|e| e.seq)
            .unwrap_or(0);
        let sink: Arc<dyn EventSink> = self.store.clone();
        let mut bus = EventBus::with_initial_seq(run_id.clone(), Some(sink), last_seq);
        if let Some(tx) = event_tx_observer {
            bus = bus.with_observer(tx);
        }

        let base_dir = options.base_working_dir.unwrap_or_else(|| {
            prev_state
                .workflow_path
                .as_ref()
                .and_then(|p| p.parent())
                .filter(|p| !p.as_os_str().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
        });

        let prior_duration_ms = prev_state.duration_ms.unwrap_or(0);
        let mut state = prev_state;
        state.status = RunStatus::Running;
        state.concurrency = concurrency;
        state.fail_fast = fail_fast;
        state.finished_at = None;
        state.tasks = tasks;
        state.task_order = plan.topological_order.clone();
        state.vars = vars.clone();

        let total_tasks = plan.task_map.len();
        let reused_tasks = succeeded_set.len();
        let remaining_tasks = total_tasks.saturating_sub(reused_tasks);

        let artifact_store = ArtifactStore::new(self.store.root_dir());
        let artifacts = artifact_store.load_run_index(&run_id)?;
        let budget_ledger = BudgetLedger::new(self.store.root_dir());
        let eval_store = EvalStore::new(self.store.root_dir());

        let eng = Engine {
            workflow,
            vars,
            base_dir,
            registry: self.registry.clone(),
            store: self.store.clone(),
            artifact_store,
            approval_store,
            budget_ledger,
            reserved_budgets: HashMap::new(),
            eval_store,
            bus: Arc::new(bus),
            plan,
            state,
            remaining,
            ready: VecDeque::new(),
            outputs,
            artifacts,
            running_ids: HashMap::new(),
            cancelling: false,
            fail_fast_reason: None,
            grace_deadline: None,
        };

        eng.emit(RunEvent::RunResumed {
            workflow_name: eng.workflow.name.clone(),
            total_tasks,
            reused_tasks,
            remaining_tasks,
            concurrency,
            fail_fast,
        })?;
        eng.save()?;

        eng.execute(concurrency, cancel, Instant::now(), prior_duration_ms)
            .await
    }

    /// Executes `workflow`. Task failures/cancellation are reflected in the returned
    /// `RunState.status` (`Ok`); `Err` is reserved for validation and infrastructure errors.
    pub async fn run(
        &self,
        workflow: &Workflow,
        options: RunOptions,
        cancel: CancelToken,
        event_tx_observer: Option<mpsc::UnboundedSender<EventEnvelope>>,
    ) -> Result<RunState, VeritasError> {
        let plan = validate_and_plan(workflow, &options.vars)?;
        let concurrency = options.concurrency.unwrap_or(workflow.defaults.concurrency);
        if concurrency < 1 {
            return Err(ValidationError::InvalidConcurrency(concurrency).into());
        }
        let fail_fast = options.fail_fast.unwrap_or(workflow.defaults.fail_fast);
        let run_id = options.run_id.clone().unwrap_or_else(generate_run_id);
        let started_at = Utc::now();
        let clock = Instant::now();

        let mut vars = workflow.vars.clone();
        vars.extend(options.vars.clone());

        let mut tasks = BTreeMap::new();
        for id in &plan.topological_order {
            let spec = &plan.task_map[id];
            let agent = if spec.kind == TaskKind::ApprovalGate {
                "approval_gate"
            } else {
                resolve_agent_name(workflow, spec).unwrap_or_default()
            };
            tasks.insert(id.clone(), TaskState::new(id, agent, spec.allow_failure));
        }
        let state = RunState {
            run_id: run_id.clone(),
            workflow_name: workflow.name.clone(),
            workflow_path: options.workflow_path.clone(),
            status: RunStatus::Pending,
            concurrency,
            fail_fast,
            started_at,
            finished_at: None,
            duration_ms: None,
            tasks,
            task_order: plan.topological_order.clone(),
            vars: vars.clone(),
        };
        self.store.init_run(workflow, &state)?;

        let sink: Arc<dyn EventSink> = self.store.clone();
        let mut bus = EventBus::new(run_id.clone(), Some(sink));
        if let Some(tx) = event_tx_observer {
            bus = bus.with_observer(tx);
        }
        let remaining: HashMap<TaskId, usize> = plan
            .dependencies
            .iter()
            .map(|(k, v)| (k.clone(), v.len()))
            .collect();
        let artifact_store = ArtifactStore::new(self.store.root_dir());
        let approval_store = ApprovalStore::new(self.store.root_dir());
        let budget_ledger = BudgetLedger::new(self.store.root_dir());
        let eval_store = EvalStore::new(self.store.root_dir());
        let mut eng = Engine {
            workflow: workflow.clone(),
            vars,
            base_dir: options.base_working_dir.clone(),
            registry: self.registry.clone(),
            store: self.store.clone(),
            artifact_store,
            approval_store,
            budget_ledger,
            reserved_budgets: HashMap::new(),
            eval_store,
            bus: Arc::new(bus),
            plan,
            state,
            remaining,
            ready: VecDeque::new(),
            outputs: HashMap::new(),
            artifacts: BTreeMap::new(),
            running_ids: HashMap::new(),
            cancelling: false,
            fail_fast_reason: None,
            grace_deadline: None,
        };

        eng.emit(RunEvent::RunStarted {
            workflow_name: workflow.name.clone(),
            total_tasks: eng.plan.task_map.len(),
            concurrency,
            fail_fast,
        })?;
        eng.state.status = RunStatus::Running;
        eng.save()?;

        eng.execute(concurrency, cancel, clock, 0).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_exponential_and_capped() {
        let p = RetryPolicy {
            max_attempts: 10,
            backoff_ms: 100,
            max_backoff_ms: 1000,
            backoff_multiplier: 2.0,
            retry_on: vec![],
        };
        assert_eq!(compute_backoff_ms(&p, 1), 100);
        assert_eq!(compute_backoff_ms(&p, 2), 200);
        assert_eq!(compute_backoff_ms(&p, 3), 400);
        assert_eq!(compute_backoff_ms(&p, 5), 1000);
        assert_eq!(compute_backoff_ms(&p, 0), 100);
    }

    #[test]
    fn preview_truncates_on_char_boundary() {
        let s = "é".repeat(5000);
        let p = preview(&s);
        assert!(p.len() <= PREVIEW_BYTES);
        assert!(s.starts_with(&p));
    }
}
