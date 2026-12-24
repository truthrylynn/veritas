//! Structured WorkOrder (작업지시서) persistence under `<state_dir>/work-orders/` (L0/L2).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::StoreError;
use crate::model::RunId;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkOrderStatus {
    #[default]
    Open,
    InProgress,
    WaitingApproval,
    Completed,
    Failed,
}

impl WorkOrderStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            WorkOrderStatus::Open => "open",
            WorkOrderStatus::InProgress => "in_progress",
            WorkOrderStatus::WaitingApproval => "waiting_approval",
            WorkOrderStatus::Completed => "completed",
            WorkOrderStatus::Failed => "failed",
        }
    }
}

/// First-class WorkOrder instance linking an SOP workflow to an OKR and execution run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkOrder {
    pub ticket_id: String,
    pub title: String,
    pub sop_path: PathBuf,
    #[serde(default)]
    pub org_path: Option<PathBuf>,
    #[serde(default)]
    pub policy_path: Option<PathBuf>,
    #[serde(default)]
    pub budget_path: Option<PathBuf>,
    #[serde(default)]
    pub requester: Option<String>,
    #[serde(default)]
    pub linked_okr: Option<String>,
    #[serde(default)]
    pub run_id: Option<RunId>,
    pub status: WorkOrderStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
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

#[derive(Debug, Clone)]
pub struct WorkOrderStore {
    root_dir: PathBuf,
}

impl WorkOrderStore {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: state_dir.into(),
        }
    }

    fn dir(&self) -> PathBuf {
        self.root_dir.join("work-orders")
    }

    pub fn path_for(&self, ticket_id: &str) -> PathBuf {
        self.dir().join(format!("{ticket_id}.json"))
    }

    pub fn save(&self, wo: &WorkOrder) -> Result<PathBuf, StoreError> {
        let dir = self.dir();
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let path = self.path_for(&wo.ticket_id);
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        let json = serde_json::to_vec_pretty(wo).map_err(serde_err(&path))?;
        {
            let mut f = fs::File::create(&tmp).map_err(io_err(&tmp))?;
            f.write_all(&json).map_err(io_err(&tmp))?;
            f.flush().map_err(io_err(&tmp))?;
        }
        fs::rename(&tmp, &path).map_err(io_err(&path))?;
        Ok(path)
    }

    pub fn load(&self, ticket_id: &str) -> Result<WorkOrder, StoreError> {
        let path = self.path_for(ticket_id);
        let bytes = fs::read(&path).map_err(io_err(&path))?;
        serde_json::from_slice(&bytes).map_err(serde_err(&path))
    }

    pub fn list(&self) -> Result<Vec<WorkOrder>, StoreError> {
        let dir = self.dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&dir).map_err(io_err(&dir))? {
            let entry = entry.map_err(io_err(&dir))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let bytes = fs::read(&path).map_err(io_err(&path))?;
                let wo: WorkOrder = serde_json::from_slice(&bytes).map_err(serde_err(&path))?;
                out.push(wo);
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        Ok(out)
    }

    /// Synchronize any WorkOrders linked to `run_id` when a run changes status (e.g. via `resume`).
    pub fn sync_from_run(
        &self,
        run_id: &str,
        run_status: crate::model::RunStatus,
    ) -> Result<usize, StoreError> {
        let mut updated = 0usize;
        for mut wo in self.list()? {
            if wo.run_id.as_deref() == Some(run_id) {
                wo.status = match run_status {
                    crate::model::RunStatus::Succeeded => WorkOrderStatus::Completed,
                    crate::model::RunStatus::WaitingApproval => WorkOrderStatus::WaitingApproval,
                    crate::model::RunStatus::Failed | crate::model::RunStatus::Cancelled => {
                        WorkOrderStatus::Failed
                    }
                    crate::model::RunStatus::Pending | crate::model::RunStatus::Running => {
                        WorkOrderStatus::InProgress
                    }
                };
                wo.updated_at = Utc::now();
                self.save(&wo)?;
                updated += 1;
            }
        }
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_order_roundtrip_and_listing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WorkOrderStore::new(tmp.path());
        let now = Utc::now();
        let wo = WorkOrder {
            ticket_id: "WO-20261224-99".into(),
            title: "Ship Phase 4".into(),
            sop_path: PathBuf::from("examples/sop-feature.yaml"),
            org_path: Some(PathBuf::from("examples/company.yaml")),
            policy_path: None,
            budget_path: None,
            requester: Some("ceo@veritas.local".into()),
            linked_okr: Some("okr-2026-q4".into()),
            run_id: None,
            status: WorkOrderStatus::Open,
            created_at: now,
            updated_at: now,
        };
        store.save(&wo).unwrap();
        let loaded = store.load("WO-20261224-99").unwrap();
        assert_eq!(loaded.title, "Ship Phase 4");
        assert_eq!(store.list().unwrap().len(), 1);
    }
}
