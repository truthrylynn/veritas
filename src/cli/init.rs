//! Sample workflow generation for `veritas init`.

use std::path::Path;

use serde_json::json;

use crate::error::VeritasError;
use crate::model::{Workflow, WorkflowFormat};

pub fn sample_workflow(name: &str) -> serde_json::Value {
    json!({
        "version": "1",
        "name": name,
        "description": "Gather context, run two parallel analyses, and summarize",
        "vars": { "topic": "veritas" },
        "defaults": {
            "agent": "shell",
            "concurrency": 4,
            "timeout_secs": 60,
            "retry": { "max_attempts": 2, "backoff_ms": 200 }
        },
        "agents": {
            "shell": {
                "type": "process",
                "command": "sh",
                "args": ["-c"],
                "output_mode": "text"
            }
        },
        "tasks": [
            {
                "id": "gather",
                "description": "Collect initial metadata",
                "args": ["printf '{\"project\":\"%s\",\"status\":\"ready\"}' \"{{vars.topic}}\""]
            },
            {
                "id": "analyze_a",
                "depends_on": ["gather"],
                "args": ["echo \"Branch A received: {{tasks.gather.json.project}}\""]
            },
            {
                "id": "analyze_b",
                "depends_on": ["gather"],
                "args": ["echo \"Branch B status: {{tasks.gather.json.status}}\""]
            },
            {
                "id": "summarize",
                "depends_on": ["analyze_a", "analyze_b"],
                "prompt": "A={{tasks.analyze_a.output}} | B={{tasks.analyze_b.output}}",
                "args": ["cat"]
            }
        ]
    })
}

/// Writes the sample workflow; refuses to overwrite unless `force`.
pub fn write_sample(path: &Path, name: &str, force: bool) -> Result<(), VeritasError> {
    let format = WorkflowFormat::from_path(path)?;
    if path.exists() && !force {
        return Err(VeritasError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "'{}' already exists (use --force to overwrite)",
                path.display()
            ),
        )));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let wf: Workflow = serde_json::from_value(sample_workflow(name)).expect("valid sample");
    let text = wf.to_string_pretty(format)?;
    let out = if text.ends_with('\n') {
        text
    } else {
        text + "\n"
    };
    std::fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dag::validate_and_plan;
    use crate::model::Workflow;

    #[test]
    fn sample_is_valid() {
        let wf: Workflow = serde_json::from_value(sample_workflow("x")).unwrap();
        let plan = validate_and_plan(&wf, &Default::default()).unwrap();
        assert_eq!(plan.layers.len(), 3);
    }

    #[test]
    fn refuses_overwrite_without_force() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("w.json");
        write_sample(&p, "x", false).unwrap();
        assert!(write_sample(&p, "x", false).is_err());
        write_sample(&p, "y", true).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("\"y\""));
    }

    #[test]
    fn writes_toml_and_yaml_and_rejects_unsupported_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_p = tmp.path().join("wf.toml");
        write_sample(&toml_p, "toml-sample", false).unwrap();
        let wf_t = Workflow::from_path(&toml_p).unwrap();
        assert_eq!(wf_t.name, "toml-sample");
        assert!(validate_and_plan(&wf_t, &Default::default()).is_ok());

        let yaml_p = tmp.path().join("wf.yaml");
        write_sample(&yaml_p, "yaml-sample", false).unwrap();
        let wf_y = Workflow::from_path(&yaml_p).unwrap();
        assert_eq!(wf_y.name, "yaml-sample");
        assert!(validate_and_plan(&wf_y, &Default::default()).is_ok());

        let yml_p = tmp.path().join("wf.yml");
        write_sample(&yml_p, "yml-sample", false).unwrap();
        let wf_yml = Workflow::from_path(&yml_p).unwrap();
        assert_eq!(wf_yml.name, "yml-sample");

        let bad_p = tmp.path().join("wf.ini");
        assert!(write_sample(&bad_p, "bad", false).is_err());
    }
}
