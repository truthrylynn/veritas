//! Workflow validation, topological ordering and execution planning.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::error::ValidationError;
use crate::model::{AgentConfig, RetryPolicy, TaskId, TaskKind, TaskSpec, Workflow};
use crate::template::analyze_template;

#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub topological_order: Vec<TaskId>,
    pub layers: Vec<Vec<TaskId>>,
    pub dependencies: HashMap<TaskId, Vec<TaskId>>,
    pub dependents: HashMap<TaskId, Vec<TaskId>>,
    pub ancestors: HashMap<TaskId, HashSet<TaskId>>,
    pub task_map: HashMap<TaskId, TaskSpec>,
}

/// Resolves a task's agent name (`task.agent` or `defaults.agent`).
pub fn resolve_agent_name<'a>(wf: &'a Workflow, task: &'a TaskSpec) -> Option<&'a str> {
    task.agent.as_deref().or(wf.defaults.agent.as_deref())
}

fn valid_task_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn check_retry(scope: &str, r: &RetryPolicy, errs: &mut Vec<ValidationError>) {
    if r.max_attempts < 1 {
        errs.push(ValidationError::InvalidRetryPolicy {
            scope: scope.to_string(),
            reason: "max_attempts must be >= 1".into(),
        });
    }
    if r.backoff_multiplier.is_nan() || r.backoff_multiplier < 1.0 {
        errs.push(ValidationError::InvalidRetryPolicy {
            scope: scope.to_string(),
            reason: format!(
                "backoff_multiplier must be >= 1.0 (got {})",
                r.backoff_multiplier
            ),
        });
    }
}

fn find_cycle(
    order_ids: &[TaskId],
    deps: &HashMap<TaskId, Vec<TaskId>>,
    in_deg: &HashMap<TaskId, usize>,
) -> String {
    let remaining: HashSet<&TaskId> = order_ids.iter().filter(|id| in_deg[*id] > 0).collect();
    let Some(start) = order_ids.iter().find(|id| remaining.contains(id)) else {
        return String::new();
    };
    let mut path: Vec<&TaskId> = Vec::new();
    let mut pos: HashMap<&TaskId, usize> = HashMap::new();
    let mut cur = start;
    loop {
        if let Some(&p) = pos.get(cur) {
            // `path[p..]` follows "depends on" edges; reverse for execution-flow order.
            let mut cycle: Vec<&TaskId> = path[p..].to_vec();
            cycle.reverse();
            let first = cycle[0];
            cycle.push(first);
            return cycle
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
        }
        pos.insert(cur, path.len());
        path.push(cur);
        match deps[cur].iter().find(|d| remaining.contains(d)) {
            Some(next) => cur = next,
            None => return String::new(),
        }
    }
}

pub fn validate_and_plan(
    workflow: &Workflow,
    cli_vars: &BTreeMap<String, String>,
) -> Result<ExecutionPlan, ValidationError> {
    let mut errs: Vec<ValidationError> = Vec::new();

    if workflow.version != "1" && workflow.version != "2" {
        errs.push(ValidationError::UnsupportedVersion(
            workflow.version.clone(),
        ));
    }
    if workflow.tasks.is_empty() {
        errs.push(ValidationError::EmptyTasks);
    }
    if workflow.defaults.concurrency < 1 {
        errs.push(ValidationError::InvalidConcurrency(
            workflow.defaults.concurrency,
        ));
    }
    if workflow.defaults.timeout_secs < 1 {
        errs.push(ValidationError::InvalidTimeout {
            scope: "defaults".into(),
            value: workflow.defaults.timeout_secs,
        });
    }
    check_retry("defaults.retry", &workflow.defaults.retry, &mut errs);

    // Identity checks.
    let mut task_map: HashMap<TaskId, TaskSpec> = HashMap::new();
    let mut order_ids: Vec<TaskId> = Vec::new();
    for t in &workflow.tasks {
        if !valid_task_id(&t.id) {
            errs.push(ValidationError::InvalidTaskId(t.id.clone()));
        }
        if task_map.contains_key(&t.id) {
            errs.push(ValidationError::DuplicateTaskId(t.id.clone()));
            continue;
        }
        task_map.insert(t.id.clone(), t.clone());
        order_ids.push(t.id.clone());
    }

    // Per-task checks and graph edges.
    let mut deps: HashMap<TaskId, Vec<TaskId>> = HashMap::new();
    for id in &order_ids {
        let t = &task_map[id];
        let mut d: Vec<TaskId> = Vec::new();
        for dep in &t.depends_on {
            if dep == id {
                errs.push(ValidationError::SelfDependency(id.clone()));
            } else if !task_map.contains_key(dep) {
                errs.push(ValidationError::UnknownDependency {
                    task_id: id.clone(),
                    dependency: dep.clone(),
                });
            } else if !d.contains(dep) {
                d.push(dep.clone());
            }
        }
        deps.insert(id.clone(), d);

        if t.kind == TaskKind::Agent {
            match resolve_agent_name(workflow, t) {
                None => errs.push(ValidationError::MissingAgent {
                    task_id: id.clone(),
                }),
                Some(a) if !workflow.agents.contains_key(a) => {
                    errs.push(ValidationError::UnknownAgent {
                        task_id: id.clone(),
                        agent: a.to_string(),
                    })
                }
                _ => {}
            }
        }
        if let Some(0) = t.timeout_secs {
            errs.push(ValidationError::InvalidTimeout {
                scope: format!("task '{id}'"),
                value: 0,
            });
        }
        if let Some(r) = &t.retry {
            check_retry(&format!("task '{id}'"), r, &mut errs);
        }
    }

    // Kahn's algorithm.
    let mut dependents: HashMap<TaskId, Vec<TaskId>> =
        order_ids.iter().map(|i| (i.clone(), Vec::new())).collect();
    let mut in_deg: HashMap<TaskId, usize> = HashMap::new();
    for id in &order_ids {
        in_deg.insert(id.clone(), deps[id].len());
        for d in &deps[id] {
            dependents.get_mut(d).expect("dep exists").push(id.clone());
        }
    }
    let mut queue: VecDeque<TaskId> = order_ids
        .iter()
        .filter(|i| in_deg[*i] == 0)
        .cloned()
        .collect();
    let mut topo: Vec<TaskId> = Vec::new();
    let mut deg = in_deg.clone();
    while let Some(id) = queue.pop_front() {
        for child in &dependents[&id] {
            let e = deg.get_mut(child).expect("child exists");
            *e -= 1;
            if *e == 0 {
                queue.push_back(child.clone());
            }
        }
        topo.push(id);
    }
    let acyclic = topo.len() == order_ids.len();
    if !acyclic {
        errs.push(ValidationError::CycleDetected(find_cycle(
            &order_ids, &deps, &deg,
        )));
    }

    // Layers and ancestors.
    let mut layers: Vec<Vec<TaskId>> = Vec::new();
    let mut ancestors: HashMap<TaskId, HashSet<TaskId>> = HashMap::new();
    if acyclic {
        let mut layer_of: HashMap<&TaskId, usize> = HashMap::new();
        for id in &topo {
            let l = deps[id].iter().map(|d| layer_of[d] + 1).max().unwrap_or(0);
            layer_of.insert(id, l);
            if layers.len() <= l {
                layers.resize(l + 1, Vec::new());
            }
            layers[l].push(id.clone());
            let mut set: HashSet<TaskId> = HashSet::new();
            for d in &deps[id] {
                set.insert(d.clone());
                set.extend(ancestors[d].iter().cloned());
            }
            ancestors.insert(id.clone(), set);
        }

        // Static template validation.
        let mut artifact_producers: HashMap<&str, &TaskId> = HashMap::new();
        for id in &order_ids {
            let t = &task_map[id];
            for art in &t.produces {
                if art.name.trim().is_empty() {
                    errs.push(ValidationError::InvalidWorkflow(format!(
                        "task '{id}' declares an artifact with empty name"
                    )));
                } else if artifact_producers.insert(art.name.as_str(), id).is_some() {
                    errs.push(ValidationError::DuplicateArtifactName {
                        task_id: id.clone(),
                        name: art.name.clone(),
                    });
                }
            }
        }
        let mut known_vars: HashSet<&str> = workflow.vars.keys().map(String::as_str).collect();
        known_vars.extend(cli_vars.keys().map(String::as_str));
        for id in &order_ids {
            let t = &task_map[id];
            let mut fields: Vec<(String, &str, bool)> = Vec::new();
            if let Some(p) = &t.prompt {
                fields.push(("prompt".into(), p, false));
            }
            if let Some(s) = &t.approval_summary {
                fields.push(("approval_summary".into(), s, false));
            }
            for (i, a) in t.args.iter().flatten().enumerate() {
                fields.push((format!("args[{i}]"), a, true));
            }
            for (k, v) in &t.env {
                fields.push((format!("env.{k}"), v, false));
            }
            for (k, v) in &workflow.defaults.env {
                fields.push((format!("defaults.env.{k}"), v, false));
            }
            match resolve_agent_name(workflow, t).and_then(|a| workflow.agents.get(a)) {
                Some(AgentConfig::Process {
                    args,
                    stdin_template,
                    env,
                    ..
                }) => {
                    for (i, a) in args.iter().enumerate() {
                        fields.push((format!("agent.args[{i}]"), a, true));
                    }
                    if let Some(s) = stdin_template {
                        fields.push(("agent.stdin_template".into(), s, false));
                    }
                    for (k, v) in env {
                        fields.push((format!("agent.env.{k}"), v, false));
                    }
                }
                Some(AgentConfig::HttpLlm {
                    endpoint,
                    system_prompt,
                    headers,
                    ..
                }) => {
                    if endpoint.trim().is_empty() {
                        errs.push(ValidationError::InvalidWorkflow(format!(
                            "task '{id}' uses http_llm agent with empty endpoint"
                        )));
                    }
                    fields.push(("agent.endpoint".into(), endpoint, false));
                    if let Some(sp) = system_prompt {
                        fields.push(("agent.system_prompt".into(), sp, false));
                    }
                    for (k, v) in headers {
                        fields.push((format!("agent.headers.{k}"), v, false));
                    }
                }
                Some(AgentConfig::Custom { kind, .. }) => {
                    if kind.trim().is_empty() {
                        errs.push(ValidationError::InvalidWorkflow(format!(
                            "task '{id}' uses custom agent with empty kind"
                        )));
                    }
                }
                Some(AgentConfig::SubprocessJsonRpc { args, env, .. }) => {
                    for (i, a) in args.iter().enumerate() {
                        fields.push((format!("agent.args[{i}]"), a, true));
                    }
                    for (k, v) in env {
                        fields.push((format!("agent.env.{k}"), v, false));
                    }
                }
                _ => {}
            }
            let mut reported: HashSet<String> = HashSet::new();
            for (field, text, allow_prompt) in fields {
                match analyze_template(text, allow_prompt) {
                    Err(source) => errs.push(ValidationError::InvalidTemplate {
                        task_id: id.clone(),
                        field,
                        source,
                    }),
                    Ok(refs) => {
                        for r in refs.tasks {
                            if !ancestors[id].contains(&r) && reported.insert(r.clone()) {
                                errs.push(ValidationError::NonAncestorTaskRef {
                                    task_id: id.clone(),
                                    referenced: r,
                                });
                            }
                        }
                        for v in refs.vars {
                            if !known_vars.contains(v.as_str()) {
                                errs.push(ValidationError::InvalidTemplate {
                                    task_id: id.clone(),
                                    field: field.clone(),
                                    source: crate::error::TemplateError::MissingVariable(v),
                                });
                            }
                        }
                        for art_name in refs.artifacts {
                            match artifact_producers.get(art_name.as_str()) {
                                None => errs.push(ValidationError::UnknownArtifactRef {
                                    task_id: id.clone(),
                                    artifact: art_name,
                                }),
                                Some(producer) if !ancestors[id].contains(*producer) => {
                                    errs.push(ValidationError::NonAncestorArtifactRef {
                                        task_id: id.clone(),
                                        artifact: art_name,
                                        producer: (*producer).clone(),
                                    });
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    match errs.len() {
        0 => Ok(ExecutionPlan {
            topological_order: topo,
            layers,
            dependencies: deps,
            dependents,
            ancestors,
            task_map,
        }),
        1 => Err(errs.remove(0)),
        _ => Err(ValidationError::Multiple(errs)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wf(tasks: serde_json::Value) -> Workflow {
        serde_json::from_value(json!({
            "name": "t",
            "vars": {"v": "1"},
            "defaults": {"agent": "m"},
            "agents": {"m": {"type": "mock"}},
            "tasks": tasks
        }))
        .unwrap()
    }

    fn plan(tasks: serde_json::Value) -> Result<ExecutionPlan, ValidationError> {
        validate_and_plan(&wf(tasks), &BTreeMap::new())
    }

    fn contains(e: &ValidationError, f: impl Fn(&ValidationError) -> bool) -> bool {
        match e {
            ValidationError::Multiple(v) => v.iter().any(f),
            other => f(other),
        }
    }

    #[test]
    fn linear_chain() {
        let p = plan(json!([
            {"id":"a"}, {"id":"b","depends_on":["a"]}, {"id":"c","depends_on":["b"]}
        ]))
        .unwrap();
        assert_eq!(p.topological_order, vec!["a", "b", "c"]);
        assert_eq!(p.layers, vec![vec!["a"], vec!["b"], vec!["c"]]);
        assert!(p.ancestors["c"].contains("a"));
        assert_eq!(p.dependents["a"], vec!["b"]);
    }

    #[test]
    fn diamond() {
        let p = plan(json!([
            {"id":"a"},
            {"id":"b","depends_on":["a"]},
            {"id":"c","depends_on":["a"]},
            {"id":"d","depends_on":["b","c"]}
        ]))
        .unwrap();
        assert_eq!(p.topological_order, vec!["a", "b", "c", "d"]);
        assert_eq!(p.layers, vec![vec!["a"], vec!["b", "c"], vec!["d"]]);
        assert_eq!(p.dependencies["d"], vec!["b", "c"]);
        assert_eq!(p.ancestors["d"].len(), 3);
    }

    #[test]
    fn multi_root_multi_leaf() {
        let p = plan(json!([
            {"id":"r1"}, {"id":"r2"},
            {"id":"x","depends_on":["r1"]},
            {"id":"y","depends_on":["r1","r2"]},
            {"id":"z","depends_on":["r2"]}
        ]))
        .unwrap();
        assert_eq!(p.layers, vec![vec!["r1", "r2"], vec!["x", "y", "z"]]);
        assert_eq!(p.topological_order.len(), 5);
        let pos = |s: &str| p.topological_order.iter().position(|x| x == s).unwrap();
        assert!(pos("r1") < pos("y") && pos("r2") < pos("y"));
    }

    #[test]
    fn two_node_cycle() {
        let e = plan(json!([
            {"id":"a","depends_on":["b"]}, {"id":"b","depends_on":["a"]}
        ]))
        .unwrap_err();
        match e {
            ValidationError::CycleDetected(path) => {
                assert!(path.contains("a") && path.contains("b"), "{path}");
                assert!(path == "b -> a -> b" || path == "a -> b -> a", "{path}");
            }
            other => panic!("unexpected {other}"),
        }
    }

    #[test]
    fn three_node_cycle_with_tail() {
        let e = plan(json!([
            {"id":"root"},
            {"id":"a","depends_on":["root","c"]},
            {"id":"b","depends_on":["a"]},
            {"id":"c","depends_on":["b"]}
        ]))
        .unwrap_err();
        match e {
            ValidationError::CycleDetected(path) => {
                // flow order edges: a -> b, b -> c, c -> a (any rotation)
                assert!(
                    path.contains("a -> b") && path.contains("b -> c") && path.contains("c -> a"),
                    "{path}"
                );
                assert_eq!(path.split(" -> ").count(), 4);
                assert!(!path.contains("root"));
            }
            other => panic!("unexpected {other}"),
        }
    }

    #[test]
    fn self_duplicate_unknown_dependency() {
        let e = plan(json!([{"id":"a","depends_on":["a"]}])).unwrap_err();
        assert!(matches!(e, ValidationError::SelfDependency(ref s) if s == "a"));
        let e = plan(json!([{"id":"a"},{"id":"a"}])).unwrap_err();
        assert!(matches!(e, ValidationError::DuplicateTaskId(ref s) if s == "a"));
        let e = plan(json!([{"id":"a","depends_on":["zz"]}])).unwrap_err();
        assert!(matches!(e, ValidationError::UnknownDependency { .. }));
    }

    #[test]
    fn invalid_ids_and_empty() {
        let e = plan(json!([{"id":"bad id"}])).unwrap_err();
        assert!(matches!(e, ValidationError::InvalidTaskId(_)));
        let e = plan(json!([])).unwrap_err();
        assert!(matches!(e, ValidationError::EmptyTasks));
    }

    #[test]
    fn unknown_and_missing_agent() {
        let e = plan(json!([{"id":"a","agent":"nope"}])).unwrap_err();
        assert!(matches!(e, ValidationError::UnknownAgent { .. }));
        let mut w = wf(json!([{"id":"a"}]));
        w.defaults.agent = None;
        let e = validate_and_plan(&w, &BTreeMap::new()).unwrap_err();
        assert!(matches!(e, ValidationError::MissingAgent { .. }));
    }

    #[test]
    fn non_ancestor_template_reference_rejected() {
        let e = plan(json!([
            {"id":"a"}, {"id":"b"},
            {"id":"c","depends_on":["a"],"prompt":"{{tasks.b.output}}"}
        ]))
        .unwrap_err();
        assert!(
            matches!(e, ValidationError::NonAncestorTaskRef { ref referenced, .. } if referenced == "b")
        );
        // transitive ancestor is fine
        plan(json!([
            {"id":"a"}, {"id":"b","depends_on":["a"]},
            {"id":"c","depends_on":["b"],"prompt":"{{tasks.a.output}}"}
        ]))
        .unwrap();
    }

    #[test]
    fn missing_variable_and_bad_template() {
        let e = plan(json!([{"id":"a","prompt":"{{vars.nope}}"}])).unwrap_err();
        assert!(matches!(
            e,
            ValidationError::InvalidTemplate {
                source: crate::error::TemplateError::MissingVariable(_),
                ..
            }
        ));
        let e = plan(json!([{"id":"a","prompt":"{{oops"}])).unwrap_err();
        assert!(matches!(e, ValidationError::InvalidTemplate { .. }));
        // cli var satisfies reference
        let w = wf(json!([{"id":"a","prompt":"{{vars.extra}}"}]));
        let cli: BTreeMap<String, String> = [("extra".to_string(), "1".to_string())].into();
        validate_and_plan(&w, &cli).unwrap();
        // {{prompt}} only allowed in args
        let e = plan(json!([{"id":"a","prompt":"{{prompt}}"}])).unwrap_err();
        assert!(matches!(e, ValidationError::InvalidTemplate { .. }));
        plan(json!([{"id":"a","args":["{{prompt}}"]}])).unwrap();
    }

    #[test]
    fn numeric_and_policy_limits() {
        let mut w = wf(json!([{"id":"a","timeout_secs":0}]));
        w.defaults.concurrency = 0;
        w.version = "99".into();
        w.defaults.retry.max_attempts = 0;
        w.defaults.retry.backoff_multiplier = 0.5;
        let e = validate_and_plan(&w, &BTreeMap::new()).unwrap_err();
        assert!(contains(&e, |x| matches!(
            x,
            ValidationError::UnsupportedVersion(_)
        )));
        assert!(contains(&e, |x| matches!(
            x,
            ValidationError::InvalidConcurrency(0)
        )));
        assert!(contains(&e, |x| matches!(
            x,
            ValidationError::InvalidTimeout { .. }
        )));
        assert!(contains(&e, |x| matches!(
            x,
            ValidationError::InvalidRetryPolicy { .. }
        )));
        assert!(matches!(e, ValidationError::Multiple(_)));
    }
}
