//! 1-Command Company Bootstrap presets (`veritas company init`) and ASCII/Unicode
//! Org Chart + Authority Matrix visualizer (`veritas org chart`) (L1/L2).
//!
//! Grounded in:
//! - "MetaGPT: Standard Operating Procedures" (Hong et al., ICLR 2024 Oral)
//! - "Why Do Multi-Agent LLM Systems Fail? (MAST)" (Cemri et al., UC Berkeley 2025)
//! - "OrgAgent: Organize Your Multi-Agent System like a Company" (arXiv:2604.01020)

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::approval::{AuthorityPolicySpec, apply_authority_policy};
use crate::budget::BudgetPolicySpec;
use crate::dag::validate_and_plan;
use crate::error::{StoreError, VeritasError};
use crate::model::Workflow;
use crate::okr::OkrSpec;
use crate::org::{CompanySpec, compile_workflow_with_org, validate_company};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompanyPreset {
    Startup,
    OpsTeam,
    Engineering,
}

impl CompanyPreset {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::OpsTeam => "ops-team",
            Self::Engineering => "engineering",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapResult {
    pub output_dir: PathBuf,
    pub preset: CompanyPreset,
    pub company_name: String,
    pub files: Vec<PathBuf>,
    pub validated: bool,
}

fn write_checked(path: &Path, content: &str, force: bool) -> Result<(), VeritasError> {
    if path.exists() && !force {
        return Err(VeritasError::Store(StoreError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "{} already exists (pass --force to overwrite)",
                    path.display()
                ),
            ),
        }));
    }
    fs::write(path, content).map_err(|source| {
        VeritasError::Store(StoreError::Io {
            path: path.to_path_buf(),
            source,
        })
    })
}

fn preset_templates(
    preset: CompanyPreset,
    company_name: &str,
) -> (String, String, String, String, String) {
    let company_id = company_name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let company_id = if company_id.is_empty() {
        "veritas-company".to_string()
    } else {
        company_id
    };

    let (dept_id, dept_name, monthly_budget): (&str, &str, f64) = match preset {
        CompanyPreset::Startup => ("dept-product", "Product & Engineering", 500.0),
        CompanyPreset::OpsTeam => ("dept-ops", "Veritas Ops Command", 1500.0),
        CompanyPreset::Engineering => ("dept-engineering", "Platform Engineering", 2500.0),
    };

    let company_yaml = format!(
        r#"api_version: "org.veritas/v1"
kind: Company
metadata:
  id: "{company_id}"
  name: "{company_name}"
  timezone: "Asia/Seoul"
  currency: "USD"

humans:
  groups:
    exec-board:
      members: ["ceo@{company_id}.local"]
    team-leads:
      members: ["lead@{company_id}.local"]

departments:
  - id: "{dept_id}"
    name: "{dept_name}"
    cost_center: "CC-100"
    lead: "human:team-leads"
    reports_to: "human:exec-board"
    monthly_budget_usd: {monthly_budget}
    teams:
      - id: "team-delivery"
        topology: "stream_aligned"
        bounded_context: "core-delivery"
        roles: ["role-planner", "role-builder", "role-reviewer"]

roles:
  role-planner:
    title: "Lead Planner & Architect"
    department: "{dept_id}"
    mission: "요구사항을 분석하고 명확한 실행 계획(RFC)과 완료 기준을 작성한다."
    agent_binding:
      type: "mock"
      output: '{{"plan":"RFC-001","acceptance_criteria":["unit tests pass","zero lint warnings"]}}'
    permissions:
      tools: ["repo.read", "docs.search"]
      denied_tools: ["prod.deploy"]
      max_cost_per_task_usd: 1.50

  role-builder:
    title: "Senior Implementation Engineer"
    department: "{dept_id}"
    mission: "승인된 계획(RFC)을 구현하고 테스트 검증 보고서를 생성한다."
    agent_binding:
      type: "process"
      command: "sh"
      args: ["-c", "echo \"built by $VERITAS_ROLE_ID ($VERITAS_DEPT_ID) from {{{{artifacts.plan_doc.sha256}}}}\""]
    permissions:
      tools: ["repo.read", "repo.write_branch", "test.run"]
      denied_tools: ["prod.deploy"]
      max_cost_per_task_usd: 3.00

  role-reviewer:
    title: "QA & Release Auditor"
    department: "{dept_id}"
    mission: "구현 산출물과 해시를 감사하고 임원 브리핑 요약을 작성한다."
    agent_binding:
      type: "process"
      command: "sh"
      args: ["-c", "echo \"audited impl={{{{artifacts.impl_report.path}}}} sha={{{{artifacts.impl_report.sha256}}}}\""]
    permissions:
      tools: ["repo.read", "ci.audit"]
      denied_tools: ["prod.deploy"]
      max_cost_per_task_usd: 1.00
"#
    );

    let authority_toml = r#"# Approval Authority Matrix (3-Tier 전결 규정)
version = "1"

[[rules]]
id = "tier0-auto-check"
risk_level = "low"
max_estimated_cost_usd = 5.0
mode = "auto_approve"

[[rules]]
id = "tier1-lead-review"
risk_level = "medium"
max_estimated_cost_usd = 50.0
mode = "human_approval"
approver_groups = ["human:team-leads"]
quorum = 1
timeout_secs = 14400

[[rules]]
id = "tier2-exec-release"
risk_level = "high"
mode = "human_approval"
approver_groups = ["human:exec-board", "human:team-leads"]
quorum = 2
timeout_secs = 86400
"#
    .to_string();

    let budgets_toml = format!(
        r#"# Department FinOps Budgets & Circuit Breakers
version = "1"

[global]
hard_stop_on_exhaustion = true
warn_threshold_ratio = 0.80

[[departments]]
department_id = "{dept_id}"
monthly_cap_usd = {monthly_budget}
daily_cap_usd = {daily_cap}
max_per_run_usd = 20.0
max_tokens_per_run = 2000000
"#,
        daily_cap = (monthly_budget / 15.0).round()
    );

    let sop_yaml = format!(
        r#"version: "2"
name: "sop-feature-delivery"
description: "표준 기능 개발 SOP (기획 -> 자동 점검 -> 팀장 결재 -> 구현 -> 감사)"
owner_department: "{dept_id}"

tasks:
  - id: "plan"
    role: "role-planner"
    prompt: "목표: 요청된 기능의 RFC를 작성한다. 배경: 기존 아키텍처 기준. 제약조건: 하위 호환 유지. 출력 형식: JSON. 완료 기준: 테스트 계획 포함. 위험 경계: 프로덕션 배포 금지."
    raci:
      responsible: ["role:role-planner"]
      accountable: "human:team-leads"
    produces:
      - name: "plan_doc"
        media_type: "application/json"

  - id: "auto_policy_check"
    kind: "approval_gate"
    depends_on: ["plan"]
    policy_ref: "tier0-auto-check"

  - id: "lead_approval_gate"
    kind: "approval_gate"
    depends_on: ["auto_policy_check"]
    policy_ref: "tier1-lead-review"
    approval_summary: "계획서(RFC) 승인 요청 (sha256={{{{artifacts.plan_doc.sha256}}}})"

  - id: "implement"
    role: "role-builder"
    depends_on: ["lead_approval_gate"]
    prompt: "목표: 승인된 plan_doc을 구현한다. 배경: 현재 워크스페이스. 제약조건: 외부 의존성 금지. 출력 형식: 텍스트 보고서. 완료 기준: 테스트 통과. 위험 경계: prod.deploy 금지."
    raci:
      responsible: ["role:role-builder"]
      accountable: "human:team-leads"
    produces:
      - name: "impl_report"
        media_type: "text/plain"

  - id: "audit"
    role: "role-reviewer"
    depends_on: ["implement"]
    prompt: "목표: 구현 산출물을 감사한다. 배경: impl_report 참조. 제약조건: 읽기 전용. 출력 형식: 감사 요약. 완료 기준: 해시 검증 통과. 위험 경계: 변경 금지."
    raci:
      responsible: ["role:role-reviewer"]
      accountable: "human:exec-board"
"#
    );

    let okr_yaml = format!(
        r#"quarter: "2026-Q4"
objectives:
  - id: "obj-reliable-company-os"
    title: "{company_name} 자율 업무 파이프라인 신뢰성 확보"
    owner_department: "{dept_id}"
    key_results:
      - id: "kr-completion"
        title: "에이전트 태스크 완료율"
        metric: "completion_rate"
        target: 95.0
        unit: "%"
      - id: "kr-first-pass"
        title: "1차 통과율"
        metric: "first_pass_rate"
        target: 90.0
        unit: "%"
      - id: "kr-runs"
        title: "누적 완료 실행 수"
        metric: "total_completed_runs"
        target: 1.0
        unit: " runs"
"#
    );

    (
        company_yaml,
        authority_toml,
        budgets_toml,
        sop_yaml,
        okr_yaml,
    )
}

/// Generate a complete, pre-validated company workspace bundle in `output_dir`.
pub fn bootstrap_company(
    output_dir: &Path,
    preset: CompanyPreset,
    company_name: Option<&str>,
    force: bool,
) -> Result<BootstrapResult, VeritasError> {
    fs::create_dir_all(output_dir).map_err(|source| {
        VeritasError::Store(StoreError::Io {
            path: output_dir.to_path_buf(),
            source,
        })
    })?;

    let default_name = match preset {
        CompanyPreset::Startup => "Veritas Startup",
        CompanyPreset::OpsTeam => "Veritas Ops",
        CompanyPreset::Engineering => "Veritas Engineering",
    };
    let name = company_name.unwrap_or(default_name);

    let (company_yaml, authority_toml, budgets_toml, sop_yaml, okr_yaml) =
        preset_templates(preset, name);

    let company_path = output_dir.join("company.yaml");
    let authority_path = output_dir.join("authority.toml");
    let budgets_path = output_dir.join("budgets.toml");
    let sop_path = output_dir.join("sop-feature.yaml");
    let okr_path = output_dir.join("okr.yaml");

    write_checked(&company_path, &company_yaml, force)?;
    write_checked(&authority_path, &authority_toml, force)?;
    write_checked(&budgets_path, &budgets_toml, force)?;
    write_checked(&sop_path, &sop_yaml, force)?;
    write_checked(&okr_path, &okr_yaml, force)?;

    // Self-validate every generated artifact so Day-0 setup is guaranteed sound.
    let company = CompanySpec::from_path(&company_path)?;
    validate_company(&company)?;
    let policy = AuthorityPolicySpec::from_path(&authority_path)?;
    let _budget = BudgetPolicySpec::from_path(&budgets_path)?;
    let workflow = Workflow::from_path(&sop_path)?;
    let workflow = compile_workflow_with_org(&workflow, &company)?;
    let workflow = apply_authority_policy(&workflow, &policy)?;
    let _plan = validate_and_plan(&workflow, &std::collections::BTreeMap::new())?;
    let _okr = OkrSpec::from_path(&okr_path)?;

    Ok(BootstrapResult {
        output_dir: output_dir.to_path_buf(),
        preset,
        company_name: name.to_string(),
        files: vec![
            company_path,
            authority_path,
            budgets_path,
            sop_path,
            okr_path,
        ],
        validated: true,
    })
}

/// Render a human-readable Org Chart & optional Authority Matrix.
pub fn render_org_chart(company: &CompanySpec, policy: Option<&AuthorityPolicySpec>) -> String {
    let mut out = format!(
        "Company: {} ({})\n",
        company.metadata.name, company.metadata.id
    );
    if !company.humans.groups.is_empty() {
        out.push_str("\n[Human Governance Groups]\n");
        for (gid, grp) in &company.humans.groups {
            out.push_str(&format!(
                "  - human:{gid}  members=[{}]\n",
                grp.members.join(", ")
            ));
        }
    }

    out.push_str("\n[Organization Hierarchy]\n");
    for dept in &company.departments {
        let lead = dept.lead.as_deref().unwrap_or("-");
        let reports_to = dept.reports_to.as_deref().unwrap_or("root");
        let budget = dept
            .monthly_budget_usd
            .map(|b| format!("${b:.0}/mo"))
            .unwrap_or_else(|| "-".into());
        out.push_str(&format!(
            "  Department: {} ({})  lead={}  reports_to={}  budget={}\n",
            dept.name, dept.id, lead, reports_to, budget
        ));
        for team in &dept.teams {
            let bc = team.bounded_context.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "    ├─ Team: {}  [{:?}]  context={}\n",
                team.id, team.topology, bc
            ));
            for role_id in &team.roles {
                if let Some(role) = company.roles.get(role_id) {
                    let denied = if role.permissions.denied_tools.is_empty() {
                        String::new()
                    } else {
                        format!("  denied=[{}]", role.permissions.denied_tools.join(", "))
                    };
                    out.push_str(&format!(
                        "    │   └─ {role_id}: {}  tools=[{}]{denied}\n",
                        role.title,
                        role.permissions.tools.join(", ")
                    ));
                } else {
                    out.push_str(&format!("    │   └─ {role_id}\n"));
                }
            }
        }
    }

    if let Some(pol) = policy {
        out.push_str("\n[Approval Authority Matrix]\n");
        for rule in &pol.rules {
            let groups = if rule.approver_groups.is_empty() {
                "auto".to_string()
            } else {
                rule.approver_groups.join(", ")
            };
            let cap = rule
                .max_estimated_cost_usd
                .map(|c| format!("<= ${c:.2}"))
                .unwrap_or_else(|| "unlimited".into());
            let mode_str = match rule.mode {
                crate::approval::ApprovalMode::AutoApprove => "auto_approve",
                crate::approval::ApprovalMode::HumanApproval => "human_approval",
            };
            let risk = rule.risk_level.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "  - {:<24} risk={:<6} mode={:<14} quorum={}  cost={}  approvers=[{}]\n",
                rule.id, risk, mode_str, rule.quorum, cap, groups
            ));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_all_presets_self_validate() {
        for preset in [
            CompanyPreset::Startup,
            CompanyPreset::OpsTeam,
            CompanyPreset::Engineering,
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let res = bootstrap_company(tmp.path(), preset, None, false).unwrap();
            assert!(res.validated);
            assert_eq!(res.files.len(), 5);
            for f in &res.files {
                assert!(f.exists(), "missing {}", f.display());
            }

            let company = CompanySpec::from_path(&tmp.path().join("company.yaml")).unwrap();
            let policy =
                AuthorityPolicySpec::from_path(&tmp.path().join("authority.toml")).unwrap();
            let chart = render_org_chart(&company, Some(&policy));
            assert!(chart.contains("[Organization Hierarchy]"));
            assert!(chart.contains("[Approval Authority Matrix]"));
            assert!(chart.contains("tier1-lead-review"));
        }
    }
}
