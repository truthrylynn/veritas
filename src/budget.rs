//! Department budget policies, append-only cost ledger, and pre-flight circuit breaker (L0/L1/L2).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{StoreError, ValidationError, VeritasError};
use crate::model::{RunId, TaskId, WorkflowFormat};

fn default_budget_version() -> String {
    "1".to_string()
}

fn default_hard_stop() -> bool {
    true
}

fn default_warn_ratio() -> f64 {
    0.80
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalBudgetConfig {
    #[serde(default = "default_hard_stop")]
    pub hard_stop_on_exhaustion: bool,
    #[serde(default = "default_warn_ratio")]
    pub warn_threshold_ratio: f64,
}

impl Default for GlobalBudgetConfig {
    fn default() -> Self {
        Self {
            hard_stop_on_exhaustion: default_hard_stop(),
            warn_threshold_ratio: default_warn_ratio(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepartmentBudgetCap {
    pub department_id: String,
    #[serde(default)]
    pub monthly_cap_usd: Option<f64>,
    #[serde(default)]
    pub daily_cap_usd: Option<f64>,
    #[serde(default)]
    pub max_per_run_usd: Option<f64>,
    #[serde(default)]
    pub max_tokens_per_run: Option<u64>,
}

/// Declarative FinOps budget specification (`budgets.toml` / `.yaml` / `.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BudgetPolicySpec {
    #[serde(default = "default_budget_version")]
    pub version: String,
    #[serde(default)]
    pub global: GlobalBudgetConfig,
    #[serde(default)]
    pub departments: Vec<DepartmentBudgetCap>,
}

impl BudgetPolicySpec {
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

    pub fn cap_for(&self, dept_id: &str) -> Option<&DepartmentBudgetCap> {
        self.departments.iter().find(|d| d.department_id == dept_id)
    }
}

/// Single append-only ledger entry written to `<state_dir>/ledger/YYYY-MM.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostEntry {
    pub timestamp: DateTime<Utc>,
    pub department_id: String,
    pub run_id: RunId,
    pub task_id: TaskId,
    pub role_id: String,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DepartmentSpendSummary {
    pub department_id: String,
    pub monthly_spent_usd: f64,
    pub daily_spent_usd: f64,
    pub total_tokens_in: u64,
    pub total_tokens_out: u64,
    pub entries: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BudgetCheckOutcome {
    Ok,
    SoftLimitWarning {
        department_id: String,
        spent_usd: f64,
        cap_usd: f64,
        ratio: f64,
    },
    HardLimitExceeded {
        department_id: String,
        reason: String,
    },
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

/// Append-only monthly JSONL budget ledger under `<state_dir>/ledger/YYYY-MM.jsonl`.
#[derive(Debug, Clone)]
pub struct BudgetLedger {
    root_dir: PathBuf,
    reservations: Arc<Mutex<BTreeMap<String, f64>>>,
}

impl BudgetLedger {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: state_dir.into(),
            reservations: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    fn ledger_path(&self, ts: DateTime<Utc>) -> PathBuf {
        self.root_dir
            .join("ledger")
            .join(format!("{}.jsonl", ts.format("%Y-%m")))
    }

    fn quarantine_path(&self, ts: DateTime<Utc>) -> PathBuf {
        self.root_dir
            .join("ledger")
            .join(format!("{}.quarantine.jsonl", ts.format("%Y-%m")))
    }

    pub fn record(&self, entry: &CostEntry) -> Result<(), StoreError> {
        let path = self.ledger_path(entry.timestamp);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        let mut line = serde_json::to_vec(entry).map_err(serde_err(&path))?;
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

    pub fn load_month(&self, now: DateTime<Utc>) -> Result<Vec<CostEntry>, StoreError> {
        let path = self.ledger_path(now);
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&path).map_err(io_err(&path))?;
        let mut entries = Vec::new();
        let mut corrupted = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<CostEntry>(trimmed) {
                Ok(entry) => entries.push(entry),
                Err(_) => corrupted.push(trimmed),
            }
        }
        if !corrupted.is_empty() {
            let qpath = self.quarantine_path(now);
            if let Ok(mut f) = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&qpath)
            {
                for bad in corrupted {
                    let _ = writeln!(f, "{bad}");
                }
            }
        }
        Ok(entries)
    }

    /// Returns `(cost_usd, tokens_in, tokens_out)` recorded for a specific `run_id`.
    pub fn summarize_run(
        &self,
        run_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(f64, u64, u64), StoreError> {
        let mut cost = 0.0;
        let mut tin = 0u64;
        let mut tout = 0u64;
        for e in self.load_month(now)? {
            if e.run_id == run_id {
                cost += e.cost_usd;
                tin += e.tokens_in;
                tout += e.tokens_out;
            }
        }
        Ok((cost, tin, tout))
    }

    pub fn summarize_current_month(
        &self,
        now: DateTime<Utc>,
    ) -> Result<BTreeMap<String, DepartmentSpendSummary>, StoreError> {
        let today = now.date_naive();
        let mut map: BTreeMap<String, DepartmentSpendSummary> = BTreeMap::new();
        for e in self.load_month(now)? {
            let s = map
                .entry(e.department_id.clone())
                .or_insert_with(|| DepartmentSpendSummary {
                    department_id: e.department_id.clone(),
                    ..Default::default()
                });
            s.monthly_spent_usd += e.cost_usd;
            if e.timestamp.date_naive() == today {
                s.daily_spent_usd += e.cost_usd;
            }
            s.total_tokens_in += e.tokens_in;
            s.total_tokens_out += e.tokens_out;
            s.entries += 1;
        }
        Ok(map)
    }

    /// Evaluates pre-flight budget caps for `department_id` before executing a task.
    /// Enforces Fail-Closed when a budget policy defines departments and `department_id` is missing.
    pub fn check_preflight(
        &self,
        policy: &BudgetPolicySpec,
        department_id: &str,
        run_id: &str,
        estimated_cost_usd: f64,
        now: DateTime<Utc>,
    ) -> Result<BudgetCheckOutcome, StoreError> {
        self.evaluate_preflight(
            policy,
            department_id,
            run_id,
            estimated_cost_usd,
            now,
            false,
        )
    }

    /// Two-Phase Reservation pre-flight: atomically reserves `estimated_cost_usd` under a mutex
    /// so parallel tasks in the same department cannot race past budget caps.
    pub fn reserve_preflight(
        &self,
        policy: &BudgetPolicySpec,
        department_id: &str,
        run_id: &str,
        estimated_cost_usd: f64,
        now: DateTime<Utc>,
    ) -> Result<BudgetCheckOutcome, StoreError> {
        self.evaluate_preflight(policy, department_id, run_id, estimated_cost_usd, now, true)
    }

    /// Releases a previously reserved amount after a task settles or aborts.
    pub fn release_reservation(&self, department_id: &str, reserved_usd: f64) {
        if let Ok(mut guard) = self.reservations.lock()
            && let Some(val) = guard.get_mut(department_id)
        {
            *val = (*val - reserved_usd).max(0.0);
        }
    }

    fn evaluate_preflight(
        &self,
        policy: &BudgetPolicySpec,
        department_id: &str,
        run_id: &str,
        estimated_cost_usd: f64,
        now: DateTime<Utc>,
        reserve: bool,
    ) -> Result<BudgetCheckOutcome, StoreError> {
        let Some(cap) = policy.cap_for(department_id) else {
            if policy.global.hard_stop_on_exhaustion && !policy.departments.is_empty() {
                return Ok(BudgetCheckOutcome::HardLimitExceeded {
                    department_id: department_id.to_string(),
                    reason: format!(
                        "fail-closed: department '{department_id}' is not registered in budget policy"
                    ),
                });
            }
            return Ok(BudgetCheckOutcome::Ok);
        };
        let mut res_guard = self.reservations.lock().unwrap_or_else(|e| e.into_inner());
        let in_flight = *res_guard.get(department_id).unwrap_or(&0.0);

        let entries = self.load_month(now)?;
        let today = now.date_naive();
        let mut monthly = in_flight;
        let mut daily = in_flight;
        let mut run_cost = in_flight;
        let mut run_tokens: u64 = 0;
        for e in entries {
            if e.department_id != department_id {
                continue;
            }
            monthly += e.cost_usd;
            if e.timestamp.date_naive() == today {
                daily += e.cost_usd;
            }
            if e.run_id == run_id {
                run_cost += e.cost_usd;
                run_tokens += e.tokens_in + e.tokens_out;
            }
        }

        if policy.global.hard_stop_on_exhaustion {
            if let Some(mcap) = cap.monthly_cap_usd
                && monthly + estimated_cost_usd > mcap
            {
                return Ok(BudgetCheckOutcome::HardLimitExceeded {
                    department_id: department_id.to_string(),
                    reason: format!(
                        "monthly budget cap exceeded: spent+reserved ${monthly:.4} + est ${estimated_cost_usd:.4} > cap ${mcap:.2}"
                    ),
                });
            }
            if let Some(dcap) = cap.daily_cap_usd
                && daily + estimated_cost_usd > dcap
            {
                return Ok(BudgetCheckOutcome::HardLimitExceeded {
                    department_id: department_id.to_string(),
                    reason: format!(
                        "daily budget cap exceeded: spent+reserved ${daily:.4} + est ${estimated_cost_usd:.4} > cap ${dcap:.2}"
                    ),
                });
            }
            if let Some(rcap) = cap.max_per_run_usd
                && run_cost + estimated_cost_usd > rcap
            {
                return Ok(BudgetCheckOutcome::HardLimitExceeded {
                    department_id: department_id.to_string(),
                    reason: format!(
                        "per-run budget cap exceeded: spent+reserved ${run_cost:.4} + est ${estimated_cost_usd:.4} > cap ${rcap:.2}"
                    ),
                });
            }
            if let Some(tcap) = cap.max_tokens_per_run
                && run_tokens >= tcap
            {
                return Ok(BudgetCheckOutcome::HardLimitExceeded {
                    department_id: department_id.to_string(),
                    reason: format!("per-run token cap exceeded: {run_tokens} >= {tcap}"),
                });
            }
        }

        if reserve && estimated_cost_usd > 0.0 {
            *res_guard.entry(department_id.to_string()).or_insert(0.0) += estimated_cost_usd;
        }

        let warn_ratio = policy.global.warn_threshold_ratio.clamp(0.0, 1.0);
        if let Some(mcap) = cap.monthly_cap_usd
            && mcap > 0.0
        {
            let ratio = (monthly + estimated_cost_usd) / mcap;
            if ratio >= warn_ratio {
                return Ok(BudgetCheckOutcome::SoftLimitWarning {
                    department_id: department_id.to_string(),
                    spent_usd: monthly + estimated_cost_usd,
                    cap_usd: mcap,
                    ratio,
                });
            }
        }

        Ok(BudgetCheckOutcome::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_preflight_warns_and_blocks_at_hard_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = BudgetLedger::new(tmp.path());
        let policy = BudgetPolicySpec::from_str_with_format(
            r#"
version = "1"
[global]
hard_stop_on_exhaustion = true
warn_threshold_ratio = 0.80

[[departments]]
department_id = "dept-eng"
monthly_cap_usd = 10.0
daily_cap_usd = 5.0
max_per_run_usd = 3.0
"#,
            WorkflowFormat::Toml,
        )
        .unwrap();

        let now = Utc::now();
        assert_eq!(
            ledger
                .check_preflight(&policy, "dept-eng", "r1", 1.0, now)
                .unwrap(),
            BudgetCheckOutcome::Ok
        );

        ledger
            .record(&CostEntry {
                timestamp: now,
                department_id: "dept-eng".into(),
                run_id: "r1".into(),
                task_id: "t1".into(),
                role_id: "role-coder".into(),
                tokens_in: 1000,
                tokens_out: 500,
                cost_usd: 2.5,
            })
            .unwrap();

        // Next task in same run exceeds max_per_run_usd (2.5 + 1.0 > 3.0)
        let blocked = ledger
            .check_preflight(&policy, "dept-eng", "r1", 1.0, now)
            .unwrap();
        assert!(matches!(
            blocked,
            BudgetCheckOutcome::HardLimitExceeded { .. }
        ));
    }
}
