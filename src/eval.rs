//! Continuous task evaluation records and per-role KPI scorecards (L0/L2).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;
use crate::model::{RunId, TaskId};

/// Evaluation record appended after every agent task completes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalRecord {
    pub timestamp: DateTime<Utc>,
    pub run_id: RunId,
    pub task_id: TaskId,
    pub role_id: String,
    #[serde(default)]
    pub department_id: Option<String>,
    pub succeeded: bool,
    pub attempts: u32,
    pub duration_ms: u64,
    pub cost_usd: f64,
    /// Deterministic execution score (0.0 ~ 100.0): 100 for 1st-pass success, penalized on retries, 0 on failure.
    pub score: f64,
}

impl EvalRecord {
    pub fn compute_score(succeeded: bool, attempts: u32) -> f64 {
        if !succeeded {
            return 0.0;
        }
        let retries = attempts.saturating_sub(1) as f64;
        (100.0 - retries * 15.0).max(40.0)
    }
}

/// Aggregated KPI scorecard for a single role across recorded runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleScorecard {
    pub role_id: String,
    #[serde(default)]
    pub department_id: Option<String>,
    pub total_tasks: usize,
    pub succeeded_tasks: usize,
    pub completion_rate: f64,
    pub rework_rate: f64,
    pub avg_score: f64,
    pub total_cost_usd: f64,
    pub avg_cost_per_task_usd: f64,
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> StoreError + '_ {
    move |source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn serde_err(path: &Path) -> impl FnOnce(serde_json::Error) -> StoreError + '_ {
    move |source| StoreError::Serde {
        path: path.to_path_buf(),
        source,
    }
}

/// Append-only evaluation store under `<state_dir>/evals/records.jsonl`.
#[derive(Debug, Clone)]
pub struct EvalStore {
    root_dir: PathBuf,
}

impl EvalStore {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: state_dir.into(),
        }
    }

    fn records_path(&self) -> PathBuf {
        self.root_dir.join("evals").join("records.jsonl")
    }

    pub fn record(&self, rec: &EvalRecord) -> Result<(), StoreError> {
        let path = self.records_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        let mut line = serde_json::to_vec(rec).map_err(serde_err(&path))?;
        line.push(b'\n');
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(io_err(&path))?;
        f.write_all(&line).map_err(io_err(&path))?;
        f.flush().map_err(io_err(&path))?;
        Ok(())
    }

    pub fn load_all(&self) -> Result<Vec<EvalRecord>, StoreError> {
        let path = self.records_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&path).map_err(io_err(&path))?;
        let mut out = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: EvalRecord = serde_json::from_str(trimmed).map_err(serde_err(&path))?;
            out.push(rec);
        }
        Ok(out)
    }

    pub fn scorecards(&self) -> Result<Vec<RoleScorecard>, StoreError> {
        let mut grouped: BTreeMap<String, Vec<EvalRecord>> = BTreeMap::new();
        for rec in self.load_all()? {
            grouped.entry(rec.role_id.clone()).or_default().push(rec);
        }
        let mut cards = Vec::with_capacity(grouped.len());
        for (role_id, recs) in grouped {
            let total = recs.len();
            let succeeded = recs.iter().filter(|r| r.succeeded).count();
            let reworked = recs
                .iter()
                .filter(|r| r.attempts > 1 || !r.succeeded)
                .count();
            let total_score: f64 = recs.iter().map(|r| r.score).sum();
            let total_cost: f64 = recs.iter().map(|r| r.cost_usd).sum();
            let dept = recs.iter().find_map(|r| r.department_id.clone());
            cards.push(RoleScorecard {
                role_id,
                department_id: dept,
                total_tasks: total,
                succeeded_tasks: succeeded,
                completion_rate: if total > 0 {
                    succeeded as f64 / total as f64
                } else {
                    0.0
                },
                rework_rate: if total > 0 {
                    reworked as f64 / total as f64
                } else {
                    0.0
                },
                avg_score: if total > 0 {
                    total_score / total as f64
                } else {
                    0.0
                },
                total_cost_usd: total_cost,
                avg_cost_per_task_usd: if total > 0 {
                    total_cost / total as f64
                } else {
                    0.0
                },
            });
        }
        Ok(cards)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregates_role_scorecards() {
        let tmp = tempfile::tempdir().unwrap();
        let store = EvalStore::new(tmp.path());
        store
            .record(&EvalRecord {
                timestamp: Utc::now(),
                run_id: "r1".into(),
                task_id: "t1".into(),
                role_id: "role-engineer".into(),
                department_id: Some("dept-eng".into()),
                succeeded: true,
                attempts: 1,
                duration_ms: 50,
                cost_usd: 0.4,
                score: EvalRecord::compute_score(true, 1),
            })
            .unwrap();
        store
            .record(&EvalRecord {
                timestamp: Utc::now(),
                run_id: "r1".into(),
                task_id: "t2".into(),
                role_id: "role-engineer".into(),
                department_id: Some("dept-eng".into()),
                succeeded: true,
                attempts: 2,
                duration_ms: 80,
                cost_usd: 0.6,
                score: EvalRecord::compute_score(true, 2),
            })
            .unwrap();

        let cards = store.scorecards().unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].total_tasks, 2);
        assert!((cards[0].completion_rate - 1.0).abs() < 1e-6);
        assert!((cards[0].rework_rate - 0.5).abs() < 1e-6);
        assert!((cards[0].avg_score - 92.5).abs() < 1e-6);
        assert!((cards[0].avg_cost_per_task_usd - 0.5).abs() < 1e-6);
    }
}
