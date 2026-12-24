//! Org-as-Code domain model, static validator, and workflow compiler (L0/L1).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{ValidationError, VeritasError};
use crate::model::{AgentConfig, Workflow, WorkflowFormat};

fn default_org_api_version() -> String {
    "org.veritas/v1".to_string()
}

fn default_org_kind() -> String {
    "Company".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamTopology {
    StreamAligned,
    Platform,
    Enabling,
    ComplicatedSubsystem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanyMetadata {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HumanGroupSpec {
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub channels: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HumansConfig {
    #[serde(default)]
    pub groups: BTreeMap<String, HumanGroupSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamSpec {
    pub id: String,
    pub topology: TeamTopology,
    #[serde(default)]
    pub bounded_context: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepartmentSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub cost_center: Option<String>,
    #[serde(default)]
    pub lead: Option<String>,
    #[serde(default)]
    pub reports_to: Option<String>,
    #[serde(default)]
    pub monthly_budget_usd: Option<f64>,
    #[serde(default)]
    pub teams: Vec<TeamSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RolePermissions {
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub denied_tools: Vec<String>,
    #[serde(default)]
    pub max_cost_per_task_usd: Option<f64>,
    #[serde(default)]
    pub max_context_tokens: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleContracts {
    #[serde(default)]
    pub input_schema: Option<String>,
    #[serde(default)]
    pub output_schema: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleSpec {
    pub title: String,
    pub department: String,
    #[serde(default)]
    pub mission: Option<String>,
    pub agent_binding: AgentConfig,
    #[serde(default)]
    pub permissions: RolePermissions,
    #[serde(default)]
    pub contracts: RoleContracts,
}

/// RACI accountability binding on a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaciBinding {
    #[serde(default)]
    pub responsible: Vec<String>,
    pub accountable: String,
    #[serde(default)]
    pub consulted: Vec<String>,
    #[serde(default)]
    pub informed: Vec<String>,
}

/// Top-level Org-as-Code company specification (`company.yaml` / `.toml` / `.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanySpec {
    #[serde(default = "default_org_api_version")]
    pub api_version: String,
    #[serde(default = "default_org_kind")]
    pub kind: String,
    pub metadata: CompanyMetadata,
    #[serde(default)]
    pub humans: HumansConfig,
    #[serde(default)]
    pub departments: Vec<DepartmentSpec>,
    #[serde(default)]
    pub roles: BTreeMap<String, RoleSpec>,
}

/// Summary produced after validating a `CompanySpec`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrgSummary {
    pub company_id: String,
    pub company_name: String,
    pub department_count: usize,
    pub team_count: usize,
    pub role_count: usize,
    pub human_group_count: usize,
}

impl CompanySpec {
    pub fn from_str_with_format(s: &str, format: WorkflowFormat) -> Result<Self, ValidationError> {
        match format {
            WorkflowFormat::Json => {
                serde_json::from_str(s).map_err(|e| ValidationError::InvalidOrg(e.to_string()))
            }
            WorkflowFormat::Toml => {
                toml::from_str(s).map_err(|e| ValidationError::InvalidOrg(e.to_string()))
            }
            WorkflowFormat::Yaml => {
                serde_yaml_ng::from_str(s).map_err(|e| ValidationError::InvalidOrg(e.to_string()))
            }
        }
    }

    pub fn from_path(path: &Path) -> Result<Self, VeritasError> {
        let format = WorkflowFormat::from_path(path)?;
        let text = std::fs::read_to_string(path)?;
        Ok(Self::from_str_with_format(&text, format)?)
    }
}

fn valid_actor_ref(actor: &str, company: &CompanySpec) -> bool {
    if let Some(group) = actor.strip_prefix("human:") {
        return company.humans.groups.contains_key(group);
    }
    if let Some(role) = actor.strip_prefix("role:") {
        return company.roles.contains_key(role);
    }
    false
}

/// Validates a `CompanySpec` for structural, reporting-line, role, and permission invariants.
pub fn validate_company(company: &CompanySpec) -> Result<OrgSummary, ValidationError> {
    let mut errs: Vec<ValidationError> = Vec::new();

    if company.api_version != "org.veritas/v1" {
        errs.push(ValidationError::InvalidOrg(format!(
            "unsupported org api_version '{}' (expected 'org.veritas/v1')",
            company.api_version
        )));
    }
    if company.metadata.id.trim().is_empty() {
        errs.push(ValidationError::InvalidOrg(
            "metadata.id must not be empty".into(),
        ));
    }

    let mut dept_ids: HashSet<&str> = HashSet::new();
    let mut team_ids: HashSet<&str> = HashSet::new();
    let mut dept_parent: HashMap<&str, &str> = HashMap::new();

    for dept in &company.departments {
        if !dept_ids.insert(dept.id.as_str()) {
            errs.push(ValidationError::InvalidOrg(format!(
                "duplicate department id '{}'",
                dept.id
            )));
        }
        if let Some(budget) = dept.monthly_budget_usd
            && (budget.is_nan() || budget < 0.0)
        {
            errs.push(ValidationError::InvalidOrg(format!(
                "department '{}' has invalid monthly_budget_usd: {budget}",
                dept.id
            )));
        }
        for team in &dept.teams {
            if !team_ids.insert(team.id.as_str()) {
                errs.push(ValidationError::InvalidOrg(format!(
                    "duplicate team id '{}'",
                    team.id
                )));
            }
            for role_id in &team.roles {
                if !company.roles.contains_key(role_id) {
                    errs.push(ValidationError::InvalidOrg(format!(
                        "team '{}' references unknown role '{role_id}'",
                        team.id
                    )));
                }
            }
        }
    }

    // Validate department reporting lines & detect cycles.
    for dept in &company.departments {
        if let Some(ref lead) = dept.lead
            && !valid_actor_ref(lead, company)
        {
            errs.push(ValidationError::InvalidOrg(format!(
                "department '{}' lead '{}' must reference a valid human:<group> or role:<id>",
                dept.id, lead
            )));
        }
        if let Some(ref target) = dept.reports_to {
            if let Some(parent_dept) = target.strip_prefix("dept:") {
                if !dept_ids.contains(parent_dept) {
                    errs.push(ValidationError::InvalidOrg(format!(
                        "department '{}' reports_to unknown department '{parent_dept}'",
                        dept.id
                    )));
                } else {
                    dept_parent.insert(dept.id.as_str(), parent_dept);
                }
            } else if !valid_actor_ref(target, company) {
                errs.push(ValidationError::InvalidOrg(format!(
                    "department '{}' reports_to '{}' must reference dept:<id>, human:<group>, or role:<id>",
                    dept.id, target
                )));
            }
        }
    }

    // Cycle check on department reporting chain.
    for &start in dept_parent.keys() {
        let mut visited: HashSet<&str> = HashSet::new();
        let mut cur = start;
        while let Some(&next) = dept_parent.get(cur) {
            if !visited.insert(cur) {
                errs.push(ValidationError::InvalidOrg(format!(
                    "cycle detected in department reporting line involving '{start}'"
                )));
                break;
            }
            cur = next;
        }
    }

    // Validate roles.
    for (role_id, role) in &company.roles {
        if !dept_ids.contains(role.department.as_str()) {
            errs.push(ValidationError::InvalidOrg(format!(
                "role '{role_id}' references unknown department '{}'",
                role.department
            )));
        }
        let allowed: HashSet<&str> = role.permissions.tools.iter().map(String::as_str).collect();
        for denied in &role.permissions.denied_tools {
            if allowed.contains(denied.as_str()) {
                errs.push(ValidationError::InvalidOrg(format!(
                    "role '{role_id}' has conflicting permission for tool '{denied}' (both allowed and denied)"
                )));
            }
        }
    }

    if errs.is_empty() {
        Ok(OrgSummary {
            company_id: company.metadata.id.clone(),
            company_name: company.metadata.name.clone(),
            department_count: company.departments.len(),
            team_count: team_ids.len(),
            role_count: company.roles.len(),
            human_group_count: company.humans.groups.len(),
        })
    } else if errs.len() == 1 {
        Err(errs.remove(0))
    } else {
        Err(ValidationError::Multiple(errs))
    }
}

/// Validates a workflow against `company` and compiles `role` bindings into `workflow.agents` and task `env`.
pub fn compile_workflow_with_org(
    workflow: &Workflow,
    company: &CompanySpec,
) -> Result<Workflow, ValidationError> {
    validate_company(company)?;

    let mut errs: Vec<ValidationError> = Vec::new();
    let dept_ids: HashSet<&str> = company.departments.iter().map(|d| d.id.as_str()).collect();

    if let Some(ref owner_dept) = workflow.owner_department
        && !dept_ids.contains(owner_dept.as_str())
    {
        errs.push(ValidationError::InvalidOrg(format!(
            "workflow owner_department '{owner_dept}' not found in company spec"
        )));
    }

    let mut compiled = workflow.clone();
    for (gid, grp) in &company.humans.groups {
        compiled
            .human_groups
            .insert(gid.clone(), grp.members.clone());
    }

    for task in &mut compiled.tasks {
        if let Some(ref role_id) = task.role {
            match company.roles.get(role_id) {
                None => errs.push(ValidationError::InvalidOrg(format!(
                    "task '{}' references unknown role '{role_id}'",
                    task.id
                ))),
                Some(role) => {
                    let agent_key = format!("role:{role_id}");
                    let mut cfg = role.agent_binding.clone();
                    if let AgentConfig::HttpLlm {
                        ref mut system_prompt,
                        ..
                    } = cfg
                        && system_prompt.is_none()
                    {
                        *system_prompt = role.mission.clone();
                    }
                    // L1 denied_tools guard on process command
                    if let AgentConfig::Process { ref command, .. } = cfg
                        && role.permissions.denied_tools.iter().any(|d| d == command)
                    {
                        errs.push(ValidationError::InvalidOrg(format!(
                            "task '{}' role '{}' attempts to run denied tool '{command}'",
                            task.id, role_id
                        )));
                    }
                    compiled.agents.entry(agent_key.clone()).or_insert(cfg);
                    if task.agent.is_none() {
                        task.agent = Some(agent_key);
                    }
                    task.env
                        .entry("VERITAS_ROLE_ID".into())
                        .or_insert_with(|| role_id.clone());
                    task.env
                        .entry("VERITAS_ROLE_TITLE".into())
                        .or_insert_with(|| role.title.clone());
                    task.env
                        .entry("VERITAS_DEPT_ID".into())
                        .or_insert_with(|| role.department.clone());
                    if !role.permissions.tools.is_empty() {
                        task.env
                            .entry("VERITAS_ALLOWED_TOOLS".into())
                            .or_insert_with(|| role.permissions.tools.join(","));
                    }
                    if !role.permissions.denied_tools.is_empty() {
                        task.denied_tools = role.permissions.denied_tools.clone();
                        task.env
                            .entry("VERITAS_DENIED_TOOLS".into())
                            .or_insert_with(|| role.permissions.denied_tools.join(","));
                    }
                    if task.estimated_cost_usd.is_none()
                        && let Some(cap) = role.permissions.max_cost_per_task_usd
                    {
                        task.estimated_cost_usd = Some(cap);
                    }
                }
            }
        }
        // Resolve human:<group> approver groups into concrete allowed_approvers for RBAC.
        if !task.approver_groups.is_empty() && task.allowed_approvers.is_empty() {
            for grp_ref in &task.approver_groups {
                if let Some(gid) = grp_ref.strip_prefix("human:")
                    && let Some(members) = compiled.human_groups.get(gid)
                {
                    for m in members {
                        if !task.allowed_approvers.contains(m) {
                            task.allowed_approvers.push(m.clone());
                        }
                    }
                }
            }
        }

        if let Some(ref raci) = task.raci {
            if raci.accountable.trim().is_empty() {
                errs.push(ValidationError::InvalidOrg(format!(
                    "task '{}' RACI must declare a single accountable actor",
                    task.id
                )));
            } else if !valid_actor_ref(&raci.accountable, company) {
                errs.push(ValidationError::InvalidOrg(format!(
                    "task '{}' RACI accountable '{}' is not a valid human:<group> or role:<id>",
                    task.id, raci.accountable
                )));
            }
            if raci.responsible.is_empty() {
                errs.push(ValidationError::InvalidOrg(format!(
                    "task '{}' RACI must declare at least one responsible actor",
                    task.id
                )));
            }
            for actor in raci
                .responsible
                .iter()
                .chain(raci.consulted.iter())
                .chain(raci.informed.iter())
            {
                if !valid_actor_ref(actor, company) {
                    errs.push(ValidationError::InvalidOrg(format!(
                        "task '{}' RACI references unknown actor '{actor}'",
                        task.id
                    )));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_company_yaml() -> &'static str {
        r#"
api_version: "org.veritas/v1"
kind: Company
metadata:
  id: "veritas-ops"
  name: "Veritas Ops"
humans:
  groups:
    eng-leads:
      members: ["lead@veritas.ai"]
departments:
  - id: "dept-eng"
    name: "Engineering"
    lead: "human:eng-leads"
    teams:
      - id: "team-core"
        topology: "stream_aligned"
        roles: ["role-architect"]
roles:
  role-architect:
    title: "Staff Architect"
    department: "dept-eng"
    mission: "Design clean systems"
    agent_binding:
      type: "mock"
      output: "rfc-ready"
    permissions:
      tools: ["repo.read"]
      denied_tools: ["prod.deploy"]
"#
    }

    #[test]
    fn valid_company_passes_validation() {
        let c =
            CompanySpec::from_str_with_format(sample_company_yaml(), WorkflowFormat::Yaml).unwrap();
        let summary = validate_company(&c).unwrap();
        assert_eq!(summary.company_id, "veritas-ops");
        assert_eq!(summary.department_count, 1);
        assert_eq!(summary.team_count, 1);
        assert_eq!(summary.role_count, 1);
    }

    #[test]
    fn detects_department_reporting_cycle() {
        let yaml = r#"
api_version: "org.veritas/v1"
metadata: { id: "c", name: "C" }
departments:
  - { id: "a", name: "A", reports_to: "dept:b" }
  - { id: "b", name: "B", reports_to: "dept:a" }
"#;
        let c = CompanySpec::from_str_with_format(yaml, WorkflowFormat::Yaml).unwrap();
        let err = validate_company(&c).unwrap_err().to_string();
        assert!(err.contains("cycle"), "got: {err}");
    }

    #[test]
    fn detects_conflicting_role_permissions() {
        let yaml = r#"
api_version: "org.veritas/v1"
metadata: { id: "c", name: "C" }
departments:
  - { id: "d1", name: "D1" }
roles:
  r1:
    title: "R1"
    department: "d1"
    agent_binding: { type: "mock", output: "ok" }
    permissions:
      tools: ["git.push"]
      denied_tools: ["git.push"]
"#;
        let c = CompanySpec::from_str_with_format(yaml, WorkflowFormat::Yaml).unwrap();
        let err = validate_company(&c).unwrap_err().to_string();
        assert!(err.contains("conflicting permission"), "got: {err}");
    }

    #[test]
    fn compiles_role_and_validates_raci() {
        let c =
            CompanySpec::from_str_with_format(sample_company_yaml(), WorkflowFormat::Yaml).unwrap();
        let wf_yaml = r#"
version: "2"
name: "sop-test"
owner_department: "dept-eng"
tasks:
  - id: "design"
    role: "role-architect"
    raci:
      responsible: ["role:role-architect"]
      accountable: "human:eng-leads"
"#;
        let wf = Workflow::from_str_with_format(wf_yaml, WorkflowFormat::Yaml).unwrap();
        let compiled = compile_workflow_with_org(&wf, &c).unwrap();
        assert_eq!(
            compiled.tasks[0].agent.as_deref(),
            Some("role:role-architect")
        );
        assert!(compiled.agents.contains_key("role:role-architect"));
        assert_eq!(
            compiled.tasks[0]
                .env
                .get("VERITAS_DEPT_ID")
                .map(String::as_str),
            Some("dept-eng")
        );
    }

    #[test]
    fn rejects_raci_with_missing_responsible_or_unknown_accountable() {
        let c =
            CompanySpec::from_str_with_format(sample_company_yaml(), WorkflowFormat::Yaml).unwrap();
        let wf_yaml = r#"
version: "2"
name: "bad-raci"
tasks:
  - id: "design"
    role: "role-architect"
    raci:
      responsible: []
      accountable: "human:ghost"
"#;
        let wf = Workflow::from_str_with_format(wf_yaml, WorkflowFormat::Yaml).unwrap();
        let err = compile_workflow_with_org(&wf, &c).unwrap_err().to_string();
        assert!(err.contains("ghost"), "got: {err}");
        assert!(err.contains("at least one responsible"), "got: {err}");
    }
}
