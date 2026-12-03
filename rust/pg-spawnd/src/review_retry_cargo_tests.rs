use super::*;
use pg_worker_core::run::{
    group::{
        Confinement, Grouped, Identity, LaunchError, LaunchSpec, Launcher, RunGroup, RunLimits,
    },
    supervise::{self, Config, NoLimit, Runtime},
};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
};

struct Drain {
    holding: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

struct FixtureLauncher(Mutex<Option<Drain>>);

impl Launcher for FixtureLauncher {
    fn launch(
        &self,
        _: &str,
        spec: &LaunchSpec<'_>,
        _: &Confinement,
        _: &RunLimits,
    ) -> Result<Grouped, LaunchError> {
        let child = Command::new(spec.program).args(spec.args).spawn()?;
        let group = FixtureGroup {
            identity: Identity {
                pid: child.id(),
                start_time: None,
                group: None,
            },
            drain: self.0.lock().unwrap().take(),
            probes: AtomicUsize::new(0),
        };
        Ok(Grouped {
            child,
            group: Box::new(group),
        })
    }
}

struct FixtureGroup {
    identity: Identity,
    drain: Option<Drain>,
    probes: AtomicUsize,
}

impl RunGroup for FixtureGroup {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn members(&self) -> io::Result<Vec<u32>> {
        let Some(drain) = &self.drain else {
            return Ok(vec![]);
        };
        // The stop deadline is zero. Its initial and post-kill probes see
        // survivors. The supervisor then enters its normal ownership drain.
        if self.probes.fetch_add(1, Ordering::Relaxed) < 2 {
            return Ok(vec![self.identity.pid]);
        }
        drain
            .holding
            .send(())
            .expect("fixture dropped the hold observer");
        drain
            .release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .expect("fixture did not release the group");
        Ok(vec![])
    }
    fn terminate(&self) {}
    fn kill(&self) {}
}

#[test]
fn retry_cargo_target_lives_until_the_supervisor_proves_the_group_empty() {
    for (survivors, leased) in [(false, false), (true, false), (true, true)] {
        let state = tempfile::tempdir().unwrap();
        let run_id = pg_worker_core::run::record::new_run_id();
        let scratch = state
            .path()
            .join("launch")
            .join(&run_id)
            .join("plangraph-claude-review-retry");
        let target = scratch.join("cargo-target");
        fs::create_dir_all(&target).unwrap();
        fs::write(scratch.join("keep"), "adapter").unwrap();
        let output = target.join("output");
        fs::write(&output, vec![1; 16384]).unwrap();
        let allocated = || fs::metadata(&output).map_or(0, |meta| meta.blocks() * 512);
        let before = allocated();
        assert!(before >= 16384);
        let previous = json!({"id":"first","harness":"opencode"});
        let leg = json!({"id":"retry","harness":"claude"});
        let mut record = runs::create(
            state.path(),
            &run_id,
            "fixture",
            json!({"role":"review", "cwd":state.path(),
                  "attempts":[{"leg":previous,"status":"failed"}]}),
            Status::Running,
        )
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        let args = json!({"role":"review","card":{},"no_fallthrough":true});
        let launch = crate::launch::LaunchSpec {
            argv: vec!["/bin/true".into()],
            cwd: state.path().into(),
            env: [
                ("CLAUDE_CODE_TMPDIR".into(), scratch.display().to_string()),
                ("CARGO_TARGET_DIR".into(), target.display().to_string()),
            ]
            .into(),
            stdin: Some("review".into()),
            prompt: Some("review".into()),
            warnings: None,
            events: None,
            max_request_tokens: None,
            split_inline_diff: false,
        };
        let mut spec = advance(
            &mut record,
            args.as_object().unwrap().clone(),
            &previous,
            1,
            leg,
            (new_job_id(), launch, None),
            None,
            None,
            &mut None,
        )
        .unwrap_or_else(|error| panic!("{}", error.into_error_data().message));
        // The public supervisor starter initializes a record. Carry forward the
        // attempt rows that advance normally hands to the running supervisor.
        spec.base.insert("role".into(), json!("review"));
        spec.base
            .insert("attempts".into(), record.get("attempts").unwrap().clone());
        assert_eq!(spec.base["attempts"].as_array().unwrap().len(), 2);
        let (holding, observed) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let runtime = Runtime::with(
            Config {
                state_dir: state.path().into(),
                kill_timeout: Duration::ZERO,
                ..Config::default()
            },
            Arc::new(NoLimit),
            Arc::new(FixtureLauncher(Mutex::new(survivors.then_some(Drain {
                holding,
                release: Mutex::new(released),
            })))),
        );
        let handle = supervise::start(&runtime, spec).unwrap();
        let mut lease = None;
        if survivors {
            observed.recv_timeout(Duration::from_secs(5)).unwrap();
            let held = fs::read_to_string(record.path()).unwrap();
            let held: Value = serde_json::from_str(&held).unwrap();
            assert_eq!(held["status"], "failed");
            assert!(held["survivors"]
                .as_array()
                .is_some_and(|pids| !pids.is_empty()));
            assert_eq!(allocated(), before);
            assert!(held["events"].as_array().unwrap().iter().any(|event| {
                event["event"] == "review_cargo_cleanup_skipped" && event["reason"] == "survivors"
            }));
            println!(
                "retry leased={leased}: {}B with survivors recorded",
                allocated()
            );
            if leased {
                lease = Some(
                    pg_worker_core::cargo_cache::try_shared_lease(&target)
                        .unwrap()
                        .unwrap(),
                );
            }
            release.send(()).unwrap();
        }
        handle.join().unwrap();
        let after = allocated();
        println!(
            "retry survivors={survivors} leased={leased}: {before}B before, {after}B after drain"
        );
        assert_eq!(after, if leased { before } else { 0 });
        assert_eq!(target.exists(), leased);
        if survivors {
            let saved = RunRecord::read_path(record.path()).unwrap().to_value();
            let expected = if leased {
                json!({"event":"review_cargo_cleanup_skipped", "reason":"leased_or_changed"})
            } else {
                json!({"event":"review_cargo_reclaimed_after_survivors"})
            };
            assert!(saved["events"].as_array().unwrap().contains(&expected));
        }
        drop(lease);
        assert_eq!(fs::read_to_string(scratch.join("keep")).unwrap(), "adapter");
    }
}

#[test]
fn native_adapter_sweep_leaves_unreclaimed_review_cargo() {
    let state = tempfile::tempdir().unwrap();
    let output = crate::test_python::command()
        .args([
            "-c",
            r#"
import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch
from plangraph.spawner import launch_spec, target as admission
from plangraph.spawner.context_pack import PromptBoundError

state = Path(sys.argv[1])
launch = state / "launch"
service = SimpleNamespace(_path=lambda name: state / "runs" / name / "record.json")
retained = []
for i, survivors, cargo in [(1, [123], True), (2, [], True), (3, [456], False), (4, [], False)]:
    name = f"run-{i:032x}"
    scratch = launch / name / "plangraph-claude-review-test"
    scratch.mkdir(parents=True)
    (scratch / "keep").write_text("fixture")
    if cargo:
        target = scratch / "cargo-target"
        target.mkdir()
        (target / "output").write_text("output")
    row = service._path(name)
    row.parent.mkdir(parents=True)
    row.write_text(json.dumps({"status": "failed", "survivors": survivors}))
    retained.append(scratch)
launch_spec._sweep(service, launch / "current")
assert [path.exists() for path in retained] == [True, True, True, False]
assert all((path / "cargo-target/output").read_text() == "output" for path in retained[:2])

retry = retained[1]
service.state = state
service.runner = SimpleNamespace()
service._leg_prompt = Mock(side_effect=PromptBoundError("fixture prompt bound"))
request = dict(run_id=retry.parent.name, job_id="fixture", role="review", dry_run=True,
               leg={"id": "claude-sonnet-5-5-high"}, writer_families=["openai"],
               prompt="fixture", card={}, cwd=str(state), state=str(state))
with (patch.object(launch_spec, "SpawnService", return_value=service),
      patch.object(launch_spec.context_pack, "annotate", return_value=None),
      patch.object(admission, "admit_leg"),
      patch.object(admission, "quota_paused", return_value=False),
      patch.object(admission, "effective_leg", side_effect=lambda leg, *args, **kw: leg)):
    try:
        launch_spec.build(request)
    except launch_spec.LaunchRefused as err:
        assert err.kind == "inline_diff_failed", err
    else:
        raise AssertionError("prompt refusal was not enforced")
assert (retry / "cargo-target/output").read_text() == "output"
"#,
        ])
        .arg(state.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
