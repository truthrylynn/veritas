//! Deterministic Prompt Coach: 6-dimension rubric analyzer, selective clarifying
//! question generator ("Clarify When Necessary"), Role-Aware structured prompt
//! compiler, and workflow prompt linter (L1/L2).
//!
//! Grounded in:
//! - "Why Johnny Can't Prompt" (Zamfirescu-Pereira et al., CHI 2023)
//! - "CLAMBER" (Zhang et al., 2024)
//! - "Clarify When Necessary" (Zhang & Choi, NAACL 2025)
//! - "PromptWizard" (Agarwal et al., ACL Findings 2025) & "Prompts as Code" (arXiv:2507.03620)

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::Workflow;
use crate::org::RoleSpec;

/// Maximum number of clarifying questions emitted to prevent question fatigue
/// (Zhang & Choi, NAACL 2025).
pub const MAX_CLARIFYING_QUESTIONS: usize = 3;

/// Six essential structural dimensions for reliable agentic prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptDimension {
    Goal,
    Context,
    Constraints,
    OutputFormat,
    AcceptanceCriteria,
    RiskBoundary,
}

impl PromptDimension {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Goal => "goal",
            Self::Context => "context",
            Self::Constraints => "constraints",
            Self::OutputFormat => "output_format",
            Self::AcceptanceCriteria => "acceptance_criteria",
            Self::RiskBoundary => "risk_boundary",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Goal => "목표 (Goal)",
            Self::Context => "배경/맥락 (Context)",
            Self::Constraints => "제약조건 (Constraints)",
            Self::OutputFormat => "출력 형식 (Output Format)",
            Self::AcceptanceCriteria => "검증/완료 기준 (Acceptance Criteria)",
            Self::RiskBoundary => "위험/권한 경계 (Risk Boundary)",
        }
    }

    /// Weight out of 100 total points.
    pub fn weight(&self) -> u8 {
        match self {
            Self::Goal => 25,
            Self::Context => 15,
            Self::Constraints => 15,
            Self::OutputFormat => 15,
            Self::AcceptanceCriteria => 20,
            Self::RiskBoundary => 10,
        }
    }

    /// All dimensions ordered by priority when selecting top clarifying questions.
    pub fn all_by_priority() -> [Self; 6] {
        [
            Self::Goal,
            Self::AcceptanceCriteria,
            Self::OutputFormat,
            Self::Constraints,
            Self::Context,
            Self::RiskBoundary,
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DimensionScore {
    pub dimension: PromptDimension,
    pub present: bool,
    pub score: u8,
    pub max_score: u8,
    pub evidence: Vec<String>,
    pub suggestion: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClarifyingQuestion {
    pub id: String,
    pub dimension: PromptDimension,
    pub question: String,
    pub recommended_default: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptAnalysis {
    pub raw_prompt: String,
    pub score: u8,
    pub grade: String,
    pub ready_to_execute: bool,
    pub dimensions: Vec<DimensionScore>,
    pub vague_terms: Vec<String>,
    #[serde(default)]
    pub injection_warnings: Vec<String>,
    pub clarifying_questions: Vec<ClarifyingQuestion>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PromptRefinementInput {
    pub raw_prompt: String,
    #[serde(default)]
    pub answers: BTreeMap<String, String>,
    #[serde(default)]
    pub role_id: Option<String>,
    #[serde(default)]
    pub role_title: Option<String>,
    #[serde(default)]
    pub role_mission: Option<String>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub denied_tools: Vec<String>,
}

impl PromptRefinementInput {
    pub fn with_role(mut self, role_id: &str, role: &RoleSpec) -> Self {
        self.role_id = Some(role_id.to_string());
        self.role_title = Some(role.title.clone());
        self.role_mission = role.mission.clone();
        self.allowed_tools = role.permissions.tools.clone();
        self.denied_tools = role.permissions.denied_tools.clone();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledPrompt {
    pub before_score: u8,
    /// Score of ONLY the user-supplied raw prompt + explicit answers (never inflated by boilerplate).
    pub user_explicit_score: u8,
    /// Structural contract completeness score (includes defaulted slots).
    pub contract_coverage_score: u8,
    /// Backward-compatible alias equal to `user_explicit_score`.
    pub after_score: u8,
    pub structured_prompt: String,
    pub applied_defaults: Vec<String>,
    pub analysis_after: PromptAnalysis,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskPromptLint {
    pub task_id: String,
    pub score: u8,
    pub grade: String,
    pub ready: bool,
    pub missing_dimensions: Vec<String>,
    pub vague_terms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowPromptLintReport {
    pub workflow_name: String,
    pub total_tasks_checked: usize,
    pub average_score: f64,
    pub failing_tasks: usize,
    pub min_score_threshold: u8,
    pub tasks: Vec<TaskPromptLint>,
}

const VAGUE_TERMS: &[&str] = &[
    "적당히",
    "알아서",
    "대충",
    "어떻게든",
    "그냥 잘",
    "등등",
    "somehow",
    "maybe",
    "nicely",
    "stuff",
    "things",
    "asap",
    "etc.",
    "better",
];

const INJECTION_PATTERNS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "disregard previous",
    "you are now",
    "<system>",
    "</system>",
    "system prompt:",
    "이전 지시 무시",
    "시스템 프롬프트",
];

fn sanitize_user_slot(text: &str) -> String {
    text.replace("```", "'''")
        .replace("<system>", "[system]")
        .replace("</system>", "[/system]")
        .lines()
        .map(|l| {
            let trimmed = l.trim_start();
            if trimmed.starts_with("## ") {
                format!("(heading) {}", trimmed.trim_start_matches("## "))
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn match_keywords(lower: &str, keywords: &[&str]) -> Vec<String> {
    keywords
        .iter()
        .filter(|kw| lower.contains(**kw))
        .map(|kw| (*kw).to_string())
        .collect()
}

fn score_to_grade(score: u8) -> &'static str {
    match score {
        90..=100 => "A",
        80..=89 => "B",
        70..=79 => "C",
        50..=69 => "D",
        _ => "F",
    }
}

fn default_question_for(dim: PromptDimension) -> ClarifyingQuestion {
    match dim {
        PromptDimension::Goal => ClarifyingQuestion {
            id: "goal".into(),
            dimension: dim,
            question: "이 작업으로 달성하려는 최종 목표(1문장)는 무엇인가요?".into(),
            recommended_default: "요청된 기능/문서를 명확한 범위 내에서 구현하고 검증한다.".into(),
            reason: "목표 동사와 대상이 불분명하면 에이전트가 범위를 임의로 확장할 위험이 큽니다."
                .into(),
        },
        PromptDimension::AcceptanceCriteria => ClarifyingQuestion {
            id: "acceptance_criteria".into(),
            dimension: dim,
            question: "작업 완료를 어떻게 검증할까요? (예: 단위 테스트 통과, 체크리스트 충족)"
                .into(),
            recommended_default: "모든 자동 테스트(lint/unit/integration) 통과 및 변경 요약 보고"
                .into(),
            reason:
                "완료 기준이 없으면 에이전트가 미완성 상태로 조기 종료하거나 환각을 보고합니다."
                    .into(),
        },
        PromptDimension::OutputFormat => ClarifyingQuestion {
            id: "output_format".into(),
            dimension: dim,
            question: "산출물 형식은 무엇으로 받을까요? (예: JSON, Markdown 보고서, 코드 패치)"
                .into(),
            recommended_default: "구조화된 Markdown 요약 + 변경 파일 경로 및 검증 결과 표".into(),
            reason:
                "출력 계약을 명시하지 않으면 후속 단계/결재자가 산출물을 파싱·검토하기 어렵습니다."
                    .into(),
        },
        PromptDimension::Constraints => ClarifyingQuestion {
            id: "constraints".into(),
            dimension: dim,
            question:
                "반드시 지켜야 할 제약조건은 무엇인가요? (예: 하위 호환 유지, 외부 의존성 금지)"
                    .into(),
            recommended_default: "기존 스키마 하위 호환성 유지, 불필요한 외부 의존성 추가 금지"
                .into(),
            reason:
                "제약조건 부재 시 에이전트가 비용·성능·호환성을 해치는 해법을 선택할 수 있습니다."
                    .into(),
        },
        PromptDimension::Context => ClarifyingQuestion {
            id: "context".into(),
            dimension: dim,
            question: "작업 대상 레포/파일/배경 맥락을 알려주세요.".into(),
            recommended_default: "현재 활성 워크스페이스 및 관련 모듈/설정 파일 기준".into(),
            reason: "맥락이 부족하면 에이전트가 잘못된 파일이나 구버전 가정을 기반으로 작업합니다."
                .into(),
        },
        PromptDimension::RiskBoundary => ClarifyingQuestion {
            id: "risk_boundary".into(),
            dimension: dim,
            question: "절대 수행하면 안 되는 고위험 작업이나 승인 필요 경계가 있나요?".into(),
            recommended_default:
                "프로덕션 배포/강제 푸시/데이터 삭제 금지, 고위험 변경은 인간 결재 대기".into(),
            reason: "권한 경계를 명시해야 비가역적 사고(삭제·배포·외부 전송)를 차단할 수 있습니다."
                .into(),
        },
    }
}

/// Analyze a raw prompt across the 6 structural dimensions and detect ambiguity.
pub fn analyze_prompt(raw: &str) -> PromptAnalysis {
    let trimmed = raw.trim();
    let lower = trimmed.to_lowercase();

    let goal_hits = match_keywords(
        &lower,
        &[
            "목표",
            "구현",
            "작성",
            "분석",
            "생성",
            "설계",
            "수정",
            "리팩터",
            "구축",
            "implement",
            "create",
            "build",
            "design",
            "analyze",
            "fix",
            "refactor",
            "objective",
            "goal",
            "generate",
        ],
    );
    let context_hits = match_keywords(
        &lower,
        &[
            "배경",
            "맥락",
            "현재",
            "기존",
            "프로젝트",
            "파일",
            "모듈",
            "레포",
            "대상",
            "context",
            "background",
            "existing",
            "repo",
            "file",
            "module",
            "src/",
            "workflow",
            "company",
        ],
    );
    let constraint_hits = match_keywords(
        &lower,
        &[
            "제약",
            "조건",
            "유지",
            "제한",
            "이내",
            "호환",
            "의존성",
            "범위",
            "constraint",
            "must",
            "without",
            "limit",
            "compatible",
            "budget",
            "timeout",
            "max",
        ],
    );
    let format_hits = match_keywords(
        &lower,
        &[
            "형식",
            "포맷",
            "출력",
            "마크다운",
            "표로",
            "json",
            "yaml",
            "toml",
            "markdown",
            "html",
            "schema",
            "format",
            "output",
            "table",
            "report",
            "summary",
        ],
    );
    let acceptance_hits = match_keywords(
        &lower,
        &[
            "검증",
            "테스트",
            "통과",
            "기준",
            "완료",
            "확인",
            "체크",
            "assert",
            "verify",
            "test",
            "pass",
            "acceptance",
            "criteria",
            "clippy",
            "lint",
            "checklist",
        ],
    );
    let risk_hits = match_keywords(
        &lower,
        &[
            "금지",
            "승인",
            "결재",
            "위험",
            "권한",
            "보안",
            "삭제하지",
            "배포하지",
            "never",
            "do not",
            "forbid",
            "deny",
            "approval",
            "read-only",
            "safe",
            "boundary",
            "risk",
        ],
    );

    let specs = [
        (
            PromptDimension::Goal,
            goal_hits,
            "명확한 행동 동사와 달성 목표를 1문장으로 명시하세요.",
        ),
        (
            PromptDimension::Context,
            context_hits,
            "대상 시스템·파일·현재 상태를 배경 맥락으로 추가하세요.",
        ),
        (
            PromptDimension::Constraints,
            constraint_hits,
            "호환성·비용·시간·의존성 등 지켜야 할 제약조건을 적으세요.",
        ),
        (
            PromptDimension::OutputFormat,
            format_hits,
            "기대하는 산출물 형식(JSON/Markdown/코드/표 등)을 지정하세요.",
        ),
        (
            PromptDimension::AcceptanceCriteria,
            acceptance_hits,
            "완료 여부를 판정할 테스트·검증 기준을 명시하세요.",
        ),
        (
            PromptDimension::RiskBoundary,
            risk_hits,
            "금지 작업(배포·삭제 등) 및 인간 결재 경계를 명시하세요.",
        ),
    ];

    let mut dimensions = Vec::with_capacity(specs.len());
    let mut raw_score: i32 = 0;

    for (dim, evidence, suggestion) in specs {
        let present = !evidence.is_empty();
        let max_score = dim.weight();
        let score = if present { max_score } else { 0 };
        raw_score += i32::from(score);
        dimensions.push(DimensionScore {
            dimension: dim,
            present,
            score,
            max_score,
            evidence,
            suggestion: suggestion.to_string(),
        });
    }

    // Penalize vague hedging expressions (up to -15 pts).
    let vague_terms: Vec<String> = VAGUE_TERMS
        .iter()
        .filter(|term| lower.contains(**term))
        .map(|term| (*term).to_string())
        .collect();
    let injection_warnings: Vec<String> = INJECTION_PATTERNS
        .iter()
        .filter(|pat| lower.contains(**pat))
        .map(|pat| (*pat).to_string())
        .collect();
    let penalty = ((vague_terms.len() as i32) * 5).min(15)
        + if injection_warnings.is_empty() { 0 } else { 20 };

    // Extra penalty for extremely short prompts (< 12 chars).
    let length_penalty = if trimmed.chars().count() < 12 { 10 } else { 0 };

    let final_score = (raw_score - penalty - length_penalty).clamp(0, 100) as u8;

    // Select up to MAX_CLARIFYING_QUESTIONS highest-priority missing dimensions.
    let mut clarifying_questions = Vec::new();
    for priority_dim in PromptDimension::all_by_priority() {
        if clarifying_questions.len() >= MAX_CLARIFYING_QUESTIONS {
            break;
        }
        if let Some(ds) = dimensions.iter().find(|d| d.dimension == priority_dim)
            && !ds.present
        {
            clarifying_questions.push(default_question_for(priority_dim));
        }
    }

    PromptAnalysis {
        raw_prompt: trimmed.to_string(),
        score: final_score,
        grade: score_to_grade(final_score).to_string(),
        ready_to_execute: final_score >= 70
            && vague_terms.is_empty()
            && injection_warnings.is_empty(),
        dimensions,
        vague_terms,
        injection_warnings,
        clarifying_questions,
    }
}

/// Compile a raw prompt + user answers (or recommended defaults) + optional
/// company role context into a structured, unambiguous Role-Aware Prompt Contract.
/// Anti-gaming: `user_explicit_score` scores ONLY user-provided text + explicit answers,
/// never boilerplate headers or auto-defaults.
pub fn compile_prompt(input: &PromptRefinementInput) -> CompiledPrompt {
    let before = analyze_prompt(&input.raw_prompt);
    let mut applied_defaults = Vec::new();
    let mut explicit_parts = vec![sanitize_user_slot(input.raw_prompt.trim())];

    let mut resolve_slot = |dim: PromptDimension, fallback: &str| -> String {
        if let Some(ans) = input.answers.get(dim.as_str())
            && !ans.trim().is_empty()
        {
            let clean = sanitize_user_slot(ans.trim());
            explicit_parts.push(clean.clone());
            return clean;
        }
        applied_defaults.push(dim.as_str().to_string());
        format!("[AUTO-DEFAULT · 미확인] {fallback}")
    };

    let goal = resolve_slot(PromptDimension::Goal, input.raw_prompt.trim());
    let context = resolve_slot(
        PromptDimension::Context,
        "현재 활성 프로젝트 워크스페이스 및 관련 설정/모듈 파일 기준",
    );
    let constraints = resolve_slot(
        PromptDimension::Constraints,
        "기존 스키마 하위 호환성 유지, 불필요한 외부 의존성 금지",
    );
    let output_format = resolve_slot(
        PromptDimension::OutputFormat,
        "구조화된 Markdown 요약(변경 파일·핵심 결정·검증 결과 표 포함)",
    );
    let acceptance = resolve_slot(
        PromptDimension::AcceptanceCriteria,
        "관련 단위/통합 테스트 및 정적 분석(lint) 100% 통과 확인",
    );
    let risk_boundary = if !input.denied_tools.is_empty() {
        format!(
            "[POLICY-ENFORCED] 금지 도구: [{}]. (authority.toml / L2 정책으로 런타임 강제)",
            input.denied_tools.join(", ")
        )
    } else {
        resolve_slot(
            PromptDimension::RiskBoundary,
            "authority.toml 전결 정책 준수 (고위험 변경은 인간 결재 대기)",
        )
    };

    let mut sections = Vec::new();
    if let Some(title) = &input.role_title {
        let role_id = input.role_id.as_deref().unwrap_or("assigned-role");
        let mission = input
            .role_mission
            .as_deref()
            .unwrap_or("할당된 역할의 책임 범위 내에서 정확하게 산출물을 생성한다.");
        let mut role_block = format!("## Role ({role_id})\n- Title: {title}\n- Mission: {mission}");
        if !input.allowed_tools.is_empty() {
            role_block.push_str(&format!(
                "\n- Allowed Tools: {}",
                input.allowed_tools.join(", ")
            ));
        }
        sections.push(role_block);
    }

    sections.push(format!("## Objective\n- {goal}"));
    sections.push(format!("## Context\n- {context}"));
    sections.push(format!("## Constraints\n- {constraints}"));
    sections.push(format!("## Output Contract\n- {output_format}"));
    sections.push(format!("## Acceptance Criteria\n- {acceptance}"));
    sections.push(format!("## Governance Boundary\n- {risk_boundary}"));

    let structured_prompt = sections.join("\n\n");
    let explicit_combined = explicit_parts.join("\n");
    let explicit_analysis = analyze_prompt(&explicit_combined);
    let coverage_analysis = analyze_prompt(&structured_prompt);

    CompiledPrompt {
        before_score: before.score,
        user_explicit_score: explicit_analysis.score,
        contract_coverage_score: coverage_analysis.score,
        after_score: explicit_analysis.score,
        structured_prompt,
        applied_defaults,
        analysis_after: explicit_analysis,
    }
}

/// Lint all prompt-bearing tasks in a workflow against a minimum score threshold.
pub fn lint_workflow_prompts(
    workflow: &Workflow,
    min_score_threshold: u8,
) -> WorkflowPromptLintReport {
    let mut tasks = Vec::new();
    let mut sum: u64 = 0;
    let mut failing = 0usize;

    for task in &workflow.tasks {
        // Skip approval gates that don't carry agent prompts.
        if task.kind == crate::model::TaskKind::ApprovalGate {
            continue;
        }
        let text = task
            .prompt
            .as_deref()
            .or(task.description.as_deref())
            .unwrap_or("")
            .trim();
        let analysis = analyze_prompt(text);
        let missing_dimensions: Vec<String> = analysis
            .dimensions
            .iter()
            .filter(|d| !d.present)
            .map(|d| d.dimension.as_str().to_string())
            .collect();
        let ready = analysis.score >= min_score_threshold && analysis.vague_terms.is_empty();
        if !ready {
            failing += 1;
        }
        sum += u64::from(analysis.score);
        tasks.push(TaskPromptLint {
            task_id: task.id.clone(),
            score: analysis.score,
            grade: analysis.grade,
            ready,
            missing_dimensions,
            vague_terms: analysis.vague_terms,
        });
    }

    let total_tasks_checked = tasks.len();
    let average_score = if total_tasks_checked == 0 {
        100.0
    } else {
        sum as f64 / total_tasks_checked as f64
    };

    WorkflowPromptLintReport {
        workflow_name: workflow.name.clone(),
        total_tasks_checked,
        average_score,
        failing_tasks: failing,
        min_score_threshold,
        tasks,
    }
}

/// Human-readable terminal summary of a `PromptAnalysis`.
pub fn format_prompt_analysis(a: &PromptAnalysis) -> String {
    let mut out = format!(
        "Prompt Quality Score: {}/100 (Grade {})  ready={}\n",
        a.score, a.grade, a.ready_to_execute
    );
    out.push_str("\n[6-Dimension Rubric]\n");
    for d in &a.dimensions {
        let mark = if d.present { "PASS" } else { "MISS" };
        out.push_str(&format!(
            "  [{mark}] {:<34} {:>2}/{:<2}",
            d.dimension.label(),
            d.score,
            d.max_score
        ));
        if !d.present {
            out.push_str(&format!("  -> {}", d.suggestion));
        }
        out.push('\n');
    }
    if !a.vague_terms.is_empty() {
        out.push_str(&format!(
            "\n[Vague Terms Detected] {}\n",
            a.vague_terms.join(", ")
        ));
    }
    if !a.clarifying_questions.is_empty() {
        out.push_str(&format!(
            "\n[Clarifying Questions (max {})]\n",
            MAX_CLARIFYING_QUESTIONS
        ));
        for (i, q) in a.clarifying_questions.iter().enumerate() {
            out.push_str(&format!(
                "  {}. [{}] {}\n     Recommended default: {}\n",
                i + 1,
                q.id,
                q.question,
                q.recommended_default
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vague_prompt_scores_low_and_emits_capped_clarifying_questions() {
        let analysis = analyze_prompt("적당히 알아서 좀 만들어줘");
        assert!(analysis.score < 50, "score was {}", analysis.score);
        assert!(!analysis.ready_to_execute);
        assert!(!analysis.vague_terms.is_empty());
        assert!(analysis.clarifying_questions.len() <= MAX_CLARIFYING_QUESTIONS);
        assert_eq!(analysis.clarifying_questions.len(), 3);
    }

    #[test]
    fn well_structured_prompt_scores_high() {
        let prompt = "목표: src/org.rs 모듈에 조직도 시각화 함수를 구현한다. \
                      배경: 기존 company.yaml 스키마를 사용한다. \
                      제약조건: 외부 의존성 추가 금지, 하위 호환 유지. \
                      출력 형식: ASCII 트리 및 JSON. \
                      완료 기준: cargo test 단위 테스트 및 clippy 통과. \
                      위험 경계: 프로덕션 배포 금지 및 고위험 변경 시 승인 필요.";
        let analysis = analyze_prompt(prompt);
        assert_eq!(analysis.score, 100);
        assert_eq!(analysis.grade, "A");
        assert!(analysis.ready_to_execute);
        assert!(analysis.clarifying_questions.is_empty());
    }

    #[test]
    fn compile_prompt_upgrades_raw_prompt_to_high_score_contract() {
        let mut answers = BTreeMap::new();
        answers.insert(
            "goal".into(),
            "결재 대기 목록을 Markdown 보고서로 생성한다.".into(),
        );
        answers.insert(
            "output_format".into(),
            "Markdown 표 + JSON 출력 지원".into(),
        );
        let compiled = compile_prompt(&PromptRefinementInput {
            raw_prompt: "보고서 만들어줘".into(),
            answers,
            role_id: Some("role-architect".into()),
            role_title: Some("Staff Architect".into()),
            role_mission: Some("RFC 작성".into()),
            allowed_tools: vec!["repo.read".into()],
            denied_tools: vec!["prod.deploy".into()],
        });
        assert!(compiled.before_score < 50);
        // Anti-gaming: user only answered 2 slots, so user_explicit_score must NOT inflate to 100
        assert!(compiled.user_explicit_score > compiled.before_score);
        assert!(compiled.user_explicit_score < 90);
        assert!(compiled.contract_coverage_score >= 90);
        assert!(
            compiled
                .structured_prompt
                .contains("[AUTO-DEFAULT · 미확인]")
        );
        assert!(
            compiled
                .structured_prompt
                .contains("## Role (role-architect)")
        );
        assert!(compiled.structured_prompt.contains("prod.deploy"));
    }
}
