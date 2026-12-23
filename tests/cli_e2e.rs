use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

fn veritas(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_veritas"))
        .current_dir(dir)
        .env_remove("VERITAS_STATE_DIR")
        .args(args)
        .output()
        .expect("run veritas")
}

fn code(o: &Output) -> i32 {
    o.status.code().expect("exit code")
}

fn stdout_json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout not JSON: {e}\n{}",
            String::from_utf8_lossy(&o.stdout)
        )
    })
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn cli_init_validate_dry_run_run_status_list_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    let o = veritas(d, &["init"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert!(d.join("veritas.workflow.json").exists());
    // init refuses to overwrite → exit 3
    assert_eq!(code(&veritas(d, &["init"])), 3);
    assert_eq!(
        code(&veritas(d, &["init", "--force", "--name", "renamed"])),
        0
    );

    let o = veritas(d, &["validate", "veritas.workflow.json"]);
    assert_eq!(code(&o), 0);
    let s = text(&o.stdout);
    assert!(s.contains("Layer 0: [gather]"), "{s}");
    assert!(s.contains("Layer 1: [analyze_a, analyze_b]"), "{s}");

    let o = veritas(d, &["--json", "validate", "veritas.workflow.json"]);
    assert_eq!(code(&o), 0);
    let v = stdout_json(&o);
    assert_eq!(v["valid"], true);
    assert_eq!(v["task_count"], 4);
    assert_eq!(v["layers"].as_array().unwrap().len(), 3);

    let o = veritas(d, &["run", "veritas.workflow.json", "--dry-run"]);
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    assert!(text(&o.stdout).contains("Layer 1:"));
    assert!(!d.join(".veritas").exists(), "dry-run must not write state");

    let o = veritas(d, &["--json", "run", "veritas.workflow.json", "--dry-run"]);
    assert_eq!(code(&o), 0);
    assert_eq!(stdout_json(&o)["dry_run"], true);

    let o = veritas(
        d,
        &[
            "run",
            "veritas.workflow.json",
            "--json",
            "--var",
            "topic=weave",
        ],
    );
    assert_eq!(code(&o), 0, "{}", text(&o.stderr));
    let v = stdout_json(&o);
    assert_eq!(v["status"], "succeeded");
    assert_eq!(v["tasks"].as_object().unwrap().len(), 4);
    assert!(
        v["tasks"]["analyze_a"]["output_preview"]
            .as_str()
            .unwrap()
            .contains("Branch A received: weave")
    );
    let run_id = v["run_id"].as_str().unwrap().to_string();

    let o = veritas(d, &["status", "latest", "--events", "--json"]);
    assert_eq!(code(&o), 0);
    let v = stdout_json(&o);
    assert_eq!(v["state"]["run_id"], run_id.as_str());
    let events = v["events"].as_array().unwrap();
    assert_eq!(events.first().unwrap()["event"]["type"], "run_started");
    assert_eq!(events.last().unwrap()["event"]["type"], "run_finished");

    let o = veritas(d, &["status", &run_id[..8]]);
    assert_eq!(code(&o), 0);
    assert!(text(&o.stdout).contains("succeeded"));
    let o = veritas(d, &["status", "latest", "--events"]);
    assert!(text(&o.stdout).contains("Events:"));

    let o = veritas(d, &["list", "--json"]);
    assert_eq!(code(&o), 0);
    assert_eq!(stdout_json(&o)["runs"].as_array().unwrap().len(), 1);
    let o = veritas(d, &["list", "--status", "failed"]);
    assert_eq!(code(&o), 0);
    assert!(text(&o.stdout).contains("No runs found"));
    let o = veritas(d, &["list", "-n", "5"]);
    assert!(text(&o.stdout).contains(&run_id));
}

#[test]
fn cli_validate_cycle_returns_exit_code_2() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = r#"{"name":"cyc","defaults":{"agent":"m"},"agents":{"m":{"type":"mock"}},
      "tasks":[{"id":"a","depends_on":["b"]},{"id":"b","depends_on":["a"]}]}"#;
    std::fs::write(tmp.path().join("cyc.json"), wf).unwrap();
    let o = veritas(tmp.path(), &["validate", "cyc.json"]);
    assert_eq!(code(&o), 2);
    let err = text(&o.stderr);
    assert!(err.contains("cycle detected"), "{err}");
    assert!(err.contains("a -> b") || err.contains("b -> a"), "{err}");

    // invalid JSON and bad CLI args are also exit 2; missing file is 3
    std::fs::write(tmp.path().join("bad.json"), "{nope").unwrap();
    assert_eq!(code(&veritas(tmp.path(), &["validate", "bad.json"])), 2);
    assert_eq!(code(&veritas(tmp.path(), &["validate", "missing.json"])), 3);
    assert_eq!(
        code(&veritas(
            tmp.path(),
            &["run", "cyc.json", "--var", "novalue"]
        )),
        2
    );
    assert_eq!(code(&veritas(tmp.path(), &["bogus"])), 2);
    // status on empty store → exit 3
    assert_eq!(code(&veritas(tmp.path(), &["status", "latest"])), 3);
    // list on empty store → 0
    assert_eq!(code(&veritas(tmp.path(), &["list"])), 0);
}

#[test]
fn cli_run_failed_task_returns_exit_code_1() {
    let tmp = tempfile::tempdir().unwrap();
    let wf = r#"{"name":"failing","defaults":{"agent":"sh"},
      "agents":{"sh":{"type":"process","command":"sh","args":["-c"]}},
      "tasks":[{"id":"bad","args":["echo oops 1>&2; exit 7"]},
               {"id":"child","depends_on":["bad"],"args":["echo never"]}]}"#;
    std::fs::write(tmp.path().join("f.json"), wf).unwrap();
    let o = veritas(tmp.path(), &["run", "f.json"]);
    assert_eq!(code(&o), 1, "{}", text(&o.stderr));
    assert!(text(&o.stdout).contains("failed"));

    let o = veritas(tmp.path(), &["status", "latest", "--json"]);
    assert_eq!(code(&o), 0);
    let v = stdout_json(&o);
    assert_eq!(v["state"]["status"], "failed");
    assert_eq!(v["state"]["tasks"]["bad"]["status"], "failed");
    assert_eq!(v["state"]["tasks"]["bad"]["exit_code"], 7);
    assert_eq!(v["state"]["tasks"]["child"]["status"], "skipped");

    let o = veritas(tmp.path(), &["list", "--status", "failed", "--json"]);
    assert_eq!(stdout_json(&o)["runs"].as_array().unwrap().len(), 1);
}

#[test]
fn cli_json_stdout_is_strictly_valid_json() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    assert_eq!(code(&veritas(d, &["init"])), 0);
    for args in [
        vec!["-vv", "--json", "run", "veritas.workflow.json"],
        vec!["-vv", "--json", "validate", "veritas.workflow.json"],
        vec!["-vv", "--json", "run", "veritas.workflow.json", "--dry-run"],
        vec!["-vv", "--json", "status", "latest", "--events"],
        vec!["-vv", "--json", "list"],
    ] {
        let o = veritas(d, &args);
        assert_eq!(code(&o), 0, "{args:?}: {}", text(&o.stderr));
        let _: Value = serde_json::from_slice(&o.stdout)
            .unwrap_or_else(|e| panic!("{args:?}: stdout not pure JSON: {e}"));
    }
    // progress/logs go to stderr
    let o = veritas(d, &["-vv", "--json", "run", "veritas.workflow.json"]);
    assert!(text(&o.stderr).contains("succeeded"));
}

#[test]
fn cli_state_dir_flag_and_custom_run_id_and_fail_fast() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let wf = r#"{"name":"ff","defaults":{"agent":"sh","concurrency":2},
      "agents":{"sh":{"type":"process","command":"sh","args":["-c"]}},
      "tasks":[{"id":"bad","args":["exit 1"]},{"id":"slow","args":["sleep 20"]},
               {"id":"after","depends_on":["slow"],"args":["true"]}]}"#;
    std::fs::write(d.join("ff.json"), wf).unwrap();
    let start = std::time::Instant::now();
    let o = veritas(
        d,
        &[
            "--state-dir",
            "custom",
            "run",
            "ff.json",
            "--fail-fast",
            "--run-id",
            "my-run",
            "--json",
        ],
    );
    assert!(start.elapsed().as_secs() < 15);
    assert_eq!(code(&o), 1, "{}", text(&o.stderr));
    assert!(d.join("custom/runs/my-run/state.json").exists());
    let v = stdout_json(&o);
    assert_eq!(v["run_id"], "my-run");
    assert_eq!(v["tasks"]["slow"]["status"], "cancelled");
    assert_eq!(v["tasks"]["after"]["status"], "cancelled");
}

#[test]
fn cli_resume_e2e_and_error_cases() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let marker = d.join("allow.txt");
    let wf = format!(
        r#"{{
            "name":"resumable",
            "vars":{{"tag":"v1"}},
            "defaults":{{"agent":"sh"}},
            "agents":{{"sh":{{"type":"process","command":"sh","args":["-c"]}}}},
            "tasks":[
                {{"id":"step1","args":["echo first"]}},
                {{"id":"step2","depends_on":["step1"],"args":["test -f '{}' && echo second-{{vars.tag}}"]}},
                {{"id":"step3","depends_on":["step2"],"args":["echo third:{{tasks.step2.output}}"]}}
            ]
        }}"#,
        marker.display()
    );
    std::fs::write(d.join("wf.json"), wf).unwrap();

    // First run fails at step2
    let o1 = veritas(
        d,
        &[
            "--state-dir",
            "st",
            "run",
            "wf.json",
            "--run-id",
            "res-1234",
            "--json",
        ],
    );
    assert_eq!(code(&o1), 1, "{}", text(&o1.stderr));
    let v1 = stdout_json(&o1);
    let step1_ts = v1["tasks"]["step1"]["finished_at"].clone();

    // Fix condition and resume by prefix
    std::fs::write(&marker, "ok").unwrap();
    let o2 = veritas(
        d,
        &[
            "--state-dir",
            "st",
            "resume",
            "res-",
            "--concurrency",
            "2",
            "--var",
            "tag=v2",
            "--json",
        ],
    );
    assert_eq!(code(&o2), 0, "{}", text(&o2.stderr));
    let v2 = stdout_json(&o2);
    assert_eq!(v2["status"], "succeeded");
    assert_eq!(v2["tasks"]["step1"]["finished_at"], step1_ts);
    assert_eq!(v2["tasks"]["step2"]["status"], "succeeded");
    assert_eq!(v2["tasks"]["step3"]["status"], "succeeded");

    // Nonexistent run_id -> exit 3
    let o_miss = veritas(d, &["--state-dir", "st", "resume", "nonexistent"]);
    assert_eq!(code(&o_miss), 3);

    // Invalid concurrency 0 -> exit 2
    let o_conc = veritas(
        d,
        &[
            "--state-dir",
            "st",
            "resume",
            "latest",
            "--concurrency",
            "0",
        ],
    );
    assert_eq!(code(&o_conc), 2);
}

#[test]
fn cli_toml_yaml_init_validate_run_and_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    for file in ["wf.toml", "wf.yaml", "wf.yml"] {
        assert_eq!(code(&veritas(d, &["init", file])), 0);
        assert_eq!(code(&veritas(d, &["validate", file, "--json"])), 0);
        let o = veritas(d, &["run", file, "--json"]);
        assert_eq!(code(&o), 0, "{file}: {}", text(&o.stderr));
        assert_eq!(stdout_json(&o)["status"], "succeeded");
    }

    // Syntax error -> exit 2 and valid: false in --json
    std::fs::write(d.join("bad.toml"), "[tasks\n id =").unwrap();
    let o_bad = veritas(d, &["validate", "bad.toml", "--json"]);
    assert_eq!(code(&o_bad), 2);
    assert_eq!(stdout_json(&o_bad)["valid"], false);

    // Unsupported format -> exit 2
    std::fs::write(d.join("wf.txt"), "{}").unwrap();
    assert_eq!(code(&veritas(d, &["validate", "wf.txt"])), 2);
    assert_eq!(code(&veritas(d, &["init", "wf.ini"])), 2);

    // Missing file -> exit 3
    assert_eq!(code(&veritas(d, &["validate", "missing.toml"])), 3);
    assert_eq!(code(&veritas(d, &["run", "missing.yaml"])), 3);
}

#[test]
fn cli_resume_force_on_stale_running_run() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let wf = r#"{
        "name": "stale-running",
        "defaults": {"agent": "sh"},
        "agents": {"sh": {"type": "process", "command": "sh", "args": ["-c"]}},
        "tasks": [
            {"id": "step1", "args": ["echo one"]},
            {"id": "step2", "depends_on": ["step1"], "args": ["echo two:{{tasks.step1.output}}"]}
        ]
    }"#;
    std::fs::write(d.join("wf.json"), wf).unwrap();

    let o1 = veritas(
        d,
        &[
            "--state-dir",
            "st",
            "run",
            "wf.json",
            "--run-id",
            "stale-1",
            "--json",
        ],
    );
    assert_eq!(code(&o1), 0, "{}", text(&o1.stderr));
    let v1 = stdout_json(&o1);
    let step1_ts = v1["tasks"]["step1"]["finished_at"].clone();

    // Mutate state.json to simulate crash while step2 was running
    let state_path = d.join("st/runs/stale-1/state.json");
    let mut state: Value =
        serde_json::from_str(&std::fs::read_to_string(&state_path).unwrap()).unwrap();
    state["status"] = serde_json::json!("running");
    state["finished_at"] = Value::Null;
    state["tasks"]["step2"]["status"] = serde_json::json!("running");
    state["tasks"]["step2"]["finished_at"] = Value::Null;
    std::fs::write(&state_path, serde_json::to_string_pretty(&state).unwrap()).unwrap();

    // E2: resume without --force -> exit 2 with running message
    let o_no_force = veritas(d, &["--state-dir", "st", "resume", "stale-1"]);
    assert_eq!(code(&o_no_force), 2);
    let err_msg = text(&o_no_force.stderr).to_lowercase();
    assert!(
        err_msg.contains("cannot resume") && err_msg.contains("running"),
        "unexpected stderr: {err_msg}"
    );

    // E3: nonexistent run with --force -> exit 3
    let o_missing = veritas(
        d,
        &["--state-dir", "st", "resume", "nonexistent", "--force"],
    );
    assert_eq!(code(&o_missing), 3);

    // E4: invalid concurrency 0 with --force -> exit 2
    let o_conc = veritas(
        d,
        &[
            "--state-dir",
            "st",
            "resume",
            "stale-1",
            "--force",
            "--concurrency",
            "0",
        ],
    );
    assert_eq!(code(&o_conc), 2);

    // N3: resume with --force --json -> exit 0, step1 preserved, step2 re-executed
    let o_force = veritas(
        d,
        &[
            "--state-dir",
            "st",
            "resume",
            "stale-1",
            "--force",
            "--json",
        ],
    );
    assert_eq!(code(&o_force), 0, "{}", text(&o_force.stderr));
    let v2 = stdout_json(&o_force);
    assert_eq!(v2["status"], "succeeded");
    assert_eq!(v2["tasks"]["step1"]["finished_at"], step1_ts);
    assert_eq!(v2["tasks"]["step2"]["status"], "succeeded");
}

#[test]
fn cli_resume_preserves_vars_and_accumulates_duration() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let marker = d.join("allow.txt");
    let wf = format!(
        r#"{{
            "name": "vars-dur",
            "defaults": {{"agent": "sh"}},
            "agents": {{"sh": {{"type": "process", "command": "sh", "args": ["-c"]}}}},
            "tasks": [
                {{"id": "step1", "args": ["sleep 0.1 && echo {{vars.env_name}}"]}},
                {{"id": "step2", "depends_on": ["step1"], "args": ["sleep 0.1 && test -f '{}' && echo {{vars.env_name}}"]}}
            ]
        }}"#,
        marker.display()
    );
    std::fs::write(d.join("wf.json"), wf).unwrap();

    // Run 1 with --var env_name=prod, fails at step2
    let o1 = veritas(
        d,
        &[
            "--state-dir",
            "st",
            "run",
            "wf.json",
            "--run-id",
            "vd-1",
            "--var",
            "env_name=prod",
            "--json",
        ],
    );
    assert_eq!(code(&o1), 1, "{}", text(&o1.stderr));
    let v1 = stdout_json(&o1);
    let d1 = v1["duration_ms"].as_u64().expect("d1");
    assert!(d1 >= 80, "expected d1 >= 80, got {d1}");

    // Fix condition and resume WITHOUT --var
    std::fs::write(&marker, "ok").unwrap();
    let o2 = veritas(d, &["--state-dir", "st", "resume", "vd-1", "--json"]);
    assert_eq!(code(&o2), 0, "{}", text(&o2.stderr));
    let v2 = stdout_json(&o2);
    assert_eq!(v2["status"], "succeeded");
    let d2 = v2["duration_ms"].as_u64().expect("d2");
    assert!(d2 >= d1 + 80, "expected d2 ({d2}) >= d1 ({d1}) + 80");
}
