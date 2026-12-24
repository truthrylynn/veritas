//! Human-readable output formatting.

use crate::dag::{ExecutionPlan, resolve_agent_name};
use crate::event::{EventEnvelope, RunEvent};
use crate::model::{RunState, Workflow};

pub fn format_duration(ms: Option<u64>) -> String {
    match ms {
        None => "-".to_string(),
        Some(ms) if ms < 1000 => format!("{ms}ms"),
        Some(ms) => format!("{:.1}s", ms as f64 / 1000.0),
    }
}

pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let parts: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{:<w$}", c, w = widths[i]))
            .collect();
        parts.join("  ").trim_end().to_string()
    };
    let mut out = line(headers.to_vec());
    out.push('\n');
    for r in rows {
        out.push_str(&line(r.iter().map(String::as_str).collect()));
        out.push('\n');
    }
    out
}

pub fn format_validate(workflow: &Workflow, plan: &ExecutionPlan) -> String {
    let mut s = format!(
        "Workflow '{}' is valid\nTasks: {}\nAgents: {}\n",
        workflow.name,
        plan.task_map.len(),
        workflow
            .agents
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    for (i, l) in plan.layers.iter().enumerate() {
        s.push_str(&format!("Layer {i}: [{}]\n", l.join(", ")));
    }
    s
}

pub fn format_dry_run(workflow: &Workflow, plan: &ExecutionPlan, concurrency: usize) -> String {
    let mut s = format!(
        "Dry run: '{}' ({} tasks, concurrency {concurrency})\n",
        workflow.name,
        plan.task_map.len()
    );
    for (i, layer) in plan.layers.iter().enumerate() {
        s.push_str(&format!("Layer {i}:\n"));
        for id in layer {
            let t = &plan.task_map[id];
            let retry = t.retry.as_ref().unwrap_or(&workflow.defaults.retry);
            s.push_str(&format!(
                "  - {id}  agent={} timeout={}s max_attempts={} depends_on=[{}]{}\n",
                resolve_agent_name(workflow, t).unwrap_or("?"),
                t.timeout_secs.unwrap_or(workflow.defaults.timeout_secs),
                retry.max_attempts,
                t.depends_on.join(", "),
                if t.allow_failure {
                    " allow_failure"
                } else {
                    ""
                },
            ));
        }
    }
    s.push_str("Templates: OK\n");
    s
}

pub fn format_run_summary(state: &RunState) -> String {
    let mut s = format!(
        "Run {}  workflow={}  status={}  duration={}\n",
        state.run_id,
        state.workflow_name,
        state.status.as_str(),
        format_duration(state.duration_ms)
    );
    s.push_str(&format_task_table(state));
    s
}

pub fn format_task_table(state: &RunState) -> String {
    let rows: Vec<Vec<String>> = state
        .task_order
        .iter()
        .filter_map(|id| state.tasks.get(id))
        .map(|t| {
            vec![
                t.task_id.clone(),
                t.status.as_str().to_string(),
                t.attempts.len().to_string(),
                format_duration(t.duration_ms),
                t.exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "-".into()),
                t.error
                    .clone()
                    .or_else(|| t.skip_reason.clone())
                    .map(|e| e.lines().next().unwrap_or("").to_string())
                    .unwrap_or_default(),
            ]
        })
        .collect();
    table(
        &[
            "TASK",
            "STATUS",
            "ATTEMPTS",
            "DURATION",
            "EXIT",
            "ERROR/REASON",
        ],
        &rows,
    )
}

pub fn format_status(state: &RunState) -> String {
    let mut s = format!(
        "Run:       {}\nWorkflow:  {}\nStatus:    {}\nStarted:   {}\nDuration:  {}\nConcurrency: {}  fail_fast: {}\n\n",
        state.run_id,
        state.workflow_name,
        state.status.as_str(),
        state.started_at.to_rfc3339(),
        format_duration(state.duration_ms),
        state.concurrency,
        state.fail_fast,
    );
    s.push_str(&format_task_table(state));
    s
}

pub fn format_list(runs: &[RunState]) -> String {
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|r| {
            vec![
                r.run_id.clone(),
                r.workflow_name.clone(),
                r.status.as_str().to_string(),
                format!(
                    "{}/{}",
                    r.count_status(crate::model::TaskStatus::Succeeded),
                    r.tasks.len()
                ),
                format_duration(r.duration_ms),
                r.started_at.to_rfc3339(),
            ]
        })
        .collect();
    table(
        &[
            "RUN_ID",
            "WORKFLOW",
            "STATUS",
            "TASKS",
            "DURATION",
            "STARTED_AT",
        ],
        &rows,
    )
}

pub fn format_event_line(e: &EventEnvelope) -> String {
    let body = match &e.event {
        RunEvent::RunStarted {
            workflow_name,
            total_tasks,
            concurrency,
            ..
        } => {
            format!("run started: {workflow_name} ({total_tasks} tasks, concurrency {concurrency})")
        }
        RunEvent::RunResumed {
            workflow_name,
            total_tasks,
            reused_tasks,
            remaining_tasks,
            concurrency,
            ..
        } => {
            format!(
                "run resumed: {workflow_name} ({remaining_tasks}/{total_tasks} tasks, reused {reused_tasks}, concurrency {concurrency})"
            )
        }
        RunEvent::RunCancelling { reason } => format!("run cancelling: {reason}"),
        RunEvent::RunFinished {
            status,
            duration_ms,
            succeeded,
            failed,
            skipped,
            cancelled,
        } => format!(
            "run finished: {} in {} (ok={succeeded} failed={failed} skipped={skipped} cancelled={cancelled})",
            status.as_str(),
            format_duration(Some(*duration_ms))
        ),
        RunEvent::TaskQueued { task_id } => format!("[{task_id}] queued"),
        RunEvent::TaskAttemptStarted {
            task_id,
            attempt,
            max_attempts,
            agent,
        } => {
            format!("[{task_id}] attempt {attempt}/{max_attempts} started (agent {agent})")
        }
        RunEvent::TaskAttemptFailed {
            task_id,
            attempt,
            error,
            will_retry,
            next_backoff_ms,
        } => {
            let first = error.lines().next().unwrap_or("");
            match (will_retry, next_backoff_ms) {
                (true, Some(b)) => {
                    format!("[{task_id}] attempt {attempt} failed: {first}; retrying in {b}ms")
                }
                _ => format!("[{task_id}] attempt {attempt} failed: {first}"),
            }
        }
        RunEvent::TaskSucceeded {
            task_id,
            duration_ms,
            ..
        } => {
            format!(
                "[{task_id}] succeeded in {}",
                format_duration(Some(*duration_ms))
            )
        }
        RunEvent::TaskFailed {
            task_id,
            attempts,
            error,
            ..
        } => {
            format!(
                "[{task_id}] FAILED after {attempts} attempt(s): {}",
                error.lines().next().unwrap_or("")
            )
        }
        RunEvent::TaskSkipped { task_id, reason } => format!("[{task_id}] skipped: {reason}"),
        RunEvent::TaskCancelled { task_id, reason } => format!("[{task_id}] cancelled: {reason}"),
        RunEvent::ApprovalRequested {
            task_id,
            policy_id,
            packet_hash,
            required_quorum,
        } => format!(
            "[{task_id}] waiting approval (policy={} quorum={required_quorum} hash={})",
            policy_id.as_deref().unwrap_or("default"),
            &packet_hash[..12.min(packet_hash.len())]
        ),
        RunEvent::ApprovalDecided {
            task_id,
            actor,
            decision,
            quorum_met,
            ..
        } => format!("[{task_id}] approval {decision} by {actor} (quorum_met={quorum_met})"),
        RunEvent::RunSuspended {
            reason,
            waiting_tasks,
        } => format!(
            "run suspended: {reason} (waiting: {})",
            waiting_tasks.join(", ")
        ),
        RunEvent::BudgetWarning {
            department_id,
            spent_usd,
            cap_usd,
            ratio,
        } => format!(
            "budget warning [{department_id}]: ${spent_usd:.4} / ${cap_usd:.2} ({:.0}%)",
            ratio * 100.0
        ),
        RunEvent::BudgetBlocked {
            task_id,
            department_id,
            reason,
        } => format!("[{task_id}] BUDGET BLOCKED [{department_id}]: {reason}"),
        RunEvent::CostRecorded {
            task_id,
            department_id,
            tokens_in,
            tokens_out,
            cost_usd,
        } => format!(
            "[{task_id}] cost recorded [{department_id}]: ${cost_usd:.4} (in={tokens_in} out={tokens_out})"
        ),
    };
    format!("{:>4} {} {body}", e.seq, e.timestamp.format("%H:%M:%S%.3f"))
}

pub fn format_events(events: &[EventEnvelope]) -> String {
    events
        .iter()
        .map(format_event_line)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_formatting() {
        assert_eq!(format_duration(None), "-");
        assert_eq!(format_duration(Some(12)), "12ms");
        assert_eq!(format_duration(Some(1500)), "1.5s");
    }

    #[test]
    fn table_aligns_columns() {
        let t = table(&["A", "BB"], &[vec!["xxx".into(), "y".into()]]);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines[0], "A    BB");
        assert_eq!(lines[1], "xxx  y");
    }
}
