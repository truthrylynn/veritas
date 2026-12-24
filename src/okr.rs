//! Digital Twin of an Organization (DTO) Telemetry & automatic OKR/KPI projection (L0/L1/L2).

use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::budget::BudgetLedger;
use crate::error::{ValidationError, VeritasError};
use crate::eval::EvalStore;
use crate::model::{RunStatus, WorkflowFormat};
use crate::store::RunStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KpiMetricKind {
    /// Percentage (0~100) of succeeded tasks across eval records.
    CompletionRate,
    /// Percentage (0~100) of tasks passing on attempt 1 without rework.
    FirstPassRate,
    /// Average duration in milliseconds across succeeded runs (lower is better).
    AvgLeadTimeMs,
    /// Total count of succeeded runs.
    TotalCompletedRuns,
    /// Average USD cost per task across eval records (lower is better).
    AvgCostPerTaskUsd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyResultSpec {
    pub id: String,
    pub title: String,
    pub metric: KpiMetricKind,
    pub target: f64,
    #[serde(default)]
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectiveSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub owner_department: Option<String>,
    #[serde(default)]
    pub key_results: Vec<KeyResultSpec>,
}

/// Declarative OKR specification (`okr-2026-q4.yaml` / `.toml` / `.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkrSpec {
    pub quarter: String,
    #[serde(default)]
    pub objectives: Vec<ObjectiveSpec>,
}

impl OkrSpec {
    pub fn from_str_with_format(s: &str, format: WorkflowFormat) -> Result<Self, ValidationError> {
        match format {
            WorkflowFormat::Json => {
                serde_json::from_str(s).map_err(|e| ValidationError::InvalidPolicy(e.to_string()))
            }
            WorkflowFormat::Toml => {
                toml::from_str(s).map_err(|e| ValidationError::InvalidPolicy(e.to_string()))
            }
            WorkflowFormat::Yaml => serde_yaml_ng::from_str(s)
                .map_err(|e| ValidationError::InvalidPolicy(e.to_string())),
        }
    }

    pub fn from_path(path: &Path) -> Result<Self, VeritasError> {
        let format = WorkflowFormat::from_path(path)?;
        let text = std::fs::read_to_string(path)?;
        Ok(Self::from_str_with_format(&text, format)?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyResultStatus {
    pub id: String,
    pub title: String,
    pub metric: KpiMetricKind,
    pub current: f64,
    pub target: f64,
    pub unit: String,
    pub progress_pct: f64,
    pub on_track: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectiveStatus {
    pub id: String,
    pub title: String,
    pub owner_department: Option<String>,
    pub key_results: Vec<KeyResultStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkrReport {
    pub quarter: String,
    pub total_runs: usize,
    pub completed_runs: usize,
    pub total_eval_tasks: usize,
    pub rework_rate_pct: f64,
    pub monthly_spend_usd: f64,
    pub objectives: Vec<ObjectiveStatus>,
}

/// Projects live DTO telemetry from `RunStore`, `EvalStore`, and `BudgetLedger` onto `OkrSpec`.
pub fn project_okrs(
    spec: &OkrSpec,
    run_store: &RunStore,
    eval_store: &EvalStore,
    budget_ledger: &BudgetLedger,
) -> Result<OkrReport, VeritasError> {
    let runs = run_store.list_runs(None, 10_000)?;
    let completed: Vec<_> = runs
        .iter()
        .filter(|r| r.status == RunStatus::Succeeded)
        .collect();
    let avg_lead_ms = if completed.is_empty() {
        0.0
    } else {
        let sum: u64 = completed.iter().filter_map(|r| r.duration_ms).sum();
        sum as f64 / completed.len() as f64
    };

    let evals = eval_store.load_all()?;
    let total_eval = evals.len();
    let rework_rate_pct = if total_eval == 0 {
        0.0
    } else {
        (evals.iter().filter(|e| e.attempts > 1).count() as f64 / total_eval as f64) * 100.0
    };

    let spend_map = budget_ledger.summarize_current_month(Utc::now())?;
    let monthly_spend_usd: f64 = spend_map.values().map(|s| s.monthly_spent_usd).sum();

    let objectives = spec
        .objectives
        .iter()
        .map(|obj| {
            // Filter eval records by objective's owner_department when specified.
            let scoped_evals: Vec<_> = match &obj.owner_department {
                Some(dept) => evals
                    .iter()
                    .filter(|e| e.department_id.as_deref() == Some(dept.as_str()))
                    .collect(),
                None => evals.iter().collect(),
            };
            let n = scoped_evals.len();
            let completion_rate = if n == 0 {
                0.0
            } else {
                (scoped_evals.iter().filter(|e| e.succeeded).count() as f64 / n as f64) * 100.0
            };
            let first_pass_rate = if n == 0 {
                0.0
            } else {
                (scoped_evals
                    .iter()
                    .filter(|e| e.succeeded && e.attempts <= 1)
                    .count() as f64
                    / n as f64)
                    * 100.0
            };
            let avg_cost = if n == 0 {
                0.0
            } else {
                scoped_evals.iter().map(|e| e.cost_usd).sum::<f64>() / n as f64
            };

            let krs = obj
                .key_results
                .iter()
                .map(|kr| {
                    let (current, lower_is_better) = match kr.metric {
                        KpiMetricKind::CompletionRate => (completion_rate, false),
                        KpiMetricKind::FirstPassRate => (first_pass_rate, false),
                        KpiMetricKind::AvgLeadTimeMs => (avg_lead_ms, true),
                        KpiMetricKind::TotalCompletedRuns => (completed.len() as f64, false),
                        KpiMetricKind::AvgCostPerTaskUsd => (avg_cost, true),
                    };
                    let (progress_pct, on_track) = if lower_is_better {
                        let ok = current <= kr.target;
                        let pct = if current <= 0.0 || kr.target <= 0.0 {
                            if ok { 100.0 } else { 0.0 }
                        } else {
                            ((kr.target / current) * 100.0).clamp(0.0, 100.0)
                        };
                        (pct, ok)
                    } else {
                        let pct = if kr.target <= 0.0 {
                            100.0
                        } else {
                            ((current / kr.target) * 100.0).clamp(0.0, 100.0)
                        };
                        (pct, current >= kr.target)
                    };
                    KeyResultStatus {
                        id: kr.id.clone(),
                        title: kr.title.clone(),
                        metric: kr.metric,
                        current,
                        target: kr.target,
                        unit: kr.unit.clone(),
                        progress_pct,
                        on_track,
                    }
                })
                .collect();
            ObjectiveStatus {
                id: obj.id.clone(),
                title: obj.title.clone(),
                owner_department: obj.owner_department.clone(),
                key_results: krs,
            }
        })
        .collect();

    Ok(OkrReport {
        quarter: spec.quarter.clone(),
        total_runs: runs.len(),
        completed_runs: completed.len(),
        total_eval_tasks: total_eval,
        rework_rate_pct,
        monthly_spend_usd,
        objectives,
    })
}
