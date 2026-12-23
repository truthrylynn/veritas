//! Filesystem-backed run store under `<state_dir>/runs/<run_id>/`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::StoreError;
use crate::event::{EventEnvelope, EventSink};
use crate::model::{RunState, RunStatus, Workflow};

#[derive(Debug, Clone)]
pub struct RunStore {
    root_dir: PathBuf,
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

impl RunStore {
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    fn runs_dir(&self) -> PathBuf {
        self.root_dir.join("runs")
    }

    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.runs_dir().join(run_id)
    }

    /// Creates the run directory, snapshot, initial state and empty event log.
    pub fn init_run(&self, workflow: &Workflow, state: &RunState) -> Result<PathBuf, StoreError> {
        let id = &state.run_id;
        let valid = !id.is_empty()
            && id != "latest"
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
            && !id.starts_with('.');
        let dir = self.run_dir(id);
        if !valid {
            return Err(StoreError::Io {
                path: dir,
                source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid run id"),
            });
        }
        if dir.exists() {
            return Err(StoreError::Io {
                path: dir,
                source: std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "run already exists",
                ),
            });
        }
        fs::create_dir_all(dir.join("outputs")).map_err(io_err(&dir))?;
        let wf_path = dir.join("workflow.json");
        let json = serde_json::to_vec_pretty(workflow).map_err(serde_err(&wf_path))?;
        fs::write(&wf_path, json).map_err(io_err(&wf_path))?;
        let ev_path = dir.join("events.jsonl");
        fs::write(&ev_path, b"").map_err(io_err(&ev_path))?;
        self.save_state(state)?;
        Ok(dir)
    }

    /// Atomically writes `state.json` (tmp file + rename).
    pub fn save_state(&self, state: &RunState) -> Result<(), StoreError> {
        let dir = self.run_dir(&state.run_id);
        let final_path = dir.join("state.json");
        let tmp = dir.join(format!("state.json.tmp.{}", std::process::id()));
        let json = serde_json::to_vec_pretty(state).map_err(serde_err(&final_path))?;
        {
            let mut f = fs::File::create(&tmp).map_err(io_err(&tmp))?;
            f.write_all(&json).map_err(io_err(&tmp))?;
            f.flush().map_err(io_err(&tmp))?;
        }
        fs::rename(&tmp, &final_path).map_err(io_err(&final_path))?;
        Ok(())
    }

    pub fn append_event(&self, envelope: &EventEnvelope) -> Result<(), StoreError> {
        let path = self.run_dir(&envelope.run_id).join("events.jsonl");
        let mut line = serde_json::to_vec(envelope).map_err(serde_err(&path))?;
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

    pub fn save_task_output(
        &self,
        run_id: &str,
        task_id: &str,
        stdout: &str,
        stderr: &str,
    ) -> Result<(PathBuf, PathBuf), StoreError> {
        let dir = self.run_dir(run_id).join("outputs");
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let out = dir.join(format!("{task_id}.stdout"));
        let err = dir.join(format!("{task_id}.stderr"));
        fs::write(&out, stdout).map_err(io_err(&out))?;
        fs::write(&err, stderr).map_err(io_err(&err))?;
        Ok((out, err))
    }

    fn run_names(&self) -> Result<Vec<String>, StoreError> {
        let dir = self.runs_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir).map_err(io_err(&dir))? {
            let entry = entry.map_err(io_err(&dir))?;
            if entry.path().is_dir()
                && let Some(n) = entry.file_name().to_str()
            {
                names.push(n.to_string());
            }
        }
        names.sort();
        Ok(names)
    }

    fn read_state(&self, run_id: &str) -> Result<RunState, StoreError> {
        let path = self.run_dir(run_id).join("state.json");
        let bytes = fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StoreError::RunNotFound(run_id.to_string())
            } else {
                StoreError::Io {
                    path: path.clone(),
                    source: e,
                }
            }
        })?;
        serde_json::from_slice(&bytes).map_err(serde_err(&path))
    }

    /// Resolves an exact id, unique prefix, or `latest`.
    pub fn resolve_run_id(&self, key: &str) -> Result<String, StoreError> {
        let names = self.run_names()?;
        if key == "latest" {
            let mut best: Option<(chrono::DateTime<chrono::Utc>, String)> = None;
            for n in &names {
                if let Ok(s) = self.read_state(n) {
                    let cand = (s.started_at, n.clone());
                    if best.as_ref().is_none_or(|b| cand > *b) {
                        best = Some(cand);
                    }
                }
            }
            return best
                .map(|(_, n)| n)
                .ok_or_else(|| StoreError::NoRunsFound(self.root_dir.clone()));
        }
        if names.iter().any(|n| n == key) {
            return Ok(key.to_string());
        }
        let matches: Vec<String> = names
            .into_iter()
            .filter(|n| !key.is_empty() && n.starts_with(key))
            .collect();
        match matches.len() {
            0 => Err(StoreError::RunNotFound(key.to_string())),
            1 => Ok(matches.into_iter().next().expect("one match")),
            _ => Err(StoreError::AmbiguousRunPrefix {
                prefix: key.to_string(),
                matches,
            }),
        }
    }

    pub fn load_state(&self, run_id_or_prefix: &str) -> Result<RunState, StoreError> {
        let id = self.resolve_run_id(run_id_or_prefix)?;
        self.read_state(&id)
    }

    pub fn load_events(&self, run_id: &str) -> Result<Vec<EventEnvelope>, StoreError> {
        let id = self.resolve_run_id(run_id)?;
        let path = self.run_dir(&id).join("events.jsonl");
        let text = fs::read_to_string(&path).map_err(io_err(&path))?;
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).map_err(serde_err(&path)))
            .collect()
    }

    pub fn load_workflow(&self, run_id_or_prefix: &str) -> Result<Workflow, StoreError> {
        let id = self.resolve_run_id(run_id_or_prefix)?;
        let path = self.run_dir(&id).join("workflow.json");
        let bytes = fs::read(&path).map_err(io_err(&path))?;
        serde_json::from_slice(&bytes).map_err(serde_err(&path))
    }

    pub fn load_task_output(
        &self,
        run_id: &str,
        task_id: &str,
    ) -> Result<(String, String), StoreError> {
        let dir = self.run_dir(run_id).join("outputs");
        let out_path = dir.join(format!("{task_id}.stdout"));
        let err_path = dir.join(format!("{task_id}.stderr"));
        let stdout = fs::read_to_string(&out_path).map_err(io_err(&out_path))?;
        let stderr = match fs::read_to_string(&err_path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(io_err(&err_path)(e)),
        };
        Ok((stdout, stderr))
    }

    /// Lists runs newest first, optionally filtered by status.
    pub fn list_runs(
        &self,
        status_filter: Option<RunStatus>,
        limit: usize,
    ) -> Result<Vec<RunState>, StoreError> {
        let mut runs: Vec<RunState> = self
            .run_names()?
            .iter()
            .filter_map(|n| self.read_state(n).ok())
            .filter(|s| status_filter.is_none_or(|f| s.status == f))
            .collect();
        runs.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| b.run_id.cmp(&a.run_id))
        });
        runs.truncate(limit);
        Ok(runs)
    }
}

impl EventSink for RunStore {
    fn append_event(&self, envelope: &EventEnvelope) -> Result<(), StoreError> {
        RunStore::append_event(self, envelope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::RunEvent;
    use crate::model::{TaskState, TaskStatus};
    use chrono::{Duration, Utc};
    use std::collections::BTreeMap;

    fn workflow() -> Workflow {
        serde_json::from_str(r#"{"name":"w","tasks":[{"id":"a"}]}"#).unwrap()
    }

    fn state(id: &str, offset_secs: i64, status: RunStatus) -> RunState {
        let mut tasks = BTreeMap::new();
        tasks.insert("a".to_string(), TaskState::new("a", "m", false));
        RunState {
            run_id: id.into(),
            workflow_name: "w".into(),
            workflow_path: None,
            status,
            concurrency: 1,
            fail_fast: false,
            started_at: Utc::now() + Duration::seconds(offset_secs),
            finished_at: None,
            duration_ms: None,
            tasks,
            task_order: vec!["a".into()],
            vars: BTreeMap::new(),
        }
    }

    fn ev(run: &str, seq: u64) -> EventEnvelope {
        EventEnvelope {
            seq,
            timestamp: Utc::now(),
            run_id: run.into(),
            event: RunEvent::TaskQueued {
                task_id: "a".into(),
            },
        }
    }

    #[test]
    fn roundtrip_state_events_outputs() {
        let tmp = tempfile::tempdir().unwrap();
        let store = RunStore::new(tmp.path().join(".veritas"));
        let mut st = state("20260101-000000-aaaaaaaa", 0, RunStatus::Running);
        let dir = store.init_run(&workflow(), &st).unwrap();
        assert!(dir.join("workflow.json").exists());
        assert!(dir.join("events.jsonl").exists());
        assert!(dir.join("outputs").is_dir());

        st.status = RunStatus::Succeeded;
        st.tasks.get_mut("a").unwrap().status = TaskStatus::Succeeded;
        store.save_state(&st).unwrap();
        assert!(
            !dir.join(format!("state.json.tmp.{}", std::process::id()))
                .exists()
        );
        let back = store.load_state(&st.run_id).unwrap();
        assert_eq!(back.status, RunStatus::Succeeded);
        assert_eq!(back.tasks["a"].status, TaskStatus::Succeeded);

        store.append_event(&ev(&st.run_id, 1)).unwrap();
        store.append_event(&ev(&st.run_id, 2)).unwrap();
        let events = store.load_events(&st.run_id).unwrap();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);

        let (o, e) = store
            .save_task_output(&st.run_id, "a", "out", "err")
            .unwrap();
        assert_eq!(std::fs::read_to_string(o).unwrap(), "out");
        assert_eq!(std::fs::read_to_string(e).unwrap(), "err");
    }

    #[test]
    fn latest_prefix_ambiguous_and_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = RunStore::new(tmp.path());
        assert!(matches!(
            store.load_state("latest"),
            Err(StoreError::NoRunsFound(_))
        ));
        for (id, off) in [
            ("20260101-000000-aaaaaaaa", 0),
            ("20260101-000100-bbbbbbbb", 10),
            ("20260202-000000-cccccccc", 20),
        ] {
            store
                .init_run(&workflow(), &state(id, off, RunStatus::Succeeded))
                .unwrap();
        }
        assert_eq!(
            store.load_state("latest").unwrap().run_id,
            "20260202-000000-cccccccc"
        );
        assert_eq!(
            store.load_state("20260202").unwrap().run_id,
            "20260202-000000-cccccccc"
        );
        assert_eq!(
            store.load_state("20260101-000000-aaaaaaaa").unwrap().run_id,
            "20260101-000000-aaaaaaaa"
        );
        match store.load_state("20260101") {
            Err(StoreError::AmbiguousRunPrefix { matches, .. }) => assert_eq!(matches.len(), 2),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            store.load_state("nope"),
            Err(StoreError::RunNotFound(_))
        ));
    }

    #[test]
    fn list_runs_sorted_filtered_limited() {
        let tmp = tempfile::tempdir().unwrap();
        let store = RunStore::new(tmp.path());
        assert!(store.list_runs(None, 10).unwrap().is_empty());
        store
            .init_run(&workflow(), &state("r1", 0, RunStatus::Succeeded))
            .unwrap();
        store
            .init_run(&workflow(), &state("r2", 10, RunStatus::Failed))
            .unwrap();
        store
            .init_run(&workflow(), &state("r3", 20, RunStatus::Succeeded))
            .unwrap();
        let all = store.list_runs(None, 10).unwrap();
        assert_eq!(
            all.iter().map(|s| s.run_id.as_str()).collect::<Vec<_>>(),
            ["r3", "r2", "r1"]
        );
        let failed = store.list_runs(Some(RunStatus::Failed), 10).unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].run_id, "r2");
        assert_eq!(store.list_runs(None, 2).unwrap().len(), 2);
    }

    #[test]
    fn rejects_duplicate_and_invalid_run_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let store = RunStore::new(tmp.path());
        store
            .init_run(&workflow(), &state("dup", 0, RunStatus::Running))
            .unwrap();
        assert!(
            store
                .init_run(&workflow(), &state("dup", 0, RunStatus::Running))
                .is_err()
        );
        assert!(
            store
                .init_run(&workflow(), &state("../evil", 0, RunStatus::Running))
                .is_err()
        );
        assert!(
            store
                .init_run(&workflow(), &state("latest", 0, RunStatus::Running))
                .is_err()
        );
    }

    #[test]
    fn load_workflow_and_task_output_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = RunStore::new(tmp.path());
        let wf = workflow();
        store
            .init_run(&wf, &state("run1", 0, RunStatus::Failed))
            .unwrap();
        store
            .save_task_output("run1", "t1", "out-text", "err-text")
            .unwrap();

        let loaded_wf = store.load_workflow("run1").unwrap();
        assert_eq!(loaded_wf.name, wf.name);
        assert_eq!(loaded_wf.tasks.len(), wf.tasks.len());

        let latest_wf = store.load_workflow("latest").unwrap();
        assert_eq!(latest_wf.name, wf.name);

        let (out, err) = store.load_task_output("run1", "t1").unwrap();
        assert_eq!(out, "out-text");
        assert_eq!(err, "err-text");
    }

    #[test]
    fn load_workflow_missing_or_corrupt_returns_error() {
        let tmp = tempfile::tempdir().unwrap();
        let store = RunStore::new(tmp.path());
        store
            .init_run(&workflow(), &state("run1", 0, RunStatus::Failed))
            .unwrap();
        let wf_path = store.run_dir("run1").join("workflow.json");
        std::fs::remove_file(&wf_path).unwrap();
        assert!(matches!(
            store.load_workflow("run1"),
            Err(StoreError::Io { .. })
        ));

        std::fs::write(&wf_path, "{broken json").unwrap();
        assert!(matches!(
            store.load_workflow("run1"),
            Err(StoreError::Serde { .. })
        ));
    }
}
