//! Lightweight `{{...}}` template parser and renderer.

use std::collections::BTreeMap;

use crate::artifact::ArtifactRef;
use crate::error::TemplateError;
use crate::model::{TaskId, TaskOutput};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expr {
    WorkflowName,
    RunId,
    TaskId,
    Var(String),
    TaskOutput(String),
    TaskJson { task_id: String, path: Vec<String> },
    TaskExitCode(String),
    ArtifactPath(String),
    ArtifactSha256(String),
    ArtifactContent(String),
    Prompt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Lit(String),
    Expr(Expr),
}

/// References extracted from a template.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateRefs {
    pub tasks: Vec<TaskId>,
    pub vars: Vec<String>,
    pub artifacts: Vec<String>,
}

pub struct TemplateContext<'a> {
    pub workflow_name: &'a str,
    pub run_id: &'a str,
    pub task_id: &'a str,
    pub vars: &'a BTreeMap<String, String>,
    pub upstream: &'a BTreeMap<TaskId, TaskOutput>,
    pub artifacts: &'a BTreeMap<String, ArtifactRef>,
}

fn parse_expr(raw: &str) -> Result<Expr, TemplateError> {
    let e = raw.trim();
    let unknown = || TemplateError::UnknownExpression(e.to_string());
    match e {
        "workflow.name" => return Ok(Expr::WorkflowName),
        "run.id" => return Ok(Expr::RunId),
        "task.id" => return Ok(Expr::TaskId),
        "prompt" => return Ok(Expr::Prompt),
        _ => {}
    }
    if let Some(key) = e.strip_prefix("vars.") {
        if key.is_empty() {
            return Err(unknown());
        }
        return Ok(Expr::Var(key.to_string()));
    }
    if let Some(rest) = e.strip_prefix("tasks.") {
        let mut parts = rest.splitn(3, '.');
        let id = parts.next().unwrap_or("");
        let field = parts.next();
        let tail = parts.next();
        if id.is_empty() {
            return Err(unknown());
        }
        return match (field, tail) {
            (Some("output"), None) => Ok(Expr::TaskOutput(id.to_string())),
            (Some("exit_code"), None) => Ok(Expr::TaskExitCode(id.to_string())),
            (Some("json"), None) => Ok(Expr::TaskJson {
                task_id: id.to_string(),
                path: Vec::new(),
            }),
            (Some("json"), Some(p)) => {
                let path: Vec<String> = p.split('.').map(str::to_string).collect();
                if path.iter().any(String::is_empty) {
                    return Err(unknown());
                }
                Ok(Expr::TaskJson {
                    task_id: id.to_string(),
                    path,
                })
            }
            _ => Err(unknown()),
        };
    }
    if let Some(rest) = e.strip_prefix("artifacts.") {
        let mut parts = rest.splitn(3, '.');
        let name = parts.next().unwrap_or("");
        let field = parts.next();
        let tail = parts.next();
        if name.is_empty() || tail.is_some() {
            return Err(unknown());
        }
        return match field {
            Some("path") => Ok(Expr::ArtifactPath(name.to_string())),
            Some("sha256") => Ok(Expr::ArtifactSha256(name.to_string())),
            Some("content") => Ok(Expr::ArtifactContent(name.to_string())),
            _ => Err(unknown()),
        };
    }
    Err(unknown())
}

fn parse(input: &str) -> Result<Vec<Segment>, TemplateError> {
    let mut segs = Vec::new();
    let mut pos = 0;
    while let Some(rel) = input[pos..].find("{{") {
        let start = pos + rel;
        if start > pos {
            segs.push(Segment::Lit(input[pos..start].to_string()));
        }
        let body_start = start + 2;
        let Some(end_rel) = input[body_start..].find("}}") else {
            return Err(TemplateError::UnclosedPlaceholder(start));
        };
        let body = &input[body_start..body_start + end_rel];
        if body.trim().is_empty() {
            return Err(TemplateError::EmptyPlaceholder(start));
        }
        segs.push(Segment::Expr(parse_expr(body)?));
        pos = body_start + end_rel + 2;
    }
    if pos < input.len() {
        segs.push(Segment::Lit(input[pos..].to_string()));
    }
    Ok(segs)
}

/// Parses `input` and returns all referenced tasks and variables.
pub fn analyze_template(
    input: &str,
    allow_prompt_token: bool,
) -> Result<TemplateRefs, TemplateError> {
    let mut refs = TemplateRefs::default();
    for seg in parse(input)? {
        let Segment::Expr(e) = seg else { continue };
        match e {
            Expr::Prompt if !allow_prompt_token => {
                return Err(TemplateError::UnknownExpression("prompt".to_string()));
            }
            Expr::Var(k) if !refs.vars.contains(&k) => refs.vars.push(k),
            Expr::TaskOutput(id) | Expr::TaskExitCode(id) | Expr::TaskJson { task_id: id, .. }
                if !refs.tasks.contains(&id) =>
            {
                refs.tasks.push(id)
            }
            Expr::ArtifactPath(name) | Expr::ArtifactSha256(name) | Expr::ArtifactContent(name)
                if !refs.artifacts.contains(&name) =>
            {
                refs.artifacts.push(name)
            }
            _ => {}
        }
    }
    Ok(refs)
}

/// Validates syntax and returns referenced upstream task ids.
pub fn validate_template(
    input: &str,
    allow_prompt_token: bool,
) -> Result<Vec<TaskId>, TemplateError> {
    analyze_template(input, allow_prompt_token).map(|r| r.tasks)
}

fn json_lookup<'v>(v: &'v serde_json::Value, path: &[String]) -> Option<&'v serde_json::Value> {
    let mut cur = v;
    for seg in path {
        cur = match cur {
            serde_json::Value::Object(m) => m.get(seg)?,
            serde_json::Value::Array(a) => a.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// Renders `input`. The reserved `{{prompt}}` token is preserved verbatim for the agent runner.
pub fn render_template(input: &str, ctx: &TemplateContext<'_>) -> Result<String, TemplateError> {
    let mut out = String::with_capacity(input.len());
    for seg in parse(input)? {
        match seg {
            Segment::Lit(s) => out.push_str(&s),
            Segment::Expr(e) => match e {
                Expr::WorkflowName => out.push_str(ctx.workflow_name),
                Expr::RunId => out.push_str(ctx.run_id),
                Expr::TaskId => out.push_str(ctx.task_id),
                Expr::Prompt => out.push_str("{{prompt}}"),
                Expr::Var(k) => match ctx.vars.get(&k) {
                    Some(v) => out.push_str(v),
                    None => return Err(TemplateError::MissingVariable(k)),
                },
                Expr::TaskOutput(id) => {
                    let o = ctx
                        .upstream
                        .get(&id)
                        .ok_or_else(|| TemplateError::MissingTaskOutput(id.clone()))?;
                    out.push_str(o.output.trim_end_matches(['\r', '\n']));
                }
                Expr::TaskExitCode(id) => {
                    let o = ctx
                        .upstream
                        .get(&id)
                        .ok_or_else(|| TemplateError::MissingTaskOutput(id.clone()))?;
                    out.push_str(&o.exit_code.to_string());
                }
                Expr::TaskJson { task_id, path } => {
                    let o = ctx
                        .upstream
                        .get(&task_id)
                        .ok_or_else(|| TemplateError::MissingTaskOutput(task_id.clone()))?;
                    let path_str = path.join(".");
                    let json =
                        o.json_output
                            .as_ref()
                            .ok_or_else(|| TemplateError::TaskOutputNotJson {
                                task_id: task_id.clone(),
                                path: path_str.clone(),
                            })?;
                    let v = json_lookup(json, &path).ok_or(TemplateError::JsonPathNotFound {
                        task_id: task_id.clone(),
                        path: path_str,
                    })?;
                    match v {
                        serde_json::Value::String(s) => out.push_str(s),
                        other => out.push_str(&other.to_string()),
                    }
                }
                Expr::ArtifactPath(name) => {
                    let a = ctx
                        .artifacts
                        .get(&name)
                        .ok_or_else(|| TemplateError::MissingArtifact(name.clone()))?;
                    out.push_str(&a.blob_path.display().to_string());
                }
                Expr::ArtifactSha256(name) => {
                    let a = ctx
                        .artifacts
                        .get(&name)
                        .ok_or_else(|| TemplateError::MissingArtifact(name.clone()))?;
                    out.push_str(&a.sha256);
                }
                Expr::ArtifactContent(name) => {
                    let a = ctx
                        .artifacts
                        .get(&name)
                        .ok_or_else(|| TemplateError::MissingArtifact(name.clone()))?;
                    let text = std::fs::read_to_string(&a.blob_path)
                        .map_err(|_| TemplateError::MissingArtifact(name.clone()))?;
                    out.push_str(text.trim_end_matches(['\r', '\n']));
                }
            },
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn upstream() -> BTreeMap<TaskId, TaskOutput> {
        let mut m = BTreeMap::new();
        m.insert(
            "a".to_string(),
            TaskOutput {
                output: "hello\n".into(),
                stderr: String::new(),
                json_output: Some(json!({"x":{"y":[10,{"z":"deep"}]},"s":"str","n":3})),
                exit_code: 0,
            },
        );
        m.insert(
            "plain".to_string(),
            TaskOutput {
                output: "text".into(),
                stderr: String::new(),
                json_output: None,
                exit_code: 7,
            },
        );
        m
    }

    fn render(s: &str) -> Result<String, TemplateError> {
        let vars: BTreeMap<String, String> = [("topic".to_string(), "veritas".to_string())].into();
        let up = upstream();
        let artifacts = BTreeMap::new();
        let ctx = TemplateContext {
            workflow_name: "wf",
            run_id: "r1",
            task_id: "t1",
            vars: &vars,
            upstream: &up,
            artifacts: &artifacts,
        };
        render_template(s, &ctx)
    }

    #[test]
    fn renders_basic_vars_and_metadata() {
        assert_eq!(
            render("{{workflow.name}}/{{run.id}}/{{task.id}}/{{ vars.topic }}!").unwrap(),
            "wf/r1/t1/veritas!"
        );
        assert_eq!(render("no placeholders").unwrap(), "no placeholders");
    }

    #[test]
    fn renders_upstream_output_trimmed_and_exit_code() {
        assert_eq!(render("[{{tasks.a.output}}]").unwrap(), "[hello]");
        assert_eq!(render("{{tasks.plain.exit_code}}").unwrap(), "7");
    }

    #[test]
    fn renders_nested_json_paths() {
        assert_eq!(render("{{tasks.a.json.x.y.1.z}}").unwrap(), "deep");
        assert_eq!(render("{{tasks.a.json.x.y.0}}").unwrap(), "10");
        assert_eq!(render("{{tasks.a.json.s}}").unwrap(), "str");
        assert_eq!(render("{{tasks.a.json.n}}").unwrap(), "3");
        assert_eq!(
            render("{{tasks.a.json.x.y.1}}").unwrap(),
            "{\"z\":\"deep\"}"
        );
    }

    #[test]
    fn prompt_token_is_preserved() {
        assert_eq!(render("echo {{prompt}}").unwrap(), "echo {{prompt}}");
    }

    #[test]
    fn errors() {
        assert!(matches!(
            render("a {{ b"),
            Err(TemplateError::UnclosedPlaceholder(2))
        ));
        assert!(matches!(
            render("{{}}"),
            Err(TemplateError::EmptyPlaceholder(0))
        ));
        assert!(matches!(
            render("{{  }}"),
            Err(TemplateError::EmptyPlaceholder(0))
        ));
        assert!(matches!(
            render("{{foo.bar}}"),
            Err(TemplateError::UnknownExpression(_))
        ));
        assert!(matches!(
            render("{{tasks.a.bogus}}"),
            Err(TemplateError::UnknownExpression(_))
        ));
        assert!(
            matches!(render("{{vars.nope}}"), Err(TemplateError::MissingVariable(v)) if v == "nope")
        );
        assert!(matches!(
            render("{{tasks.zzz.output}}"),
            Err(TemplateError::MissingTaskOutput(_))
        ));
        assert!(matches!(
            render("{{tasks.plain.json.a}}"),
            Err(TemplateError::TaskOutputNotJson { .. })
        ));
        assert!(matches!(
            render("{{tasks.a.json.x.nope}}"),
            Err(TemplateError::JsonPathNotFound { .. })
        ));
    }

    #[test]
    fn validate_extracts_task_refs_and_vars() {
        let refs = analyze_template(
            "{{tasks.a.output}} {{tasks.b.json.k}} {{tasks.a.exit_code}} {{vars.v}}",
            false,
        )
        .unwrap();
        assert_eq!(refs.tasks, vec!["a", "b"]);
        assert_eq!(refs.vars, vec!["v"]);
        assert_eq!(
            validate_template("{{tasks.q.output}}", false).unwrap(),
            vec!["q"]
        );
    }

    #[test]
    fn validate_prompt_token_gating() {
        assert!(validate_template("{{prompt}}", true).is_ok());
        assert!(matches!(
            validate_template("{{prompt}}", false),
            Err(TemplateError::UnknownExpression(_))
        ));
    }
}
