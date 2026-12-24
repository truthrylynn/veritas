//! Approval Authority Matrix (전결 규정), immutable audit packets, and `ApprovalStore` (L0/L1/L2).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::artifact::sha256_hex;
use crate::error::{StoreError, ValidationError, VeritasError};
use crate::model::{RunId, TaskId, TaskKind, Workflow, WorkflowFormat};

fn default_policy_version() -> String {
    "1".to_string()
}

fn default_quorum() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    AutoApprove,
    #[default]
    HumanApproval,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalPolicyRule {
    pub id: String,
    #[serde(default)]
    pub risk_level: Option<String>,
    #[serde(default)]
    pub max_estimated_cost_usd: Option<f64>,
    #[serde(default)]
    pub mode: ApprovalMode,
    #[serde(default)]
    pub approver_groups: Vec<String>,
    #[serde(default = "default_quorum")]
    pub quorum: u32,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

/// Declarative authority policy document (`authority.toml` / `.yaml` / `.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorityPolicySpec {
    #[serde(default = "default_policy_version")]
    pub version: String,
    #[serde(default)]
    pub rules: Vec<ApprovalPolicyRule>,
}

impl AuthorityPolicySpec {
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

    pub fn rule(&self, id: &str) -> Option<&ApprovalPolicyRule> {
        self.rules.iter().find(|r| r.id == id)
    }
}

/// Compiles `policy_ref` rules from `AuthorityPolicySpec` onto `ApprovalGate` tasks.
pub fn apply_authority_policy(
    workflow: &Workflow,
    policy: &AuthorityPolicySpec,
) -> Result<Workflow, ValidationError> {
    let mut errs = Vec::new();
    let mut compiled = workflow.clone();
    for task in &mut compiled.tasks {
        if task.kind != TaskKind::ApprovalGate {
            continue;
        }
        if let Some(ref policy_ref) = task.policy_ref {
            match policy.rule(policy_ref) {
                None => errs.push(ValidationError::InvalidPolicy(format!(
                    "approval gate '{}' references unknown policy_ref '{policy_ref}'",
                    task.id
                ))),
                Some(rule) => {
                    if rule.mode == ApprovalMode::AutoApprove {
                        task.auto_approve = true;
                    } else {
                        task.approval_quorum = Some(rule.quorum.max(1));
                        if task.approver_groups.is_empty() {
                            task.approver_groups = rule.approver_groups.clone();
                        }
                    }
                }
            }
        }
    }
    if errs.is_empty() {
        Ok(compiled)
    } else if errs.len() == 1 {
        Err(errs.remove(0))
    } else {
        Err(ValidationError::Multiple(errs))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Rejected,
}

impl ApprovalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ApprovalStatus::Pending => "pending",
            ApprovalStatus::Approved => "approved",
            ApprovalStatus::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionKind {
    Approved,
    Rejected,
}

impl ApprovalDecisionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ApprovalDecisionKind::Approved => "approved",
            ApprovalDecisionKind::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignerDecision {
    pub actor: String,
    pub decision: ApprovalDecisionKind,
    #[serde(default)]
    pub comment: Option<String>,
    pub decided_at: DateTime<Utc>,
}

/// Persisted immutable-packet approval record under `<run_dir>/approvals/<task_id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRecord {
    pub gate_id: TaskId,
    pub run_id: RunId,
    #[serde(default)]
    pub policy_id: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub approver_groups: Vec<String>,
    pub required_quorum: u32,
    pub status: ApprovalStatus,
    /// SHA-256 hash of the canonical audit packet (TOCTOU integrity binding).
    pub packet_hash: String,
    #[serde(default)]
    pub decisions: Vec<SignerDecision>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ApprovalRecord {
    pub fn new(
        run_id: &str,
        gate_id: &str,
        policy_id: Option<String>,
        summary: String,
        approver_groups: Vec<String>,
        required_quorum: u32,
        packet_payload: &serde_json::Value,
    ) -> Self {
        let canonical = serde_json::to_vec(packet_payload).unwrap_or_default();
        let packet_hash = sha256_hex(&canonical);
        let now = Utc::now();
        Self {
            gate_id: gate_id.to_string(),
            run_id: run_id.to_string(),
            policy_id,
            summary,
            approver_groups,
            required_quorum: required_quorum.max(1),
            status: ApprovalStatus::Pending,
            packet_hash,
            decisions: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }

    pub fn apply_decision(
        &mut self,
        actor: &str,
        decision: ApprovalDecisionKind,
        comment: Option<String>,
    ) -> Result<bool, ValidationError> {
        if self.status != ApprovalStatus::Pending {
            return Err(ValidationError::InvalidPolicy(format!(
                "approval gate '{}' is already '{}'",
                self.gate_id,
                self.status.as_str()
            )));
        }
        if actor.trim().is_empty() {
            return Err(ValidationError::InvalidPolicy(
                "approver actor (--by) must not be empty".into(),
            ));
        }
        if self.decisions.iter().any(|d| d.actor == actor) {
            return Err(ValidationError::InvalidPolicy(format!(
                "actor '{actor}' already recorded a decision on gate '{}'",
                self.gate_id
            )));
        }
        let now = Utc::now();
        self.decisions.push(SignerDecision {
            actor: actor.to_string(),
            decision,
            comment,
            decided_at: now,
        });
        self.updated_at = now;

        match decision {
            ApprovalDecisionKind::Rejected => {
                self.status = ApprovalStatus::Rejected;
                Ok(false)
            }
            ApprovalDecisionKind::Approved => {
                let approved_count = self
                    .decisions
                    .iter()
                    .filter(|d| d.decision == ApprovalDecisionKind::Approved)
                    .count() as u32;
                if approved_count >= self.required_quorum {
                    self.status = ApprovalStatus::Approved;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }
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

/// Filesystem-backed store for `<state_dir>/runs/<run_id>/approvals/<task_id>.json`.
#[derive(Debug, Clone)]
pub struct ApprovalStore {
    root_dir: PathBuf,
}

impl ApprovalStore {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: state_dir.into(),
        }
    }

    fn approvals_dir(&self, run_id: &str) -> PathBuf {
        self.root_dir.join("runs").join(run_id).join("approvals")
    }

    pub fn record_path(&self, run_id: &str, gate_id: &str) -> PathBuf {
        self.approvals_dir(run_id).join(format!("{gate_id}.json"))
    }

    pub fn save(&self, record: &ApprovalRecord) -> Result<PathBuf, StoreError> {
        let dir = self.approvals_dir(&record.run_id);
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let path = self.record_path(&record.run_id, &record.gate_id);
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        let json = serde_json::to_vec_pretty(record).map_err(serde_err(&path))?;
        {
            let mut f = fs::File::create(&tmp).map_err(io_err(&tmp))?;
            f.write_all(&json).map_err(io_err(&tmp))?;
            f.flush().map_err(io_err(&tmp))?;
        }
        fs::rename(&tmp, &path).map_err(io_err(&path))?;
        Ok(path)
    }

    pub fn load(&self, run_id: &str, gate_id: &str) -> Result<ApprovalRecord, StoreError> {
        let path = self.record_path(run_id, gate_id);
        let bytes = fs::read(&path).map_err(io_err(&path))?;
        serde_json::from_slice(&bytes).map_err(serde_err(&path))
    }

    pub fn load_all(&self, run_id: &str) -> Result<BTreeMap<TaskId, ApprovalRecord>, StoreError> {
        let dir = self.approvals_dir(run_id);
        if !dir.exists() {
            return Ok(BTreeMap::new());
        }
        let mut out = BTreeMap::new();
        for entry in fs::read_dir(&dir).map_err(io_err(&dir))? {
            let entry = entry.map_err(io_err(&dir))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let bytes = fs::read(&path).map_err(io_err(&path))?;
                let rec: ApprovalRecord =
                    serde_json::from_slice(&bytes).map_err(serde_err(&path))?;
                out.insert(rec.gate_id.clone(), rec);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn quorum_and_rejection_transitions() {
        let mut rec = ApprovalRecord::new(
            "run-1",
            "prod_gate",
            Some("tier2".into()),
            "Deploy to prod".into(),
            vec!["human:exec-board".into()],
            2,
            &json!({"run": "run-1"}),
        );
        assert_eq!(rec.status, ApprovalStatus::Pending);
        assert!(!rec.packet_hash.is_empty());

        let met = rec
            .apply_decision("ceo@veritas.ai", ApprovalDecisionKind::Approved, None)
            .unwrap();
        assert!(!met);
        assert_eq!(rec.status, ApprovalStatus::Pending);

        // Duplicate signer rejected
        assert!(
            rec.apply_decision("ceo@veritas.ai", ApprovalDecisionKind::Approved, None)
                .is_err()
        );

        let met = rec
            .apply_decision(
                "ciso@veritas.ai",
                ApprovalDecisionKind::Approved,
                Some("LGTM".into()),
            )
            .unwrap();
        assert!(met);
        assert_eq!(rec.status, ApprovalStatus::Approved);
    }

    #[test]
    fn policy_toml_parses_and_compiles_onto_gates() {
        let toml = r#"
version = "1"

[[rules]]
id = "tier0-auto"
mode = "auto_approve"

[[rules]]
id = "tier2-prod"
mode = "human_approval"
approver_groups = ["human:exec-board", "human:sec-leads"]
quorum = 2
"#;
        let policy = AuthorityPolicySpec::from_str_with_format(toml, WorkflowFormat::Toml).unwrap();
        let wf = Workflow::from_yaml_str(
            r#"
version: "2"
name: "gate-test"
agents: { m: { type: "mock", output: "ok" } }
tasks:
  - id: "auto_gate"
    kind: "approval_gate"
    policy_ref: "tier0-auto"
  - id: "prod_gate"
    kind: "approval_gate"
    depends_on: ["auto_gate"]
    policy_ref: "tier2-prod"
"#,
        )
        .unwrap();
        let compiled = apply_authority_policy(&wf, &policy).unwrap();
        assert!(compiled.tasks[0].auto_approve);
        assert!(!compiled.tasks[1].auto_approve);
        assert_eq!(compiled.tasks[1].approval_quorum, Some(2));
        assert_eq!(compiled.tasks[1].approver_groups.len(), 2);
    }
}
