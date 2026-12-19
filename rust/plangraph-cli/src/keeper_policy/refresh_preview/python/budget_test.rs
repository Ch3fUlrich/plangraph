//! Replay a cold generation through the scheduled client and Keeper's close dispatcher.
use super::{
    batch::{invoke, method},
    MethodDef, Object, Python, Raw, Result,
};
use crate::{
    feeder::Transport,
    merge_close::{run_pass, Pass, ScheduleTiming},
};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

const KEY: &str = "alpha:DELIVERY";
static SLOW_DEPLOY: MethodDef = method(c"test_slow_deploy", slow_deploy);
static FETCH: MethodDef = method(c"test_default_ref", fetch);

struct Keeper<'py> {
    py: &'py Python,
    handler: Object<'py>,
    system: Object<'py>,
}

impl Transport for Keeper<'_> {
    /// Send each scheduled request through the same dispatch as an authenticated HTTP write.
    fn call(&self, verb: &str, body: Option<Value>) -> Result<Value> {
        let py = self.py;
        if body
            .as_ref()
            .is_some_and(|body| body["refresh"] == "status")
        {
            let threads = py.module("threading")?.method("enumerate", &[])?;
            let count = threads.method("__len__", &[])?.decode_json()?;
            for index in 0..count {
                let thread = threads.method("__getitem__", &[&py.int(index)?])?;
                if py.decode(&thread.attr("name")?)? == "keeper-merge-index" {
                    thread.method("join", &[&py.int(5)?])?;
                }
            }
        }
        let api = py.module("plangraph.keeper.api")?;
        api.attr("KeeperHandler")?
            .method(
                "_write",
                &[
                    &self.handler,
                    &py.text(verb)?,
                    &py.json(&body)?,
                    &self.system,
                ],
            )?
            .decode_json()
    }
}

/// A cold deployment read must leave time for the next repository and the close step.
pub(in crate::keeper_policy::refresh_preview) fn exercise_cold_scheduled_refresh(py: &Python) {
    let root = tempfile::tempdir().unwrap();
    let git = |at, args: &[&str]| {
        let output = pg_worker_core::git_test_support::command(at)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    let source = root.path().join("source");
    let mirror = root.path().join("mirror");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&mirror).unwrap();
    git(&source, &["init", "-qb", "main"]);
    git(
        &source,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "delivery\n\nPlan-Item: alpha:DELIVERY",
        ],
    );
    git(&mirror, &["init", "-qb", "main"]);
    git(
        &mirror,
        &["remote", "add", "origin", source.to_str().unwrap()],
    );

    for native in [false, true] {
        replay(py, &source, &mirror, native).unwrap();
    }
}

/// Start a fresh Keeper and verify both the fetch allowance and the applying call.
fn replay(py: &Python, source: &Path, mirror: &Path, native: bool) -> Result<()> {
    let routes = py.module("plangraph.keeper.api_routes")?;
    let timing = py.module("plangraph.keeper.timing")?;
    let builtins = py.module("builtins")?;
    let no = builtins.attr("False")?;
    let mock_module = py.module("unittest.mock")?;
    let mock = mock_module.attr("Mock")?;
    let clock = mock.call(&[], &[("return_value", &py.int(100)?)])?;
    let budgets = py.json(&json!([]))?;
    let namespace = py.module("types")?.attr("SimpleNamespace")?;
    let time = namespace.call(&[], &[("monotonic", &clock)])?;
    let store_class = py.module("plangraph.keeper.store")?.attr("Store")?;
    let git = py.module("plangraph.keeper.evidence_git")?.method(
        "GitAdapter",
        &[&py.json(&json!({"alpha":source,"peer":{"path":mirror,"ref":"origin/main"}}))?],
    )?;
    let ctx = py.dict()?;
    ctx.method("__setitem__", &[&py.text("git")?, &git])?;
    let store = store_class.call(&[&mock.call(&[], &[])?], &[("ctx", &ctx)])?;
    let items =
        py.json(&json!([{"key":KEY,"project":"alpha","state":"in_review","kind":"lane"}]))?;
    store.set("_all_items", &py.select_page(&items)?)?;
    let close = mock.call(
        &[],
        &[(
            "return_value",
            &py.json(&json!({"closed":[{"key":KEY}], "merged_not_done":0}))?,
        )],
    )?;
    store.set("close_merged_auto", &close)?;
    let lock = timing
        .attr("KeeperLock")?
        .call(&[], &[("log_timing", &no)])?;
    let server = namespace.call(&[], &[("store", &store), ("lock", &lock)])?;
    let refresh = routes.method("MergeRefresh", &[&server])?;
    server.set("merge_refresh", &refresh)?;
    if native {
        py.daemon_ready(&py.dict()?)?.call(&[&server], &[])?;
    }
    let handler_class = py.module("plangraph.keeper.api")?.attr("KeeperHandler")?;
    let handler = builtins
        .attr("object")?
        .method("__new__", &[&handler_class])?;
    handler.set("server", &server)?;
    let keeper = Keeper {
        py,
        handler,
        system: py.module("plangraph.keeper.auth")?.method(
            "Principal",
            &[
                &py.text("system")?,
                &py.text("system")?,
                &py.json(&json!([]))?,
                &builtins.attr("None")?,
            ],
        )?,
    };
    let patch = mock_module.attr("patch")?.attr("object")?;
    let stack = py.module("contextlib")?.method("ExitStack", &[])?;
    let deploy = py.scoped_callable(&SLOW_DEPLOY, &clock)?;
    let fetch = builtins.method("staticmethod", &[&py.scoped_callable(&FETCH, &budgets)?])?;
    let result = py.with(&stack, |stack| {
        for (object, name, replacement) in [
            (
                &py.module("plangraph.keeper.store_close")?,
                "unnamed_deploy",
                &deploy,
            ),
            (&store_class, "_refresh_merged_default_ref", &fetch),
            (&routes, "monotonic", &clock),
            (&timing, "time", &time),
        ] {
            stack.method(
                "enter_context",
                &[&patch.call(&[object, &py.text(name)?, replacement], &[])?],
            )?;
        }
        Ok(run_pass(
            &keeper,
            &keeper,
            None,
            true,
            None,
            false,
            ScheduleTiming::new(Duration::ZERO, Duration::from_secs(400)),
            &mut |_| Ok(()),
        ))
    })?;
    let budgets: Vec<(String, f64)> = budgets.decode_json()?;
    assert_eq!(
        budgets,
        [
            ("alpha".into(), 20.),
            ("peer".into(), if native { 20. } else { 0. })
        ]
    );
    if native {
        let Pass::Done(done) = result.unwrap() else {
            panic!("cold generation did not finish");
        };
        assert!(
            done.text.contains(&format!("closed\t{KEY}\t\n")),
            "{done:?}"
        );
        close.method("assert_called_once", &[])?;
        let kwargs: Value = close.attr("call_args")?.attr("kwargs")?.decode_json()?;
        assert!(kwargs["apply"] == true && kwargs["frozen"] == true);
        let warmed = store.attr("_warmed")?;
        assert!(warmed
            .method("__contains__", &[&py.text("peer")?])?
            .truth()?);
        assert_eq!(
            git.attr("_context_work_index")?
                .method("__len__", &[])?
                .decode_json::<u64>()?,
            2
        );
        let key = py.arguments(&[&py.text("alpha")?, &py.text(KEY)?])?;
        let deploy = store.attr("_deploy_warm")?.method("__getitem__", &[&key])?;
        assert_eq!(
            deploy
                .method("__getitem__", &[&py.text("changes")?])?
                .decode_json::<Value>()?,
            json!([])
        );
    } else {
        let error = result.unwrap_err();
        assert!(
            error.starts_with("keeper merge index refresh failed"),
            "{error}"
        );
        close.method("assert_not_called", &[])?;
    }
    Ok(())
}

/// Inject the old cold-path expense only when the original fallback is called.
unsafe extern "C" fn slow_deploy(clock: Raw, args: Raw) -> Raw {
    invoke(clock, args, |py, clock, _| {
        clock.set("return_value", &py.int(281)?)?;
        Err("cold deployment snapshot exhausted the generation".into())
    })
}

/// Observe the real Keeper I/O deadline before fetching the fixture's default ref.
unsafe extern "C" fn fetch(budgets: Raw, args: Raw) -> Raw {
    invoke(budgets, args, |py, budgets, args| {
        let git = args.tuple_at(0)?;
        let project = args.tuple_at(1)?;
        let remaining = py
            .module("plangraph.keeper.timing")?
            .method("io_timeout", &[&py.int(20)?])?;
        budgets.method("append", &[&py.arguments(&[&project, &remaining])?])?;
        let fetched = if py.decode(&project)? == "alpha" {
            true
        } else if !remaining.truth()? {
            false
        } else {
            let path = git.method("repo_path", &[&project])?;
            let args = py.json(&json!(["fetch", "--no-tags", "origin"]))?;
            git.method("_run", &[&path, &args])?
                .attr("returncode")?
                .decode_json::<i32>()?
                == 0
        };
        Ok(Some(py.json(&fetched)?))
    })
}
