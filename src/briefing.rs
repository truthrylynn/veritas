//! Executive Briefing & Pending Approval Dossier ("Minimal Explanation Packet") (L3).
//!
//! Grounded in:
//! - "Delegation-Scoped Agent Observability" (arXiv 2025/2026)
//! - "OrchVis: Hierarchical Multi-Agent Orchestration for Human Oversight" (arXiv:2510.24937)
//! - "Supervision Tax & Cognitive Forcing Functions" (CHI 2024/2025)

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::approval::{ApprovalDecisionKind, ApprovalStatus, ApprovalStore};
use crate::artifact::{ArtifactRef, ArtifactStore};
use crate::budget::{BudgetLedger, DepartmentSpendSummary};
use crate::error::VeritasError;
use crate::model::{RunStatus, TaskStatus};
use crate::store::RunStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BriefingFormat {
    Terminal,
    Markdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskProgressItem {
    pub task_id: String,
    pub status: String,
    pub duration_ms: Option<u64>,
    pub attempts: usize,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalDossierItem {
    pub run_id: String,
    pub workflow_name: String,
    pub gate_id: String,
    pub status: String,
    #[serde(default)]
    pub risk_level: Option<String>,
    pub requires_packet_hash: bool,
    pub summary: String,
    pub approvals_received: usize,
    pub required_quorum: usize,
    pub approver_groups: Vec<String>,
    pub packet_hash: String,
    pub packet_hash_short: String,
    pub approve_command: String,
    pub reject_command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunBriefing {
    pub run_id: String,
    pub workflow_name: String,
    pub status: String,
    pub progress_pct: u8,
    pub tasks_total: usize,
    pub tasks_succeeded: usize,
    pub tasks_waiting_approval: usize,
    pub tasks_failed: usize,
    pub duration_ms: Option<u64>,
    pub bottleneck_task_id: Option<String>,
    pub bottleneck_duration_ms: Option<u64>,
    pub run_cost_usd: f64,
    pub run_tokens_in: u64,
    pub run_tokens_out: u64,
    pub tasks: Vec<TaskProgressItem>,
    pub artifacts: Vec<ArtifactRef>,
    pub approvals: Vec<ApprovalDossierItem>,
    pub department_spend: BTreeMap<String, DepartmentSpendSummary>,
    pub next_action: String,
}

/// Build an Executive Briefing ("Minimal Explanation Packet") for a single run.
pub fn build_run_briefing(
    store: &RunStore,
    run_id_or_prefix: &str,
) -> Result<RunBriefing, VeritasError> {
    let resolved = store.resolve_run_id(run_id_or_prefix)?;
    let state = store.load_state(&resolved)?;

    let tasks_total = state.task_order.len();
    let tasks_succeeded = state.count_status(TaskStatus::Succeeded);
    let tasks_waiting_approval = state.count_status(TaskStatus::WaitingApproval);
    let tasks_failed = state.count_status(TaskStatus::Failed);
    let progress_pct = if tasks_total == 0 {
        100
    } else {
        ((tasks_succeeded as f64 / tasks_total as f64) * 100.0).round() as u8
    };

    let tasks: Vec<TaskProgressItem> = state
        .task_order
        .iter()
        .filter_map(|id| state.tasks.get(id))
        .map(|t| TaskProgressItem {
            task_id: t.task_id.clone(),
            status: t.status.as_str().to_string(),
            duration_ms: t.duration_ms,
            attempts: t.attempts.len(),
            note: t
                .error
                .clone()
                .or_else(|| t.skip_reason.clone())
                .map(|s| s.lines().next().unwrap_or("").to_string()),
        })
        .collect();

    let artifacts = ArtifactStore::new(store.root_dir())
        .load_run_index(&resolved)?
        .into_values()
        .collect::<Vec<_>>();

    let raw_approvals = ApprovalStore::new(store.root_dir()).load_all(&resolved)?;
    let approvals: Vec<ApprovalDossierItem> = raw_approvals
        .into_iter()
        .map(|(gate_id, rec)| {
            let received = rec
                .decisions
                .iter()
                .filter(|d| d.decision == ApprovalDecisionKind::Approved)
                .count();
            let short = rec.packet_hash.chars().take(12).collect::<String>();
            let high_risk = rec.risk_level.as_deref() == Some("high") || rec.required_quorum >= 2;
            let approve_command = if high_risk {
                format!(
                    "veritas approve {} {} --by <approver-id> --packet-hash {}",
                    resolved, gate_id, short
                )
            } else {
                format!(
                    "veritas approve {} {} --by <approver-id>",
                    resolved, gate_id
                )
            };
            ApprovalDossierItem {
                run_id: resolved.clone(),
                workflow_name: state.workflow_name.clone(),
                gate_id: gate_id.clone(),
                status: rec.status.as_str().to_string(),
                risk_level: rec.risk_level,
                requires_packet_hash: high_risk,
                summary: rec.summary,
                approvals_received: received,
                required_quorum: rec.required_quorum as usize,
                approver_groups: rec.approver_groups,
                packet_hash: rec.packet_hash,
                packet_hash_short: short,
                approve_command,
                reject_command: format!(
                    "veritas reject {} {} --by <approver-id> --comment \"<reason>\"",
                    resolved, gate_id
                ),
            }
        })
        .collect();

    let ledger = BudgetLedger::new(store.root_dir());
    let now = chrono::Utc::now();
    let (run_cost_usd, run_tokens_in, run_tokens_out) = ledger.summarize_run(&resolved, now)?;
    let department_spend = ledger.summarize_current_month(now)?;

    let (bottleneck_task_id, bottleneck_duration_ms) = tasks
        .iter()
        .filter_map(|t| t.duration_ms.map(|d| (t.task_id.clone(), d)))
        .max_by_key(|(_, d)| *d)
        .map(|(id, d)| (Some(id), Some(d)))
        .unwrap_or((None, None));

    let next_action = match state.status {
        RunStatus::WaitingApproval => {
            if let Some(pending) = approvals.iter().find(|a| a.status == "pending") {
                format!(
                    "결재 대기 중: `{}` 실행 후 `veritas resume {}`로 재개하세요.",
                    pending.approve_command, resolved
                )
            } else {
                format!(
                    "결재 승인 완료됨: `veritas resume {}`로 실행을 재개하세요.",
                    resolved
                )
            }
        }
        RunStatus::Failed => format!(
            "실패 태스크 확인 후 `veritas resume {}`로 재시도하세요.",
            resolved
        ),
        RunStatus::Succeeded => {
            "모든 태스크가 정상 완료되었습니다. 산출물 해시를 확인하세요.".into()
        }
        RunStatus::Cancelled => format!(
            "취소된 실행입니다. 필요 시 `veritas resume {}`로 재개하세요.",
            resolved
        ),
        RunStatus::Pending | RunStatus::Running => "실행 진행 중입니다.".into(),
    };

    Ok(RunBriefing {
        run_id: resolved,
        workflow_name: state.workflow_name,
        status: state.status.as_str().to_string(),
        progress_pct,
        tasks_total,
        tasks_succeeded,
        tasks_waiting_approval,
        tasks_failed,
        duration_ms: state.duration_ms,
        bottleneck_task_id,
        bottleneck_duration_ms,
        run_cost_usd,
        run_tokens_in,
        run_tokens_out,
        tasks,
        artifacts,
        approvals,
        department_spend,
        next_action,
    })
}

/// Scan waiting runs for all pending approval gates (no 50-run silent truncation).
pub fn collect_pending_approvals(
    store: &RunStore,
) -> Result<Vec<ApprovalDossierItem>, VeritasError> {
    let runs = store.list_runs(Some(RunStatus::WaitingApproval), 10_000)?;
    let approval_store = ApprovalStore::new(store.root_dir());
    let mut items = Vec::new();
    for run in runs {
        let records = approval_store.load_all(&run.run_id)?;
        for (gate_id, rec) in records {
            if rec.status == ApprovalStatus::Pending {
                let received = rec
                    .decisions
                    .iter()
                    .filter(|d| d.decision == ApprovalDecisionKind::Approved)
                    .count();
                let short = rec.packet_hash.chars().take(12).collect::<String>();
                let high_risk =
                    rec.risk_level.as_deref() == Some("high") || rec.required_quorum >= 2;
                let approve_command = if high_risk {
                    format!(
                        "veritas approve {} {} --by <approver-id> --packet-hash {}",
                        run.run_id, gate_id, short
                    )
                } else {
                    format!(
                        "veritas approve {} {} --by <approver-id>",
                        run.run_id, gate_id
                    )
                };
                items.push(ApprovalDossierItem {
                    run_id: run.run_id.clone(),
                    workflow_name: run.workflow_name.clone(),
                    gate_id: gate_id.clone(),
                    status: rec.status.as_str().to_string(),
                    risk_level: rec.risk_level,
                    requires_packet_hash: high_risk,
                    summary: rec.summary,
                    approvals_received: received,
                    required_quorum: rec.required_quorum as usize,
                    approver_groups: rec.approver_groups,
                    packet_hash: rec.packet_hash,
                    packet_hash_short: short,
                    approve_command,
                    reject_command: format!(
                        "veritas reject {} {} --by <approver-id> --comment \"<reason>\"",
                        run.run_id, gate_id
                    ),
                });
            }
        }
    }
    Ok(items)
}

fn progress_bar(pct: u8, width: usize) -> String {
    let filled = ((usize::from(pct) * width) + 50) / 100;
    let filled = filled.min(width);
    format!(
        "[{}{}] {}%",
        "#".repeat(filled),
        "-".repeat(width - filled),
        pct
    )
}

pub fn format_run_briefing(b: &RunBriefing, format: BriefingFormat) -> String {
    match format {
        BriefingFormat::Terminal => {
            let mut out = format!(
                "=== Veritas Executive Briefing ===\nRun:      {}  ({})\nStatus:   {}\nProgress: {}  ({}/{} succeeded, {} waiting, {} failed)\nRun Cost: ${:.4}  (tokens: in={} / out={})\n",
                b.run_id,
                b.workflow_name,
                b.status,
                progress_bar(b.progress_pct, 20),
                b.tasks_succeeded,
                b.tasks_total,
                b.tasks_waiting_approval,
                b.tasks_failed,
                b.run_cost_usd,
                b.run_tokens_in,
                b.run_tokens_out
            );
            if let (Some(bt), Some(bd)) = (&b.bottleneck_task_id, b.bottleneck_duration_ms) {
                out.push_str(&format!("Bottleneck: {bt} ({bd}ms)\n"));
            }

            out.push_str("\n[Tasks]\n");
            for t in &b.tasks {
                let dur = t
                    .duration_ms
                    .map(|d| format!("{d}ms"))
                    .unwrap_or_else(|| "-".into());
                let note = t
                    .note
                    .as_deref()
                    .map(|n| format!("  // {n}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "  - {:<22} {:<16} {:>7}  attempts={}{note}\n",
                    t.task_id, t.status, dur, t.attempts
                ));
            }

            if !b.artifacts.is_empty() {
                out.push_str("\n[Artifacts]\n");
                for a in &b.artifacts {
                    let short = a.sha256.chars().take(12).collect::<String>();
                    let media = a
                        .media_type
                        .as_deref()
                        .unwrap_or("application/octet-stream");
                    out.push_str(&format!(
                        "  - {} ({}, {}B, sha256={})\n",
                        a.name, media, a.size_bytes, short
                    ));
                }
            }

            if !b.approvals.is_empty() {
                out.push_str("\n[Approval Gates]\n");
                for a in &b.approvals {
                    out.push_str(&format!(
                        "  - {} [{}] quorum={}/{} hash={} summary={}\n",
                        a.gate_id,
                        a.status,
                        a.approvals_received,
                        a.required_quorum,
                        a.packet_hash_short,
                        a.summary
                    ));
                    if a.status == "pending" {
                        out.push_str(&format!("    Approve: {}\n", a.approve_command));
                        out.push_str(&format!("    Reject:  {}\n", a.reject_command));
                    }
                }
            }

            if !b.department_spend.is_empty() {
                out.push_str("\n[Monthly FinOps Spend]\n");
                for (dept, s) in &b.department_spend {
                    out.push_str(&format!(
                        "  - {dept}: monthly=${:.4} daily=${:.4} tokens={}/{}\n",
                        s.monthly_spent_usd,
                        s.daily_spent_usd,
                        s.total_tokens_in,
                        s.total_tokens_out
                    ));
                }
            }

            out.push_str(&format!("\n[Next Action]\n  {}\n", b.next_action));
            out
        }
        BriefingFormat::Markdown => {
            let mut out = format!(
                "## Veritas 브리핑 — `{}` (`{}`)\n\n\
                 - **상태**: `{}` | **진행률**: {} ({}/{})\n\
                 - **결재 대기**: {}건 | **실패**: {}건\n\n\
                 ### 태스크 현황\n\
                 | 태스크 | 상태 | 시도 | 비고 |\n\
                 |---|---|---|---|\n",
                b.workflow_name,
                b.run_id,
                b.status,
                progress_bar(b.progress_pct, 16),
                b.tasks_succeeded,
                b.tasks_total,
                b.tasks_waiting_approval,
                b.tasks_failed
            );
            for t in &b.tasks {
                out.push_str(&format!(
                    "| `{}` | `{}` | {} | {} |\n",
                    t.task_id,
                    t.status,
                    t.attempts,
                    t.note.as_deref().unwrap_or("-")
                ));
            }
            if !b.artifacts.is_empty() {
                out.push_str("\n### 산출물 (Content-Addressed)\n");
                for a in &b.artifacts {
                    let short = a.sha256.chars().take(12).collect::<String>();
                    let media = a
                        .media_type
                        .as_deref()
                        .unwrap_or("application/octet-stream");
                    out.push_str(&format!(
                        "- `{}` (`{}`, {}B, `sha256:{}...`)\n",
                        a.name, media, a.size_bytes, short
                    ));
                }
            }
            if !b.approvals.is_empty() {
                out.push_str("\n### 결재 게이트\n");
                for a in &b.approvals {
                    out.push_str(&format!(
                        "- `{}`: **{}** ({}/{}) — {} (`hash:{}`)\n",
                        a.gate_id,
                        a.status,
                        a.approvals_received,
                        a.required_quorum,
                        a.summary,
                        a.packet_hash_short
                    ));
                    if a.status == "pending" {
                        out.push_str(&format!("  - 승인: `{}`\n", a.approve_command));
                    }
                }
            }
            out.push_str(&format!("\n### 다음 액션\n- {}\n", b.next_action));
            out
        }
    }
}

pub fn format_pending_approvals(items: &[ApprovalDossierItem], format: BriefingFormat) -> String {
    if items.is_empty() {
        return match format {
            BriefingFormat::Terminal => "No pending approval gates across runs.\n".into(),
            BriefingFormat::Markdown => {
                "### 결재 대기 목록\n- 현재 승인 대기 중인 게이트가 없습니다.\n".into()
            }
        };
    }
    match format {
        BriefingFormat::Terminal => {
            let mut out = format!("=== Pending Approval Dossier ({} items) ===\n", items.len());
            for (i, a) in items.iter().enumerate() {
                out.push_str(&format!(
                    "\n{}. [{} / {}] gate={}  quorum={}/{}  hash={}\n   Approvers: {}\n   Summary:   {}\n   Approve:   {}\n   Reject:    {}\n",
                    i + 1,
                    a.run_id,
                    a.workflow_name,
                    a.gate_id,
                    a.approvals_received,
                    a.required_quorum,
                    a.packet_hash_short,
                    a.approver_groups.join(", "),
                    a.summary,
                    a.approve_command,
                    a.reject_command
                ));
            }
            out
        }
        BriefingFormat::Markdown => {
            let mut out = format!("## 결재 대기 도시에 ({}건)\n\n", items.len());
            for a in items {
                out.push_str(&format!(
                    "- [ ] **`{}` / `{}`** (`{}`)\n  - 요약: {}\n  - 정족수: {}/{} | 승인권자: `{}` | TOCTOU 해시: `{}`\n  - 승인 명령: `{}`\n",
                    a.workflow_name,
                    a.gate_id,
                    a.run_id,
                    a.summary,
                    a.approvals_received,
                    a.required_quorum,
                    a.approver_groups.join(", "),
                    a.packet_hash_short,
                    a.approve_command
                ));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_bar_renders_bounds() {
        assert_eq!(progress_bar(0, 10), "[----------] 0%");
        assert_eq!(progress_bar(50, 10), "[#####-----] 50%");
        assert_eq!(progress_bar(100, 10), "[##########] 100%");
    }
}
